use uncaged_completer::completer::CommandExitStatus;
use uncaged_core::command::ExitCode;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(30);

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

#[test]
fn later_refusal_moves_waiting_requests_to_the_shell_without_replaying() {
    uncaged_ui::r#async::block_on(async {
        let session = new_session();
        let healthy = async {
            Ok(CommandOutput {
                stdout: vec![],
                stderr: vec![],
                status: CommandExitStatus::Success,
                exit_code: Some(ExitCode::from(0)),
            })
        };
        let unexpected = || async { panic!("unexpected SSH request") };
        let (release, wait) = futures::channel::oneshot::channel();
        let mut first = Box::pin(session.try_master(
            healthy,
            async {
                wait.await.unwrap();
                Ok(refusal())
            },
            TIMEOUT,
        ));
        assert!(futures::poll!(&mut first).is_pending());
        assert!(session.has_in_band_fallback());
        assert!(!session.uses_in_band());
        let mut queued = Box::pin(session.try_master(unexpected(), unexpected(), TIMEOUT));
        assert!(futures::poll!(&mut queued).is_pending());
        release.send(()).unwrap();
        assert!(first.await.is_err());
        assert!(queued.await.unwrap().is_none());
        assert!(session.uses_in_band());
        assert!(session
            .try_master(unexpected(), unexpected(), TIMEOUT)
            .await
            .unwrap()
            .is_none());
    });
}

#[test]
fn cancelling_a_master_request_releases_only_its_session_slot() {
    uncaged_ui::r#async::block_on(async {
        let session = new_session();
        let other = new_session();
        let ordinary_failure = || async {
            let mut output = refusal();
            output.stderr = b"command failed".to_vec();
            Ok(output)
        };
        let mut first =
            Box::pin(session.try_master(ordinary_failure(), std::future::pending(), TIMEOUT));
        assert!(futures::poll!(&mut first).is_pending());
        let mut queued =
            Box::pin(session.try_master(ordinary_failure(), ordinary_failure(), TIMEOUT));
        assert!(futures::poll!(&mut queued).is_pending());
        let mut independent =
            Box::pin(other.try_master(ordinary_failure(), ordinary_failure(), TIMEOUT));
        assert!(futures::poll!(&mut independent).is_ready());
        drop(first);
        assert!(queued.await.unwrap().is_some());
        assert!(!session.uses_in_band());
    });
}

#[test]
fn stalled_helper_times_out_and_the_next_request_uses_the_master() {
    uncaged_ui::r#async::block_on(async {
        let session = new_session();
        let success = || async {
            Ok(CommandOutput {
                stdout: vec![],
                stderr: vec![],
                status: CommandExitStatus::Success,
                exit_code: Some(ExitCode::from(0)),
            })
        };
        let mut stalled = Box::pin(session.try_master(
            success(),
            std::future::pending(),
            Duration::from_millis(10),
        ));
        assert!(futures::poll!(&mut stalled).is_pending());
        let mut queued = Box::pin(session.try_master(
            async { panic!("the successful probe should still be cached") },
            success(),
            TIMEOUT,
        ));
        assert!(futures::poll!(&mut queued).is_pending());
        assert_eq!(
            stalled.await.unwrap_err().to_string(),
            "Background SSH command timed out"
        );
        assert!(queued.await.unwrap().unwrap().success());
        assert!(!session.uses_in_band());
    });
}

#[test]
fn agent_searches_get_longer_than_other_background_commands() {
    assert!(
        ExecuteCommandOptions::for_agent_search().ssh_timeout
            > ExecuteCommandOptions::default().ssh_timeout
    );
}
