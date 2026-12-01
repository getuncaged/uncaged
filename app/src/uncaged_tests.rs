use super::*;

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
    assert_eq!(levels(&view), ["Off", "Low", "Medium", "High"]);
    assert_eq!(view.effective.as_deref(), Some("none"));
    assert_eq!(view.effective_label, "Off");
    assert!(view.offered());
    assert!(!view.manual);
}

#[test]
fn a_saved_level_the_model_lacks_shows_as_adjusted() {
    let view = effort_view(
        None,
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-5",
        Some("xhigh"),
        &[],
        None,
    );
    assert_eq!(view.saved_label, "XHigh");
    assert_eq!(view.effective_label, "High");
    assert!(view.adjusted);
}

#[test]
fn a_model_with_no_known_levels_offers_default_only() {
    let view = effort_view(
        None,
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-4o",
        None,
        &[],
        None,
    );
    assert!(view.levels.is_empty());
    assert!(!view.offered());
    assert_eq!(view.effective_label, DEFAULT_EFFORT_LABEL);

    // The manual field fills the gap, unknown names included.
    let manual = parse_effort_levels("high, turbo, low");
    let view = effort_view(
        None,
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-4o",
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
fn effort_held_back_by_the_replay_gate_is_not_offered_in_the_picker() {
    let view = effort_view(
        None,
        "deepseek",
        "openai_compatible",
        "https://api.deepseek.com/v1",
        "deepseek-reasoner",
        Some("high"),
        &[],
        None,
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High"]);
    assert!(view.held_back);
    assert!(!view.offered());

    // Claude on the Anthropic wire has passed, so its levels are offered.
    let view = effort_view(
        None,
        "anthropic",
        "anthropic",
        "",
        "claude-sonnet-4-5",
        Some("high"),
        &[],
        None,
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High", "XHigh", "Max"]);
    assert!(!view.held_back);
    assert!(view.offered());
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
    // Claude on the Anthropic wire passed the replay gate, but "never send" wins.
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
    assert!(!view.held_back);
    assert!(!view.offered());

    // OpenRouter's reasoning object hasn't passed a live check, so it's held back.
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
    assert!(view.held_back);
    assert!(!view.offered());
}

#[test]
fn a_model_that_rejected_effort_gets_no_effort_menu() {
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
    assert!(!view.offered());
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
