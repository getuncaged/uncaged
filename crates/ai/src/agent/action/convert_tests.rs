use uncaged_agent_api as api;
use uncaged_agent_api::RiskCategory;

use super::AIAgentActionType;

/// `(is_read_only, is_risky)` of the action the client gets for `command`.
fn flags(command: api::message::tool_call::RunShellCommand) -> (Option<bool>, Option<bool>) {
    match AIAgentActionType::from(command) {
        AIAgentActionType::RequestCommandOutput {
            is_read_only,
            is_risky,
            ..
        } => (is_read_only, is_risky),
        other => panic!("wrong action: {other:?}"),
    }
}

fn labelled(risk: RiskCategory) -> api::message::tool_call::RunShellCommand {
    api::message::tool_call::RunShellCommand {
        command: "git push --force".to_owned(),
        risk_category: risk.into(),
        ..Default::default()
    }
}

/// `is_risky: Some(false)` lets a command run without asking, so a command nobody classified
/// must not get it.
#[test]
fn unclassified_command_is_not_marked_safe() {
    assert_eq!(
        flags(labelled(RiskCategory::Unspecified)),
        (Some(false), None)
    );
}

#[test]
fn only_a_read_only_command_is_marked_safe() {
    assert_eq!(
        flags(labelled(RiskCategory::ReadOnly)),
        (Some(true), Some(false))
    );
    for risk in [
        RiskCategory::TrivialLocalChange,
        RiskCategory::NontrivialLocalChange,
        RiskCategory::ExternalChange,
        RiskCategory::Risky,
    ] {
        assert_eq!(flags(labelled(risk)), (Some(false), Some(true)), "{risk:?}");
    }
}

/// Saved conversations carry the deprecated flags without a category.
#[test]
fn deprecated_flags_still_count_when_set() {
    let mut command = labelled(RiskCategory::Unspecified);
    command.is_read_only = true;
    assert_eq!(flags(command), (Some(true), None));

    let mut command = labelled(RiskCategory::Unspecified);
    command.is_risky = true;
    assert_eq!(flags(command), (Some(false), Some(true)));
}
