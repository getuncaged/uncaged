use uncaged_completer::completer::CommandExitStatus;
use uncaged_core::command::ExitCode;

use super::*;

fn refusal() -> CommandOutput {
    CommandOutput {
        stdout: vec![],
        stderr:
            b"mux_client_request_session: session request failed: Session open refused by peer\r\n"
                .to_vec(),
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
    let unexpected_probe = || async { panic!("unexpected extra SSH channel") };
    uncaged_ui::r#async::block_on(async {
        let limited = new_session();
        let (first, second) = futures::join!(
            limited.fallback_for(async { Ok(refusal()) }, PROBE_TIMEOUT),
            limited.fallback_for(async { Ok(refusal()) }, PROBE_TIMEOUT),
        );
        assert!(first.unwrap().is_some());
        assert!(second.unwrap().is_some());
        assert!(limited.uses_in_band());
        assert!(limited
            .fallback_for(unexpected_probe(), PROBE_TIMEOUT)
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
            .fallback_for(async { Ok(success) }, PROBE_TIMEOUT)
            .await
            .unwrap()
            .is_none());
        assert!(healthy
            .fallback_for(unexpected_probe(), PROBE_TIMEOUT)
            .await
            .unwrap()
            .is_none());
        assert!(!healthy.uses_in_band());
        let disabled = RemoteCommandExecutor::new(PathBuf::new(), None, None);
        assert!(disabled
            .fallback_for(unexpected_probe(), PROBE_TIMEOUT)
            .await
            .unwrap()
            .is_none());
    });
}

fn new_session() -> RemoteCommandExecutor {
    RemoteCommandExecutor::new(
        PathBuf::new(),
        None,
        Some(Arc::new(InBandCommandExecutor::new(
            Default::default(),
            async_channel::unbounded().0,
            async_channel::unbounded().0,
        ))),
    )
}

#[test]
fn interrupted_ssh_probe_leaves_the_session_undecided() {
    uncaged_ui::r#async::block_on(async {
        let session = new_session();
        let mut probe = Box::pin(session.fallback_for(std::future::pending(), PROBE_TIMEOUT));
        assert!(futures::poll!(&mut probe).is_pending());
        drop(probe);
        assert!(session.channel_refused.get().is_none());

        let result = session
            .fallback_for(std::future::pending(), Duration::from_millis(5))
            .await;
        assert!(result.unwrap_err().to_string().contains("timed out"));
        assert!(session.channel_refused.get().is_none());
        assert!(session
            .fallback_for(async { Ok(refusal()) }, PROBE_TIMEOUT)
            .await
            .unwrap()
            .is_some());
    });
}
