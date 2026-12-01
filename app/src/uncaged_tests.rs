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
        "",
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-5.1",
        Some("none"),
        &[],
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
        "",
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-5",
        Some("xhigh"),
        &[],
    );
    assert_eq!(view.saved_label, "XHigh");
    assert_eq!(view.effective_label, "High");
    assert!(view.adjusted);
}

#[test]
fn a_model_with_no_known_levels_offers_default_only() {
    let view = effort_view(
        "",
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-4o",
        None,
        &[],
    );
    assert!(view.levels.is_empty());
    assert!(!view.offered());
    assert_eq!(view.effective_label, DEFAULT_EFFORT_LABEL);

    // The manual field fills the gap, unknown names included.
    let manual = parse_effort_levels("high, turbo, low");
    let view = effort_view(
        "",
        "openai",
        "openai_compatible",
        "https://api.openai.com/v1",
        "gpt-4o",
        Some("turbo"),
        &manual,
    );
    assert_eq!(levels(&view), ["Low", "High", "Turbo"]);
    assert!(view.manual);
    assert_eq!(view.effective.as_deref(), Some("turbo"));
    assert_eq!(format_effort_levels(&manual), "low, high, turbo");
}

#[test]
fn effort_held_back_by_the_replay_gate_is_not_offered_in_the_picker() {
    let view = effort_view(
        "",
        "deepseek",
        "openai_compatible",
        "https://api.deepseek.com/v1",
        "deepseek-reasoner",
        Some("high"),
        &[],
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High"]);
    assert!(view.held_back);
    assert!(!view.offered());

    // Claude on the Anthropic wire has passed, so its levels are offered.
    let view = effort_view(
        "",
        "anthropic",
        "anthropic",
        "",
        "claude-sonnet-4-5",
        Some("high"),
        &[],
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High", "XHigh", "Max"]);
    assert!(!view.held_back);
    assert!(view.offered());
}

#[test]
fn label_of_falls_back_to_the_value_and_default() {
    let view = effort_view(
        "",
        "lmstudio",
        "openai_compatible",
        "http://localhost:1234/v1",
        "qwen",
        None,
        &[],
    );
    assert_eq!(view.label_of(None), "Default");
    assert_eq!(view.label_of(Some("medium")), "Medium");
    assert_eq!(view.label_of(Some("warp")), "warp");
}

#[test]
fn claude_code_keeps_its_built_in_levels() {
    let view = effort_view(
        "claude-code",
        "claude-code",
        "cli",
        "",
        "sonnet",
        Some("max"),
        &[],
    );
    assert_eq!(levels(&view), ["Low", "Medium", "High", "Max"]);
    assert_eq!(view.effective.as_deref(), Some("max"));
}

#[test]
fn another_cli_agent_has_no_levels_before_its_first_session() {
    let view = effort_view(
        "codex-never-run",
        "codex",
        "cli",
        "",
        "gpt-5-codex",
        Some("high"),
        &[],
    );
    assert!(view.levels.is_empty());
    assert!(!view.offered());
}
