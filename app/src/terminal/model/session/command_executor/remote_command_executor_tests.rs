use uncaged_completer::completer::CommandExitStatus;
use uncaged_core::command::ExitCode;

use super::*;

fn refusal() -> CommandOutput {
    CommandOutput {
        stdout: vec![],
        stderr: b"mux_client_request_session: session request failed: Session open refused by peer\r\nssh: Could not resolve hostname placeholder\r\n".to_vec(),
        exit_code: Some(ExitCode::from(255)),
        status: CommandExitStatus::Failure,
    }
}

#[test]
fn only_a_mux_session_refusal_selects_the_fallback() {
    let mut output = refusal();
    assert!(channel_refused(&output));
    output.stdout = b"command output".to_vec();
    assert!(!channel_refused(&output));
    output.stdout.clear();
    output.exit_code = Some(ExitCode::from(1));
    assert!(!channel_refused(&output));
    output.exit_code = Some(ExitCode::from(255));
    for message in [
        "channel 21: open failed: connect failed: open failed",
        "Permission denied",
        "Control socket connect failed",
        "",
    ] {
        output.stderr = message.as_bytes().to_vec();
        assert!(!channel_refused(&output));
    }
}

#[test]
fn ssh_probe_is_shared_within_one_session_and_respects_disabled_fallback() {
    let new_session = || {
        RemoteCommandExecutor::new(
            PathBuf::new(),
            None,
            Some(Arc::new(InBandCommandExecutor::new(
                Default::default(),
                async_channel::unbounded().0,
                async_channel::unbounded().0,
            ))),
        )
    };
    let unexpected_probe = || async { panic!("unexpected extra SSH channel") };
    uncaged_ui::r#async::block_on(async {
        let limited = new_session();
        let (first, second) = futures::join!(
            limited.fallback_for(async { Ok(refusal()) }),
            limited.fallback_for(async { Ok(refusal()) }),
        );
        assert!(first.unwrap().is_some());
        assert!(second.unwrap().is_some());
        assert!(limited.uses_in_band());
        assert!(limited
            .fallback_for(unexpected_probe())
            .await
            .unwrap()
            .is_some());

        let healthy = new_session();
        let success = CommandOutput {
            stdout: vec![],
            stderr: vec![],
            status: CommandExitStatus::Success,
            exit_code: Some(ExitCode::from(0)),
        };
        assert!(healthy
            .fallback_for(async { Ok(success) })
            .await
            .unwrap()
            .is_none());
        assert!(healthy
            .fallback_for(unexpected_probe())
            .await
            .unwrap()
            .is_none());
        assert!(!healthy.uses_in_band());
        let disabled = RemoteCommandExecutor::new(PathBuf::new(), None, None);
        assert!(disabled
            .fallback_for(unexpected_probe())
            .await
            .unwrap()
            .is_none());
    });
}
