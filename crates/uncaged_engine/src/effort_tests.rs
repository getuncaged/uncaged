use super::*;

fn strings(levels: &[&str]) -> Vec<String> {
    levels.iter().map(|level| level.to_string()).collect()
}

fn inputs<'a>(wire: &'a str, preset: &'a str) -> EffortInputs<'a> {
    EffortInputs {
        wire,
        preset,
        ..Default::default()
    }
}

#[test]
fn levels_show_with_the_providers_names_capitalized() {
    assert_eq!(label("none"), "Off");
    assert_eq!(label("off"), "Off");
    assert_eq!(label("minimal"), "Minimal");
    assert_eq!(label("low"), "Low");
    assert_eq!(label("xhigh"), "XHigh");
    assert_eq!(label("max"), "Max");
    assert_eq!(label("turbo"), "Turbo");
}

#[test]
fn levels_are_listed_in_the_fixed_order_with_unknown_names_last() {
    let given = [
        "max", "turbo", "Low", "none", "off", " medium ", "xhigh", "", "turbo",
    ];
    assert_eq!(
        ordered(&given),
        strings(&["none", "low", "medium", "xhigh", "max", "turbo"])
    );
    assert_eq!(ordered(&["high", "minimal"]), strings(&["minimal", "high"]));
}

#[test]
fn the_manual_field_parses_commas_and_spaces() {
    assert_eq!(
        parse_levels("low, Medium high,,"),
        strings(&["low", "medium", "high"])
    );
    assert_eq!(parse_levels("  "), Vec::<String>::new());
    assert_eq!(
        format_levels(&strings(&["low", "high"])),
        "low, high".to_string()
    );
}

#[test]
fn a_supported_choice_is_sent_as_it_is() {
    let levels = strings(&["low", "medium", "high"]);
    assert_eq!(
        effective(Some("medium"), &levels).as_deref(),
        Some("medium")
    );
    assert_eq!(
        effective(Some("MEDIUM"), &levels).as_deref(),
        Some("medium")
    );
    assert_eq!(effective(None, &levels), None, "Default sends nothing");
    assert_eq!(effective(Some(" "), &levels), None, "blank is Default");
}

#[test]
fn an_unsupported_choice_steps_down_to_the_next_lower_supported_level() {
    let levels = strings(&["low", "medium", "high"]);
    assert_eq!(effective(Some("max"), &levels).as_deref(), Some("high"));
    assert_eq!(effective(Some("xhigh"), &levels).as_deref(), Some("high"));
    // Gaps are skipped: the highest level below wins, not the nearest name.
    let sparse = strings(&["low", "high"]);
    assert_eq!(effective(Some("medium"), &sparse).as_deref(), Some("low"));
    // `none` and `off` are the same level; the model's own spelling is sent.
    let with_off = strings(&["off", "low"]);
    assert_eq!(effective(Some("none"), &with_off).as_deref(), Some("off"));
}

#[test]
fn a_level_that_asks_for_reasoning_never_turns_it_off() {
    // GH100 success 1b.
    let on_off = strings(&["off", "on"]);
    assert_eq!(effective(Some("high"), &on_off).as_deref(), Some("on"));
    assert_eq!(effective(Some("minimal"), &on_off).as_deref(), Some("on"));
    assert_eq!(
        effective(Some("high"), &strings(&["on"])).as_deref(),
        Some("on")
    );
    let with_none = strings(&["none", "low", "medium", "high"]);
    assert_eq!(effective(Some("low"), &with_none).as_deref(), Some("low"));
    // With `low` rejected, nothing at or below Low asks for reasoning.
    let low_rejected = strings(&["none", "medium", "high"]);
    assert_eq!(effective(Some("low"), &low_rejected), None);
    assert_eq!(effective(Some("minimal"), &with_none), None);
    // Off still resolves to the model's own Off.
    assert_eq!(effective(Some("off"), &on_off).as_deref(), Some("off"));
    assert_eq!(effective(Some("off"), &with_none).as_deref(), Some("none"));
    assert_eq!(effective(Some("off"), &strings(&["on"])), None);
    // `on` stands in only when it's the model's only level that asks for
    // reasoning: otherwise the ranked levels decide.
    let low_and_on = strings(&["off", "low", "on"]);
    assert_eq!(effective(Some("high"), &low_and_on).as_deref(), Some("low"));
    assert_eq!(effective(Some("minimal"), &low_and_on), None);
}

#[test]
fn nothing_is_sent_when_no_lower_level_is_supported() {
    let levels = strings(&["medium", "high"]);
    assert_eq!(effective(Some("low"), &levels), None);
    assert_eq!(effective(Some("high"), &[]), None, "no known levels");
}

#[test]
fn unknown_names_match_only_exactly() {
    let levels = strings(&["low", "turbo", "high"]);
    assert_eq!(effective(Some("turbo"), &levels).as_deref(), Some("turbo"));
    assert_eq!(effective(Some("Turbo"), &levels), None);
    assert_eq!(effective(Some("warp"), &levels), None);
    // An unknown name never stands in for a known one when stepping down.
    let only_unknown = strings(&["turbo"]);
    assert_eq!(effective(Some("max"), &only_unknown), None);
}

#[test]
fn levels_come_from_the_manual_field_then_discovery_then_the_built_in_table() {
    let manual = strings(&["high", "low"]);
    let discovered = strings(&["minimal", "low"]);

    let mut from = inputs("openai_compatible", "openai");
    assert_eq!(
        levels(&from),
        (
            strings(&["none", "minimal", "low", "medium", "high", "xhigh"]),
            Some(LevelSource::BuiltIn)
        )
    );

    from.discovered = Some(&discovered);
    assert_eq!(
        levels(&from),
        (strings(&["minimal", "low"]), Some(LevelSource::Discovered))
    );

    from.manual = &manual;
    assert_eq!(
        levels(&from),
        (strings(&["low", "high"]), Some(LevelSource::Manual))
    );

    // A blank manual list doesn't count.
    let blank = strings(&[" "]);
    from.manual = &blank;
    assert_eq!(levels(&from).1, Some(LevelSource::Discovered));

    // A provider that reports no levels for the model isn't overridden by the table.
    from.discovered = Some(&[]);
    assert_eq!(levels(&from), (Vec::new(), None));

    // ...but the manual field still overrides that report (GH100 invariant 1c).
    from.manual = &manual;
    assert_eq!(
        levels(&from),
        (strings(&["low", "high"]), Some(LevelSource::Manual))
    );

    // Nothing reported is unknown, not "no levels": the table applies.
    from.manual = &[];
    from.discovered = None;
    assert_eq!(levels(&from).1, Some(LevelSource::BuiltIn));
}

#[test]
fn built_in_tables_start_from_the_old_per_wire_lists() {
    let builtin = |wire, preset| levels(&inputs(wire, preset)).0;
    assert_eq!(
        builtin("cli", "claude-code"),
        strings(&["low", "medium", "high", "max"])
    );
    assert!(builtin("cli", "gemini-cli").is_empty());
    assert!(builtin("cli", "codex").is_empty());
}

#[test]
fn each_preset_has_one_set() {
    // GH100 product invariant 1b: no entries keyed on ID prefixes, so the model
    // ID isn't an input at all.
    let menus = [
        (
            "openai_compatible",
            "openai",
            strings(&["none", "minimal", "low", "medium", "high", "xhigh"]),
        ),
        (
            "openai_compatible",
            "xai",
            strings(&["low", "medium", "high"]),
        ),
        (
            "openai_compatible",
            "custom",
            strings(&["low", "medium", "high"]),
        ),
        (
            "openai_compatible",
            "openrouter",
            strings(&["low", "medium", "high"]),
        ),
        (
            "anthropic",
            "anthropic",
            strings(&["low", "medium", "high", "xhigh", "max"]),
        ),
    ];
    for (wire, preset, menu) in menus {
        assert_eq!(
            levels(&inputs(wire, preset)),
            (menu, Some(LevelSource::BuiltIn)),
            "{preset}"
        );
    }
}

#[test]
fn saved_openai_levels_survive_id_only_discovery() {
    // GH100 product invariant 20a / success 5t: a saved Off, Minimal or XHigh
    // resolves unchanged with nothing discovered.
    for saved in ["none", "minimal", "xhigh"] {
        let mut from = inputs("openai_compatible", "openai");
        from.saved = Some(saved);
        let state = resolve(&from);
        assert_eq!(state.effective.as_deref(), Some(saved), "{saved}");
        assert!(!state.adjusted, "{saved}");
    }
}

#[test]
fn other_levels_keep_the_saved_choice_and_mark_the_step_down() {
    let with_xhigh = strings(&["none", "low", "medium", "high", "xhigh"]);
    let without = strings(&["minimal", "low", "medium", "high"]);
    let mut from = inputs("openai_compatible", "openai");
    from.discovered = Some(&with_xhigh);
    from.saved = Some("xhigh");
    let state = resolve(&from);
    assert_eq!(state.effective.as_deref(), Some("xhigh"));
    assert!(!state.adjusted);

    from.discovered = Some(&without);
    let state = resolve(&from);
    assert_eq!(state.saved.as_deref(), Some("xhigh"), "the choice is kept");
    assert_eq!(state.effective.as_deref(), Some("high"));
    assert!(state.adjusted);

    from.discovered = Some(&[]);
    let state = resolve(&from);
    assert_eq!(state.effective, None, "no levels: nothing is sent");
    assert!(state.adjusted);
    assert!(state.levels.is_empty());

    from.saved = None;
    let state = resolve(&from);
    assert_eq!(state.effective, None);
    assert!(!state.adjusted, "Default is never adjusted");
}

#[test]
fn a_saved_claude_code_level_still_resolves_to_the_same_level() {
    for level in ["low", "medium", "high", "max"] {
        let mut from = inputs("cli", "claude-code");
        from.saved = Some(level);
        let state = resolve(&from);
        assert_eq!(state.effective.as_deref(), Some(level));
        assert!(!state.adjusted);
    }
    // The old "Extra high" was sent to Claude Code as `high`, and still is.
    let mut from = inputs("cli", "claude-code");
    from.saved = Some("xhigh");
    assert_eq!(resolve(&from).effective.as_deref(), Some("high"));
}

#[test]
fn levels_come_from_the_manual_field_then_a_report_then_the_preset() {
    // GH100 product invariant 1a.
    let manual = strings(&["low", "high"]);
    let reported = strings(&["low", "medium"]);
    let mut from = inputs("openai_compatible", "custom");
    from.saved = Some("high");
    // Unknown support on a generic connection: the default set, never nothing.
    let state = resolve(&from);
    assert_eq!(state.levels, strings(&["low", "medium", "high"]));
    assert_eq!(state.source, Some(LevelSource::BuiltIn));
    assert_eq!(state.effective.as_deref(), Some("high"));

    // A report overrides the preset's set.
    from.discovered = Some(&reported);
    let state = resolve(&from);
    assert_eq!(state.levels, reported);
    assert_eq!(state.effective.as_deref(), Some("medium"));

    // The manual field overrides a report.
    from.manual = &manual;
    let state = resolve(&from);
    assert_eq!(state.source, Some(LevelSource::Manual));
    assert_eq!(state.effective.as_deref(), Some("high"));
}

#[test]
fn malformed_values_load_as_their_defaults() {
    #[derive(serde::Deserialize)]
    struct Fields {
        #[serde(default, deserialize_with = "deserialize_effort")]
        effort: Option<String>,
        #[serde(default, deserialize_with = "deserialize_levels")]
        effort_levels: Vec<String>,
    }
    let parse = |json: &str| serde_json::from_str::<Fields>(json).unwrap();

    let ok = parse(r#"{"effort": "High", "effort_levels": ["low", "turbo"]}"#);
    assert_eq!(ok.effort.as_deref(), Some("high"));
    assert_eq!(ok.effort_levels, strings(&["low", "turbo"]));

    let bad_effort = parse(r#"{"effort": 3, "effort_levels": ["low"]}"#);
    assert_eq!(bad_effort.effort, None);
    assert_eq!(bad_effort.effort_levels, strings(&["low"]));

    let bad_levels = parse(r#"{"effort": "low", "effort_levels": "low, high"}"#);
    assert_eq!(bad_levels.effort.as_deref(), Some("low"));
    assert!(bad_levels.effort_levels.is_empty());

    let mixed = parse(r#"{"effort": {"level": "low"}, "effort_levels": ["low", 2]}"#);
    assert_eq!(mixed.effort, None);
    assert!(mixed.effort_levels.is_empty());

    let nulls = parse(r#"{"effort": null, "effort_levels": null}"#);
    assert_eq!(nulls.effort, None);
    assert!(nulls.effort_levels.is_empty());
}

#[test]
fn a_request_resolves_the_choice_an_engine_json_provider_carries() {
    // GH100 product invariant 23.
    let levels = strings(&["low", "medium", "high"]);
    let from = |choice, effort, levels: Option<&[String]>| {
        RequestEffort::from_config(choice, effort, levels).level()
    };
    assert_eq!(from(None, Some("high"), None).as_deref(), Some("high"));
    assert_eq!(
        from(None, Some("high"), Some(&levels)).as_deref(),
        Some("high")
    );
    assert_eq!(
        from(Some("medium"), Some("high"), Some(&levels)).as_deref(),
        Some("medium"),
        "effort_choice wins"
    );
    assert_eq!(
        from(Some("max"), Some("high"), Some(&levels)).as_deref(),
        Some("high"),
        "the choice steps down against the levels"
    );
    assert_eq!(from(None, Some("high"), Some(&[])), None, "no levels");
    assert_eq!(from(Some("low"), None, None).as_deref(), Some("low"));
    assert_eq!(from(None, None, Some(&levels)), None, "Default");
    assert_eq!(
        RequestEffort::exactly(Some("turbo")).level().as_deref(),
        Some("turbo")
    );
    assert_eq!(RequestEffort::exactly(None).level(), None);
}

fn rejection(item: crate::rejections::RejectedItem) -> crate::rejections::Rejection {
    crate::rejections::Rejection::new(
        crate::rejections::Target {
            endpoint: "http://x.test/v1",
            wire: "openai_compatible",
            style: Some("reasoning_effort"),
            model: "m",
        },
        item,
    )
}

#[test]
fn withheld_lists_what_keeps_effort_and_reasoning_out_in_order_of_precedence() {
    use crate::rejections::RejectedItem;
    // GH100 product invariant 16.
    let value = rejection(RejectedItem::EffortValue {
        path: "reasoning_effort".into(),
        value: "xhigh".into(),
    });
    let replay = rejection(RejectedItem::ReplayField {
        path: "messages[].reasoning_content".into(),
    });
    let rejections = [replay.clone(), value.clone()];
    let all = ModelControls {
        effort: Control::DontSend,
        replay: Control::DontSend,
    };
    assert_eq!(
        withheld(&WithheldInputs {
            style: Some(EffortStyle::Never),
            controls: all,
            rejections: &rejections,
            conversation_dropped: true,
        }),
        [
            Withheld::NeverSend,
            Withheld::DontSend(Subject::Effort),
            Withheld::Rejected(value.clone()),
            Withheld::DontSend(Subject::Reasoning),
            Withheld::Rejected(replay.clone()),
            Withheld::ConversationDropped,
        ]
    );
    // Never send doesn't keep the reasoning out.
    let never = withheld(&WithheldInputs {
        style: Some(EffortStyle::Never),
        ..Default::default()
    });
    assert_eq!(never, [Withheld::NeverSend]);
    assert_eq!(never[0].subject(), Subject::Effort);
    // Auto leaves a saved rejection in place.
    let auto = withheld(&WithheldInputs {
        style: Some(EffortStyle::ReasoningEffort),
        rejections: &rejections,
        ..Default::default()
    });
    assert_eq!(
        auto,
        [Withheld::Rejected(value), Withheld::Rejected(replay)]
    );
    assert_eq!(auto[1].subject(), Subject::Reasoning);
    assert!(
        withheld(&WithheldInputs {
            style: Some(EffortStyle::ReasoningEffort),
            ..Default::default()
        })
        .is_empty()
    );
}

#[test]
fn model_controls_load_leniently() {
    // GH100 product invariants 19 and 22.
    let loaded: std::collections::BTreeMap<String, ModelControls> =
        deserialize_model_controls(serde_json::json!({
            "a": {"effort": "dont_send"},
            "b": {"replay": "dont_send", "effort": "sometimes"},
            "c": "dont_send",
            "d": {"effort": "auto"},
        }))
        .unwrap();
    assert_eq!(
        loaded,
        std::collections::BTreeMap::from([
            (
                "a".to_string(),
                ModelControls {
                    effort: Control::DontSend,
                    replay: Control::Auto
                }
            ),
            (
                "b".to_string(),
                ModelControls {
                    effort: Control::Auto,
                    replay: Control::DontSend
                }
            ),
        ]),
        "an invalid value is Auto, a non-object is dropped, all-Auto isn't kept"
    );
    assert!(
        deserialize_model_controls(serde_json::json!([1]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        serde_json::to_value(ModelControls {
            effort: Control::DontSend,
            replay: Control::Auto
        })
        .unwrap(),
        serde_json::json!({"effort": "dont_send"})
    );
}
