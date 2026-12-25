use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_channel::Receiver;
use async_trait::async_trait;
use uncaged_completer::completer::{CommandExitStatus, CommandOutput};
use uncaged_core::command::ExitCode;
use uncaged_ui::elements::Empty;
use uncaged_ui::platform::WindowStyle;
use uncaged_ui::{
    App, AppContext, Element, Entity, ModelHandle, TypedActionView, View, ViewContext,
};

use super::command_executor::testing::TestCommandExecutor;
use super::{
    BootstrapSessionType, CommandExecutor, ExecuteCommandOptions, Session, SessionId, SessionInfo,
    Sessions, SessionsEvent,
};
use crate::terminal::shell::Shell;

struct TestView {
    events: Vec<SessionsEvent>,
}

impl Entity for TestView {
    type Event = usize;
}

impl View for TestView {
    fn render<'a>(&self, _: &AppContext) -> Box<dyn Element> {
        Empty::new().finish()
    }

    fn ui_name() -> &'static str {
        "TestView"
    }
}

impl TypedActionView for TestView {
    type Action = ();
}

impl TestView {
    fn new(model: ModelHandle<Sessions>, ctx: &mut ViewContext<Self>) -> Self {
        ctx.subscribe_to_model(&model, |me, _, event, _| {
            me.events.push(event.to_owned());
        });
        Self { events: Vec::new() }
    }
}

#[test]
fn test_set_env_var_emits_event() {
    App::test((), |mut app| async move {
        let model_handle = app.add_model(|_| Sessions::new_for_test());
        let session_id: SessionId = 0.into();
        let (_, view_handle) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
            TestView::new(model_handle.clone(), ctx)
        });
        view_handle.read(&app, |view, _ctx| {
            assert!(view.events.is_empty());
        });
        model_handle.update(&mut app, |sessions, ctx| {
            let new_vars = HashMap::from_iter([("foo".to_string(), "bar".to_string())]);
            sessions.set_env_vars_for_session(session_id, new_vars, ctx)
        });

        view_handle.read(&app, |view, _ctx| {
            assert_eq!(view.events.len(), 1);
            let expected_session_id = session_id;
            let event = view.events.first().expect("checked length already");
            if let SessionsEvent::EnvironmentVariablesUpdated { session_id } = event {
                assert_eq!(*session_id, expected_session_id);
            } else {
                assert!(matches!(
                    event,
                    SessionsEvent::EnvironmentVariablesUpdated { .. }
                ));
            }
        });
    });
}

#[test]
fn test_set_env_var_emits_no_event_when_no_change() {
    App::test((), |mut app| async move {
        let model_handle = app.add_model(|_| Sessions::new_for_test());
        let session_id: SessionId = 0.into();
        let (_, view_handle) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
            TestView::new(model_handle.clone(), ctx)
        });
        view_handle.read(&app, |view, _ctx| {
            assert!(view.events.is_empty());
        });
        model_handle.update(&mut app, |sessions, ctx| {
            let new_vars = HashMap::from_iter([("foo".to_string(), "bar".to_string())]);
            sessions.set_env_vars_for_session(session_id, new_vars, ctx)
        });

        view_handle.read(&app, |view, _ctx| {
            assert_eq!(view.events.len(), 1);
        });

        model_handle.update(&mut app, |sessions, ctx| {
            let new_vars = HashMap::from_iter([("foo".to_string(), "bar".to_string())]);
            sessions.set_env_vars_for_session(session_id, new_vars, ctx)
        });

        view_handle.read(&app, |view, _ctx| {
            assert_eq!(view.events.len(), 1);
        });
    });
}

#[test]
fn test_malicious_histfile_path_does_not_execute_injected_commands() {
    App::test((), |_app| async move {
        // If escaping is missing, `touch /tmp/warp_injection_test` would execute
        // as a side effect of reading history.
        let marker = "/tmp/warp_injection_test";
        // Clean up in case a previous broken run left the marker.
        let _ = std::fs::remove_file(marker);

        let malicious_histfile = format!("/tmp/x'; touch {marker}; echo '");

        let session_info = SessionInfo::new_for_test()
            .with_session_type(BootstrapSessionType::WarpifiedRemote)
            .with_histfile(Some(malicious_histfile));
        let session = Session::new(session_info, Arc::new(TestCommandExecutor::default()));

        // read_history for a WarpifiedRemote session calls read_history_from_file,
        // which builds `cat '{escaped_path}'` and executes it via TestCommandExecutor
        let _ = session.read_history(false).await;

        assert!(
            !std::path::Path::new(marker).exists(),
            "Injected command executed — escaping regression!"
        );
    });
}

/// Returns one queued result per command, waiting until there is one.
#[derive(Debug)]
struct QueuedCommandExecutor(Receiver<Result<CommandOutput>>);

#[async_trait]
impl CommandExecutor for QueuedCommandExecutor {
    async fn execute_command(
        &self,
        _command: &str,
        _shell: &Shell,
        _current_directory_path: Option<&str>,
        _environment_variables: Option<HashMap<String, String>>,
        _execute_command_options: ExecuteCommandOptions,
    ) -> Result<CommandOutput> {
        self.0.recv().await.unwrap()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn supports_parallel_command_execution(&self) -> bool {
        false
    }
}

fn command_output(stdout: &str, exit_code: Option<i32>) -> Result<CommandOutput> {
    Ok(CommandOutput {
        stdout: stdout.as_bytes().to_vec(),
        stderr: vec![],
        status: if exit_code == Some(0) {
            CommandExitStatus::Success
        } else {
            CommandExitStatus::Failure
        },
        exit_code: exit_code.map(ExitCode::from),
    })
}

#[test]
fn external_commands_load_again_only_after_a_failed_attempt() {
    uncaged_ui::r#async::block_on(async {
        let (results, queue) = async_channel::unbounded();
        let info =
            SessionInfo::new_for_test().with_session_type(BootstrapSessionType::WarpifiedRemote);
        let session = Session::new(info, Arc::new(QueuedCommandExecutor(queue)));

        // A timed out helper and a cancelled request both leave the session ready for a retry.
        for failure in [Err(anyhow!("timed out")), command_output("", None)] {
            let mut first = Box::pin(session.load_external_commands());
            assert!(futures::poll!(&mut first).is_pending());
            assert!(session.has_attempted_to_load_external_commands());
            // A second caller waits for the same attempt instead of starting its own.
            let mut second = Box::pin(session.load_external_commands());
            assert!(futures::poll!(&mut second).is_pending());
            results.try_send(failure).unwrap();
            futures::join!(first, second);
            assert!(!session.has_attempted_to_load_external_commands());
            assert!(!session.has_loaded_external_commands());
        }

        results
            .try_send(command_output("git\nls", Some(0)))
            .unwrap();
        session.load_external_commands().await;
        assert!(session.has_attempted_to_load_external_commands());
        assert_eq!(session.executable_names().count(), 2);

        // Loaded commands are kept. Another request would hang on the empty queue.
        session.load_external_commands().await;
        assert_eq!(session.executable_names().count(), 2);
    });
}

#[test]
fn external_commands_are_not_retried_when_the_shell_reports_an_error() {
    uncaged_ui::r#async::block_on(async {
        let (results, queue) = async_channel::unbounded();
        let info =
            SessionInfo::new_for_test().with_session_type(BootstrapSessionType::WarpifiedRemote);
        let session = Session::new(info, Arc::new(QueuedCommandExecutor(queue)));
        results.try_send(command_output("", Some(1))).unwrap();
        session.load_external_commands().await;
        assert!(session.has_loaded_external_commands());
        assert_eq!(session.executable_names().count(), 0);
    });
}
