use serde_json::{Value, json};

use super::*;

/// A `session/new` result in the ACP v1 schema's shape: a mode, a model and a
/// thought-level option, the last with a value of its own that means default.
fn session_new_result() -> Value {
    json!({
        "sessionId": "sess_abc123",
        "configOptions": [
            {
                "id": "mode",
                "name": "Session Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "ask",
                "options": [
                    { "value": "ask", "name": "Ask" },
                    { "value": "code", "name": "Code" }
                ]
            },
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "gpt-5-codex",
                "options": [
                    { "value": "gpt-5-codex", "name": "GPT-5 Codex" },
                    { "value": "gpt-5", "name": "GPT-5" }
                ]
            },
            {
                "id": "reasoning_effort",
                "name": "Reasoning effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": "default",
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High", "description": "Thinks longest" }
                ]
            }
        ]
    })
}

fn parse(result: &Value) -> AgentConfig {
    AgentConfig::parse(result.get("configOptions"))
}

#[test]
fn reads_the_thought_level_and_model_options() {
    let config = parse(&session_new_result());
    let thought = config.thought_level.expect("a thought_level option");
    assert_eq!(thought.id, "reasoning_effort");
    assert_eq!(thought.current_value.as_deref(), Some("default"));
    // The agent's own "default" is Default already, so it isn't a level.
    assert_eq!(thought.values, ["low", "medium", "high"]);
    assert_eq!(thought.levels(), ["low", "medium", "high"]);

    let model = config.model.expect("a model option");
    assert_eq!(model.id, "model");
    assert_eq!(model.current_value.as_deref(), Some("gpt-5-codex"));
    assert_eq!(model.values, ["gpt-5-codex", "gpt-5"]);
}

#[test]
fn a_missing_current_value_is_unknown_not_empty() {
    let config = AgentConfig::parse(Some(&json!([{
        "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
        "options": [{ "value": "low" }, { "value": "high" }]
    }])));
    let thought = config.thought_level.expect("a thought_level option");
    assert_eq!(thought.current_value, None);
    assert_eq!(thought.values, ["low", "high"]);
}

#[test]
fn an_agent_without_a_thought_level_option_has_none() {
    let result = json!({
        "sessionId": "s",
        "configOptions": [{
            "id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": "ask", "options": [{ "value": "ask", "name": "Ask" }]
        }]
    });
    assert_eq!(parse(&result), AgentConfig::default());
    // No `configOptions` at all, or not a list.
    assert_eq!(parse(&json!({ "sessionId": "s" })), AgentConfig::default());
    assert_eq!(
        parse(&json!({ "configOptions": null })),
        AgentConfig::default()
    );
    assert_eq!(
        parse(&json!({ "configOptions": "high" })),
        AgentConfig::default()
    );
}

#[test]
fn categories_are_matched_exactly_and_other_types_ignored() {
    let result = json!({
        "configOptions": [
            // An uncategorized option named like effort isn't taken for one.
            { "id": "effort", "name": "Effort", "type": "select", "currentValue": "low",
              "options": [{ "value": "low", "name": "Low" }] },
            // A boolean option has no levels.
            { "id": "think", "name": "Think", "category": "thought_level",
              "type": "boolean", "currentValue": true },
            { "id": "thinking", "name": "Thinking", "category": "thought_level",
              "type": "select", "currentValue": "low",
              "options": [{ "value": "low", "name": "Low" }, { "value": "max", "name": "Max" }] },
            // The first option of a category wins.
            { "id": "later", "name": "Later", "category": "thought_level",
              "type": "select", "currentValue": "x", "options": [{ "value": "x", "name": "X" }] }
        ]
    });
    let thought = parse(&result).thought_level.unwrap();
    assert_eq!(thought.id, "thinking");
    assert_eq!(thought.values, ["low", "max"]);
}

#[test]
fn grouped_values_are_flattened() {
    let result = json!({
        "configOptions": [{
            "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
            "currentValue": "medium",
            "options": [
                { "group": "fast", "name": "Fast", "options": [
                    { "value": "minimal", "name": "Minimal" },
                    { "value": "low", "name": "Low" }
                ]},
                { "group": "deep", "name": "Deep", "options": [
                    { "value": "medium", "name": "Medium" },
                    { "value": "xhigh", "name": "Extra high" }
                ]}
            ]
        }]
    });
    let thought = parse(&result).thought_level.unwrap();
    assert_eq!(thought.values, ["minimal", "low", "medium", "xhigh"]);
}

#[test]
fn values_that_mean_default_merge_into_default() {
    assert!(means_default("default", "Default"));
    assert!(means_default("DEFAULT", "Whatever"));
    assert!(means_default("auto", "Default"));
    assert!(means_default("standard", "Default (medium)"));
    assert!(!means_default("medium", "Medium"));
    assert!(!means_default("high", "Defaultish"));

    // An option whose only value is the agent's default offers no levels.
    let result = json!({
        "configOptions": [{
            "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
            "currentValue": "auto",
            "options": [{ "value": "auto", "name": "Default (medium)" }]
        }]
    });
    let config = parse(&result);
    assert!(config.thought_level.as_ref().unwrap().levels().is_empty());
}

#[test]
fn the_value_sent_is_the_choice_in_the_agents_spelling() {
    let option = SelectOption {
        id: "effort".into(),
        current_value: Some("Medium".into()),
        values: vec!["Low".into(), "Medium".into(), "High".into()],
    };
    assert_eq!(option.levels(), ["low", "medium", "high"]);
    assert_eq!(
        thought_level_value(&option, Some("high"), &[]).as_deref(),
        Some("High")
    );
    // Default sets nothing.
    assert_eq!(thought_level_value(&option, None, &[]), None);
    // A choice the agent lacks steps down (invariant 9), or to nothing.
    assert_eq!(
        thought_level_value(&option, Some("max"), &[]).as_deref(),
        Some("High")
    );
    assert_eq!(thought_level_value(&option, Some("minimal"), &[]), None);
}

#[test]
fn a_manual_list_replaces_the_agents_values() {
    let option = parse(&session_new_result()).thought_level.unwrap();
    let manual = vec!["low".to_string(), "turbo".to_string()];
    // "high" isn't in the manual list: it steps down to the manual "low".
    assert_eq!(
        thought_level_value(&option, Some("high"), &manual).as_deref(),
        Some("low")
    );
    // A manual name the agent doesn't advertise is sent verbatim.
    assert_eq!(
        thought_level_value(&option, Some("turbo"), &manual).as_deref(),
        Some("turbo")
    );
}

fn inputs<'a>(preset: &'a str, saved: Option<&'a str>, manual: &'a [String]) -> EffortInputs<'a> {
    EffortInputs {
        wire: "cli",
        preset,
        base_url: "",
        model: "",
        saved,
        manual,
        discovered: None,
        thinking: None,
        rejected: false,
        style: None,
    }
}

#[test]
fn the_picker_shows_the_levels_after_the_first_session() {
    let id = "acp-config-tests-codex";
    // Before the first session, the connection has no levels.
    let state = resolve_effort(&inputs("codex", Some("high"), &[]), id);
    assert!(state.levels.is_empty());
    assert_eq!(state.effective, None);

    remember(id, &parse(&session_new_result()));
    let state = resolve_effort(&inputs("codex", Some("high"), &[]), id);
    assert_eq!(state.levels, ["low", "medium", "high"]);
    assert_eq!(state.source, Some(effort::LevelSource::Discovered));
    assert_eq!(state.effective.as_deref(), Some("high"));
    // CLI agents aren't behind the replay gate.
    assert!(!state.held_back);

    // The manual list replaces what the agent advertised.
    let manual = vec!["minimal".to_string(), "medium".to_string()];
    let state = resolve_effort(&inputs("codex", Some("high"), &manual), id);
    assert_eq!(state.levels, ["minimal", "medium"]);
    assert_eq!(state.source, Some(effort::LevelSource::Manual));
    assert_eq!(state.effective.as_deref(), Some("medium"));
    assert!(state.adjusted);
}

#[test]
fn an_agent_with_no_thought_level_option_has_no_levels_even_manual_ones() {
    let id = "acp-config-tests-gemini";
    remember(id, &AgentConfig::default());
    assert_eq!(advertised(id), Advertised::NoLevels);
    let manual = vec!["low".to_string(), "high".to_string()];
    let state = resolve_effort(&inputs("gemini-cli", Some("high"), &manual), id);
    assert!(state.levels.is_empty());
    assert_eq!(state.effective, None);
}

#[test]
fn claude_code_ignores_what_its_agent_advertises() {
    let id = "acp-config-tests-claude-code";
    // Even if Claude Code's adapter advertised a thought level, its built-in levels
    // and its saved level stay as they were.
    remember(id, &parse(&session_new_result()));
    assert!(!uses_config_option("cli", "claude-code"));
    let state = resolve_effort(&inputs("claude-code", Some("max"), &[]), id);
    assert_eq!(state.levels, ["low", "medium", "high", "max"]);
    assert_eq!(state.source, Some(effort::LevelSource::BuiltIn));
    assert_eq!(state.effective.as_deref(), Some("max"));
}
