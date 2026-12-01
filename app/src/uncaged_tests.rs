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
    );
    assert_eq!(view.label_of(None), "Default");
    assert_eq!(view.label_of(Some("medium")), "Medium");
    assert_eq!(view.label_of(Some("warp")), "warp");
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
