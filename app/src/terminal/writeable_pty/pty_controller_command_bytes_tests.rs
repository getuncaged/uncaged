use uncaged_ui::App;

use super::*;
use crate::terminal::model::session::BootstrapSessionType;

#[test]
#[cfg(windows)]
fn bracketed_paste_command_execution_normalizes_crlf_to_lf_for_posix_shells_on_windows() {
    let command = "curl 'https://google.com' \\\r\n  -H 'accept: application/json'";

    let bytes = bytes_to_execute_command(command, ShellType::Bash, true);

    let mut expected = ShellType::Bash.kill_buffer_bytes().to_vec();
    expected.extend_from_slice(escape_sequences::BRACKETED_PASTE_START);
    expected.extend_from_slice(b"curl 'https://google.com' \\\n  -H 'accept: application/json'");
    expected.extend_from_slice(escape_sequences::BRACKETED_PASTE_END);
    expected.extend_from_slice(ShellType::Bash.execute_command_bytes());

    assert_eq!(bytes, expected);
    assert!(!bytes.contains(&b'\r'));
}

#[test]
#[cfg(not(windows))]
fn bracketed_paste_command_execution_preserves_crlf_for_posix_shells_off_windows() {
    let command = "curl 'https://google.com' \\\r\n  -H 'accept: application/json'";

    let bytes = bytes_to_execute_command(command, ShellType::Bash, true);

    let mut expected = ShellType::Bash.kill_buffer_bytes().to_vec();
    expected.extend_from_slice(escape_sequences::BRACKETED_PASTE_START);
    expected.extend_from_slice(b"curl 'https://google.com' \\\r\n  -H 'accept: application/json'");
    expected.extend_from_slice(escape_sequences::BRACKETED_PASTE_END);
    expected.extend_from_slice(ShellType::Bash.execute_command_bytes());

    assert_eq!(bytes, expected);
    assert!(bytes.contains(&b'\r'));
}

#[test]
fn unbracketed_paste_command_execution_preserves_lf_for_posix_shells() {
    let command = "printf 'hello'\nprintf 'world'";

    let bytes = bytes_to_execute_command(command, ShellType::Bash, false);

    let mut expected = ShellType::Bash.kill_buffer_bytes().to_vec();
    expected.extend_from_slice(b"printf 'hello'\nprintf 'world'");
    expected.extend_from_slice(ShellType::Bash.execute_command_bytes());

    assert_eq!(bytes, expected);
    assert!(!bytes.contains(&b'\r'));
}

#[test]
fn powershell_command_execution_normalizes_linefeeds_to_carriage_returns() {
    let command = "Write-Output 'hello'\r\nWrite-Output 'world'\nWrite-Output 'again'";

    let bytes = bytes_to_execute_command(command, ShellType::PowerShell, false);

    let mut expected = ShellType::PowerShell.kill_buffer_bytes().to_vec();
    expected.extend_from_slice(b"Write-Output 'hello'\rWrite-Output 'world'\rWrite-Output 'again'");
    expected.extend_from_slice(ShellType::PowerShell.execute_command_bytes());

    assert_eq!(bytes, expected);
    assert!(!bytes.contains(&b'\n'));
}

#[test]
fn ssh_bootstrap_accepts_completion_requests_before_parent_ssh_exits() {
    struct RecordingPty(Sender<Message>);
    impl EventLoopSender for RecordingPty {
        fn send(&self, message: Message) -> Result<(), EventLoopSendError> {
            assert!(self.0.try_send(message).is_ok());
            Ok(())
        }
    }

    App::test((), |mut app| async move {
        let sessions = app.add_model(|_| Sessions::new_for_test());
        let info =
            SessionInfo::new_for_test().with_session_type(BootstrapSessionType::WarpifiedRemote);
        let session_id = info.session_id;
        sessions.update(&mut app, |sessions, _| {
            sessions.register_session_for_test(info)
        });
        let (_events, rx) = async_channel::unbounded();
        let dispatcher = app.add_model(|ctx| ModelEventDispatcher::new(rx, sessions.clone(), ctx));
        let editor =
            app.add_model(|ctx| LineEditorStatus::new(dispatcher.clone(), sessions.clone(), ctx));
        let (_commands, rx) = async_channel::unbounded();
        let (writes, sent) = async_channel::unbounded();
        let controller = app.add_model(|ctx| {
            PtyController::new(
                RecordingPty(writes),
                dispatcher.clone(),
                editor,
                sessions,
                rx,
                Arc::new(FairMutex::new(TerminalModel::mock(None, None))),
                ctx,
            )
        });
        controller.update(&mut app, |pty, _| pty.is_user_command_executing = true);
        dispatcher.update(&mut app, |dispatcher, ctx| {
            dispatcher.set_active_session_id(session_id);
            ctx.emit(ModelEvent::Handler(AnsiHandlerEvent::Bootstrapped {
                session_id,
            }));
        });
        let (cancel, cancelled) = async_channel::unbounded();
        let queue = |pty: &mut PtyController<RecordingPty>,
                     id: &str,
                     ctx: &mut ModelContext<PtyController<RecordingPty>>| {
            pty.queue_in_band_command(
                InBandCommand {
                    session_id,
                    command: "ls".into(),
                    shell_type: ShellType::Bash,
                    command_id: id.into(),
                },
                cancel.clone(),
                ctx,
            );
        };
        controller.update(&mut app, |pty, ctx| {
            queue(pty, "1", ctx);
            assert!(cancelled.is_empty());
            assert_eq!(pty.pending_writes.len(), 1);
            assert!(sent.is_empty());
            pty.flush_ready_writes(ctx);
            assert!(matches!(sent.try_recv(), Ok(Message::Input(_))));
            queue(pty, "2", ctx);
        });
        dispatcher.update(&mut app, |dispatcher, _| {
            dispatcher.set_active_session_id(SessionId::from(42));
        });
        controller.update(&mut app, |pty, ctx| {
            pty.flush_ready_writes(ctx);
            assert!(sent.is_empty());
            assert_eq!(cancelled.try_recv().unwrap().command_id, "2");
            assert!(pty.pending_writes.is_empty());
        });
    });
}
