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
