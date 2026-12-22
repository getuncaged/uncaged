use super::*;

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
    use uncaged_ui::App;

    use crate::terminal::model::session::BootstrapSessionType;

    struct IdlePty;
    impl EventLoopSender for IdlePty {
        fn send(&self, _: Message) -> Result<(), EventLoopSendError> {
            panic!("must wait for the remote line editor before writing")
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
        let controller = app.add_model(|ctx| {
            PtyController::new(
                IdlePty,
                dispatcher.clone(),
                editor,
                sessions,
                rx,
                Arc::new(FairMutex::new(TerminalModel::mock(None, None))),
                ctx,
            )
        });
        controller.update(&mut app, |pty, _| pty.is_user_command_executing = true);
        dispatcher.update(&mut app, |_, ctx| {
            ctx.emit(ModelEvent::Handler(AnsiHandlerEvent::Bootstrapped {
                session_id,
            }));
        });
        controller.update(&mut app, |pty, ctx| {
            let (cancel, cancelled) = async_channel::unbounded();
            pty.queue_in_band_command("ls", ShellType::Bash, "1".into(), cancel, ctx);
            assert!(cancelled.is_empty());
            assert_eq!(pty.pending_writes.len(), 1);
        });
    });
}
