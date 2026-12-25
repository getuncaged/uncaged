use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use command::r#async::Command;
use futures_lite::future::or;
use itertools::Itertools as _;
use tokio::sync::{Mutex, OnceCell};
use uncaged_ui::r#async::Timer;

use super::shared::shell_escape_single_quotes;
use super::{CommandExecutor, CommandOutput, ExecuteCommandOptions, InBandCommandExecutor};
use crate::env_vars::{serialize_variables_for_shell, EnvVarValue};
use crate::terminal::shell::Shell;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// `CommandExecutor` implementation that executes the given `command` in a forked process
/// that establishes a one-off SSH session with the same remote host as the active SSH session
/// using SSH's ControlMaster/ControlPath feature. This is typically used to run generator
/// commands for remote SSH sessions.
#[derive(Debug)]
pub struct RemoteCommandExecutor {
    control_socket_path: PathBuf,
    wsl_distro: Option<String>,
    fallback: Option<Arc<InBandCommandExecutor>>,
    channel_refused: OnceCell<AtomicBool>,
    master_slot: Mutex<()>,
}

impl RemoteCommandExecutor {
    pub fn new(
        control_socket_path: PathBuf,
        wsl_distro: Option<String>,
        fallback: Option<Arc<InBandCommandExecutor>>,
    ) -> Self {
        Self {
            control_socket_path,
            wsl_distro,
            fallback,
            channel_refused: OnceCell::new(),
            master_slot: Mutex::new(()),
        }
    }

    /// Share one capability check across concurrent startup requests. A new
    /// connection gets a new decision, even when it connects to the same host.
    async fn fallback_for(
        &self,
        probe: impl Future<Output = Result<CommandOutput>>,
        timeout: Duration,
    ) -> Result<Option<&InBandCommandExecutor>> {
        let Some(fallback) = self.fallback.as_deref() else {
            return Ok(None);
        };
        let decision = self.channel_refused.get_or_try_init(|| async {
            let output = probe.await?;
            let refused = channel_refused(&output);
            if refused {
                log::info!("SSH master refused a session channel, using in-band generators for this session");
            }
            Ok::<_, anyhow::Error>(AtomicBool::new(refused))
        });
        // Bound the wait for every caller. Dropping an unfinished initializer
        // kills its SSH child and leaves the cell available for a later probe.
        let refused = or(decision, async {
            Timer::after(timeout).await;
            Err(anyhow!("SSH session channel probe timed out"))
        })
        .await?;
        Ok(refused.load(Ordering::Relaxed).then_some(fallback))
    }

    // Completions, prompt chips and agent tools can all submit work independently.
    // Serialize just the SSH children. Never hold the slot while waiting on the PTY.
    async fn try_master(
        &self,
        probe: impl Future<Output = Result<CommandOutput>>,
        command: impl Future<Output = Result<CommandOutput>>,
        timeout: Duration,
    ) -> Result<Option<CommandOutput>> {
        if self.fallback_for(probe, PROBE_TIMEOUT).await?.is_some() {
            return Ok(None);
        }
        let _slot = self.master_slot.lock().await;
        // A preceding request may have switched this session while we waited.
        if self.uses_in_band() {
            return Ok(None);
        }
        // Start the deadline only once this helper owns the slot. Dropping
        // run_ssh kills the local child. A timeout says nothing about whether
        // the remote command ran, so do not retry it or change transports.
        let output = or(command, async {
            Timer::after(timeout).await;
            Err(anyhow!("Background SSH command timed out"))
        })
        .await?;
        if let Some(refused) = self
            .channel_refused
            .get()
            .filter(|_| channel_refused(&output))
        {
            refused.store(true, Ordering::Relaxed);
            log::info!("SSH master refused a later session channel, switching future generators to in-band");
            // Returning an error preserves the last listing. Never replay a
            // command based on stderr that could also come from the command.
            return Err(anyhow!("SSH master refused a session channel"));
        }
        Ok(Some(output))
    }

    async fn run_ssh(&self, command_str: &str) -> Result<CommandOutput> {
        let ssh_args = [
            "-o",
            "LogLevel=ERROR",
            "-o",
            "BatchMode=yes",
            // Only the existing master can reach the intended host. If the
            // socket fails, prevent SSH from connecting directly to placeholder.
            "-o",
            "ProxyCommand=false",
            // Disable X11 forwarding, as none of our background commands
            // should need it, and it can cause warnings to appear in the
            // user's session.
            "-o",
            "ForwardX11=no",
            "-o",
            &format!(
                "ControlPath={}",
                self.control_socket_path
                    .to_str()
                    .ok_or_else(|| anyhow!("socket path must exist"))?
            ),
            "placeholder@placeholder",
            command_str,
        ];

        // If the SSH session originated from WSL, the ControlPath also exists inside WSL.
        // Therefore, SSH commands directly from the Windows host will not work. They must be run
        // inside that same WSL instance
        let mut command = match &self.wsl_distro {
            None => Command::new("ssh"),
            Some(distro_name) => {
                let mut command = Command::new("wsl");
                command.args(["-d", distro_name.as_str(), "-e", "ssh"]);
                command
            }
        };

        command.args(ssh_args);
        command
            .kill_on_drop(true)
            .output()
            .await
            .map(|output| output.into())
            .map_err(|e| anyhow!(e))
    }
}

// A generic PTY channel error or exit 255 alone does not identify a mux refusal.
fn channel_refused(output: &CommandOutput) -> bool {
    output.exit_code.is_some_and(|code| code.value() == 255)
        && output.stdout.is_empty()
        && String::from_utf8_lossy(&output.stderr).lines().any(|line| {
            line == "mux_client_request_session: session request failed: Session open refused by peer"
        })
}

#[async_trait]
impl CommandExecutor for RemoteCommandExecutor {
    async fn execute_command(
        &self,
        command: &str,
        shell: &Shell,
        current_directory_path: Option<&str>,
        environment_variables: Option<HashMap<String, String>>,
        execute_command_options: ExecuteCommandOptions,
    ) -> Result<CommandOutput> {
        // We can't use `.env` and `.current_dir` here to set the PATH and current dir respectively
        // since this is run locally. We just need the subprocess to send the bytes over the
        // ssh connection. That's why we explicitly set the path and cwd as part of command_str.
        let mut command_str = String::new();
        if let Some(environment_variables) = &environment_variables {
            let env_vars = environment_variables
                .iter()
                .map(|(key, value)| (key, EnvVarValue::Constant(value.clone())))
                .collect_vec();
            let env_vars_str = serialize_variables_for_shell(
                env_vars.iter().map(|(key, value)| (key.as_str(), value)),
                shell.shell_type(),
            );
            command_str.push_str(&env_vars_str);
            command_str.push(';');
        }
        if let Some(current_directory_path) = current_directory_path {
            // Ensure the path escapes embedded single quotes from the remote host's serialized block.
            let escaped_path =
                shell_escape_single_quotes(current_directory_path, shell.shell_type());
            command_str.push_str(&format!("cd '{escaped_path}' && "));
        }
        command_str.push_str(command);

        if let Some(output) = self
            .try_master(
                self.run_ssh("true"),
                self.run_ssh(&command_str),
                execute_command_options.ssh_timeout,
            )
            .await?
        {
            return Ok(output);
        }
        self.fallback
            .as_ref()
            .ok_or_else(|| anyhow!("Missing in-band SSH fallback"))?
            .execute_command(
                command,
                shell,
                current_directory_path,
                environment_variables,
                execute_command_options,
            )
            .await
    }

    fn uses_in_band(&self) -> bool {
        self.channel_refused
            .get()
            .is_some_and(|refused| refused.load(Ordering::Relaxed))
    }

    fn has_in_band_fallback(&self) -> bool {
        self.fallback.is_some()
    }

    fn cancel_active_commands(&self) {
        if let Some(executor) = &self.fallback {
            executor.cancel_active_commands();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    /// The RemoteCommandExecutor can't be run in parallel because a remote box could have a value
    /// of `MaxSessions` (the max number of open sessions for a single connection) that is less than
    /// the number of commands we'd be trying to run in in parallel. Functionally, this would result
    /// in  `channel: open  failed` messages sent back over the PTY in the running sessions.
    fn supports_parallel_command_execution(&self) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "remote_command_executor_tests.rs"]
mod tests;
