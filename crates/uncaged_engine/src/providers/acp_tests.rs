use serde_json::json;

use super::*;
use crate::model::AssistantTurn;

#[test]
fn agent_and_path_probe_explicitly_remove_the_model_key() {
    // Inspect the commands without running a login shell or mutating the test process.
    let probe = path_probe("shell");
    assert!(
        probe
            .get_envs()
            .any(|(k, v)| k == "UNCAGED_API_KEY" && v.is_none())
    );

    let cmd = agent_command("agent", &[], Some("agent-bin"));
    for name in ["UNCAGED_API_KEY", "CLAUDECODE", "CLAUDE_CODE_SSE_PORT"] {
        assert!(
            cmd.as_std()
                .get_envs()
                .any(|(k, v)| k == name && v.is_none()),
            "{name}"
        );
    }
    assert!(
        cmd.as_std()
            .get_envs()
            .any(|(k, v)| k == "PATH" && v.is_some_and(|path| path == "agent-bin"))
    );
    let inherited = agent_command("agent", &[], None);
    assert!(!inherited.as_std().get_envs().any(|(k, _)| k == "PATH"));
}

#[test]
fn prefers_allow_once_then_allow_always() {
    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
            { "optionId": "once", "kind": "allow_once", "name": "Allow" },
            { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("once"));

    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "always", "kind": "allow_always" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("always"));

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

#[test]
fn a_reject_option_without_an_id_counts_as_absent() {
    let params = json!({ "options": [{ "kind": "reject_once" }] });
    assert_eq!(decline_outcome(&params), json!({ "outcome": "cancelled" }));
}

/// The declined message's opening for a request with this tool call title.
fn declined_opening(title: &str) -> String {
    let message = declined_message(&json!({ "toolCall": { "title": title } }));
    let (opening, _) = message.split_once(". Uncaged can't").unwrap();
    opening
        .strip_prefix("Declined the agent's request for permission")
        .unwrap()
        .to_string()
}

#[test]
fn a_title_is_shown_as_one_code_span() {
    assert_eq!(
        declined_opening("Write /tmp/hello.txt"),
        ": `Write /tmp/hello.txt`"
    );
    // Several lines become one.
    assert_eq!(
        declined_opening("cat <<EOF\n  [a](http://x)\nEOF"),
        ": `cat <<EOF [a](http://x) EOF`"
    );
    // Claude Code's own wrapping and escaping are undone, and the frame outgrows the
    // backticks left inside.
    assert_eq!(declined_opening("`ls -la`"), ": `ls -la`");
    assert_eq!(
        declined_opening("`echo \\`date\\` done`"),
        ": ``echo `date` done``"
    );
    assert_eq!(declined_opening("a ``b`` c"), ": ```a ``b`` c```");
    assert_eq!(declined_opening("run `date`"), ": `` run `date` ``");
    // A blank title is no title.
    assert_eq!(declined_opening(" \n "), "");
    assert_eq!(declined_opening("``"), "");
}

#[test]
fn a_long_title_is_cut() {
    let exact = "é".repeat(200);
    assert_eq!(declined_opening(&exact), format!(": `{exact}`"));
    assert_eq!(declined_opening(&"é".repeat(201)), format!(": `{exact}…`"));
}

/// End-to-end turns against a fake agent: a small `sh` script that logs each
/// request and answers it with recorded ACP JSON. No real CLI agent runs.
#[cfg(unix)]
mod fake_agent {
    use std::path::PathBuf;
    use std::time::Duration;

    use futures::StreamExt as _;
    use serde_json::{Value, json};

    use super::super::*;
    use crate::acp_config::{self, Advertised};

    /// Answers `initialize`, `session/new` (with `session_new.json`),
    /// `session/set_config_option` (with `set_config_option.json`), `session/prompt`
    /// (one text chunk, then `end_turn`) and anything else with `{}`.
    ///
    /// With `agent_messages.jsonl`, `session/prompt` first sends each of its lines, and
    /// for a line with an `id` waits for the reply, logged to `replies.jsonl`.
    const SCRIPT: &str = r#"
dir="$1"
[ -z "${UNCAGED_API_KEY+x}" ] || exit 1
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/requests.jsonl"
  id=$(printf '%s' "$line" | grep -o '"id":[0-9]*' | head -n 1 | cut -d: -f2)
  case "$line" in
    *'"method":"initialize"'*) result='{"protocolVersion":1}' ;;
    *'"method":"session/new"'*) result=$(cat "$dir/session_new.json") ;;
    *'"method":"session/set_config_option"'*) result=$(cat "$dir/set_config_option.json") ;;
    *'"method":"session/prompt"'*)
      if [ -f "$dir/agent_messages.jsonl" ]; then
        while IFS= read -r message <&3; do
          printf '%s\n' "$message"
          case "$message" in
            *'"id":'*) IFS= read -r reply; printf '%s\n' "$reply" >> "$dir/replies.jsonl" ;;
          esac
        done 3< "$dir/agent_messages.jsonl"
      fi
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

        /// What the agent sends during each later `session/prompt`, before its answer.
        fn sends(&self, messages: &[Value]) {
            let lines: String = messages
                .iter()
                .map(|message| format!("{message}\n"))
                .collect();
            std::fs::write(self.dir.path().join("agent_messages.jsonl"), lines).unwrap();
        }

        fn path(&self, name: &str) -> String {
            self.dir.path().join(name).to_string_lossy().into_owned()
        }

        fn command(&self) -> Vec<String> {
            vec!["/bin/sh".into(), self.path("agent.sh"), self.path("")]
        }

        /// Every request the agent received, in order.
        fn requests(&self) -> Vec<Value> {
            self.logged("requests.jsonl")
        }

        /// Every reply to the agent's own requests, in order.
        fn replies(&self) -> Vec<Value> {
            self.logged("replies.jsonl")
        }

        fn logged(&self, name: &str) -> Vec<Value> {
            std::fs::read_to_string(PathBuf::from(self.path(name)))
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

        async fn run(&self, provider: &AcpProvider) -> Vec<ProviderEvent> {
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
            let events: Vec<ProviderEvent> = tokio::time::timeout(
                Duration::from_secs(10),
                provider.stream(conversation).collect(),
            )
            .await
            .expect("the turn hangs");
            assert!(
                matches!(events.last(), Some(ProviderEvent::Done)),
                "the turn finishes: {events:?}"
            );
            events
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

    /// A session belongs to the agent it was opened with.
    #[tokio::test]
    async fn switching_agents_in_a_conversation_reaches_the_second_one() {
        let first = FakeAgent::new(codex_like_options());
        let second = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-agents");
        turns
            .run(&provider(&first, AcpEffort::ClaudeCodeOptions, None))
            .await;
        turns
            .run(&provider(&second, AcpEffort::ConfigOption, None))
            .await;

        let new_session = ["initialize", "session/new", "session/prompt"];
        assert_eq!(first.methods(), new_session);
        assert_eq!(second.methods(), new_session);

        // The first agent doesn't have the messages in between, so it starts again too.
        turns
            .run(&provider(&first, AcpEffort::ClaudeCodeOptions, None))
            .await;
        assert_eq!(first.methods(), [new_session, new_session].concat());
        assert_eq!(first.params_of("session/new")[1].get("_meta"), None);
        assert_eq!(second.methods(), new_session);
    }

    #[tokio::test]
    async fn an_agent_that_cant_start_isnt_replaced_by_the_one_before() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-to-missing-agent");
        let first = provider(&agent, AcpEffort::ConfigOption, None);
        turns.run(&first).await;

        let missing = AcpProvider {
            command: vec![agent.path("missing")],
            conversation_id: turns.conversation_id.clone(),
            ..first
        };
        let conversation = Conversation {
            messages: vec![NeutralMsg::User("hello".into())],
            ..Default::default()
        };
        let events: Vec<ProviderEvent> = missing.stream(conversation).collect().await;
        assert!(
            matches!(events.as_slice(), [ProviderEvent::Error(_)]),
            "{events:?}"
        );
        assert_eq!(agent.params_of("session/prompt").len(), 1);
        assert!(
            slot_for(&turns.conversation_id).lock().await.is_none(),
            "the first agent's session is gone"
        );
    }

    /// An effort set one way can't be changed the other way on a live session.
    #[tokio::test]
    async fn a_command_that_takes_effort_another_way_is_another_agent() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-effort-via");
        for effort_via in [AcpEffort::ConfigOption, AcpEffort::ClaudeCodeOptions] {
            turns.run(&provider(&agent, effort_via, Some("high"))).await;
        }
        assert_eq!(
            agent.params_of("session/new")[1]["_meta"],
            json!({ "claudeCode": { "options": { "effort": "high" } } })
        );
    }

    /// Only another agent ends the session: a changed model is set on the live one.
    #[tokio::test]
    async fn changing_the_model_keeps_the_session() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-model");
        for model in ["sonnet", "opus"] {
            let provider = AcpProvider {
                model: Some(model.into()),
                ..provider(&agent, AcpEffort::ClaudeCodeOptions, None)
            };
            turns.run(&provider).await;
        }
        assert_eq!(agent.params_of("session/new").len(), 1);
        assert_eq!(agent.params_of("session/set_model").len(), 2);
        assert_eq!(agent.params_of("session/prompt").len(), 2);
    }

    /// Claude Code takes its effort when a session opens, so its own session is resumed.
    #[tokio::test]
    async fn changing_claude_codes_effort_resumes_its_own_session() {
        let agent = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-effort");
        for effort in ["low", "high"] {
            turns
                .run(&provider(
                    &agent,
                    AcpEffort::ClaudeCodeOptions,
                    Some(effort),
                ))
                .await;
        }
        assert_eq!(
            agent.params_of("session/new")[1]["_meta"],
            json!({ "claudeCode": { "options": { "effort": "high", "resume": "sess_fake" } } })
        );
    }

    #[tokio::test]
    async fn an_agent_never_gets_the_session_id_of_another_one() {
        let first = FakeAgent::new(codex_like_options());
        let second = FakeAgent::new(codex_like_options());
        let turns = Turns::new("acp-tests-switch-agents-and-effort");
        turns
            .run(&provider(&first, AcpEffort::ClaudeCodeOptions, Some("low")))
            .await;
        turns
            .run(&provider(
                &second,
                AcpEffort::ClaudeCodeOptions,
                Some("high"),
            ))
            .await;

        assert_eq!(
            second.params_of("session/new")[0]["_meta"],
            json!({ "claudeCode": { "options": { "effort": "high" } } })
        );
    }

    const DECLINED: &str = "Declined the agent's request for permission: `Write /tmp/hello.txt`. \
        Uncaged can't show approval prompts for CLI agents yet. To allow this, change the CLI's \
        own permission settings.";
    const DECLINED_UNTITLED: &str = "Declined the agent's request for permission. Uncaged can't \
        show approval prompts for CLI agents yet. To allow this, change the CLI's own permission \
        settings.";
    const WRITE: Option<&str> = Some("Write /tmp/hello.txt");
    const SEARCH: Option<&str> = Some("mcp__uncaged__search_codebase");

    /// A permission request offering one option of each of `kinds`, with the kind as
    /// its id.
    fn permission_request(id: Value, title: Option<&str>, kinds: &[&str]) -> Value {
        let options: Vec<Value> = kinds
            .iter()
            .map(|kind| json!({ "optionId": kind, "kind": kind, "name": kind }))
            .collect();
        let mut tool_call = json!({ "toolCallId": "call_1" });
        if let Some(title) = title {
            tool_call["title"] = json!(title);
        }
        json!({
            "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": { "sessionId": "sess_fake", "toolCall": tool_call, "options": options }
        })
    }

    fn chunk(text: &str) -> Value {
        json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "sess_fake", "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            } }
        })
    }

    fn selected(id: Value, option_id: &str) -> Value {
        let outcome = json!({ "outcome": "selected", "optionId": option_id });
        json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })
    }

    fn cancelled(id: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } } })
    }

    /// One turn in which the agent sends `messages`, then says "ok". Returns the
    /// replies it got and the conversation's text.
    async fn turn_with(conversation_id: &str, messages: &[Value]) -> (Vec<Value>, String) {
        let agent = FakeAgent::new(json!([]));
        agent.sends(messages);
        let turns = Turns::new(conversation_id);
        let events = turns
            .run(&provider(&agent, AcpEffort::ClaudeCodeOptions, None))
            .await;
        let text = events
            .into_iter()
            .filter_map(|event| {
                if let ProviderEvent::TextDelta(text) = event {
                    Some(text)
                } else {
                    None
                }
            })
            .collect();
        (agent.replies(), text)
    }

    const ALL_KINDS: &[&str] = &["allow_always", "allow_once", "reject_once", "reject_always"];

    #[tokio::test]
    async fn a_permission_request_is_declined_with_reject_once() {
        let (replies, text) = turn_with(
            "acp-tests-reject-once",
            &[permission_request(json!(0), WRITE, ALL_KINDS)],
        )
        .await;
        assert_eq!(replies, [selected(json!(0), "reject_once")]);
        assert_eq!(text, format!("{DECLINED}\n\nok"));
    }

    #[tokio::test]
    async fn without_reject_once_a_permission_request_is_cancelled() {
        let (replies, text) = turn_with(
            "acp-tests-cancelled",
            &[
                permission_request(
                    json!(0),
                    WRITE,
                    &["allow_always", "allow_once", "reject_always"],
                ),
                permission_request(json!(1), None, &[]),
            ],
        )
        .await;
        assert_eq!(replies, [cancelled(json!(0)), cancelled(json!(1))]);
        // Each request gets its own paragraph.
        assert_eq!(text, format!("{DECLINED}\n\n{DECLINED_UNTITLED}\n\nok"));
    }

    #[tokio::test]
    async fn the_declined_message_is_a_paragraph_between_the_agents_text() {
        let (_, text) = turn_with(
            "acp-tests-paragraph",
            &[
                chunk("I'll write it."),
                permission_request(json!(0), WRITE, ALL_KINDS),
                chunk("It was"),
                chunk(" refused."),
            ],
        )
        .await;
        assert_eq!(
            text,
            format!("I'll write it.\n\n{DECLINED}\n\nIt was refused.ok")
        );
    }

    #[tokio::test]
    async fn uncageds_own_code_search_is_still_allowed() {
        let (replies, text) = turn_with(
            "acp-tests-own-search",
            &[permission_request(json!(0), SEARCH, ALL_KINDS)],
        )
        .await;
        assert_eq!(replies, [selected(json!(0), "allow_once")]);
        assert_eq!(text, "ok");
    }

    #[tokio::test]
    async fn code_search_with_no_allow_option_is_declined() {
        let (replies, text) = turn_with(
            "acp-tests-own-search-no-allow",
            &[permission_request(json!(0), SEARCH, &["reject_once"])],
        )
        .await;
        assert_eq!(replies, [selected(json!(0), "reject_once")]);
        assert!(text.starts_with("Declined the agent's request"), "{text}");
    }

    #[tokio::test]
    async fn a_request_with_the_awaited_id_is_not_taken_for_the_response() {
        // A fresh Claude Code session with no model sends `session/prompt` as id 3.
        let (replies, text) = turn_with(
            "acp-tests-same-id",
            &[permission_request(json!(3), WRITE, ALL_KINDS)],
        )
        .await;
        assert_eq!(replies, [selected(json!(3), "reject_once")]);
        assert_eq!(text, format!("{DECLINED}\n\nok"));
    }

    #[tokio::test]
    async fn a_string_request_id_is_echoed() {
        let (replies, _) = turn_with(
            "acp-tests-string-id",
            &[permission_request(json!("req-1"), WRITE, ALL_KINDS)],
        )
        .await;
        assert_eq!(replies, [selected(json!("req-1"), "reject_once")]);
    }

    #[tokio::test]
    async fn an_unsupported_request_gets_method_not_found() {
        let (replies, text) = turn_with(
            "acp-tests-unsupported",
            &[json!({
                "jsonrpc": "2.0", "id": "fs-1", "method": "fs/read_text_file",
                "params": { "path": "/tmp/hello.txt" }
            })],
        )
        .await;
        assert_eq!(
            replies,
            [json!({
                "jsonrpc": "2.0", "id": "fs-1",
                "error": { "code": -32601, "message": "Method not found" }
            })]
        );
        assert_eq!(text, "ok");
    }

    #[tokio::test]
    async fn a_notification_gets_no_reply() {
        let agent = FakeAgent::new(json!([]));
        agent.sends(&[json!({ "jsonrpc": "2.0", "method": "agent/progress", "params": {} })]);
        let turns = Turns::new("acp-tests-notification");
        let provider = provider(&agent, AcpEffort::ClaudeCodeOptions, None);
        turns.run(&provider).await;
        // By the time the second prompt is answered, the agent has read anything sent
        // during the first.
        turns.run(&provider).await;
        // A reply would be a line without a method, which `methods` can't read.
        assert_eq!(
            agent.methods(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "session/prompt"
            ]
        );
    }
}
