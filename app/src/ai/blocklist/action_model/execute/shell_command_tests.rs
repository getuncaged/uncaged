use std::sync::Arc;

use async_channel::unbounded;
use futures::channel::oneshot;
use parking_lot::FairMutex;
use uncaged_ui::{App, EntityId};

use super::{
    prepare_agent_command, unwrap_agent_command, BlockSelector, ShellCommandDelay,
    ShellCommandExecutor, ShellType,
};
use crate::ai::agent::conversation::AIConversationId;
use crate::ai::agent::task::TaskId;
use crate::ai::agent::{
    AIAgentAction, AIAgentActionResultType, AIAgentActionType, ReadShellCommandOutputResult,
};
use crate::ai::blocklist::action_model::execute::{AnyActionExecution, ExecuteActionInput};
use crate::terminal::event::{BlockMetadataReceivedEvent, BlockWorkingDirectoryUpdatedEvent};
use crate::terminal::model::block::{AgentInteractionMetadata, BlockId, BlockMetadata};
use crate::terminal::model::session::active_session::ActiveSession;
use crate::terminal::model::session::Sessions;
use crate::terminal::model::terminal_model::{BlockIndex, TerminalModel};
use crate::terminal::model_events::{ModelEvent, ModelEventDispatcher};

/// Locks in the contract that `ShellCommandExecutor`'s requested-command finish
/// detector reacts only to `BlockMetadataReceived` (precmd) and not to
/// `BlockWorkingDirectoryUpdated` (OSC 7). The detector relies on
/// `BlockMetadataReceived` firing exactly once per block; OSC 7 can fire many
/// times per block, so wiring it into the detector would resolve the wait
/// future before the requested command actually finishes.
#[test]
fn block_working_directory_updated_does_not_drain_finish_senders() {
    App::test((), |mut app| async move {
        let terminal_view_id = EntityId::new();
        let sessions = app.add_model(|_| Sessions::new_for_test());
        let (_model_events_tx, model_events_rx) = unbounded();
        let model_event_dispatcher =
            app.add_model(|ctx| ModelEventDispatcher::new(model_events_rx, sessions.clone(), ctx));
        let active_session = app.add_model(|ctx| {
            ActiveSession::new(sessions.clone(), model_event_dispatcher.clone(), ctx)
        });
        let terminal_model = Arc::new(FairMutex::new(TerminalModel::mock(None, None)));
        let executor = app.add_model(|ctx| {
            ShellCommandExecutor::new(
                active_session,
                terminal_model.clone(),
                &model_event_dispatcher,
                terminal_view_id,
                ctx,
            )
        });

        let block_id = BlockId::new();
        let selector = BlockSelector::Id(block_id);
        let (tx, _rx) = oneshot::channel::<()>();
        executor.update(&mut app, |executor, _ctx| {
            executor.block_finished_senders.insert(selector, tx);
        });
        assert_eq!(
            app.read(|ctx| executor.as_ref(ctx).block_finished_senders.len()),
            1
        );

        // OSC 7 update — must NOT drain or resolve the finish sender.
        model_event_dispatcher.update(&mut app, |_dispatcher, ctx| {
            ctx.emit(ModelEvent::BlockWorkingDirectoryUpdated(
                BlockWorkingDirectoryUpdatedEvent {
                    block_metadata: BlockMetadata::new(None, Some("/tmp/new".to_string())),
                    block_index: BlockIndex::zero(),
                    is_for_in_band_command: false,
                    is_done_bootstrapping: true,
                },
            ));
        });
        assert_eq!(
            app.read(|ctx| executor.as_ref(ctx).block_finished_senders.len()),
            1,
            "BlockWorkingDirectoryUpdated must not touch block_finished_senders — \
             that map is reserved for precmd (BlockMetadataReceived)"
        );

        // Precmd event — the senders map should be drained (and since the
        // block isn't in the terminal model, the sender is dropped).
        model_event_dispatcher.update(&mut app, |_dispatcher, ctx| {
            ctx.emit(ModelEvent::BlockMetadataReceived(
                BlockMetadataReceivedEvent {
                    block_metadata: BlockMetadata::new(None, Some("/tmp/precmd".to_string())),
                    block_index: BlockIndex::zero(),
                    is_after_in_band_command: false,
                    is_done_bootstrapping: true,
                },
            ));
        });
        assert_eq!(
            app.read(|ctx| executor.as_ref(ctx).block_finished_senders.len()),
            0,
            "BlockMetadataReceived should drain the finish senders"
        );
    });
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn agent_command_exit_and_shell_options_stay_in_the_tool_call() {
    use command::blocking::Command;

    fn assert_isolation(shell: ShellType, executable: &str) {
        for suppress_pager in [false, true] {
            let prepare = |script| prepare_agent_command(script, Some(shell), suppress_pager);
            let pipeline = prepare("false | true");
            let exit = prepare("echo stdout-line; echo stderr-line >&2; exit 3 # done");
            let fail = prepare("set -eu; cd /; export TOOL_VAR=changed; false; echo unreachable");
            let heredoc = prepare("cat <<'END'\nquoted ' ) $HOME\nEND");
            let script = format!(
                r#"before=$PWD
TOOL_VAR=original
set -o pipefail
{pipeline}
echo "enabled=$?"
set +o pipefail
{pipeline}
echo "disabled=$?"
{exit}
echo "exit=$?"
{fail}
echo "failure=$?"
false
test "$before" = "$PWD" || exit 9
echo "$TOOL_VAR"
{heredoc}
echo alive"#
            );
            let output = Command::new(executable)
                .args(["-c", &script])
                .output()
                .unwrap();
            assert!(output.status.success(), "{shell:?}: {output:?}");
            assert_eq!(output.stderr, b"stderr-line\n");
            assert_eq!(
                output.stdout,
                b"enabled=1\ndisabled=0\nstdout-line\nexit=3\nfailure=1\noriginal\nquoted ' ) $HOME\nalive\n"
            );
        }
    }

    assert_isolation(ShellType::Bash, "/bin/bash");
    #[cfg(target_os = "macos")]
    assert_isolation(ShellType::Zsh, "/bin/zsh");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn agent_command_fires_parent_bash_debug_trap_before_execution() {
    use command::blocking::Command;

    for pager in [false, true] {
        let wrapped = prepare_agent_command("echo running; exit 3", Some(ShellType::Bash), pager);
        let script = format!("trap 'echo started' DEBUG\n{wrapped}");
        let output = Command::new("/bin/bash")
            .args(["--norc", "-c", &script])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"started\nrunning\n");
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn pager_status_uses_the_running_shell_even_when_session_metadata_is_stale() {
    use command::blocking::Command;

    fn assert_pager_status(reported: ShellType, executable: &str) {
        let wrapped = prepare_agent_command("exit 3", Some(reported), true);
        let script = format!("set -u\n{wrapped}");
        let output = Command::new(executable)
            .args(["-c", &script])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    }

    assert_pager_status(ShellType::Zsh, "/bin/bash");
    #[cfg(target_os = "macos")]
    assert_pager_status(ShellType::Bash, "/bin/zsh");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn shell_title_shows_the_original_agent_command() {
    use command::blocking::Command;

    /// Copies a top-level function out of a bootstrap script by matching its indentation.
    fn shell_function(script: &str, name: &str) -> String {
        let lines = script
            .lines()
            .skip_while(|line| !line.contains(name) || !line.ends_with('{'))
            .collect::<Vec<_>>();
        let first = lines.first().expect("function should exist");
        let indent = &first[..first.len() - first.trim_start().len()];
        let end = lines
            .iter()
            .position(|line| *line == format!("{indent}}}"))
            .expect("function should end");
        lines[..=end].join("\n")
    }

    fn assert_titles(shell: ShellType, executable: &str, bootstrap: &str, expected_exit: &str) {
        let functions = ["warp_title", "warp_set_title_active_on_preexec"]
            .map(|name| shell_function(bootstrap, name))
            .join("\n");
        let title = |command: &str| {
            let script =
                format!("{functions}\nwarp_set_title_active_on_preexec \"$1\" \"$1\" \"$1\"");
            let output = Command::new(executable)
                .args(["-c", &script, "title", command])
                .output()
                .unwrap();
            assert!(output.stderr.is_empty(), "{shell:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        };

        assert_eq!(title("exit 3"), expected_exit);
        for command in [
            "exit 3",
            " echo token",
            "echo 'it'\"'\"'s' \"$HOME\" 100%",
            "cat <<'EOF'\n# body\n('x')\nEOF",
            "git log --oneline --graph --decorate # ')",
        ] {
            for suppress_pager in [false, true] {
                let wrapped = prepare_agent_command(command, Some(shell), suppress_pager);
                assert_eq!(title(&wrapped), title(command), "{shell:?}: {wrapped}");
            }
        }
    }

    assert_titles(
        ShellType::Bash,
        "/bin/bash",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/bundled/bootstrap/bash_body.sh"
        )),
        "\u{1b}]0;exit 3\u{7}",
    );
    #[cfg(target_os = "macos")]
    assert_titles(
        ShellType::Zsh,
        "/bin/zsh",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/bundled/bootstrap/zsh_body.sh"
        )),
        // The Zsh title is only the command's name.
        "\u{1b}]0;exit\u{7}",
    );
}

#[test]
fn agent_commands_keep_other_shells_pager_behavior() {
    for shell in [None, Some(ShellType::Fish), Some(ShellType::PowerShell)] {
        assert_eq!(prepare_agent_command("ls", shell, false), "ls");
    }
    assert_eq!(prepare_agent_command("ls", None, true), "ls");
    assert_eq!(
        prepare_agent_command("ls", Some(ShellType::Fish), true),
        "begin; ls ;end | command cat"
    );
    assert_eq!(
        prepare_agent_command("ls", Some(ShellType::PowerShell), true),
        r"(ls) | \Out-Host"
    );
}

#[test]
fn unwrapping_recovers_only_commands_the_wrapper_produced() {
    let scripts = [
        "ls -la",
        " echo token",
        "echo 'it'\"'\"'s' \"$HOME\"",
        "cat <<'EOF'\n# body\n\n('x')\nEOF",
        "git log # ')",
        "",
    ];
    for shell in [ShellType::Bash, ShellType::Zsh] {
        for script in scripts {
            for suppress_pager in [false, true] {
                let wrapped = prepare_agent_command(script, Some(shell), suppress_pager);
                assert_eq!(unwrap_agent_command(&wrapped).as_deref(), Some(script));
                // Bash saves a multi-line command as separate history lines.
                let history = format!("pwd\n{wrapped}\nls\n");
                assert_eq!(
                    ShellType::Bash.parse_history(history.as_bytes()),
                    vec!["pwd", wrapped.as_str(), "ls"]
                );
            }
        }
    }

    // The shell only sees the leading space if it comes before the wrapper.
    assert_eq!(
        prepare_agent_command(" echo token", Some(ShellType::Bash), false),
        " builtin : && (builtin eval ' echo token')"
    );

    for command in [
        "ls -la",
        "builtin : && (builtin eval 'ls'); rm file",
        "builtin : && (builtin eval 'a' 'b')",
        "(builtin eval 'ls')",
    ] {
        assert_eq!(unwrap_agent_command(command), None, "{command}");
    }
}

#[test]
fn read_shell_command_output_reports_the_requested_command() {
    App::test((), |mut app| async move {
        let sessions = app.add_model(|_| Sessions::new_for_test());
        let (_model_events_tx, model_events_rx) = unbounded();
        let model_event_dispatcher =
            app.add_model(|ctx| ModelEventDispatcher::new(model_events_rx, sessions.clone(), ctx));
        let active_session = app.add_model(|ctx| {
            ActiveSession::new(sessions.clone(), model_event_dispatcher.clone(), ctx)
        });
        let terminal_model = Arc::new(FairMutex::new(TerminalModel::mock(None, None)));
        let executor = app.add_model(|ctx| {
            ShellCommandExecutor::new(
                active_session,
                terminal_model.clone(),
                &model_event_dispatcher,
                EntityId::new(),
                ctx,
            )
        });

        let conversation_id = AIConversationId::new();
        let requested = "make test";
        let wrapped = prepare_agent_command(requested, Some(ShellType::Bash), false);
        let block_id = {
            let mut model = terminal_model.lock();
            model.simulate_long_running_block(wrapped.as_str(), "output");
            let block = model.block_list_mut().active_block_mut();
            // Check that the shell really echoed the wrapper into the block.
            assert_eq!(block.command_to_string(), wrapped);
            block.set_agent_interaction_mode(
                AgentInteractionMetadata::new_hidden(String::from("run").into(), conversation_id)
                    .with_requested_command(Some(requested.to_owned())),
            );
            block.id().clone()
        };
        let action = AIAgentAction {
            id: String::from("read").into(),
            task_id: TaskId::new("task".to_owned()),
            action: AIAgentActionType::ReadShellCommandOutput {
                block_id,
                delay: Some(ShellCommandDelay::Duration(std::time::Duration::ZERO)),
            },
            requires_result: true,
        };

        let running: AnyActionExecution = executor.update(&mut app, |executor, ctx| {
            let input = ExecuteActionInput {
                action: &action,
                conversation_id,
            };
            executor.execute(input, ctx).into()
        });
        let AnyActionExecution::Async {
            execute_future,
            on_complete,
        } = running
        else {
            panic!("a running command should be read asynchronously");
        };
        let result = execute_future.await;
        let result = app.update(|ctx| on_complete(result, ctx));
        let AIAgentActionResultType::ReadShellCommandOutput(
            ReadShellCommandOutputResult::LongRunningCommandSnapshot { command, .. },
        ) = result
        else {
            panic!("unexpected result: {result:?}");
        };
        assert_eq!(command, requested);

        terminal_model.lock().finish_block();
        let finished: AnyActionExecution = executor.update(&mut app, |executor, ctx| {
            let input = ExecuteActionInput {
                action: &action,
                conversation_id,
            };
            executor.execute(input, ctx).into()
        });
        let AnyActionExecution::Sync(AIAgentActionResultType::ReadShellCommandOutput(
            ReadShellCommandOutputResult::CommandFinished { command, .. },
        )) = finished
        else {
            panic!("a finished command should be read synchronously");
        };
        assert_eq!(command, requested);
    });
}
