use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use command::r#async::Command;
use itertools::Itertools as _;
use tokio::sync::OnceCell;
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
    channel_refused: OnceCell<bool>,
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
            Ok::<_, anyhow::Error>(refused)
        });
        // Bound the wait for every caller. Dropping an unfinished initializer
        // kills its SSH child and leaves the cell available for a later probe.
        let refused = futures_lite::future::or(decision, async {
            Timer::after(timeout).await;
            Err(anyhow!("SSH session channel probe timed out"))
        })
        .await?;
        Ok(refused.then_some(fallback))
    }

    async fn run_ssh(&self, command_str: &str, probe: bool) -> Result<CommandOutput> {
        let ssh_args = [
            "-o",
            if probe {
                "LogLevel=ERROR"
            } else {
                "LogLevel=QUIET"
            },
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

// Only trust OpenSSH's own mux refusal on a fixed, side-effect-free probe.
// Never retry an arbitrary command based on its output or exit code.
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
        if let Some(fallback) = self
            .fallback_for(self.run_ssh("true", true), PROBE_TIMEOUT)
            .await?
        {
            return fallback
                .execute_command(
                    command,
                    shell,
                    current_directory_path,
                    environment_variables,
                    execute_command_options,
                )
                .await;
        }

        // We can't use `.env` and `.current_dir` here to set the PATH and current dir respectively
        // since this is run locally. We just need the subprocess to send the bytes over the
        // ssh connection. That's why we explicitly set the path and cwd as part of command_str.
        let mut command_str = String::new();
        if let Some(environment_variables) = environment_variables {
            let env_vars = environment_variables
                .into_iter()
                .map(|(key, value)| (key, EnvVarValue::Constant(value)))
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

        self.run_ssh(&command_str, false).await
    }

    fn uses_in_band(&self) -> bool {
        self.channel_refused.get() == Some(&true)
    }

    fn has_in_band_fallback(&self) -> bool {
        self.fallback.is_some() && self.channel_refused.get() != Some(&false)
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
