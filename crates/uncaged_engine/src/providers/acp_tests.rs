use serde_json::json;

use super::*;
use crate::model::AssistantTurn;

#[test]
fn prefers_allow_always_then_allow_once() {
    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
            { "optionId": "once", "kind": "allow_once", "name": "Allow" },
            { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("always"));

    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "once", "kind": "allow_once" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("once"));

    let params = json!({ "options": [{ "optionId": "reject", "kind": "reject_once" }] });
    assert_eq!(allow_option(&params), None);
}

#[test]
fn reads_http_mcp_support_from_initialize() {
    let claude_code = json!({
        "protocolVersion": 1,
        "agentCapabilities": { "mcpCapabilities": { "http": true, "sse": true } },
    });
    assert!(supports_http_mcp(&claude_code));
    let stdio_only = json!({ "agentCapabilities": { "mcpCapabilities": { "http": false } } });
    assert!(!supports_http_mcp(&stdio_only));
    assert!(!supports_http_mcp(&json!({})));
}

#[test]
fn only_existing_absolute_folders_are_used() {
    let here = std::env::current_dir().unwrap();
    let here = here.to_str().unwrap();
    assert_eq!(usable_directory(Some(here)).as_deref(), Some(here));
    assert_eq!(usable_directory(Some("relative/path")), None);
    assert_eq!(
        usable_directory(Some("/definitely/not/a/real/folder")),
        None
    );
    assert_eq!(usable_directory(None), None);
}

#[test]
fn a_turn_from_tool_results_prompts_with_them() {
    use crate::model::ToolResult;
    let mut conversation = Conversation {
        system_prompt: String::new(),
        messages: vec![NeutralMsg::User("is the build done?".into())],
        tools: vec![],
        ..Default::default()
    };
    assert_eq!(latest_prompt(&conversation), "is the build done?");

    // The engine waited on the command after the agent answered: the agent
    // hears how that went, not the old question again.
    conversation
        .messages
        .push(NeutralMsg::Assistant(AssistantTurn::new(
            Some("Not yet."),
            vec![],
        )));
    conversation
        .messages
        .push(NeutralMsg::ToolResults(vec![ToolResult {
            id: "wait-1".into(),
            content: "Command finished with exit code 0.".into(),
            is_error: false,
        }]));
    assert_eq!(
        latest_prompt(&conversation),
        "Command finished with exit code 0."
    );
}

#[test]
fn with_default_session_new_carries_no_meta() {
    let params = new_session_params("/work", Vec::new(), None, None);
    assert_eq!(params, json!({ "cwd": "/work", "mcpServers": [] }));
}

#[test]
fn a_level_reaches_claude_codes_agent_sdk_options_as_named() {
    let params = new_session_params("/work", Vec::new(), Some("max"), Some("abc"));
    assert_eq!(
        params["_meta"],
        json!({ "claudeCode": { "options": { "effort": "max", "resume": "abc" } } })
    );
}

#[test]
fn set_config_option_params_follow_the_acp_schema() {
    assert_eq!(
        set_config_option_params("sess_1", "reasoning_effort", "high"),
        json!({ "sessionId": "sess_1", "configId": "reasoning_effort", "value": "high" })
    );
}

/// End-to-end turns against a fake agent: a small `sh` script that logs each
/// request and answers it with recorded ACP JSON. No real CLI agent runs.
#[cfg(unix)]
mod fake_agent {
    use std::path::PathBuf;

    use futures::StreamExt as _;
    use serde_json::{Value, json};

    use super::super::*;
    use crate::acp_config::{self, Advertised};

    /// Answers `initialize`, `session/new` (with `session_new.json`),
    /// `session/set_config_option` (with `set_config_option.json`), `session/prompt`
    /// (one text chunk, then `end_turn`) and anything else with `{}`.
    const SCRIPT: &str = r#"
dir="$1"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/requests.jsonl"
  id=$(printf '%s' "$line" | grep -o '"id":[0-9]*' | head -n 1 | cut -d: -f2)
  case "$line" in
    *'"method":"initialize"'*) result='{"protocolVersion":1}' ;;
    *'"method":"session/new"'*) result=$(cat "$dir/session_new.json") ;;
    *'"method":"session/set_config_option"'*) result=$(cat "$dir/set_config_option.json") ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess_fake","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ok"}}}}'
      result='{"stopReason":"end_turn"}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

    /// A recorded `configOptions` list: a model option and a thought-level option
    /// whose first value is the agent's own default.
    fn codex_like_options() -> Value {
        json!([
            {
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "gpt-5-codex",
                "options": [
                    { "value": "gpt-5-codex", "name": "GPT-5 Codex" },
                    { "value": "gpt-5", "name": "GPT-5" }
                ]
            },
            {
                "id": "reasoning_effort", "name": "Reasoning effort",
                "category": "thought_level", "type": "select", "currentValue": "default",
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" }
                ]
            }
        ])
    }

    fn mode_only_options() -> Value {
        json!([{
            "id": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": "ask", "options": [{ "value": "ask", "name": "Ask" }]
        }])
    }

    struct FakeAgent {
        dir: tempfile::TempDir,
    }

    impl FakeAgent {
        fn new(config_options: Value) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let write = |name: &str, contents: String| {
                std::fs::write(dir.path().join(name), contents).unwrap();
            };
            write("agent.sh", SCRIPT.to_string());
            write(
                "session_new.json",
                json!({ "sessionId": "sess_fake", "configOptions": config_options }).to_string(),
            );
            write(
                "set_config_option.json",
                json!({ "configOptions": config_options }).to_string(),
            );
            FakeAgent { dir }
        }

        /// Change what the agent answers to `session/set_config_option` from now on.
        fn answer_set_config_option(&self, config_options: Value) {
            std::fs::write(
                self.dir.path().join("set_config_option.json"),
                json!({ "configOptions": config_options }).to_string(),
            )
            .unwrap();
        }

        fn path(&self, name: &str) -> String {
            self.dir.path().join(name).to_string_lossy().into_owned()
        }

        fn command(&self) -> Vec<String> {
            vec!["/bin/sh".into(), self.path("agent.sh"), self.path("")]
        }

        /// Every request the agent received, in order.
        fn requests(&self) -> Vec<Value> {
            std::fs::read_to_string(PathBuf::from(self.path("requests.jsonl")))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn methods(&self) -> Vec<String> {
            self.requests()
                .iter()
                .map(|request| request["method"].as_str().unwrap().to_string())
                .collect()
        }

        fn params_of(&self, method: &str) -> Vec<Value> {
            self.requests()
                .into_iter()
                .filter(|request| request["method"] == method)
                .map(|request| request["params"].clone())
                .collect()
        }
    }

    struct Turns {
        conversation_id: String,
    }

    impl Drop for Turns {
        /// Drop the pooled session, which kills the fake agent.
        fn drop(&mut self) {
            SESSIONS.lock().unwrap().remove(&self.conversation_id);
        }
    }

    impl Turns {
        fn new(conversation_id: &str) -> Self {
            Turns {
                conversation_id: conversation_id.to_string(),
            }
        }

        async fn run(&self, provider: &AcpProvider) {
            let provider = AcpProvider {
                conversation_id: self.conversation_id.clone(),
                ..provider.clone()
            };
            let conversation = Conversation {
                system_prompt: String::new(),
                messages: vec![NeutralMsg::User("hello".into())],
                tools: vec![],
                ..Default::default()
            };
            let events: Vec<ProviderEvent> = provider.stream(conversation).collect().await;
            assert!(
                matches!(events.last(), Some(ProviderEvent::Done)),
                "the turn finishes: {events:?}"
            );
        }
    }

    fn provider(agent: &FakeAgent, effort_via: AcpEffort, effort: Option<&str>) -> AcpProvider {
        AcpProvider {
            command: agent.command(),
            model: None,
            effort: effort.map(str::to_string),
            effort_via,
            effort_levels: Vec::new(),
            connection_id: None,
            conversation_id: String::new(),
            working_directory: None,
        }
    }

    #[tokio::test]
    async fn a_chosen_level_is_set_through_the_thought_level_option() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-chosen-level");
        let provider = AcpProvider {
            model: Some("gpt-5".into()),
            connection_id: Some("acp-tests-codex".into()),
            ..provider(&agent, AcpEffort::ConfigOption, Some("high"))
        };
        turns.run(&provider).await;

        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                // The model through the agent's model option, not session/set_model.
                "session/set_config_option",
                "session/set_config_option",
                "session/prompt",
            ]
        );
        // Claude Code's `_meta` isn't sent to another agent.
        assert_eq!(agent.params_of("session/new")[0].get("_meta"), None);
        assert_eq!(
            agent.params_of("session/set_config_option"),
            [
                json!({ "sessionId": "sess_fake", "configId": "model", "value": "gpt-5" }),
                json!({ "sessionId": "sess_fake", "configId": "reasoning_effort", "value": "high" }),
            ]
        );
        // The picker now knows the agent's levels, its "default" merged into Default.
        assert_eq!(
            acp_config::advertised("acp-tests-codex"),
            Advertised::Levels(vec!["low".into(), "medium".into(), "high".into()])
        );
    }

    #[tokio::test]
    async fn default_sends_nothing_and_a_later_change_applies_to_the_live_session() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-default");
        // The model the agent already runs is not set again.
        let at_default = AcpProvider {
            model: Some("gpt-5-codex".into()),
            ..provider(&agent, AcpEffort::ConfigOption, None)
        };
        turns.run(&at_default).await;
        assert_eq!(
            agent.methods(),
            ["initialize", "session/new", "session/prompt"]
        );

        // A level chosen mid-conversation is set on the same session.
        let at_medium = AcpProvider {
            effort: Some("medium".into()),
            ..at_default.clone()
        };
        turns.run(&at_medium).await;
        // Unchanged, it isn't sent again.
        turns.run(&at_medium).await;
        // Back to Default puts back the agent's own value.
        turns.run(&at_default).await;

        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "session/set_config_option",
                "session/prompt",
                "session/prompt",
                "session/set_config_option",
                "session/prompt",
            ]
        );
        let values: Vec<Value> = agent
            .params_of("session/set_config_option")
            .into_iter()
            .map(|params| params["value"].clone())
            .collect();
        assert_eq!(values, [json!("medium"), json!("default")]);
    }

    #[tokio::test]
    async fn an_agent_without_a_thought_level_option_gets_no_level() {
        let agent = FakeAgent::new(mode_only_options());
        let turns = Turns::new("acp-tests-no-option");
        let provider = AcpProvider {
            model: Some("some-model".into()),
            connection_id: Some("acp-tests-gemini".into()),
            ..provider(&agent, AcpEffort::ConfigOption, Some("high"))
        };
        turns.run(&provider).await;

        // No model option either, so the model goes through session/set_model.
        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                "session/set_model",
                "session/prompt"
            ]
        );
        assert_eq!(
            acp_config::advertised("acp-tests-gemini"),
            Advertised::NoLevels
        );
    }

    /// [`codex_like_options`] with the model and thought level the agent reports.
    fn codex_like_options_at(model: &str, thought_level: &str) -> Value {
        let mut options = codex_like_options();
        options[0]["currentValue"] = json!(model);
        options[1]["currentValue"] = json!(thought_level);
        options
    }

    #[tokio::test]
    async fn a_level_the_agent_reset_is_set_again_but_a_refusal_is_not_repeated() {
        let agent = FakeAgent::new(codex_like_options());
        agent.answer_set_config_option(codex_like_options_at("gpt-5-codex", "high"));
        let turns = Turns::new("acp-tests-agent-reset");
        let on_codex = AcpProvider {
            model: Some("gpt-5-codex".into()),
            ..provider(&agent, AcpEffort::ConfigOption, Some("high"))
        };
        turns.run(&on_codex).await;
        // Unchanged, and the agent still reports it: not sent again.
        turns.run(&on_codex).await;

        // Switching the model resets the agent's level to its default.
        agent.answer_set_config_option(codex_like_options_at("gpt-5", "default"));
        let on_gpt5 = AcpProvider {
            model: Some("gpt-5".into()),
            ..on_codex.clone()
        };
        turns.run(&on_gpt5).await;
        // The agent keeps reporting its default (it refused the level): the level
        // isn't sent again every turn.
        turns.run(&on_gpt5).await;

        let values: Vec<Value> = agent
            .params_of("session/set_config_option")
            .into_iter()
            .map(|params| params["value"].clone())
            .collect();
        assert_eq!(values, [json!("high"), json!("gpt-5"), json!("high")]);
    }

    #[tokio::test]
    async fn back_to_default_sends_nothing_when_the_agent_never_said_its_value() {
        // A thought-level option without a `currentValue`.
        let agent = FakeAgent::new(json!([{
            "id": "reasoning_effort", "name": "Reasoning effort",
            "category": "thought_level", "type": "select",
            "options": [
                { "value": "low", "name": "Low" },
                { "value": "medium", "name": "Medium" }
            ]
        }]));
        let turns = Turns::new("acp-tests-no-current-value");
        let at_medium = provider(&agent, AcpEffort::ConfigOption, Some("medium"));
        turns.run(&at_medium).await;
        let at_default = AcpProvider {
            effort: None,
            ..at_medium.clone()
        };
        turns.run(&at_default).await;

        // The level was set; going back to Default has no value to put back, so
        // nothing is sent (not an empty value).
        let values: Vec<Value> = agent
            .params_of("session/set_config_option")
            .into_iter()
            .map(|params| params["value"].clone())
            .collect();
        assert_eq!(values, [json!("medium")]);
    }

    #[tokio::test]
    async fn a_model_the_option_does_not_offer_goes_through_set_model() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-unlisted-model");
        let provider = AcpProvider {
            model: Some("o3".into()),
            ..provider(&agent, AcpEffort::ConfigOption, None)
        };
        turns.run(&provider).await;

        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                "session/set_model",
                "session/prompt"
            ]
        );
        assert_eq!(
            agent.params_of("session/set_model")[0],
            json!({ "sessionId": "sess_fake", "modelId": "o3" })
        );
    }

    #[tokio::test]
    async fn a_manual_list_replaces_the_agents_values() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-manual");
        let provider = AcpProvider {
            effort_levels: vec!["low".into(), "turbo".into()],
            ..provider(&agent, AcpEffort::ConfigOption, Some("turbo"))
        };
        turns.run(&provider).await;
        assert_eq!(
            agent.params_of("session/set_config_option"),
            [json!({ "sessionId": "sess_fake", "configId": "reasoning_effort", "value": "turbo" })]
        );
    }

    #[tokio::test]
    async fn claude_code_keeps_its_agent_sdk_effort_and_set_model() {
        // Even an adapter that advertises config options gets the old path.
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-claude-code");
        let provider = AcpProvider {
            model: Some("sonnet".into()),
            ..provider(&agent, AcpEffort::ClaudeCodeOptions, Some("high"))
        };
        turns.run(&provider).await;

        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                "session/set_model",
                "session/prompt"
            ]
        );
        assert_eq!(
            agent.params_of("session/new")[0]["_meta"],
            json!({ "claudeCode": { "options": { "effort": "high" } } })
        );
        assert_eq!(
            agent.params_of("session/set_model")[0],
            json!({ "sessionId": "sess_fake", "modelId": "sonnet" })
        );
    }
}
