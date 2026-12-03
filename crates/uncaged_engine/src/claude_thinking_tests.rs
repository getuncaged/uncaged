use serde_json::json;

use super::*;

fn caps(types: &[&str], takes_effort: bool) -> ThinkingCaps {
    ThinkingCaps {
        types: types.iter().map(|t| t.to_string()).collect(),
        takes_effort,
    }
}

fn strings(levels: &[&str]) -> Vec<String> {
    levels.iter().map(|level| level.to_string()).collect()
}

const ALL_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

fn every_shape(_: EffortShape) -> bool {
    true
}

fn no_shape(_: EffortShape) -> bool {
    false
}

/// The gate as recorded today: only `output_config.effort` has passed.
fn output_config_only(shape: EffortShape) -> bool {
    shape == EffortShape::OutputConfigEffort
}

#[test]
fn the_mode_follows_the_last_known_capabilities() {
    assert_eq!(
        ThinkingMode::of(
            "claude-opus-4-8",
            Some(&caps(&["adaptive", "disabled"], true))
        ),
        ThinkingMode::Adaptive { can_disable: true }
    );
    assert_eq!(
        ThinkingMode::of("claude-opus-5-5", Some(&caps(&["adaptive"], true))),
        ThinkingMode::Adaptive { can_disable: false }
    );
    assert_eq!(
        ThinkingMode::of(
            "claude-haiku-4-5",
            Some(&caps(&["disabled", "enabled"], false))
        ),
        ThinkingMode::Budget {
            can_disable: true,
            takes_effort: false
        }
    );
    // A model that doesn't think: effort alone, as before.
    assert_eq!(
        ThinkingMode::of("claude-old", Some(&caps(&[], false))),
        ThinkingMode::NoThinking
    );
}

#[test]
fn only_a_claude_model_never_discovered_is_assumed_adaptive() {
    assert_eq!(
        ThinkingMode::of("Claude-Sonnet-5", None),
        ThinkingMode::Adaptive { can_disable: false }
    );
    // Another model on an Anthropic-compatible server keeps what it had.
    assert_eq!(
        ThinkingMode::of("MiniMax-M2", None),
        ThinkingMode::NoThinking
    );
}

#[test]
fn the_offered_levels_follow_the_mode() {
    let reported = Some(strings(ALL_LEVELS));
    // Adaptive: the reported levels, with Off only where it can be sent.
    assert_eq!(
        caps(&["adaptive"], true).offered_levels(reported.clone()),
        Some(strings(ALL_LEVELS))
    );
    assert_eq!(
        caps(&["adaptive", "disabled"], true).offered_levels(reported.clone()),
        Some(strings(&["off", "low", "medium", "high", "xhigh", "max"]))
    );
    // Budget-only: Low/Medium/High whatever was reported, and no XHigh or Max.
    for reported in [None, Some(Vec::new()), reported.clone()] {
        assert_eq!(
            caps(&["enabled"], false).offered_levels(reported),
            Some(strings(&["low", "medium", "high"]))
        );
    }
    assert_eq!(
        caps(&["disabled", "enabled"], false).offered_levels(None),
        Some(strings(&["off", "low", "medium", "high"]))
    );
    // No thinking: the reported levels; unknown ones leave it to the table.
    assert_eq!(
        caps(&[], false).offered_levels(Some(Vec::new())),
        Some(Vec::new())
    );
    assert_eq!(caps(&["adaptive"], false).offered_levels(None), None);
}

#[test]
fn budgets_follow_the_agreed_table() {
    assert_eq!(budget_tokens("low"), Some(1024));
    assert_eq!(budget_tokens("medium"), Some(2048));
    assert_eq!(budget_tokens("high"), Some(4096));
    // Manual names outside Low/Medium/High take the nearest.
    assert_eq!(budget_tokens("minimal"), Some(1024));
    assert_eq!(budget_tokens("XHigh"), Some(4096));
    assert_eq!(budget_tokens("max"), Some(4096));
    assert_eq!(budget_tokens("turbo"), None);
}

#[test]
fn each_effort_goes_on_the_body_in_its_shape() {
    let base = || json!({ "max_tokens": 4096 });

    let mut body = base();
    ClaudeEffort::OutputConfig("high".into()).insert(&mut body);
    assert_eq!(
        body,
        json!({ "max_tokens": 4096, "output_config": { "effort": "high" } })
    );

    let mut body = base();
    ClaudeEffort::Adaptive("max".into()).insert(&mut body);
    assert_eq!(
        body,
        json!({
            "max_tokens": 4096,
            "thinking": { "type": "adaptive", "display": "summarized" },
            "output_config": { "effort": "max" },
        })
    );

    let mut body = base();
    ClaudeEffort::Budget(2048).insert(&mut body);
    assert_eq!(
        body,
        json!({
            "max_tokens": 2048 + BUDGET_HEADROOM,
            "thinking": { "type": "enabled", "budget_tokens": 2048 },
        })
    );

    let mut body = json!({ "max_tokens": 32000 });
    ClaudeEffort::Budget(4096).insert(&mut body);
    assert_eq!(body["max_tokens"], 32000, "already enough room");

    let mut body = base();
    ClaudeEffort::Disabled.insert(&mut body);
    assert_eq!(
        body,
        json!({ "max_tokens": 4096, "thinking": { "type": "disabled" } })
    );
}

#[test]
fn the_gate_keeps_what_was_sent_before_until_a_shape_passes() {
    let adaptive = ThinkingMode::Adaptive { can_disable: false };
    let budget = ThinkingMode::Budget {
        can_disable: false,
        takes_effort: false,
    };
    let budget_with_effort = ThinkingMode::Budget {
        can_disable: false,
        takes_effort: true,
    };

    // Today: adaptive models keep `output_config.effort`; budget-only ones
    // get nothing unless they take effort.
    assert_eq!(
        choose("high", adaptive, output_config_only),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );
    assert!(!held_back("high", adaptive, output_config_only));
    assert_eq!(choose("high", budget, output_config_only), None);
    assert!(held_back("high", budget, output_config_only));
    assert_eq!(
        choose("high", budget_with_effort, output_config_only),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );

    // Once passes are recorded: the new shapes.
    assert_eq!(
        choose("high", adaptive, every_shape),
        Some(ClaudeEffort::Adaptive("high".into()))
    );
    assert_eq!(
        choose("medium", budget_with_effort, every_shape),
        Some(ClaudeEffort::Budget(2048))
    );

    // Nothing passed: nothing is sent.
    assert_eq!(choose("high", adaptive, no_shape), None);
    assert!(held_back("high", adaptive, no_shape));
}

#[test]
fn off_is_sent_only_where_thinking_can_be_turned_off() {
    let can = ThinkingMode::Adaptive { can_disable: true };
    let cannot = ThinkingMode::Adaptive { can_disable: false };
    assert_eq!(choose("off", can, no_shape), Some(ClaudeEffort::Disabled));
    assert_eq!(choose("none", can, no_shape), Some(ClaudeEffort::Disabled));
    assert!(!held_back("off", can, no_shape));
    assert_eq!(candidates("off", cannot), Vec::new());
    assert!(!held_back("off", cannot, no_shape), "nothing to hold back");
    assert_eq!(candidates("off", ThinkingMode::NoThinking), Vec::new());
}

#[test]
fn a_rejected_display_leaves_only_display_out() {
    // GH100 tech §1b: `thinking.display` is optional, so its rejection rules
    // out no shape; adaptive thinking goes out without it.
    let mode = ThinkingMode::Adaptive { can_disable: false };
    let display = strings(&["thinking.display"]);
    let chosen = choose_excluding("high", mode, every_shape, &[], &display).unwrap();
    assert_eq!(chosen, ClaudeEffort::Adaptive("high".into()));
    assert!(
        !chosen
            .fields_without(&display)
            .contains(&"thinking.display")
    );

    let mut body = json!({ "max_tokens": 4096 });
    chosen.insert_without(&mut body, &display);
    assert_eq!(
        body,
        json!({
            "max_tokens": 4096,
            "thinking": { "type": "adaptive" },
            "output_config": { "effort": "high" },
        })
    );

    // A rejected `thinking` still rules adaptive thinking out.
    let thinking = strings(&["thinking"]);
    assert_eq!(
        choose_excluding("high", mode, every_shape, &[], &thinking),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );
}
