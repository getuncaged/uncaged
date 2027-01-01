use super::*;

#[test]
fn profiles_show_the_configured_model_and_allow_cli_defaults() {
    let provider = serde_json::from_value(serde_json::json!({
        "kind": "openai_compatible",
        "base_url": "https://openrouter.ai/api/v1",
        "model": "deepseek/example",
    }))
    .unwrap();
    assert_eq!(profile_model(provider).as_deref(), Some("deepseek/example"));

    let cli = serde_json::from_value(serde_json::json!({
        "kind": "acp",
        "command": ["agent"],
    }))
    .unwrap();
    assert_eq!(profile_model(cli), None);
}

fn levels(view: &EffortView) -> Vec<&str> {
    view.levels
        .iter()
        .map(|(_, label)| label.as_str())
        .collect()
}

#[test]
fn the_editor_shows_the_models_levels_in_the_providers_names() {
    let view = effort_view(
        None,
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-5.1",
        Some("none"),
        &[],
        None,
    );
    assert_eq!(
        levels(&view),
        ["Off", "Minimal", "Low", "Medium", "High", "XHigh"]
    );
    assert_eq!(view.effective.as_deref(), Some("none"));
    assert_eq!(view.effective_label, "Off");
    assert!(view.offered());
    assert!(!view.manual);
}

#[test]
fn a_saved_level_the_model_lacks_shows_as_adjusted() {
    let manual = parse_effort_levels("low, medium, high");
    let view = effort_view(
        None,
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-5",
        Some("xhigh"),
        &manual,
        None,
    );
    assert_eq!(view.saved_label, "XHigh");
    assert_eq!(view.effective_label, "High");
    assert!(view.adjusted);
}

#[test]
fn a_model_with_no_known_levels_offers_default_only() {
    // A CLI agent before its first session has advertised nothing.
    let view = effort_view(None, "codex", "cli", "", "gpt-5-codex", None, &[], None);
    assert!(view.levels.is_empty());
    assert!(!view.offered());
    assert_eq!(view.effective_label, DEFAULT_EFFORT_LABEL);

    // The manual field fills the gap, unknown names included.
    let manual = parse_effort_levels("high, turbo, low");
    let view = effort_view(
        None,
        "codex",
        "cli",
        "",
        "gpt-5-codex",
        Some("turbo"),
        &manual,
        None,
    );
    assert_eq!(levels(&view), ["Low", "High", "Turbo"]);
    assert!(view.manual);
    assert_eq!(view.effective.as_deref(), Some("turbo"));
    assert_eq!(format_effort_levels(&manual), "low, high, turbo");
}

#[test]
fn every_model_with_levels_is_offered_its_effort_menu() {
    // GH100 product invariant 17: no model family is held back.
    for (preset, wire, base_url, model, expected) in [
        (
            "deepseek",
            "openai_compatible",
            "https://api.deepseek.com/v1",
            "deepseek-reasoner",
            vec!["Low", "Medium", "High"],
        ),
        (
            "openrouter",
            "openai_compatible",
            "https://openrouter.ai/api/v1",
            "moonshotai/kimi-k2-thinking",
            vec!["Low", "Medium", "High"],
        ),
        (
            "anthropic",
            "anthropic",
            "",
            "claude-sonnet-4-5",
            vec!["Low", "Medium", "High", "XHigh", "Max"],
        ),
    ] {
        let view = effort_view(None, preset, wire, base_url, model, Some("high"), &[], None);
        assert_eq!(levels(&view), expected, "{model}");
        assert!(view.offered(), "{model}");
        assert_eq!(view.effective.as_deref(), Some("high"), "{model}");
    }
}

#[test]
fn label_of_falls_back_to_the_value_and_default() {
    let view = effort_view(
        None,
        "lmstudio",
        "openai_compatible",
        "http://localhost:1234/v1",
        "qwen",
        None,
        &[],
        None,
    );
    assert_eq!(view.label_of(None), "Default");
    assert_eq!(view.label_of(Some("medium")), "Medium");
    assert_eq!(view.label_of(Some("warp")), "warp");
}

#[test]
fn the_editor_lists_the_send_styles_each_wire_can_use() {
    fn keys(styles: &[EffortStyleOption]) -> Vec<(&str, bool)> {
        styles
            .iter()
            .map(|style| (style.key.as_str(), style.is_default))
            .collect()
    }
    assert_eq!(
        keys(&effort_styles("openrouter", "openai_compatible")),
        [
            ("reasoning_effort", false),
            ("reasoning", true),
            ("never", false)
        ]
    );
    assert_eq!(
        keys(&effort_styles("custom", "openai_compatible")),
        [
            ("reasoning_effort", true),
            ("reasoning", false),
            ("never", false)
        ]
    );
    assert_eq!(
        keys(&effort_styles("anthropic", "anthropic")),
        [("output_config", true), ("never", false)]
    );
    assert!(effort_styles("claude-code", "cli").is_empty());
}

#[test]
fn a_connection_set_to_never_send_offers_no_effort_menu() {
    // "Never send" wins whatever the model.
    let view = effort_view(
        None,
        "anthropic",
        "anthropic",
        "",
        "claude-sonnet-4-5",
        Some("high"),
        &[],
        Some("never"),
    );
    assert!(view.never_sent);
    assert!(!view.offered());

    // Any other send style offers the menu, OpenRouter's reasoning object included.
    let view = effort_view(
        None,
        "openrouter",
        "openai_compatible",
        "https://openrouter.ai/api/v1",
        "openai/gpt-5",
        Some("high"),
        &[],
        None,
    );
    assert!(!view.never_sent);
    assert!(view.offered());
}

#[test]
fn a_model_that_rejected_effort_keeps_its_effort_menu() {
    // GH100 invariant 17: a saved rejection no longer hides the menu.
    let mut view = effort_view(
        None,
        "anthropic",
        "anthropic",
        "",
        "claude-sonnet-4-5",
        Some("high"),
        &[],
        None,
    );
    assert!(view.offered());
    view.rejected = true;
    assert!(view.offered());
}

#[test]
fn the_editor_says_when_models_were_last_refreshed() {
    let now = 1_000_000;
    assert_eq!(
        DiscoveryView::default().describe(now),
        "Models haven't been refreshed yet."
    );
    assert!(!DiscoveryView::default().attempted());
    let fresh = DiscoveryView {
        last_success: Some(now - 30),
        failure: None,
    };
    assert_eq!(fresh.describe(now), "Models last refreshed just now.");
    assert!(fresh.attempted());
    let failed = DiscoveryView {
        last_success: Some(now - 2 * 3_600),
        failure: Some("HTTP 401 Unauthorized: invalid key.".into()),
    };
    assert_eq!(
        failed.describe(now),
        "Couldn't refresh models: HTTP 401 Unauthorized: invalid key. Models last refreshed 2 hours ago."
    );
    let never = DiscoveryView {
        last_success: None,
        failure: Some("offline".into()),
    };
    assert_eq!(
        never.describe(now),
        "Couldn't refresh models: offline. Models haven't been refreshed yet."
    );
    assert!(never.attempted());
    let minute = DiscoveryView {
        last_success: Some(now - 60),
        failure: None,
    };
    assert_eq!(minute.describe(now), "Models last refreshed 1 minute ago.");
    let days = DiscoveryView {
        last_success: Some(now - 3 * 86_400),
        failure: None,
    };
    assert_eq!(days.describe(now), "Models last refreshed 3 days ago.");
}

#[test]
fn claude_code_keeps_its_built_in_levels() {
    let view = effort_view(
        Some("claude-code"),
        "claude-code",
        "cli",
        "",
        "sonnet",
        Some("max"),
        &[],
        None,
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High", "Max"]);
    assert_eq!(view.effective.as_deref(), Some("max"));
}

#[test]
fn another_cli_agent_has_no_levels_before_its_first_session() {
    let view = effort_view(
        Some("codex-never-run"),
        "codex",
        "cli",
        "",
        "gpt-5-codex",
        Some("high"),
        &[],
        None,
    );
    assert!(view.levels.is_empty());
    assert!(!view.offered());
}

fn rejection(item: uncaged_engine::RejectedItem, session: bool) -> uncaged_engine::Rejection {
    uncaged_engine::Rejection {
        endpoint: "https://api.openai.com/v1".into(),
        wire: "openai_compatible".into(),
        style: item.is_effort().then(|| "reasoning_effort".to_string()),
        model: "gpt-5".into(),
        item,
        at: 1_764_590_400,
        session,
    }
}

fn inspected(withheld: Vec<uncaged_engine::Withheld>) -> uncaged_engine::ModelEffort {
    uncaged_engine::ModelEffort {
        model: "gpt-5".into(),
        levels: vec!["low".into(), "high".into(), "xhigh".into()],
        saved: Some("xhigh".into()),
        effective: Some("high".into()),
        withheld,
        ..Default::default()
    }
}

#[test]
fn each_withheld_item_has_a_note_with_when_it_happened() {
    use uncaged_engine::{RejectedItem, Subject, Withheld};
    let xhigh = rejection(
        RejectedItem::EffortValue {
            path: "reasoning_effort".into(),
            value: "xhigh".into(),
        },
        false,
    );
    let replay = rejection(
        RejectedItem::ReplayField {
            path: "messages[].reasoning_content".into(),
        },
        true,
    );
    let day = super::imp::day_of(xhigh.at);
    let model = inspected(vec![
        Withheld::Rejected(xhigh.clone()),
        Withheld::Rejected(replay.clone()),
    ]);
    let note = |withheld: &Withheld| super::imp::withheld_note(withheld, &model);
    assert_eq!(
        note(&Withheld::Rejected(xhigh.clone())),
        format!(
            "This server rejected the XHigh level for this model on {day}. High is sent instead."
        )
    );
    assert_eq!(
        note(&Withheld::Rejected(replay)),
        "This server doesn't accept this model's reasoning being sent back as \
         `reasoning_content` (rejected this session). Requests go out without it."
    );
    let field = rejection(
        RejectedItem::EffortField {
            path: "reasoning_effort".into(),
        },
        false,
    );
    assert!(note(&Withheld::Rejected(field)).contains(&format!("(rejected {day})")));
    assert!(note(&Withheld::NeverSend).contains("never sends"));
    assert!(note(&Withheld::DontSend(Subject::Effort)).contains("not to send an effort"));
    assert!(note(&Withheld::DontSend(Subject::Reasoning)).contains("reasoning back"));

    // With effort not sent at all, a value note doesn't claim a level is sent.
    let blocked = inspected(vec![
        Withheld::DontSend(Subject::Effort),
        Withheld::Rejected(xhigh.clone()),
    ]);
    assert_eq!(
        super::imp::withheld_note(&Withheld::Rejected(xhigh.clone()), &blocked),
        format!("This server rejected the XHigh level for this model on {day}.")
    );

    // Nor when the server rejected every way of sending a level.
    let unsendable = uncaged_engine::ModelEffort {
        unsendable: true,
        ..inspected(vec![Withheld::Rejected(xhigh.clone())])
    };
    assert_eq!(
        super::imp::withheld_note(&Withheld::Rejected(xhigh), &unsendable),
        format!("This server rejected the XHigh level for this model on {day}.")
    );
}

#[test]
fn the_inspector_numbers_only_rejections_for_try_again_and_drops_taken_suggestions() {
    use uncaged_engine::{Control, ModelControls, Omission, RejectedItem, Subject, Withheld};
    let mut model = inspected(vec![
        Withheld::DontSend(Subject::Effort),
        Withheld::Rejected(rejection(
            RejectedItem::EffortField {
                path: "reasoning_effort".into(),
            },
            false,
        )),
        Withheld::Rejected(rejection(
            RejectedItem::ReplayField {
                path: "messages[].reasoning".into(),
            },
            false,
        )),
    ]);
    model.controls = ModelControls {
        effort: Control::DontSend,
        replay: Control::Auto,
    };
    model.suggestions = vec![
        Omission::Effort {
            style: "reasoning_effort".into(),
        },
        Omission::Replay,
    ];
    let view = super::imp::model_effort_view(&model);
    let try_again: Vec<_> = view
        .notes
        .iter()
        .map(|note| note.try_again.is_some())
        .collect();
    assert_eq!(try_again, [false, true, true]);
    assert_ne!(
        view.notes[1].try_again, view.notes[2].try_again,
        "each rejection has its own identity"
    );
    assert_eq!(view.levels, ["Low", "High", "XHigh"]);
    assert!(view.dont_send_effort && !view.dont_send_reasoning);
    // Effort is already Don't send: only the reasoning suggestion is left.
    assert_eq!(view.suggestions.len(), 1);
    assert_eq!(view.suggestions[0].subject, EffortSubject::Reasoning);
    assert_eq!(view.suggestions[0].action_label, DONT_SEND_REASONING_LABEL);
}

#[test]
fn a_saved_rejection_or_dont_send_never_hides_the_picker_menu() {
    let view = EffortView {
        levels: vec![("high".into(), "High".into())],
        rejected: true,
        dont_send: true,
        ..Default::default()
    };
    assert!(view.offered());
    let never = EffortView {
        never_sent: true,
        ..view.clone()
    };
    assert!(!never.offered());
}

#[test]
fn a_level_held_by_the_thinking_switch_shows_as_not_sent() {
    // GH100 #108 review: the picker names no level as sent, and keeps the menu.
    let view = EffortView {
        levels: vec![("high".into(), "High".into())],
        effective: Some("high".into()),
        effective_label: "High".into(),
        unsent: Some(Unsent::HeldBySwitch("high".into())),
        ..Default::default()
    };
    assert!(view.offered());
    assert!(view.nothing_sent());
}

#[test]
fn a_cli_agent_gets_no_dont_send_control_even_if_one_is_saved() {
    // GH100 #107 review: the ACP provider takes its effort option whatever the
    // per-model controls say, so the picker mustn't claim none is sent.
    let conn: uncaged_engine::Connection = serde_json::from_value(serde_json::json!({
        "id": "claude-code-conn",
        "preset": "claude-code",
        "label": "Claude Code",
        "wire": "cli",
        "model": "sonnet",
        "cli_command": ["claude-code-acp"],
        "effort": "high",
        "model_controls": {"sonnet": {"effort": "dont_send", "replay": "dont_send"}},
    }))
    .unwrap();
    assert_eq!(
        conn.controls_for("sonnet").effort,
        uncaged_engine::Control::DontSend,
        "the saved control is read"
    );
    let view = super::imp::connection_view(&conn, None, &Default::default());
    assert!(!view.effort.dont_send);
    assert!(view.effort.suggestions.is_empty());
}

#[test]
fn a_stepped_down_level_that_isnt_sent_either_isnt_called_sent() {
    // GH100 #109 review: XHigh rejected steps down to High, whose only shape
    // left is a thinking budget the switch holds back.
    use uncaged_engine::{RejectedItem, Withheld};
    let xhigh = rejection(
        RejectedItem::EffortValue {
            path: "reasoning_effort".into(),
            value: "xhigh".into(),
        },
        false,
    );
    let held = uncaged_engine::ModelEffort {
        held_by_switch: true,
        ..inspected(vec![Withheld::Rejected(xhigh.clone())])
    };
    let note = super::imp::withheld_note(&Withheld::Rejected(xhigh.clone()), &held);
    assert!(note.ends_with("so no level is sent."), "{note}");
    assert!(!note.contains("is sent instead"), "{note}");

    let refused = uncaged_engine::ModelEffort {
        level_rejected: true,
        ..inspected(vec![Withheld::Rejected(xhigh.clone())])
    };
    let note = super::imp::withheld_note(&Withheld::Rejected(xhigh), &refused);
    assert!(note.ends_with("No lower level is sent."), "{note}");
}

/// #139: one message however many changes there were, none once nobody listens.
#[test]
fn watchers_hear_about_changes_once() {
    let first = watch_connections();
    let second = watch_connections();
    connections_changed();
    connections_changed();
    for watcher in [&first, &second] {
        assert!(watcher.try_recv().is_ok());
        assert!(watcher.try_recv().is_err());
    }
    drop(first);
    connections_changed();
    assert!(second.try_recv().is_ok());
}

#[test]
fn discovery_coalesces_saves_into_one_rerun_and_releases_the_worker() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let id = "go-discovery-queue-test";
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    imp::schedule_discovery(id, move |id| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            for _ in 0..3 {
                assert!(imp::schedule_discovery(id, |_| {}).is_none());
            }
        }
    })
    .unwrap()
    .join()
    .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    imp::schedule_discovery(id, |_| {}).unwrap().join().unwrap();
}

/// Settings shows it, so it can be in a screenshot.
#[test]
fn an_endpoint_label_has_no_secret_from_the_url() {
    for url in [
        "https://user:password@example.com:8443/v1",
        "https://example.com:8443?key=secret",
        "example.com:8443/v1?key=user@secret",
    ] {
        assert_eq!(super::imp::host_label(url), "example.com:8443", "{url}");
    }
    assert_eq!(super::imp::host_label(""), "no endpoint");
}
