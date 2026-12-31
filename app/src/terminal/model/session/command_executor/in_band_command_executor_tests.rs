use futures_util::future::{AbortHandle, Abortable, Aborted};
use uncaged_ui::App;

use super::*;
use crate::terminal::model::session::ExecuteCommandOptions;

impl InBandCommandExecutor {
    /// Returns an `Option` containing the ID of the actively running command.
    pub fn running_command_id(&self) -> Option<String> {
        self.running_command
            .lock()
            .as_ref()
            .map(|command_info| command_info.id.clone())
    }

    /// Returns a `HashSet` containing IDs of all pending commands (i.e. commands that are queued
    /// for execution but not executing yet).
    pub fn pending_command_ids(&self) -> Vec<String> {
        Vec::from_iter(
            self.pending_commands
                .lock()
                .iter()
                .map(|command_info| &command_info.id)
                .cloned(),
        )
    }
}

/// Returns a closure that asserts the given `Result<CommandOutput>` is `Ok(..)` and contains
/// `CommandOutput` with the given `expected_output` and `expected_success` values.
fn assert_command_output_result_fn(
    expected_output: &'static str,
    expected_success: bool,
) -> impl FnOnce(Result<CommandOutput>) {
    move |result| {
        assert!(result.is_ok());

        let output = result.unwrap();
        assert_eq!(output.success(), expected_success);
        assert_eq!(output.output(), expected_output.as_bytes());
    }
}

async fn execute_test_command<F>(
    executor: Arc<InBandCommandExecutor>,
    command: &'static str,
    assert_result_fn: F,
) where
    F: FnOnce(Result<CommandOutput>) + Send + 'static,
{
    let shell = Shell::new(ShellType::Zsh, None, None, Default::default(), None);
    let test_command_result = executor
        .execute_command(
            command,
            &shell,
            /*current_directory_path=*/ None,
            /*environment_variables=*/ None,
            ExecuteCommandOptions::default(),
        )
        .await;

    assert_result_fn(test_command_result);
}

#[test]
fn test_emits_successful_command_output() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            assert_command_output_result_fn("foo", true),
        ));
        let handle_command_output_future = task_executor.spawn(async move {
            let pending_command_ids = executor.pending_command_ids();
            assert!(pending_command_ids.is_empty());

            let test_command_id = executor
                .running_command_id()
                .expect("Executor should be running test command.");
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: test_command_id,
                exit_code: 0,
                output: "foo".as_bytes().to_vec(),
            });
        });

        task_executor
            .run(async move {
                execute_command_future.await;
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_emits_error_command_output() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo bar",
            assert_command_output_result_fn("failed!", false),
        ));
        let handle_command_output_future = task_executor.spawn(async move {
            let pending_command_ids = executor.pending_command_ids();
            assert!(pending_command_ids.is_empty());

            let test_command_id = executor
                .running_command_id()
                .expect("Executor should be running test command.");
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: test_command_id,
                exit_code: 1,
                output: "failed!".as_bytes().to_vec(),
            });
        });

        task_executor
            .run(async move {
                execute_command_future.await;
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_runs_commands_serially() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let first_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            assert_command_output_result_fn("foo", true),
        ));
        let second_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo bar",
            assert_command_output_result_fn("bar", true),
        ));

        let handle_command_output_future = task_executor.spawn(async move {
            // "echo bar" is pending.
            let pending_command_ids = executor.pending_command_ids();
            assert_eq!(pending_command_ids.len(), 1);

            // "echo foo" is running.
            let test_command_id = executor
                .running_command_id()
                .expect("Executor should be running test command.");
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: test_command_id,
                exit_code: 0,
                output: "foo".as_bytes().to_vec(),
            });

            // "echo bar" is now running.
            assert_eq!(
                pending_command_ids[0],
                executor.running_command_id().unwrap()
            );
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: pending_command_ids[0].clone(),
                exit_code: 0,
                output: "bar".as_bytes().to_vec(),
            });
        });

        task_executor
            .run(async move {
                first_execute_command_future.await;
                second_execute_command_future.await;
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_runs_commands_serially_after_failed_command() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let first_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            assert_command_output_result_fn("foo", true),
        ));
        let second_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo bar",
            assert_command_output_result_fn("bar", false),
        ));
        let third_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo baz",
            assert_command_output_result_fn("baz", true),
        ));

        let handle_command_output_future = task_executor.spawn(async move {
            // "echo bar" is pending.
            let pending_command_ids = executor.pending_command_ids();
            assert_eq!(pending_command_ids.len(), 2);

            // "echo foo" is running.
            let test_command_id = executor
                .running_command_id()
                .expect("Executor should be running test command.");
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: test_command_id,
                exit_code: 0,
                output: "foo".as_bytes().to_vec(),
            });

            // "echo bar" is now running.
            assert_eq!(
                pending_command_ids[0],
                executor.running_command_id().unwrap()
            );
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: pending_command_ids[0].clone(),
                exit_code: 1,
                output: "bar".as_bytes().to_vec(),
            });

            // "echo baz" is now running.
            assert_eq!(
                pending_command_ids[1],
                executor.running_command_id().unwrap()
            );
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: pending_command_ids[1].clone(),
                exit_code: 0,
                output: "baz".as_bytes().to_vec(),
            });
        });

        task_executor
            .run(async move {
                first_execute_command_future.await;
                second_execute_command_future.await;
                third_execute_command_future.await;
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_clears_running_and_pending_commands_on_cancellation() {
    App::test((), |_app| async move {
        fn assert_failed(result: Result<CommandOutput>) {
            let output = result.unwrap();
            assert!(!output.success());
            assert!(output.exit_code.is_none());
        }

        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let first_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            assert_failed,
        ));
        let second_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo bar",
            assert_failed,
        ));
        let third_execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo baz",
            assert_failed,
        ));

        let handle_command_output_future = task_executor.spawn(async move {
            executor.cancel_active_commands();

            assert_eq!(executor.running_command_id(), None);
            assert_eq!(executor.pending_command_ids().len(), 0);
        });

        task_executor
            .run(async move {
                first_execute_command_future.await;
                second_execute_command_future.await;
                third_execute_command_future.await;
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_commands_are_cleared_if_execute_command_future_is_aborted() {
    App::test((), |_app| async move {
        fn assert_failed(result: Result<CommandOutput>) {
            assert!(result.is_err());
        }

        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        // TODO(zachbai): Figure out how to make these tests work without
        // requiring a single-threaded executor (e.g.: running on
        // app.background_executor()).
        let task_executor = async_executor::LocalExecutor::new();

        let executor_clone = executor.clone();
        let execute_commands_future = async move {
            execute_test_command(executor_clone.clone(), "echo foo", assert_failed).await;
            execute_test_command(executor_clone.clone(), "echo bar", assert_failed).await;
            execute_test_command(executor_clone.clone(), "echo baz", assert_failed).await;
        };

        let (handle, registration) = AbortHandle::new_pair();
        let execute_command_future =
            task_executor.spawn(Abortable::new(execute_commands_future, registration));
        // Abort the future where the commands are executing.
        handle.abort();

        let handle_command_output_future = task_executor.spawn(async move {
            assert_eq!(executor.running_command_id(), None);
            assert_eq!(executor.pending_command_ids().len(), 0);
        });

        task_executor
            .run(async move {
                assert_eq!(execute_command_future.await, Err(Aborted));
                handle_command_output_future.await;
            })
            .await;
    });
}

#[test]
fn test_commands_are_cleared_if_controller_cancels_command() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        let task_executor = async_executor::LocalExecutor::new();

        let execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            |result| {
                let output = result.expect("Expect result to be ok");
                assert_eq!(output.status, CommandExitStatus::Failure)
            },
        ));

        let cancel_command_future = task_executor.spawn(async move {
            let current_running_id = executor
                .running_command_id()
                .expect("There should be a running command");
            executor.handle_cancelled_in_band_command_event(InBandCommandCancelledEvent {
                command_id: current_running_id,
            });
            assert_eq!(executor.running_command_id(), None);
        });

        task_executor
            .run(async move {
                execute_command_future.await;
                cancel_command_future.await;
            })
            .await;
    });
}

#[test]
fn test_commands_are_not_cleared_if_controller_cancels_different_command() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        let task_executor = async_executor::LocalExecutor::new();

        let execute_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            assert_command_output_result_fn("foo", true),
        ));

        let cancel_command_future = task_executor.spawn(async move {
            let current_running_id = executor
                .running_command_id()
                .expect("There should be a running command");

            let a_different_id = format!("{current_running_id}_but_not_really");
            executor.handle_cancelled_in_band_command_event(InBandCommandCancelledEvent {
                command_id: a_different_id,
            });
            assert!(executor
                .running_command_id()
                .is_some_and(|id| id == current_running_id));

            // Resolving the command to unblock the test
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: current_running_id,
                exit_code: 0,
                output: "foo".as_bytes().to_vec(),
            })
        });

        task_executor
            .run(async move {
                execute_command_future.await;
                cancel_command_future.await;
            })
            .await;
    });
}

#[test]
fn test_cancelling_command_queues_up_next_command_command() {
    App::test((), |_app| async move {
        let (executor_command_tx, _) = async_channel::unbounded();
        let (in_band_command_cancelled_tx, _) = async_channel::unbounded();
        let executor = Arc::new(InBandCommandExecutor::new(
            SessionId::default(),
            executor_command_tx,
            in_band_command_cancelled_tx,
        ));

        let task_executor = async_executor::LocalExecutor::new();

        let execute_first_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo foo",
            |result| {
                let output = result.expect("Expect result to be ok");
                assert_eq!(output.status, CommandExitStatus::Failure)
            },
        ));
        let execute_second_command_future = task_executor.spawn(execute_test_command(
            executor.clone(),
            "echo bar",
            assert_command_output_result_fn("bar", true),
        ));

        let cancel_command_future = task_executor.spawn(async move {
            let current_running_id = executor
                .running_command_id()
                .expect("There should be a running command");

            let pending_command_id = executor
                .pending_command_ids()
                .first()
                .expect("There should be at least one pending command")
                .to_string();
            executor.handle_cancelled_in_band_command_event(InBandCommandCancelledEvent {
                command_id: current_running_id,
            });
            assert!(executor
                .running_command_id()
                .is_some_and(|id| id == pending_command_id));

            // Resolving the command to unblock the test
            executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
                command_id: pending_command_id,
                exit_code: 0,
                output: "bar".as_bytes().to_vec(),
            })
        });

        task_executor
            .run(async move {
                execute_first_command_future.await;
                execute_second_command_future.await;
                cancel_command_future.await;
            })
            .await;
    });
}

#[test]
fn late_cancellation_cannot_clear_the_next_queued_command() {
    let (tx, rx) = async_channel::unbounded();
    let executor = InBandCommandExecutor::new(SessionId::from(1), tx, async_channel::unbounded().0);
    let shell = Shell::new(ShellType::Bash, None, None, Default::default(), None);
    let first = executor.enqueue_command("first", "pwd", &shell).unwrap();
    let second = executor.enqueue_command("second", "ls", &shell).unwrap();
    executor.handle_executed_command_event(ExecutedExecutorCommandEvent {
        command_id: "first".into(),
        exit_code: 0,
        output: vec![],
    });
    assert!(first.try_recv().unwrap().success());
    executor.cancel_command("first");
    assert_eq!(executor.running_command_id().as_deref(), Some("second"));
    executor.cancel_active_commands();
    assert!(second.try_recv().unwrap().exit_code.is_none());
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(
        |event| matches!(event, ExecutorCommandEvent::CancelCommand { id } if id == "second")
    ));
}

#[test]
fn simultaneous_executors_use_distinct_ids_and_retain_session_ownership() {
    App::test((), |_app| async move {
        let (tx, rx) = async_channel::unbounded();
        let shell = Shell::new(ShellType::Bash, None, None, Default::default(), None);
        let make = |id| {
            InBandCommandExecutor::new(
                SessionId::from(id),
                tx.clone(),
                async_channel::unbounded().0,
            )
        };
        let first = make(1_u64);
        let second = make(2_u64);
        let mut a = first.execute_command("pwd", &shell, None, None, Default::default());
        let mut b = second.execute_command("pwd", &shell, None, None, Default::default());
        assert!(futures::poll!(&mut a).is_pending());
        assert!(futures::poll!(&mut b).is_pending());
        let next = || {
            let ExecutorCommandEvent::ExecuteCommand { command, .. } = rx.try_recv().unwrap()
            else {
                panic!("expected command")
            };
            command
        };
        let a = next();
        let b = next();
        assert_ne!(a.command_id, b.command_id);
        assert_eq!(a.session_id, SessionId::from(1));
        assert_eq!(b.session_id, SessionId::from(2));
    });
}

#[cfg(unix)]
#[test]
fn generator_uses_requested_directory_without_running_cd_hooks() {
    fn check(shell: ShellType, executable: &str) {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("src 'quoted'");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("entry"), "ok").unwrap();
        let script = command_in_directory("cat entry", target.to_str().unwrap(), shell).unwrap();
        let missing = command_in_directory("true; echo wrong", "missing", shell).unwrap();
        let line = format!("cd() {{ echo alias; }}; chpwd() {{ echo hook; }}; before=$PWD; {script}; {missing} 2>/dev/null; test \"$before\" = \"$PWD\"");
        let out = command::blocking::Command::new(executable)
            .current_dir(root.path())
            .args(["-c", &line])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"ok");
    }
    check(ShellType::Bash, "/bin/bash");
    #[cfg(target_os = "macos")]
    check(ShellType::Zsh, "/bin/zsh");
}

#[cfg(unix)]
#[test]
fn fish_generator_preserves_quoted_directory_and_arguments_through_queue() {
    // Fish is optional on the build hosts.
    if !std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|path| path.join("fish").is_file())
    {
        return;
    }
    App::test((), |_app| async move {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join(r"src 'quoted' \");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join(r"it's \here"), "ok").unwrap();
        let (tx, rx) = async_channel::unbounded();
        let executor =
            InBandCommandExecutor::new(SessionId::from(1), tx, async_channel::unbounded().0);
        let shell = Shell::new(ShellType::Fish, None, None, Default::default(), None);
        let mut result = executor.execute_command(
            r"cat 'it\'s \\here'",
            &shell,
            target.to_str(),
            None,
            Default::default(),
        );
        assert!(futures::poll!(&mut result).is_pending());
        let ExecutorCommandEvent::ExecuteCommand { command, .. } = rx.try_recv().unwrap() else {
            panic!("expected generator")
        };
        // Mirror the Fish bootstrap's handoff to the background Fish process.
        let line = format!(
            r#"
            function warp_run_generator_command
                set -l script (string escape $argv[2])
                fish --no-config -c "set -l script $script; eval \$script"
            end
            {}
        "#,
            command.command
        );
        let out = command::blocking::Command::new("fish")
            .args(["--no-config", "-c", &line])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"ok");
    });
}
