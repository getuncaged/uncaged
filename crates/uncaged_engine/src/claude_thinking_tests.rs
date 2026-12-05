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
fn the_switch_keeps_what_was_sent_before_until_it_is_on() {
    let adaptive = ThinkingMode::Adaptive { can_disable: false };
    let budget = ThinkingMode::Budget {
        can_disable: false,
        takes_effort: false,
    };
    let budget_with_effort = ThinkingMode::Budget {
        can_disable: false,
        takes_effort: true,
    };
    // Off: adaptive models keep `output_config.effort`; budget-only ones get
    // nothing unless they take effort; models that don't think are unchanged.
    assert_eq!(
        choose("high", adaptive, false),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );
    assert_eq!(choose("high", budget, false), None);
    assert_eq!(
        choose("high", budget_with_effort, false),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );
    assert_eq!(
        choose("high", ThinkingMode::NoThinking, false),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );

    // On: each model's own shape.
    assert_eq!(
        choose("high", adaptive, true),
        Some(ClaudeEffort::Adaptive("high".into()))
    );
    assert_eq!(
        choose("medium", budget_with_effort, true),
        Some(ClaudeEffort::Budget(2048))
    );
    assert_eq!(
        choose("high", budget, true),
        Some(ClaudeEffort::Budget(4096))
    );
}

#[test]
fn the_switch_doesnt_look_at_the_model_id() {
    // An opaque ID whose capabilities say adaptive is treated as a Claude ID
    // is: `output_config.effort` while the switch is off.
    let caps = caps(&["adaptive"], true);
    for model in ["claude-opus-4-8", "acme-x1"] {
        assert_eq!(
            choose("high", ThinkingMode::of(model, Some(&caps)), false),
            Some(ClaudeEffort::OutputConfig("high".into())),
            "{model}"
        );
    }
}

#[test]
fn only_a_level_the_switch_alone_keeps_out_is_held_by_it() {
    let budget = ThinkingMode::Budget {
        can_disable: true,
        takes_effort: false,
    };
    let budget_with_effort = ThinkingMode::Budget {
        can_disable: true,
        takes_effort: true,
    };
    let adaptive = ThinkingMode::Adaptive { can_disable: false };
    assert!(held_by_switch("high", budget, false, &[], &[]));
    assert!(
        !held_by_switch("off", budget, false, &[], &[]),
        "Off is sent"
    );
    // With the switch on, nothing is held by it.
    assert!(!held_by_switch("high", budget, true, &[], &[]));
    assert!(!held_by_switch("high", budget_with_effort, false, &[], &[]));
    assert!(!held_by_switch("high", adaptive, false, &[], &[]));
    // Refused budgets are a rejection, not the switch.
    assert!(!held_by_switch(
        "high",
        budget,
        false,
        &[EffortShape::BudgetThinking],
        &[]
    ));
    // Adaptive left only in its thinking shape is held.
    assert!(held_by_switch(
        "high",
        adaptive,
        false,
        &[EffortShape::OutputConfigEffort],
        &[]
    ));
}

#[test]
fn off_is_sent_only_where_thinking_can_be_turned_off() {
    let can = ThinkingMode::Adaptive { can_disable: true };
    let cannot = ThinkingMode::Adaptive { can_disable: false };
    // The switch doesn't cover Off's disabled shape.
    assert_eq!(choose("off", can, false), Some(ClaudeEffort::Disabled));
    assert_eq!(choose("none", can, false), Some(ClaudeEffort::Disabled));
    assert_eq!(choose("off", cannot, false), None);
    assert_eq!(candidates("off", cannot), Vec::new());
    assert_eq!(candidates("off", ThinkingMode::NoThinking), Vec::new());
}

#[test]
fn a_rejected_display_leaves_only_display_out() {
    // GH100 tech §1b: `thinking.display` is optional, so its rejection rules
    // out no shape; adaptive thinking goes out without it.
    let mode = ThinkingMode::Adaptive { can_disable: false };
    let display = strings(&["thinking.display"]);
    let chosen = choose_excluding("high", mode, &[], &display).unwrap();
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
        choose_excluding("high", mode, &[], &thinking),
        Some(ClaudeEffort::OutputConfig("high".into()))
    );
}

#[test]
fn a_level_with_no_shape_at_all_is_not_taken() {
    let budget = ThinkingMode::Budget {
        can_disable: true,
        takes_effort: false,
    };
    let budget_with_effort = ThinkingMode::Budget {
        can_disable: true,
        takes_effort: true,
    };
    assert!(not_taken(
        "off",
        ThinkingMode::Adaptive { can_disable: false }
    ));
    assert!(!not_taken(
        "off",
        ThinkingMode::Adaptive { can_disable: true }
    ));
    assert!(not_taken("turbo", budget), "no budget, no output_config");
    assert!(!not_taken("turbo", budget_with_effort));
    assert!(
        !not_taken("high", budget),
        "held by the switch, not untaken"
    );
    assert!(!not_taken("turbo", ThinkingMode::NoThinking));
}
