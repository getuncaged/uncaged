//! Behavioral tests for the Uncaged engine. These run against the real
//! generated `uncaged_agent_api` types, so they validate both the protocol
//! mapping and the conversation logic.

use std::collections::HashMap;

use serde_json::json;

use crate::config::{ProviderConfig, UncagedConfig};
use crate::model::NeutralMsg;
use crate::proto::api;
use crate::tools::{McpToolNames, ToolRegistry, decode_history_result, decode_tool_call_named};
use crate::{request_parse, wire};

// ---- config round-trips (must match what script/uncaged-setup writes) ----

#[test]
fn config_openai_compatible_round_trips() {
    let raw = r#"{
        "enabled": true,
        "provider": {
            "kind": "openai_compatible",
            "base_url": "http://localhost:11434/v1",
            "model": "llama3.1:8b",
            "max_tokens": 8192,
            "label": "ollama"
        }
    }"#;
    let cfg: UncagedConfig = serde_json::from_str(raw).unwrap();
    assert!(cfg.enabled);
    match cfg.provider {
        ProviderConfig::OpenAiCompatible {
            model, base_url, ..
        } => {
            assert_eq!(model, "llama3.1:8b");
            assert_eq!(base_url, "http://localhost:11434/v1");
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn config_anthropic_round_trips() {
    let raw = r#"{"enabled":true,"provider":{"kind":"anthropic","api_key":"sk-ant-x","model":"claude-sonnet-4-5"}}"#;
    let cfg: UncagedConfig = serde_json::from_str(raw).unwrap();
    match cfg.provider {
        ProviderConfig::Anthropic {
            model,
            base_url,
            max_tokens,
            ..
        } => {
            assert_eq!(model, "claude-sonnet-4-5");
            // base_url + max_tokens come from serde defaults.
            assert_eq!(base_url, crate::config::ANTHROPIC_DEFAULT_BASE_URL);
            assert_eq!(max_tokens, 8192);
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn config_acp_round_trips() {
    let raw = r#"{"enabled":true,"provider":{"kind":"acp","command":["claude-code-acp"]}}"#;
    let cfg: UncagedConfig = serde_json::from_str(raw).unwrap();
    match cfg.provider {
        ProviderConfig::Acp { command, .. } => assert_eq!(command, vec!["claude-code-acp"]),
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn config_serializes_with_expected_tag() {
    let cfg = UncagedConfig {
        enabled: true,
        provider: ProviderConfig::OpenAiCompatible {
            base_url: "http://localhost:1234/v1".into(),
            api_key: None,
            model: "x".into(),
            max_tokens: 8192,
            effort_choice: None,
            effort_levels: None,
            effort: None,
            effort_style: None,
            model_controls: Default::default(),
            label: Some("lmstudio".into()),
            headers: Default::default(),
            router: false,
        },
    };
    let json = serde_json::to_string(&cfg).unwrap();
    assert!(
        json.contains("\"kind\":\"openai_compatible\""),
        "tag mismatch: {json}"
    );
}

// ---- tool registry: schema, encode, decode ----

#[test]
fn registry_exposes_supported_builtins_only() {
    let request = api::Request {
        settings: Some(api::request::Settings {
            supported_tools: vec![api::ToolType::RunShellCommand as i32],
            ..Default::default()
        }),
        ..Default::default()
    };
    let registry = ToolRegistry::build(&request, false);
    let names: Vec<&str> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"run_shell_command"));
    assert!(
        !names.contains(&"grep"),
        "grep should not be offered when unsupported"
    );
}

#[test]
fn encode_run_shell_command() {
    let request = api::Request::default();
    let registry = ToolRegistry::build(&request, false);
    let tool = registry
        .encode("run_shell_command", &json!({ "command": "ls -la" }))
        .expect("should encode");
    match tool {
        api::message::tool_call::Tool::RunShellCommand(c) => assert_eq!(c.command, "ls -la"),
        other => panic!("wrong tool: {other:?}"),
    }
}

/// The client asks before running anything not labelled read-only, so the label
/// has to reach it, and one that's missing or made up must not look safe.
#[test]
fn shell_command_risk_reaches_the_client_and_replays() {
    use api::RiskCategory as Risk;

    let registry = ToolRegistry::build(&api::Request::default(), false);
    let spec = registry
        .specs
        .iter()
        .find(|spec| spec.name == "run_shell_command")
        .expect("offered");
    assert_eq!(spec.schema["required"], json!(["command", "risk"]));

    for (label, expected) in [
        (Some("read_only"), Risk::ReadOnly),
        (Some("local_change"), Risk::NontrivialLocalChange),
        (Some("external_change"), Risk::ExternalChange),
        (Some("destructive"), Risk::Risky),
        (Some("harmless"), Risk::Unspecified),
        (None, Risk::Unspecified),
    ] {
        let mut input = json!({ "command": "git push --force" });
        if let Some(label) = label {
            input["risk"] = json!(label);
        }
        let tool = registry.encode("run_shell_command", &input);
        let Some(api::message::tool_call::Tool::RunShellCommand(command)) = &tool else {
            panic!("wrong tool: {tool:?}");
        };
        assert_eq!(command.risk_category(), expected, "{label:?}");

        let replayed = crate::tools::decode_tool_call(&api::message::ToolCall {
            tool_call_id: "call".into(),
            tool,
        });
        let replayed_label = replayed.input.get("risk").and_then(|risk| risk.as_str());
        let expected_label = label.filter(|_| expected != Risk::Unspecified);
        assert_eq!(replayed_label, expected_label);
    }
}

// ---- attached context (regression: pinned blocks must reach the model) ----

#[test]
#[allow(deprecated)] // `executed_shell_commands` is deprecated upstream but still what clients send.
fn attached_block_context_is_surfaced_to_the_model() {
    // A user pins a terminal block ("Attach as agent context") and asks a question.
    // The block rides on `input.context.executed_shell_commands`; the engine must
    // fold it into the user turn (it used to be silently dropped).
    let request = api::Request {
        input: Some(api::request::Input {
            context: Some(api::InputContext {
                executed_shell_commands: vec![api::ExecutedShellCommand {
                    command: "git stus".to_string(),
                    output: "git: 'stus' is not a git command.".to_string(),
                    ..Default::default()
                }],
                selected_text: vec![api::input_context::SelectedText {
                    text: "let x = broken;".to_string(),
                }],
                ..Default::default()
            }),
            // The context path runs independently of the query type; leaving this
            // `None` isolates the regression (attached context being dropped).
            r#type: None,
        }),
        ..Default::default()
    };

    let parsed = request_parse::parse(&request);
    let user_text = parsed
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::User(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        user_text.contains("git stus"),
        "attached command missing:\n{user_text}"
    );
    assert!(
        user_text.contains("not a git command"),
        "attached output missing:\n{user_text}"
    );
    assert!(
        user_text.contains("let x = broken;"),
        "selected text missing:\n{user_text}"
    );
}

// ---- passive suggestions (chip after a shell command completes) ----

#[test]
fn passive_suggestion_request_prompts_for_a_tool_call() {
    // The client fires `GeneratePassiveSuggestions` after `git stat` fails. The
    // engine must (a) surface the command in a user turn that instructs the model
    // to call `suggest_prompt`, and (b) actually advertise that tool.
    use api::request::input::{GeneratePassiveSuggestions, generate_passive_suggestions as gps};

    let request = api::Request {
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::GeneratePassiveSuggestions(
                GeneratePassiveSuggestions {
                    trigger: Some(gps::Trigger::ShellCommandCompleted(
                        gps::ShellCommandCompleted {
                            executed_shell_command: Some(api::ExecutedShellCommand {
                                command: "git stat".into(),
                                output: "git: 'stat' is not a git command.".into(),
                                exit_code: 1,
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            )),
            ..Default::default()
        }),
        settings: Some(api::request::Settings {
            supported_tools: vec![api::ToolType::SuggestPrompt as i32],
            ..Default::default()
        }),
        ..Default::default()
    };

    let parsed = request_parse::parse(&request);
    let user_text = parsed
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::User(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        user_text.contains("git stat"),
        "command missing:\n{user_text}"
    );
    assert!(
        user_text.contains("suggest_prompt"),
        "directive to call the tool missing:\n{user_text}"
    );

    // The tool must be offered, or the model has nothing to call.
    let registry = ToolRegistry::build(&request, false);
    let names: Vec<&str> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"suggest_prompt"),
        "suggest_prompt not advertised: {names:?}"
    );
}

/// An ordinary turn doesn't offer `suggest_prompt`, even when the client
/// supports it: the client would hold the turn open until the user acted on
/// the chip (#89).
#[test]
fn an_ordinary_turn_does_not_offer_suggest_prompt() {
    use api::request::input::{UserInputs, user_inputs};

    let request = api::Request {
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(UserInputs {
                inputs: vec![user_inputs::UserInput {
                    input: Some(user_inputs::user_input::Input::UserQuery(
                        api::request::input::UserQuery {
                            query: "what's in this folder?".into(),
                            ..Default::default()
                        },
                    )),
                }],
            })),
            ..Default::default()
        }),
        settings: Some(api::request::Settings {
            supported_tools: vec![
                api::ToolType::RunShellCommand as i32,
                api::ToolType::SuggestPrompt as i32,
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let registry = ToolRegistry::build(&request, false);
    let names: Vec<&str> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"run_shell_command"),
        "the turn's other tools are missing: {names:?}"
    );
    assert!(
        !names.contains(&"suggest_prompt"),
        "suggest_prompt offered on an ordinary turn: {names:?}"
    );
}

/// A request whose MCP servers are given as (id, name, tool names).
fn request_with_mcp(servers: &[(&str, &str, &[&str])]) -> api::Request {
    use api::request::mcp_context::{McpServer, McpTool};
    api::Request {
        mcp_context: Some(api::request::McpContext {
            servers: servers
                .iter()
                .map(|(id, name, tools)| McpServer {
                    id: id.to_string(),
                    name: name.to_string(),
                    tools: tools
                        .iter()
                        .map(|tool| McpTool {
                            name: tool.to_string(),
                            description: format!("{name}'s {tool}"),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }),
        settings: Some(api::request::Settings {
            supported_tools: vec![api::ToolType::Grep as i32],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn mcp_call_of(tool: Option<api::message::tool_call::Tool>) -> (String, String) {
    match tool {
        Some(api::message::tool_call::Tool::CallMcpTool(call)) => (call.server_id, call.name),
        other => panic!("expected an MCP call, got {other:?}"),
    }
}

/// An MCP tool named like a built-in is offered under its server's name, and
/// its calls reach its server; the built-in keeps its name (#90).
#[test]
fn an_mcp_tool_named_like_a_built_in_reaches_its_server() {
    let request = request_with_mcp(&[("srv-1", "Code Search", &["grep", "lookup"])]);
    let registry = ToolRegistry::build(&request, false);
    let names: Vec<&str> = registry.specs.iter().map(|s| s.name.as_str()).collect();

    assert_eq!(names.iter().filter(|name| **name == "grep").count(), 1);
    assert!(names.contains(&"Code_Search__grep"), "{names:?}");
    assert!(
        names.contains(&"lookup"),
        "a unique name is kept: {names:?}"
    );

    let call = registry.encode("Code_Search__grep", &json!({ "pattern": "x" }));
    assert_eq!(mcp_call_of(call), ("srv-1".into(), "grep".into()));
    assert!(matches!(
        registry.encode("grep", &json!({ "queries": ["x"], "path": "." })),
        Some(api::message::tool_call::Tool::Grep(_))
    ));
}

/// Two servers with a tool of the same name: both are offered, under
/// different names, and each call reaches its own server (#90).
#[test]
fn mcp_tools_with_the_same_name_on_two_servers_stay_apart() {
    let request = request_with_mcp(&[("a", "Linear", &["search"]), ("b", "GitHub", &["search"])]);
    let registry = ToolRegistry::build(&request, false);
    let names: Vec<&str> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Linear__search"), "{names:?}");
    assert!(names.contains(&"GitHub__search"), "{names:?}");
    assert!(!names.contains(&"search"), "{names:?}");

    let linear = registry.encode("Linear__search", &json!({}));
    let github = registry.encode("GitHub__search", &json!({}));
    assert_eq!(mcp_call_of(linear), ("a".into(), "search".into()));
    assert_eq!(mcp_call_of(github), ("b".into(), "search".into()));
}

/// The MCP tool names a request offers, without the built-ins.
fn mcp_names_offered(request: &api::Request) -> Vec<String> {
    ToolRegistry::build(request, false)
        .specs
        .iter()
        .map(|s| s.name.clone())
        .filter(|name| name != "grep")
        .collect()
}

/// A tool name model APIs reject is cleaned up. Two installations that would
/// get the same alias each get one with a suffix from their server id, and
/// neither takes the bare alias (#93).
#[test]
fn invalid_and_clashing_mcp_tool_names_are_made_valid_and_unique() {
    let request = request_with_mcp(&[("a", "jira", &["get.issue"]), ("b", "jira", &["get.issue"])]);
    let names = mcp_names_offered(&request);
    assert_eq!(names.len(), 2, "{names:?}");
    assert_ne!(names[0], names[1]);
    for name in &names {
        assert!(name.starts_with("jira__get_issue_"), "{names:?}");
        assert_eq!(name.len(), "jira__get_issue_".len() + 6, "{names:?}");
    }
    let registry = ToolRegistry::build(&request, false);
    let routed: Vec<(String, String)> = names
        .iter()
        .map(|name| mcp_call_of(registry.encode(name, &json!({}))))
        .collect();
    assert!(routed.contains(&("a".into(), "get.issue".into())));
    assert!(routed.contains(&("b".into(), "get.issue".into())));

    let long = "x".repeat(80);
    let request = request_with_mcp(&[("c", "server", &[long.as_str()])]);
    let registry = ToolRegistry::build(&request, false);
    assert!(registry.specs.iter().all(|s| s.name.len() <= 64));
}

/// An alias never takes a name another server's tool already has: that tool
/// keeps its name, and the alias gets a suffix (#93).
#[test]
fn an_mcp_alias_never_takes_an_existing_tools_name() {
    let request = request_with_mcp(&[
        ("a", "jira", &["get.issue"]),
        ("b", "tracker", &["jira__get_issue"]),
    ]);
    let registry = ToolRegistry::build(&request, false);
    let call = registry.encode("jira__get_issue", &json!({}));
    assert_eq!(mcp_call_of(call), ("b".into(), "jira__get_issue".into()));

    let names = mcp_names_offered(&request);
    let alias = names
        .iter()
        .find(|name| name.starts_with("jira__get_issue_"))
        .unwrap_or_else(|| panic!("no alias for jira's get.issue: {names:?}"));
    let call = registry.encode(alias, &json!({}));
    assert_eq!(mcp_call_of(call), ("a".into(), "get.issue".into()));
}

/// The names don't depend on the order the client lists servers in, which
/// can change between turns (#93).
#[test]
fn mcp_aliases_dont_depend_on_server_order() {
    let forward = request_with_mcp(&[("a", "jira", &["get.issue"]), ("b", "jira", &["get.issue"])]);
    let reversed =
        request_with_mcp(&[("b", "jira", &["get.issue"]), ("a", "jira", &["get.issue"])]);
    let route = |request: &api::Request| -> Vec<(String, (String, String))> {
        let registry = ToolRegistry::build(request, false);
        let mut routes: Vec<_> = mcp_names_offered(request)
            .into_iter()
            .map(|name| {
                let target = mcp_call_of(registry.encode(&name, &json!({})));
                (name, target)
            })
            .collect();
        routes.sort();
        routes
    };
    assert_eq!(route(&forward), route(&reversed));
}

/// A past call to a renamed MCP tool is replayed under the name the tool is
/// offered under, so the history matches the tools the model sees.
#[test]
fn a_past_mcp_call_is_replayed_under_its_offered_name() {
    let request = request_with_mcp(&[("srv-1", "Code Search", &["grep"])]);
    let names = McpToolNames::from_request(&request);
    let call = api::message::ToolCall {
        tool_call_id: "call-1".into(),
        tool: Some(api::message::tool_call::Tool::CallMcpTool(
            api::message::tool_call::CallMcpTool {
                name: "grep".into(),
                server_id: "srv-1".into(),
                args: None,
            },
        )),
    };
    assert_eq!(
        decode_tool_call_named(&call, &names).name,
        "Code_Search__grep"
    );
    // A server that's no longer connected: a valid name no offered tool
    // has, never the built-in's (#94).
    let gone = McpToolNames::from_request(&api::Request::default());
    let replayed = decode_tool_call_named(&call, &gone).name;
    assert_ne!(replayed, "grep");
    assert!(replayed.starts_with("unavailable_"), "{replayed}");
}

/// A past call to a disconnected server's tool is replayed under a valid
/// name, even when the tool's own name isn't one, and never under the name
/// of a tool on offer (#94).
#[test]
fn a_disconnected_mcp_tool_is_replayed_under_a_valid_unused_name() {
    let call = |server_id: &str, name: &str| api::message::ToolCall {
        tool_call_id: "call-1".into(),
        tool: Some(api::message::tool_call::Tool::CallMcpTool(
            api::message::tool_call::CallMcpTool {
                name: name.into(),
                server_id: server_id.into(),
                args: None,
            },
        )),
    };
    // The server "gone" was removed; "here" still offers a tool `get_issue`.
    let request = request_with_mcp(&[("here", "tracker", &["get_issue"])]);
    let names = McpToolNames::from_request(&request);
    let is_valid = |name: &str| {
        !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };

    let invalid = decode_tool_call_named(&call("gone", "get.issue"), &names).name;
    assert!(is_valid(&invalid), "{invalid}");

    let clashing = decode_tool_call_named(&call("gone", "get_issue"), &names).name;
    assert!(is_valid(&clashing), "{clashing}");
    assert_ne!(
        clashing, "get_issue",
        "replayed under an offered tool's name"
    );

    let free = decode_tool_call_named(&call("gone", "list_projects"), &names).name;
    assert_eq!(free, "list_projects", "a valid, unused name is kept");
}

#[test]
fn encode_apply_file_diffs() {
    let registry = ToolRegistry::build(&api::Request::default(), false);
    let tool = registry
        .encode(
            "apply_file_diffs",
            &json!({
                "summary": "tweak",
                "diffs": [{ "file_path": "a.rs", "search": "foo", "replace": "bar" }]
            }),
        )
        .expect("should encode");
    match tool {
        api::message::tool_call::Tool::ApplyFileDiffs(a) => {
            assert_eq!(a.summary, "tweak");
            assert_eq!(a.diffs.len(), 1);
            assert_eq!(a.diffs[0].file_path, "a.rs");
            assert_eq!(a.diffs[0].replace, "bar");
        }
        other => panic!("wrong tool: {other:?}"),
    }
}

#[test]
fn apply_file_diffs_replays_the_edits_from_history() {
    let registry = ToolRegistry::build(&api::Request::default(), false);
    let new_files = json!([{ "file_path": "hello.sh", "content": "#!/bin/sh\necho \"hello\"\n" }]);
    for input in [
        json!({ "summary": "Create hello.sh", "new_files": new_files }),
        json!({
            "summary": "Replace the old greeting",
            "diffs": [
                { "file_path": "README.md", "search": "Usage:\n  old.sh", "replace": "Exécution :\n  hello.sh" },
                { "file_path": "README.md", "search": " (obsolete)", "replace": "" }
            ],
            "new_files": new_files,
            "deleted_files": ["old.sh", "old.txt"]
        }),
    ] {
        let call = api::message::ToolCall {
            tool_call_id: "tc-1".into(),
            tool: registry.encode("apply_file_diffs", &input),
        };
        let replayed = crate::tools::decode_tool_call(&call);
        assert_eq!(replayed.name, "apply_file_diffs");
        assert_eq!(replayed.input, input);
    }
}

#[tokio::test]
async fn created_file_contents_reach_the_provider_on_success_and_follow_up() {
    let mut client = FakeClient::new(vec![]);
    let expected = json!({
        "summary": "Create hello.sh",
        "new_files": [{ "file_path": "hello.sh", "content": "echo hello\n" }]
    });
    let mut input = expected.clone();
    input["diffs"] = json!([]);
    client
        .turn(
            follow_up_request(vec![], "Create hello.sh"),
            then_done(tool_call("tc-1", "apply_file_diffs", input)),
        )
        .await;

    let result = api::request::input::ToolCallResult {
        tool_call_id: "tc-1".into(),
        result: Some(
            api::request::input::tool_call_result::Result::ApplyFileDiffs(
                api::ApplyFileDiffsResult {
                    result: Some(api::apply_file_diffs_result::Result::Success(
                        Default::default(),
                    )),
                },
            ),
        ),
    };
    for request in [
        tool_results_request(vec![], vec![result]),
        follow_up_request(vec![], "What did you create?"),
    ] {
        let conversation = client.turn(request, says_done()).await;
        let call = conversation
            .messages
            .iter()
            .find_map(|message| match message {
                NeutralMsg::Assistant(turn) => turn.tool_uses().next(),
                _ => None,
            })
            .expect("the provider should see the saved edit");
        assert_eq!(call.name, "apply_file_diffs");
        assert_eq!(call.input, expected);
    }
}

#[test]
fn encode_unknown_tool_returns_none() {
    let registry = ToolRegistry::build(&api::Request::default(), false);
    assert!(
        registry
            .encode("definitely_not_a_tool", &json!({}))
            .is_none()
    );
}

#[test]
fn decode_shell_result_includes_output_and_exit() {
    let result = api::message::ToolCallResult {
        tool_call_id: "t1".into(),
        result: Some(api::message::tool_call_result::Result::RunShellCommand(
            api::RunShellCommandResult {
                command: "echo hi".into(),
                result: Some(api::run_shell_command_result::Result::CommandFinished(
                    api::ShellCommandFinished {
                        output: "hi".into(),
                        exit_code: 0,
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )),
        ..Default::default()
    };
    let decoded = decode_history_result(&result);
    assert_eq!(decoded.id, "t1");
    assert!(decoded.content.contains("hi"));
    assert!(decoded.content.contains("exit code 0"));
    assert!(!decoded.is_error);
}

#[test]
fn decode_shell_result_nonzero_exit_is_error() {
    let result = api::message::ToolCallResult {
        tool_call_id: "t2".into(),
        result: Some(api::message::tool_call_result::Result::RunShellCommand(
            api::RunShellCommandResult {
                command: "false".into(),
                result: Some(api::run_shell_command_result::Result::CommandFinished(
                    api::ShellCommandFinished {
                        output: String::new(),
                        exit_code: 1,
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )),
        ..Default::default()
    };
    assert!(decode_history_result(&result).is_error);
}

// ---- request parsing: coalescing + dedup ----

#[test]
fn parse_builds_coalesced_deduped_conversation() {
    // History: a user query, an agent reply, a tool call.
    let history_task = api::Task {
        id: "task-1".into(),
        messages: vec![
            message_with(api::message::Message::UserQuery(api::message::UserQuery {
                query: "list files".into(),
                ..Default::default()
            })),
            message_with(api::message::Message::AgentOutput(
                api::message::AgentOutput {
                    text: "Sure.".into(),
                },
            )),
            message_with(api::message::Message::ToolCall(api::message::ToolCall {
                tool_call_id: "tc-1".into(),
                tool: Some(api::message::tool_call::Tool::RunShellCommand(
                    api::message::tool_call::RunShellCommand {
                        command: "ls".into(),
                        ..Default::default()
                    },
                )),
            })),
        ],
        ..Default::default()
    };

    // New input: the tool result the client just produced.
    let tool_result_input = api::request::input::user_inputs::UserInput {
        input: Some(
            api::request::input::user_inputs::user_input::Input::ToolCallResult(
                api::request::input::ToolCallResult {
                    tool_call_id: "tc-1".into(),
                    result: Some(
                        api::request::input::tool_call_result::Result::RunShellCommand(
                            api::RunShellCommandResult {
                                command: "ls".into(),
                                result: Some(
                                    api::run_shell_command_result::Result::CommandFinished(
                                        api::ShellCommandFinished {
                                            output: "a.txt".into(),
                                            exit_code: 0,
                                            ..Default::default()
                                        },
                                    ),
                                ),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    };

    let request = api::Request {
        task_context: Some(api::request::TaskContext {
            tasks: vec![history_task],
        }),
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: vec![tool_result_input],
                },
            )),
            ..Default::default()
        }),
        metadata: Some(api::request::Metadata {
            conversation_id: "conv-1".into(),
            ..Default::default()
        }),
        ..Default::default()
    };

    let parsed = request_parse::parse(&request);
    assert_eq!(parsed.conversation_id, "conv-1");
    assert_eq!(parsed.target_task_id.as_deref(), Some("task-1"));

    // Expect: User("list files"), Assistant{text+tool_use}, ToolResults[1].
    assert_eq!(parsed.messages.len(), 3);
    assert!(matches!(parsed.messages[0], NeutralMsg::User(ref t) if t == "list files"));
    match &parsed.messages[1] {
        NeutralMsg::Assistant(turn) => {
            assert_eq!(turn.text(), "Sure.");
            let tool_uses: Vec<_> = turn.tool_uses().collect();
            assert_eq!(tool_uses.len(), 1);
            assert_eq!(tool_uses[0].id, "tc-1");
            assert_eq!(tool_uses[0].name, "run_shell_command");
        }
        other => panic!("expected assistant turn, got {other:?}"),
    }
    match &parsed.messages[2] {
        NeutralMsg::ToolResults(results) => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].id, "tc-1");
            assert!(results[0].content.contains("a.txt"));
        }
        other => panic!("expected tool results, got {other:?}"),
    }
}

// ---- Luke's reproductions from the review of #92 (#93, #94) ----

/// Whether `name` is a tool name every provider accepts.
fn is_provider_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// #93, case 1, as reported: server A (`jira`) lists `get.issue` first, then
/// server B has a tool literally named `jira__get_issue`. A call to
/// `jira__get_issue` must reach B, as it did before #92.
#[test]
fn review_92_alias_does_not_claim_another_tools_unique_name() {
    let request = request_with_mcp(&[
        ("A", "jira", &["get.issue"]),
        ("B", "tracker", &["jira__get_issue"]),
    ]);
    let registry = ToolRegistry::build(&request, false);
    let call = registry.encode("jira__get_issue", &json!({}));
    assert_eq!(mcp_call_of(call), ("B".into(), "jira__get_issue".into()));
}

/// #93, case 2, as reported: installations A and B, both named `jira`, each
/// with `get.issue`. Reversing only the server order must leave every
/// offered name mapped to the same installation and tool, including
/// `jira__get_issue` itself.
#[test]
fn review_92_reversing_server_order_keeps_every_name_on_its_installation() {
    let a_first = request_with_mcp(&[("A", "jira", &["get.issue"]), ("B", "jira", &["get.issue"])]);
    let b_first = request_with_mcp(&[("B", "jira", &["get.issue"]), ("A", "jira", &["get.issue"])]);
    let mapping = |request: &api::Request| -> Vec<(String, (String, String))> {
        let registry = ToolRegistry::build(request, false);
        let mut pairs: Vec<_> = registry
            .specs
            .iter()
            .filter(|spec| spec.name != "grep")
            .map(|spec| {
                let target = mcp_call_of(registry.encode(&spec.name, &json!({})));
                (spec.name.clone(), target)
            })
            .collect();
        pairs.sort();
        pairs
    };
    let forward = mapping(&a_first);
    assert_eq!(forward, mapping(&b_first));
    assert_eq!(forward.len(), 2);

    // The bare alias from the report goes to the same place (nowhere) in
    // both orders, rather than to A in one and B in the other.
    let bare = |request: &api::Request| {
        ToolRegistry::build(request, false)
            .encode("jira__get_issue", &json!({}))
            .map(|tool| mcp_call_of(Some(tool)))
    };
    assert_eq!(bare(&a_first), bare(&b_first));
}

/// #94, as reported: `jira`'s `get.issue` is called through its alias, the
/// server disconnects, and the next request replays the stored call. The
/// provider-facing history (what both adapters send) must carry a valid
/// name, distinct from every tool on offer, here including another server's
/// `get_issue`.
#[test]
fn review_92_disconnected_tool_replays_under_a_valid_distinct_name() {
    // Turn 1: the model calls the alias; keep the encoded call.
    let turn_1 = request_with_mcp(&[("jira-id", "jira", &["get.issue"])]);
    let registry = ToolRegistry::build(&turn_1, false);
    let alias = registry
        .specs
        .iter()
        .map(|spec| spec.name.clone())
        .find(|name| name.starts_with("jira__get_issue"))
        .expect("get.issue is offered under an alias");
    let stored = registry
        .encode(&alias, &json!({ "key": "UNC-1" }))
        .expect("the alias encodes to an MCP call");
    assert_eq!(
        mcp_call_of(Some(stored.clone())),
        ("jira-id".into(), "get.issue".into())
    );

    // Turn 2: the server is gone; another server offers `get_issue`.
    let mut turn_2 = request_with_mcp(&[("other-id", "tracker", &["get_issue"])]);
    turn_2.task_context = Some(api::request::TaskContext {
        tasks: vec![api::Task {
            id: "task-1".into(),
            messages: vec![
                message_with(api::message::Message::UserQuery(api::message::UserQuery {
                    query: "look up UNC-1".into(),
                    ..Default::default()
                })),
                message_with(api::message::Message::ToolCall(api::message::ToolCall {
                    tool_call_id: "tc-1".into(),
                    tool: Some(stored),
                })),
            ],
            ..Default::default()
        }],
    });

    let parsed = request_parse::parse(&turn_2);
    let replayed: Vec<String> = parsed
        .messages
        .iter()
        .filter_map(|message| match message {
            NeutralMsg::Assistant(turn) => Some(turn.tool_uses()),
            _ => None,
        })
        .flatten()
        .filter(|tool_use| tool_use.id == "tc-1")
        .map(|tool_use| tool_use.name.clone())
        .collect();
    assert_eq!(replayed.len(), 1, "the stored call is replayed once");
    let name = &replayed[0];
    assert!(
        is_provider_valid_tool_name(name),
        "invalid replay name {name:?}"
    );
    assert_ne!(name, "get.issue");
    let offered: Vec<String> = ToolRegistry::build(&turn_2, false)
        .specs
        .iter()
        .map(|spec| spec.name.clone())
        .collect();
    assert!(
        !offered.contains(name),
        "{name:?} collides with an offered tool: {offered:?}"
    );
}

// ---- wire builders ----

#[test]
fn wire_init_and_finished_have_expected_variants() {
    let init = wire::init_event("c", "r", "run");
    assert!(matches!(
        init.r#type,
        Some(api::response_event::Type::Init(_))
    ));
    let finished = wire::finished_done(None);
    match finished.r#type {
        Some(api::response_event::Type::Finished(f)) => assert!(matches!(
            f.reason,
            Some(api::response_event::stream_finished::Reason::Done(_))
        )),
        _ => panic!("expected finished event"),
    }
}

#[test]
fn wire_append_text_targets_agent_output() {
    let action = wire::append_text("task-1", "msg-1", "hello");
    match action.action {
        Some(api::client_action::Action::AppendToMessageContent(append)) => {
            assert_eq!(append.task_id, "task-1");
            let mask = append.mask.expect("mask present");
            assert_eq!(mask.paths, vec!["agent_output.text".to_string()]);
        }
        other => panic!("wrong action: {other:?}"),
    }
}

fn message_with(message: api::message::Message) -> api::Message {
    api::Message {
        message: Some(message),
        ..Default::default()
    }
}

#[test]
fn effort_serializes_as_lowercase_and_is_omitted_when_unset() {
    let with_effort = ProviderConfig::Anthropic {
        api_key: String::new(),
        model: "claude-opus-5-5".into(),
        base_url: "https://api.anthropic.com".into(),
        max_tokens: 8192,
        effort_choice: None,
        effort_levels: None,
        effort: Some("xhigh".into()),
        effort_style: None,
        model_controls: Default::default(),
    };
    let json = serde_json::to_value(&with_effort).unwrap();
    assert_eq!(json["effort"], "xhigh");

    let without = ProviderConfig::OpenAiCompatible {
        base_url: "http://localhost:1234/v1".into(),
        api_key: None,
        model: "qwen".into(),
        max_tokens: 8192,
        label: None,
        headers: Default::default(),
        router: false,
        effort_choice: None,
        effort_levels: None,
        effort: None,
        effort_style: None,
        model_controls: Default::default(),
    };
    let json = serde_json::to_value(&without).unwrap();
    assert!(json.get("effort").is_none());

    // Old configs without the field still load.
    let parsed: ProviderConfig = serde_json::from_value(json!({
        "kind": "openai_compatible", "base_url": "http://x/v1", "model": "m"
    }))
    .unwrap();
    assert!(matches!(
        parsed,
        ProviderConfig::OpenAiCompatible { effort: None, .. }
    ));

    // A malformed effort in a hand-edited `engine.json` loads as Default, and the rest
    // of the config still loads.
    let parsed: ProviderConfig = serde_json::from_value(json!({
        "kind": "anthropic", "api_key": "", "model": "m", "effort": 3
    }))
    .unwrap();
    assert!(matches!(
        parsed,
        ProviderConfig::Anthropic { effort: None, .. }
    ));
}

#[test]
fn model_ids_parse_from_a_models_list() {
    let body = json!({ "data": [{ "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5" }, { "id": "qwen" }, { "name": "no id" }] });
    assert_eq!(
        crate::models::parse_model_ids(&body)
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>(),
        ["claude-opus-5-5", "qwen"]
    );
    assert!(crate::models::parse_model_ids(&json!({})).is_empty());
}

// ---- system prompt ----

#[test]
fn system_prompt_points_at_uncaged_docs_not_warp_cloud() {
    let prompt = crate::system_prompt::build(
        &api::Request::default(),
        &ToolRegistry::build(&api::Request::default(), false),
    );
    assert!(prompt.starts_with("You are the agent inside Uncaged"));
    assert!(prompt.contains("https://github.com/getuncaged/uncaged#readme"));
    assert!(prompt.contains("don't point the user at docs.warp.dev"));
}

/// A context in `pwd` on `branch`, with `rules` and an attached selection.
fn context_in(pwd: &str, branch: &str, rules: &str, selection: &str) -> api::InputContext {
    api::InputContext {
        directory: Some(api::input_context::Directory {
            pwd: pwd.into(),
            ..Default::default()
        }),
        git: Some(api::input_context::Git {
            branch: branch.into(),
            ..Default::default()
        }),
        project_rules: vec![api::input_context::ProjectRules {
            active_rule_files: vec![api::FileContent {
                content: rules.into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        selected_text: (!selection.is_empty())
            .then(|| api::input_context::SelectedText {
                text: selection.into(),
            })
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn the_prompt_sent_before_stays_the_same_when_the_environment_changes() {
    // #121: Anthropic binds thinking blocks to the system prompt and every
    // message before them, and prompt caches need the same prefix. Each
    // request must repeat the last one's system prompt and turns unchanged,
    // through a `cd`, a branch switch and another repository's rules.
    let mut history = Vec::new();

    // 1. The first message, with a selection attached.
    let mut first = follow_up_request(history.clone(), "list files");
    first.input.as_mut().unwrap().context =
        Some(context_in("/work/a", "main", "Rule A.", "fn main() {}"));
    let (actions, one) = run_fake_turn(&first, says_done()).await;
    assert!(one.system_prompt.contains("- Working directory: /work/a"));
    assert!(one.system_prompt.contains("Rule A."));
    assert!(
        one.system_prompt
            .contains("If a later message gives the project rules now"),
        "the model knows a note can replace the rules: {}",
        one.system_prompt
    );
    apply_actions(&actions, &mut history);

    // 2. Another message after a `cd` into another repository: the earlier
    //    turn keeps its attachment, and this one says what changed.
    let mut second = follow_up_request(history.clone(), "and here?");
    second.input.as_mut().unwrap().context = Some(context_in("/work/b", "feature", "Rule B.", ""));
    let call = vec![
        crate::providers::ProviderEvent::ToolCall {
            id: "call-1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "ls" }),
        },
        crate::providers::ProviderEvent::Done,
    ];
    let (actions, two) = run_fake_turn(&second, call).await;
    assert_eq!(two.system_prompt, one.system_prompt);
    assert_eq!(
        format!("{:?}", two.messages[0]),
        format!("{:?}", one.messages[0]),
        "the first turn as sent"
    );
    assert!(
        matches!(&two.messages[0], NeutralMsg::User(text) if text.contains("fn main() {}")),
        "{:#?}",
        two.messages
    );
    let NeutralMsg::User(note) = &two.messages[2] else {
        panic!("{:#?}", two.messages);
    };
    assert_eq!(
        note,
        "[Environment now]\n- Working directory: /work/b\n- Git: branch feature\n\
         [Project rules now (follow these instead of any earlier project rules)]\nRule B.\n\
         and here?"
    );
    apply_actions(&actions, &mut history);

    // 3. The tool result, from a terminal now somewhere else again: the
    //    prompt and every earlier turn are as request 2 sent them.
    let call_id = history
        .iter()
        .find_map(|message| match &message.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .expect("the call was recorded");
    let mut third = tool_results_request(history.clone(), vec![shell_result(&call_id, "x.rs")]);
    third.input.as_mut().unwrap().context = Some(context_in("/work/c", "other", "Rule C.", ""));
    let (_, three) = run_fake_turn(&third, says_done()).await;
    assert_eq!(three.system_prompt, one.system_prompt);
    assert_eq!(
        format!("{:?}", &three.messages[..two.messages.len()]),
        format!("{:?}", two.messages)
    );
    assert!(
        !format!("{:?}", three.messages).contains("/work/c"),
        "only a message from the user carries a change"
    );
}

#[test]
fn a_note_names_only_what_changed_and_none_when_nothing_did() {
    let a = context_in("/work/a", "main", "Rule A.", "");
    assert_eq!(crate::system_prompt::environment_note(&a, &a), None);
    // An attachment isn't part of the environment.
    let attached = context_in("/work/a", "main", "Rule A.", "picked");
    assert_eq!(crate::system_prompt::environment_note(&a, &attached), None);
    let moved = context_in("/work/b", "main", "Rule A.", "");
    assert_eq!(
        crate::system_prompt::environment_note(&a, &moved).as_deref(),
        Some("[Environment now]\n- Working directory: /work/b\n- Git: branch main")
    );
    let no_rules = api::InputContext {
        project_rules: Vec::new(),
        ..a.clone()
    };
    assert_eq!(
        crate::system_prompt::environment_note(&a, &no_rules).as_deref(),
        Some("[No project rules apply now; earlier ones no longer apply]")
    );
}

/// [`context_in`], in a shell that is or isn't on a remote host.
fn context_in_shell(pwd: &str, is_remote: bool) -> api::InputContext {
    api::InputContext {
        shell: Some(api::input_context::Shell {
            name: "bash".into(),
            is_remote,
            ..Default::default()
        }),
        ..context_in(pwd, "main", "", "")
    }
}

const REMOTE_SESSION: &str = "- Remote session: the terminal's shell is already on another host";
const LEFT_REMOTE: &str = "- The terminal's shell is on the user's own machine";
const UNKNOWN_HOST: &str = "- It isn't known which host the terminal's shell is on now";

#[tokio::test]
async fn a_conversation_started_over_ssh_says_so_from_the_first_request() {
    // #147: the model has to know its commands already run on the host.
    let mut request = follow_up_request(Vec::new(), "list the tracked files");
    request.input.as_mut().unwrap().context = Some(context_in_shell("/srv/app", true));
    let (_, remote) = run_fake_turn(&request, says_done()).await;
    assert!(
        remote.system_prompt.contains(REMOTE_SESSION),
        "{}",
        remote.system_prompt
    );

    // Neither a local shell nor an unknown one is described as remote.
    for context in [
        context_in_shell("/work/a", false),
        context_in("/work/a", "main", "", ""),
    ] {
        request.input.as_mut().unwrap().context = Some(context);
        let (_, local) = run_fake_turn(&request, says_done()).await;
        assert!(
            !local.system_prompt.contains("- Remote session"),
            "{}",
            local.system_prompt
        );
    }
}

#[tokio::test]
async fn entering_and_leaving_ssh_is_said_in_the_turn_where_it_happens() {
    let mut history = Vec::new();
    let mut prompts = Vec::new();
    let mut turns = Vec::new();
    // Local, into a host, on to a second one from there, then back.
    for (pwd, is_remote) in [
        ("/work/a", false),
        ("/srv/one", true),
        ("/srv/two", true),
        ("/work/a", false),
    ] {
        let mut request = follow_up_request(history.clone(), pwd);
        request.input.as_mut().unwrap().context = Some(context_in_shell(pwd, is_remote));
        let (actions, sent) = run_fake_turn(&request, says_done()).await;
        apply_actions(&actions, &mut history);
        let Some(NeutralMsg::User(turn)) = sent.messages.last() else {
            panic!("{:#?}", sent.messages);
        };
        turns.push(turn.clone());
        prompts.push(sent.system_prompt);
    }

    assert!(prompts.iter().all(|prompt| *prompt == prompts[0]));
    assert!(!prompts[0].contains(REMOTE_SESSION), "{}", prompts[0]);
    let said = turns
        .iter()
        .map(|turn| (turn.contains(REMOTE_SESSION), turn.contains(LEFT_REMOTE)))
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [(false, false), (true, false), (true, false), (false, true)],
        "{turns:#?}"
    );
}

#[tokio::test]
async fn an_unknown_host_takes_back_the_remote_session_and_so_does_the_next_local_turn() {
    let mut history = Vec::new();
    let mut turns = Vec::new();
    let unknown = api::InputContext::default();
    for context in [
        context_in_shell("/srv/one", true),
        unknown,
        context_in_shell("/work/a", false),
    ] {
        let mut request = follow_up_request(history.clone(), "go on");
        request.input.as_mut().unwrap().context = Some(context);
        let (actions, sent) = run_fake_turn(&request, says_done()).await;
        apply_actions(&actions, &mut history);
        assert!(sent.system_prompt.contains(REMOTE_SESSION));
        let Some(NeutralMsg::User(turn)) = sent.messages.last() else {
            panic!("{:#?}", sent.messages);
        };
        turns.push((turn.contains(UNKNOWN_HOST), turn.contains(LEFT_REMOTE)));
    }
    assert_eq!(turns, [(false, false), (true, false), (false, true)]);
}

#[tokio::test]
async fn a_result_says_when_the_shell_moved_to_another_host_and_later_requests_repeat_it() {
    for started_remote in [true, false] {
        let said = if started_remote {
            LEFT_REMOTE
        } else {
            REMOTE_SESSION
        };
        // The user asks, and the agent runs a command.
        let mut first = follow_up_request(Vec::new(), "run the build");
        first.input.as_mut().unwrap().context = Some(context_in_shell("/a", started_remote));
        let call = vec![crate::providers::ProviderEvent::ToolCall {
            id: "call-1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "make" }),
        }];
        let mut history = Vec::new();
        let (actions, _) = run_fake_turn(&first, call).await;
        apply_actions(&actions, &mut history);
        let call_id = history
            .iter()
            .find_map(|message| match &message.message {
                Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
                _ => None,
            })
            .expect("the call was recorded");

        // SSH dropped, or connected, before the result came back.
        let mut second =
            tool_results_request(history.clone(), vec![shell_result(&call_id, "built")]);
        second.input.as_mut().unwrap().context = Some(context_in_shell("/a", !started_remote));
        let (actions, two) = run_fake_turn(&second, says_done()).await;
        apply_actions(&actions, &mut history);
        let Some(NeutralMsg::ToolResults(results)) = two.messages.last() else {
            panic!("{:#?}", two.messages);
        };
        assert!(
            results[0].content.contains("built\n\n[Environment now]"),
            "{results:#?}"
        );
        assert!(results[0].content.contains(said), "{results:#?}");

        // The next turn repeats it word for word, and doesn't say it again.
        let mut third = follow_up_request(history, "and now?");
        third.input.as_mut().unwrap().context = Some(context_in_shell("/a", !started_remote));
        let (_, three) = run_fake_turn(&third, says_done()).await;
        assert_eq!(three.system_prompt, two.system_prompt);
        assert_eq!(
            format!("{:?}", &three.messages[..two.messages.len()]),
            format!("{:?}", two.messages)
        );
        let Some(NeutralMsg::User(turn)) = three.messages.last() else {
            panic!("{:#?}", three.messages);
        };
        assert_eq!(turn, "and now?");
    }
}

#[test]
fn a_result_from_the_same_host_says_nothing_about_it() {
    let call = [user_query("list files"), shell_call("tc-1", "ls")];
    for is_remote in [false, true] {
        let mut history = call.to_vec();
        if let Some(api::message::Message::UserQuery(query)) = &mut history[0].message {
            query.context = Some(context_in_shell("/a", is_remote));
        }
        let mut request = tool_results_request(history, vec![shell_result("tc-1", "a.txt")]);
        request.input.as_mut().unwrap().context = Some(context_in_shell("/a", is_remote));
        let parsed = request_parse::parse(&request);
        assert_eq!(parsed.moved_to_shell, None);
        assert!(!format!("{:?}", parsed.messages).contains("[Environment now]"));
    }
}

#[test]
fn a_conversation_from_before_keeps_the_new_inputs_environment() {
    // A history whose queries were saved without a context: the new input's
    // environment stands in, as before #121, and there's nothing to compare.
    let mut request = follow_up_request(vec![user_query("hi"), agent_text("Hello.")], "next");
    request.input.as_mut().unwrap().context = Some(context_in("/work/z", "main", "", ""));
    let prompt = crate::system_prompt::build(
        &request,
        &ToolRegistry::build(&api::Request::default(), false),
    );
    assert!(prompt.contains("- Working directory: /work/z"), "{prompt}");
    let parsed = request_parse::parse(&request);
    assert!(
        !format!("{:?}", parsed.messages).contains("[Environment now]"),
        "{:#?}",
        parsed.messages
    );
}

/// A user query saved with `context`, as the engine echoes one.
fn user_query_in(text: &str, context: api::InputContext) -> api::Message {
    message_with(api::message::Message::UserQuery(api::message::UserQuery {
        query: text.into(),
        context: Some(context),
        ..Default::default()
    }))
}

#[test]
fn the_conversations_context_is_its_first_in_the_order_the_history_is_sent() {
    // The conversation began with a question about a running command: its
    // query, and so its context, is in the subtask, which stands at its
    // subagent call. A later message to the agent is in the root task.
    use api::message::tool_call::subagent::{CliSubagent, Metadata};
    let call = message_with(api::message::Message::ToolCall(api::message::ToolCall {
        tool_call_id: "sub-call".into(),
        tool: Some(api::message::tool_call::Tool::Subagent(
            api::message::tool_call::Subagent {
                task_id: "sub-1".into(),
                payload: "The user is asking about this command".into(),
                metadata: Some(Metadata::Cli(CliSubagent {
                    command_id: "block-7".into(),
                })),
            },
        )),
    }));
    let root = api::Task {
        id: "task-1".into(),
        messages: vec![
            call,
            user_query_in("back to you", context_in("/work/b", "main", "", "")),
        ],
        ..Default::default()
    };
    let subtask = api::Task {
        id: "sub-1".into(),
        dependencies: Some(api::task::Dependencies {
            parent_task_id: "task-1".into(),
        }),
        messages: vec![user_query_in(
            "is it done?",
            context_in("/work/a", "main", "", ""),
        )],
        ..Default::default()
    };
    // The client lists tasks in no particular order.
    for tasks in [vec![root.clone(), subtask.clone()], vec![subtask, root]] {
        let mut request = follow_up_request(Vec::new(), "next");
        request.task_context = Some(api::request::TaskContext { tasks });
        request.input.as_mut().unwrap().context = Some(context_in("/work/b", "main", "", ""));
        let prompt = crate::system_prompt::build(
            &request,
            &ToolRegistry::build(&api::Request::default(), false),
        );
        assert!(prompt.contains("- Working directory: /work/a"), "{prompt}");
        // The subtask's turn says nothing about a change; the later one does.
        let parsed = request_parse::parse(&request);
        let users: Vec<_> = parsed
            .messages
            .iter()
            .filter_map(|message| match message {
                NeutralMsg::User(text) => Some(text.as_str()),
                NeutralMsg::Assistant(_) | NeutralMsg::ToolResults(_) => None,
            })
            .collect();
        assert_eq!(
            users
                .iter()
                .filter(|text| text.contains("[Environment now]"))
                .count(),
            1,
            "{users:#?}"
        );
        assert!(
            users
                .iter()
                .any(|text| text.contains("[Environment now]") && text.contains("back to you")),
            "{users:#?}"
        );
    }
}

#[test]
fn the_same_message_twice_in_one_batch_is_sent_once_now_and_later() {
    // The live input drops a message that repeats the one before it; so does
    // the history the engine echoed it into.
    let mut request = follow_up_request(Vec::new(), "continue");
    let Some(api::request::input::Type::UserInputs(inputs)) =
        &mut request.input.as_mut().unwrap().r#type
    else {
        panic!("a user input");
    };
    inputs.inputs.push(inputs.inputs[0].clone());
    let live = request_parse::parse(&request).messages;
    let replayed = request_parse::parse(&follow_up_request(
        vec![user_query("continue"), user_query("continue")],
        "",
    ))
    .messages;
    assert_eq!(format!("{live:?}"), format!("{replayed:?}"));
}

#[test]
fn mcp_tools_are_offered_in_the_same_order_whatever_order_the_servers_come_in() {
    let names = |request: &api::Request| -> Vec<String> {
        ToolRegistry::build(request, false)
            .specs
            .iter()
            .map(|spec| spec.name.clone())
            .collect()
    };
    let one = request_with_mcp(&[("srv-b", "B", &["fetch", "add"]), ("srv-a", "A", &["list"])]);
    let other = request_with_mcp(&[("srv-a", "A", &["list"]), ("srv-b", "B", &["add", "fetch"])]);
    assert_eq!(names(&one), names(&other));
}

#[test]
fn a_saved_context_keeps_only_what_the_engine_renders() {
    let mut ctx = context_in("/work/a", "main", "Rule A.", "picked");
    ctx.project_rules[0].root_path = "/work/a".into();
    ctx.project_rules[0].active_rule_files[0].file_path = "/work/a/AGENTS.md".into();
    ctx.project_rules[0].additional_rule_file_paths = vec!["/work/a/docs/RULES.md".into()];
    ctx.project_rules.push(api::input_context::ProjectRules {
        root_path: "/work".into(),
        ..Default::default()
    });
    let saved = crate::system_prompt::for_history(&ctx);
    assert_eq!(
        saved.project_rules,
        vec![api::input_context::ProjectRules {
            active_rule_files: vec![api::FileContent {
                content: "Rule A.".into(),
                ..Default::default()
            }],
            ..Default::default()
        }]
    );
    // It renders as the full context did.
    assert_eq!(crate::system_prompt::environment_note(&ctx, &saved), None);
    assert_eq!(crate::system_prompt::environment_note(&saved, &ctx), None);
    assert_eq!(saved.selected_text, ctx.selected_text);
}

// ---- tool calls and their results (#43) ----

/// A history `ToolCall` message running `command`.
fn shell_call(id: &str, command: &str) -> api::Message {
    message_with(api::message::Message::ToolCall(api::message::ToolCall {
        tool_call_id: id.into(),
        tool: Some(api::message::tool_call::Tool::RunShellCommand(
            api::message::tool_call::RunShellCommand {
                command: command.into(),
                ..Default::default()
            },
        )),
    }))
}

fn user_query(text: &str) -> api::Message {
    message_with(api::message::Message::UserQuery(api::message::UserQuery {
        query: text.into(),
        ..Default::default()
    }))
}

fn agent_text(text: &str) -> api::Message {
    message_with(api::message::Message::AgentOutput(
        api::message::AgentOutput { text: text.into() },
    ))
}

/// A request continuing `history` with a new typed `query`.
fn follow_up_request(history: Vec<api::Message>, query: &str) -> api::Request {
    api::Request {
        task_context: Some(api::request::TaskContext {
            tasks: vec![api::Task {
                id: "task-1".into(),
                messages: history,
                ..Default::default()
            }],
        }),
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: vec![api::request::input::user_inputs::UserInput {
                        input: Some(
                            api::request::input::user_inputs::user_input::Input::UserQuery(
                                api::request::input::UserQuery {
                                    query: query.into(),
                                    ..Default::default()
                                },
                            ),
                        ),
                    }],
                },
            )),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The rule OpenAI-compatible and Anthropic backends enforce: every tool call
/// is immediately followed by a result for it, and every result answers a tool
/// call in the assistant turn right before it.
fn assert_tool_calls_answered(messages: &[NeutralMsg]) {
    for (i, message) in messages.iter().enumerate() {
        match message {
            NeutralMsg::Assistant(turn) if turn.tool_uses().next().is_some() => {
                let Some(NeutralMsg::ToolResults(results)) = messages.get(i + 1) else {
                    panic!("tool calls at {i} aren't followed by results: {messages:#?}");
                };
                for call in turn.tool_uses() {
                    assert!(
                        results.iter().any(|r| r.id == call.id),
                        "tool call {} has no result: {messages:#?}",
                        call.id
                    );
                }
            }
            NeutralMsg::ToolResults(results) => {
                let Some(NeutralMsg::Assistant(turn)) =
                    i.checked_sub(1).and_then(|p| messages.get(p))
                else {
                    panic!("tool results at {i} don't follow tool calls: {messages:#?}");
                };
                for result in results {
                    assert!(
                        turn.tool_uses().any(|c| c.id == result.id),
                        "result {} answers no tool call: {messages:#?}",
                        result.id
                    );
                }
            }
            _ => {}
        }
    }
}

#[test]
fn a_tool_call_whose_result_was_never_recorded_still_gets_one() {
    // The conversation from #43: an earlier round ran a shell command, but its
    // result never made it into the task, then the model replied and the user
    // asked something else.
    let request = follow_up_request(
        vec![
            user_query("list files"),
            shell_call("run_shell_command:1", "ls"),
            agent_text("There are two files."),
            user_query("now count the lines"),
        ],
        "now count the lines",
    );

    let parsed = request_parse::parse(&request);
    assert_tool_calls_answered(&parsed.messages);
}

/// The result of running `ls`, as the client sends it in `input`.
fn shell_result(id: &str, output: &str) -> api::request::input::ToolCallResult {
    api::request::input::ToolCallResult {
        tool_call_id: id.into(),
        result: Some(
            api::request::input::tool_call_result::Result::RunShellCommand(
                api::RunShellCommandResult {
                    command: "ls".into(),
                    result: Some(api::run_shell_command_result::Result::CommandFinished(
                        api::ShellCommandFinished {
                            output: output.into(),
                            exit_code: 0,
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            ),
        ),
    }
}

/// A request sending `results` for tool calls in `history`.
fn tool_results_request(
    history: Vec<api::Message>,
    results: Vec<api::request::input::ToolCallResult>,
) -> api::Request {
    let inputs = results
        .into_iter()
        .map(|result| api::request::input::user_inputs::UserInput {
            input: Some(
                api::request::input::user_inputs::user_input::Input::ToolCallResult(result),
            ),
        })
        .collect();
    let mut request = follow_up_request(history, "");
    request.input = Some(api::request::Input {
        r#type: Some(api::request::input::Type::UserInputs(
            api::request::input::UserInputs { inputs },
        )),
        ..Default::default()
    });
    request
}

#[test]
fn a_missing_result_gets_a_placeholder_and_stray_results_are_dropped() {
    use crate::model::{MISSING_TOOL_RESULT, ToolResult, ToolUse, answer_tool_calls};

    let call = |id: &str| ToolUse {
        id: id.into(),
        name: "run_shell_command".into(),
        input: json!({}),
    };
    let result = |id: &str| ToolResult {
        id: id.into(),
        content: format!("output of {id}"),
        is_error: false,
    };
    let messages = answer_tool_calls(
        vec![
            NeutralMsg::User("go".into()),
            // Two calls; only the second has a result, plus one that answers
            // nothing.
            NeutralMsg::Assistant(crate::model::AssistantTurn::new(
                None,
                vec![call("a"), call("b")],
            )),
            NeutralMsg::ToolResults(vec![result("stray"), result("b")]),
            // A result with no tool call before it at all.
            NeutralMsg::ToolResults(vec![result("orphan")]),
            NeutralMsg::User("next".into()),
        ],
        &[],
    );
    assert_tool_calls_answered(&messages);
    assert_eq!(messages.len(), 4);
    let NeutralMsg::ToolResults(results) = &messages[2] else {
        panic!("expected tool results: {messages:#?}");
    };
    // In call order: a placeholder for `a`, then `b`'s real result.
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].id, "a");
    assert_eq!(results[0].content, MISSING_TOOL_RESULT);
    assert!(results[0].is_error);
    assert_eq!(results[1].id, "b");
    assert_eq!(results[1].content, "output of b");
}

#[test]
fn a_new_tool_result_is_reported_for_recording_once() {
    let history = vec![user_query("list files"), shell_call("tc-1", "ls")];

    // Fresh from the client: not in the history yet, so it's reported.
    let parsed = request_parse::parse(&tool_results_request(
        history.clone(),
        vec![shell_result("tc-1", "a.txt")],
    ));
    assert_eq!(parsed.new_tool_results.len(), 1);
    assert_eq!(parsed.new_tool_results[0].tool_call_id, "tc-1");

    // Already in the history (recorded by an earlier turn): not reported again.
    let mut recorded = history;
    recorded.push(wire::tool_call_result_message(
        "m-1",
        &shell_result("tc-1", "a.txt"),
        None,
        None,
        "req-1",
    ));
    let parsed = request_parse::parse(&tool_results_request(
        recorded,
        vec![shell_result("tc-1", "a.txt")],
    ));
    assert!(parsed.new_tool_results.is_empty());
    assert_tool_calls_answered(&parsed.messages);
}

#[test]
fn a_recorded_tool_result_reads_back_the_same() {
    let input = shell_result("tc-1", "a.txt");
    let message = wire::tool_call_result_message("m-1", &input, Some("/work"), None, "req-1");
    let Some(api::message::Message::ToolCallResult(recorded)) = &message.message else {
        panic!("expected a tool call result message: {message:?}");
    };
    let read_back = decode_history_result(recorded);
    let original = crate::tools::decode_input_result(&input);
    assert_eq!(message.id, "m-1");
    assert_eq!(read_back.id, original.id);
    assert_eq!(read_back.content, original.content);
    assert_eq!(read_back.is_error, original.is_error);
}

/// A provider that streams `reply` and keeps what it was sent.
struct FakeProvider {
    sent: std::sync::Arc<std::sync::Mutex<Option<crate::model::Conversation>>>,
    reply: Vec<crate::providers::ProviderEvent>,
}

impl crate::providers::Provider for FakeProvider {
    fn stream(
        &self,
        conversation: crate::model::Conversation,
    ) -> futures::stream::BoxStream<'static, crate::providers::ProviderEvent> {
        use futures::StreamExt as _;
        *self.sent.lock().unwrap() = Some(conversation);
        futures::stream::iter(self.reply.clone()).boxed()
    }
}

/// A model reply of just "Done.".
fn says_done() -> Vec<crate::providers::ProviderEvent> {
    vec![
        crate::providers::ProviderEvent::TextDelta("Done.".into()),
        crate::providers::ProviderEvent::Done,
    ]
}

/// Run one turn of `request` against a [`FakeProvider`] that streams `reply`:
/// the client actions the engine sent, in order, and the conversation the
/// provider got.
async fn run_fake_turn(
    request: &api::Request,
    reply: Vec<crate::providers::ProviderEvent>,
) -> (Vec<api::client_action::Action>, crate::model::Conversation) {
    let (actions, conversation) = run_engine_turn(request, reply).await;
    (actions, conversation.expect("the provider was called"))
}

/// Runs one turn of the engine with a fake provider that replies `reply`:
/// the client actions, and what the provider was sent, if it was called.
async fn run_engine_turn(
    request: &api::Request,
    reply: Vec<crate::providers::ProviderEvent>,
) -> (
    Vec<api::client_action::Action>,
    Option<crate::model::Conversation>,
) {
    use futures::StreamExt as _;
    let sent = std::sync::Arc::new(std::sync::Mutex::new(None));
    let provider = FakeProvider {
        sent: sent.clone(),
        reply,
    };
    let events: Vec<_> = crate::engine::run_turn_with(request, |_, _| Box::new(provider))
        .collect()
        .await;
    let actions = events
        .into_iter()
        .filter_map(|event| match event.unwrap().r#type {
            Some(api::response_event::Type::ClientActions(actions)) => Some(actions.actions),
            _ => None,
        })
        .flatten()
        .filter_map(|action| action.action)
        .collect();
    let conversation = sent.lock().unwrap().take();
    (actions, conversation)
}

#[tokio::test]
async fn a_turn_records_its_tool_results_before_the_reply() {
    let history = vec![user_query("list files"), shell_call("tc-1", "ls")];
    let request = tool_results_request(history.clone(), vec![shell_result("tc-1", "a.txt")]);

    let (actions, conversation) = run_fake_turn(&request, says_done()).await;
    assert_tool_calls_answered(&conversation.messages);

    // The result is added to the task first, then the reply.
    let added: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            api::client_action::Action::AddMessagesToTask(add) => Some(add),
            _ => None,
        })
        .collect();
    assert_eq!(added.len(), 2, "{actions:#?}");
    assert_eq!(added[0].task_id, "task-1");
    let recorded = &added[0].messages[0];
    let Some(api::message::Message::ToolCallResult(result)) = &recorded.message else {
        panic!("expected the tool result first: {actions:#?}");
    };
    assert_eq!(result.tool_call_id, "tc-1");
    assert!(matches!(
        added[1].messages[0].message,
        Some(api::message::Message::AgentOutput(_))
    ));

    // The client applies those actions to the task; the next request then
    // replays the call with its real result, not a placeholder.
    let mut next = history;
    next.push(recorded.clone());
    next.push(added[1].messages[0].clone());
    next.push(user_query("now count them"));
    let (_, conversation) =
        run_fake_turn(&follow_up_request(next, "now count them"), says_done()).await;
    assert_tool_calls_answered(&conversation.messages);
    let results: Vec<_> = conversation
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::ToolResults(results) => Some(results),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(results.len(), 1);
    assert!(results[0].content.contains("a.txt"), "{results:#?}");
}

/// The output of every tool result the provider was sent.
fn result_contents(conversation: &crate::model::Conversation) -> Vec<&str> {
    conversation
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::ToolResults(results) => Some(results),
            NeutralMsg::User(_) | NeutralMsg::Assistant(_) => None,
        })
        .flatten()
        .map(|r| r.content.as_str())
        .collect()
}

#[tokio::test]
async fn a_reused_tool_call_id_is_replaced_so_both_results_survive() {
    use crate::providers::ProviderEvent;

    // Round 1 ran `run_shell_command:1` and recorded its result.
    let mut history = vec![
        user_query("list files"),
        shell_call("run_shell_command:1", "ls"),
        wire::tool_call_result_message(
            "m-1",
            &shell_result("run_shell_command:1", "a.txt"),
            None,
            None,
            "req-1",
        ),
        agent_text("There is one file."),
    ];

    // Round 2: a backend that numbers calls per response reuses that id, next
    // to a call with a fresh one.
    let reply = vec![
        ProviderEvent::ToolCall {
            id: "run_shell_command:1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "ls -a" }),
        },
        ProviderEvent::ToolCall {
            id: "call-fresh".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "pwd" }),
        },
        ProviderEvent::Done,
    ];
    let (actions, _) = run_fake_turn(
        &follow_up_request(history.clone(), "and hidden ones?"),
        reply,
    )
    .await;
    let calls: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            api::client_action::Action::AddMessagesToTask(add) => Some(add.messages.clone()),
            _ => None,
        })
        .flatten()
        .filter(|m| matches!(m.message, Some(api::message::Message::ToolCall(_))))
        .collect();
    let ids: Vec<_> = calls
        .iter()
        .map(|m| match &m.message {
            Some(api::message::Message::ToolCall(tc)) => tc.tool_call_id.clone(),
            other => panic!("expected a tool call: {other:?}"),
        })
        .collect();
    assert_eq!(ids.len(), 2, "{actions:#?}");
    assert!(!ids[0].is_empty());
    assert_ne!(
        ids[0], "run_shell_command:1",
        "a reused id must be replaced"
    );
    assert_eq!(ids[1], "call-fresh", "an unused id is kept");

    // The client runs the calls and sends their results under the new ids.
    history.push(user_query("and hidden ones?"));
    history.extend(calls);
    let request = tool_results_request(
        history,
        vec![
            shell_result(&ids[0], ".hidden"),
            shell_result(&ids[1], "/home"),
        ],
    );
    let parsed = request_parse::parse(&request);
    assert_eq!(
        parsed.new_tool_results.len(),
        2,
        "both results are recorded"
    );

    let (_, conversation) = run_fake_turn(&request, says_done()).await;
    assert_tool_calls_answered(&conversation.messages);
    let contents = result_contents(&conversation);
    assert_eq!(contents.len(), 3, "{contents:#?}");
    assert!(contents[0].contains("a.txt"), "{contents:#?}");
    assert!(contents[1].contains(".hidden"), "{contents:#?}");
    assert!(contents[2].contains("/home"), "{contents:#?}");
}

#[tokio::test]
async fn a_result_sent_with_an_attachment_stays_with_its_call() {
    // The user types a query with a selection attached while a tool result is
    // pending; the client sends the result and the query together.
    let history = vec![user_query("list files"), shell_call("tc-1", "ls")];
    let mut request = tool_results_request(history, vec![shell_result("tc-1", "a.txt")]);
    let input = request.input.as_mut().unwrap();
    input.context = Some(api::InputContext {
        selected_text: vec![api::input_context::SelectedText {
            text: "notes.md".into(),
        }],
        ..Default::default()
    });
    let Some(api::request::input::Type::UserInputs(inputs)) = &mut input.r#type else {
        panic!("expected user inputs");
    };
    inputs
        .inputs
        .push(api::request::input::user_inputs::UserInput {
            input: Some(
                api::request::input::user_inputs::user_input::Input::UserQuery(
                    api::request::input::UserQuery {
                        query: "which of these is newer?".into(),
                        ..Default::default()
                    },
                ),
            ),
        });

    let (_, conversation) = run_fake_turn(&request, says_done()).await;
    assert_tool_calls_answered(&conversation.messages);
    let contents = result_contents(&conversation);
    assert_eq!(contents.len(), 1, "{contents:#?}");
    assert!(
        contents[0].contains("a.txt"),
        "the real result is kept: {contents:#?}"
    );
    let Some(NeutralMsg::User(last)) = conversation.messages.last() else {
        panic!("expected the user turn last: {:#?}", conversation.messages);
    };
    assert!(last.contains("notes.md"), "{last}");
    assert!(last.contains("which of these is newer?"), "{last}");
}

// ---- long-running commands (#50) ----

/// What the client reports when it stops waiting for `du` while it still runs.
fn still_running(id: &str) -> api::request::input::ToolCallResult {
    api::request::input::ToolCallResult {
        tool_call_id: id.into(),
        result: Some(
            api::request::input::tool_call_result::Result::RunShellCommand(
                api::RunShellCommandResult {
                    command: "du -sh .".into(),
                    result: Some(
                        api::run_shell_command_result::Result::LongRunningCommandSnapshot(
                            api::LongRunningShellCommandSnapshot {
                                output: "12G\t./Library<|cursor|>".into(),
                                cursor: "<|cursor|>".into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                    ..Default::default()
                },
            ),
        ),
    }
}

#[test]
fn a_still_running_command_shows_its_output_and_how_to_follow_up() {
    let result = crate::tools::decode_input_result(&still_running("tc-1"));
    assert!(!result.is_error);
    // The output as the client sent it, with its cursor marker explained.
    assert!(
        result.content.contains("12G\t./Library<|cursor|>"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("<|cursor|> marks the cursor"),
        "{}",
        result.content
    );
    assert!(result.content.contains("block-7"), "{}", result.content);
    assert!(
        result.content.contains("read_shell_command_output"),
        "{}",
        result.content
    );
}

#[test]
fn read_shell_command_output_waits_for_completion_unless_told_otherwise() {
    use api::message::tool_call::Tool;
    use api::message::tool_call::read_shell_command_output::Delay;

    let registry = ToolRegistry::build(&api::Request::default(), false);
    let names: Vec<_> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"read_shell_command_output"));
    // Offered to the agent too, so its tools don't change when a subagent
    // starts (#122), but it can write only from a CLI subagent, whose view
    // can ask the user to allow the write (#66).
    assert!(names.contains(&"write_to_long_running_shell_command"));
    let write = json!({ "command_id": "block-7", "input": "y" });
    assert!(
        registry
            .encode("write_to_long_running_shell_command", &write)
            .is_none()
    );
    assert_eq!(
        registry.unavailable_here("write_to_long_running_shell_command"),
        Some("it works only while you follow a running command")
    );
    assert!(
        ToolRegistry::build(&api::Request::default(), true)
            .encode("write_to_long_running_shell_command", &write)
            .is_some()
    );

    let encode = |input| match registry.encode("read_shell_command_output", &input) {
        Some(Tool::ReadShellCommandOutput(read)) => read,
        other => panic!("wrong tool: {other:?}"),
    };
    let wait = encode(json!({ "command_id": "block-7" }));
    assert_eq!(wait.command_id, "block-7");
    assert_eq!(wait.delay, Some(Delay::OnCompletion(())));
    let seconds =
        |wait| match encode(json!({ "command_id": "block-7", "wait_seconds": wait })).delay {
            Some(Delay::Duration(duration)) => duration.seconds,
            other => panic!("expected a duration: {other:?}"),
        };
    assert_eq!(seconds(json!(5)), 5);
    assert_eq!(seconds(json!(5.0)), 5);
    assert_eq!(seconds(json!(-3)), 0);
    assert_eq!(seconds(json!(500)), 120, "the client's cap");
    let not_a_number = json!({ "command_id": "block-7", "wait_seconds": "soon" });
    assert!(
        registry
            .encode("read_shell_command_output", &not_a_number)
            .is_none()
    );
    let peek = encode(json!({ "command_id": "block-7", "wait_seconds": 5 }));

    // Replayed from history as the same call.
    let call = api::message::ToolCall {
        tool_call_id: "tc-2".into(),
        tool: Some(Tool::ReadShellCommandOutput(peek)),
    };
    let replayed = crate::tools::decode_tool_call(&call);
    assert_eq!(replayed.name, "read_shell_command_output");
    assert_eq!(
        replayed.input,
        json!({ "command_id": "block-7", "wait_seconds": 5 })
    );

    // A read with no delay waits the client's default two seconds.
    let call = api::message::ToolCall {
        tool_call_id: "tc-2".into(),
        tool: Some(Tool::ReadShellCommandOutput(
            api::message::tool_call::ReadShellCommandOutput {
                command_id: "block-7".into(),
                delay: None,
            },
        )),
    };
    assert_eq!(
        crate::tools::decode_tool_call(&call).input,
        json!({ "command_id": "block-7", "wait_seconds": 2 })
    );
}

#[test]
fn write_to_long_running_shell_command_sends_keys() {
    use api::message::tool_call::Tool;
    use api::message::tool_call::write_to_long_running_shell_command::mode::Mode as M;

    let registry = ToolRegistry::build(&api::Request::default(), true);
    let encode = |input| match registry.encode("write_to_long_running_shell_command", &input) {
        Some(Tool::WriteToLongRunningShellCommand(write)) => write,
        other => panic!("wrong tool: {other:?}"),
    };
    // A line is the text plus Enter, with nothing in front of it.
    let answer = encode(json!({ "command_id": "block-7", "input": "y" }));
    assert_eq!(answer.input, b"y\r");
    assert_eq!(answer.mode.and_then(|m| m.mode), Some(M::Raw(())));
    let enter = encode(json!({ "command_id": "block-7", "input": "", "mode": "line" }));
    assert_eq!(enter.input, b"\r");
    let interrupt = encode(json!({ "command_id": "block-7", "input": "\u{3}", "mode": "raw" }));
    assert_eq!(interrupt.input, [3]);
    assert_eq!(interrupt.mode.and_then(|m| m.mode), Some(M::Raw(())));
    // Models often spell the key out as an escape, as text.
    for spelled in [r"\u0003", r"\x03"] {
        let interrupt = encode(json!({ "command_id": "block-7", "input": spelled, "mode": "raw" }));
        assert_eq!(interrupt.input, [3], "{spelled}");
    }
    // Anything else after a backslash is sent as it is.
    let text = encode(json!({ "command_id": "block-7", "input": r"a\b\x0\u12", "mode": "raw" }));
    assert_eq!(text.input, br"a\b\x0\u12");
    // Including an escape for a key that isn't a control key.
    let text = encode(json!({ "command_id": "block-7", "input": r"C:\x41\u00e9", "mode": "raw" }));
    assert_eq!(text.input, br"C:\x41\u00e9");

    // A malformed call writes nothing.
    for input in [
        json!({ "command_id": "block-7" }),
        json!({ "command_id": "block-7", "input": 42 }),
        json!({ "command_id": "block-7", "input": "y", "mode": "block" }),
        json!({ "command_id": "block-7", "input": "y", "mode": "typo" }),
    ] {
        assert!(
            registry
                .encode("write_to_long_running_shell_command", &input)
                .is_none(),
            "{input}"
        );
    }

    let call = api::message::ToolCall {
        tool_call_id: "tc-3".into(),
        tool: Some(Tool::WriteToLongRunningShellCommand(interrupt)),
    };
    let replayed = crate::tools::decode_tool_call(&call);
    assert_eq!(replayed.name, "write_to_long_running_shell_command");
    assert_eq!(
        replayed.input,
        json!({ "command_id": "block-7", "input": "\u{3}", "mode": "raw" })
    );
}

#[test]
fn following_up_on_a_command_reads_back_as_text() {
    use api::request::input::tool_call_result::Result as R;

    let finished = crate::tools::decode_input_result(&api::request::input::ToolCallResult {
        tool_call_id: "tc-2".into(),
        result: Some(R::ReadShellCommandOutput(
            api::ReadShellCommandOutputResult {
                command: "du -sh .".into(),
                result: Some(
                    api::read_shell_command_output_result::Result::CommandFinished(
                        api::ShellCommandFinished {
                            output: "45G\t.".into(),
                            exit_code: 0,
                            ..Default::default()
                        },
                    ),
                ),
            },
        )),
    });
    assert!(!finished.is_error);
    assert!(
        finished.content.contains("$ du -sh ."),
        "{}",
        finished.content
    );
    assert!(finished.content.contains("45G"), "{}", finished.content);

    let gone = crate::tools::decode_input_result(&api::request::input::ToolCallResult {
        tool_call_id: "tc-3".into(),
        result: Some(R::WriteToLongRunningShellCommand(
            api::WriteToLongRunningShellCommandResult {
                result: Some(
                    api::write_to_long_running_shell_command_result::Result::Error(
                        api::ShellCommandError {
                            r#type: Some(api::shell_command_error::Type::CommandNotFound(())),
                        },
                    ),
                ),
            },
        )),
    });
    assert!(gone.is_error);
    assert!(gone.content.contains("command_id"), "{}", gone.content);
}

// ---- CLI subagents (#50) ----

/// Applies the engine's client actions to its tasks the way Warp's client
/// does, and sends what the client would with the next request: the root task
/// plus each subagent's subtask, ended ones included (#122).
#[derive(Clone)]
struct FakeClient {
    tasks: Vec<api::Task>,
    /// The ids the engine sent the model's tool calls under, by the model's
    /// id (it gives a subagent's calls fresh ones). Tests use the model's.
    ids: HashMap<String, String>,
    /// Whether it sends a subtask whose subagent has ended. Warp's client
    /// doesn't, nor does a conversation restored without it.
    sends_ended_subtasks: bool,
}

impl FakeClient {
    fn new(history: Vec<api::Message>) -> Self {
        Self {
            tasks: vec![api::Task {
                id: "task-1".into(),
                messages: history,
                ..Default::default()
            }],
            ids: HashMap::new(),
            sends_ended_subtasks: true,
        }
    }

    /// This client as one that doesn't send a subtask whose subagent has
    /// ended.
    fn without_ended_subtasks(&self) -> Self {
        Self {
            sends_ended_subtasks: false,
            ..self.clone()
        }
    }

    /// The id the engine sent the model's call `id` under.
    fn id(&self, id: &str) -> String {
        self.ids.get(id).cloned().unwrap_or_else(|| id.to_string())
    }

    /// Note which ids the engine gave the model's calls in `reply`: the sent
    /// calls of the same tool, in order.
    fn note_ids(
        &mut self,
        reply: &[crate::providers::ProviderEvent],
        actions: &[api::client_action::Action],
    ) {
        let mut sent: Vec<(String, String)> = actions
            .iter()
            .filter_map(|action| match action {
                api::client_action::Action::AddMessagesToTask(add) => Some(&add.messages),
                _ => None,
            })
            .flatten()
            .filter_map(|m| match &m.message {
                Some(api::message::Message::ToolCall(call)) => {
                    let name = crate::tools::decode_tool_call(call).name;
                    Some((name, call.tool_call_id.clone()))
                }
                _ => None,
            })
            .collect();
        for event in reply {
            if let crate::providers::ProviderEvent::ToolCall { id, name, .. } = event
                && let Some(at) = sent.iter().position(|(sent_name, _)| sent_name == name)
            {
                let (_, sent_id) = sent.remove(at);
                self.ids.insert(id.clone(), sent_id);
            }
        }
    }

    fn apply(&mut self, actions: Vec<api::client_action::Action>) {
        use api::client_action::Action;
        for action in actions {
            match action {
                Action::CreateTask(create) => self.tasks.push(create.task.unwrap()),
                Action::AddMessagesToTask(add) => {
                    self.task_mut(&add.task_id).messages.extend(add.messages)
                }
                Action::AppendToMessageContent(append) => {
                    let delta = append.message.unwrap();
                    let task = self.task_mut(&append.task_id);
                    let message = task.messages.iter_mut().find(|m| m.id == delta.id).unwrap();
                    if let (
                        Some(api::message::Message::AgentOutput(text)),
                        Some(api::message::Message::AgentOutput(more)),
                    ) = (&mut message.message, delta.message)
                    {
                        text.text.push_str(&more.text);
                    }
                }
                other => panic!("unexpected client action: {other:#?}"),
            }
        }
    }

    fn task_mut(&mut self, id: &str) -> &mut api::Task {
        self.tasks
            .iter_mut()
            .find(|task| task.id == id)
            .unwrap_or_else(|| panic!("no task {id}"))
    }

    fn task(&self, id: &str) -> &api::Task {
        self.tasks.iter().find(|task| task.id == id).unwrap()
    }

    /// The subagent calls in the root task, with whether each has a result.
    fn subagent_calls(&self) -> Vec<(&api::message::tool_call::Subagent, bool)> {
        let root = &self.tasks[0];
        root.messages
            .iter()
            .filter_map(|message| match &message.message {
                Some(api::message::Message::ToolCall(api::message::ToolCall {
                    tool_call_id,
                    tool: Some(api::message::tool_call::Tool::Subagent(subagent)),
                })) => {
                    let answered = root.messages.iter().any(|m| {
                        matches!(&m.message, Some(api::message::Message::ToolCallResult(r))
                            if r.tool_call_id == *tool_call_id)
                    });
                    Some((subagent, answered))
                }
                _ => None,
            })
            .collect()
    }

    /// `request` as the client would send it, with the tasks in progress and
    /// its results under the ids the engine sent the calls with.
    fn send(&self, mut request: api::Request) -> api::Request {
        if let Some(api::request::input::Type::UserInputs(inputs)) = request
            .input
            .as_mut()
            .and_then(|input| input.r#type.as_mut())
        {
            for item in &mut inputs.inputs {
                if let Some(api::request::input::user_inputs::user_input::Input::ToolCallResult(
                    result,
                )) = &mut item.input
                {
                    result.tool_call_id = self.id(&result.tool_call_id);
                }
            }
        }
        let mut tasks = vec![self.tasks[0].clone()];
        for (subagent, answered) in self.subagent_calls() {
            if !answered || self.sends_ended_subtasks {
                tasks.push(self.task(&subagent.task_id).clone());
            }
        }
        // The client sends them in no particular order.
        tasks.reverse();
        request.task_context = Some(api::request::TaskContext { tasks });
        request
    }

    /// Run one turn: send `request`, apply what comes back.
    async fn turn(
        &mut self,
        request: api::Request,
        reply: Vec<crate::providers::ProviderEvent>,
    ) -> crate::model::Conversation {
        let (actions, conversation) = run_fake_turn(&self.send(request), reply.clone()).await;
        assert_tool_calls_answered(&conversation.messages);
        self.note_ids(&reply, &actions);
        self.apply(actions);
        conversation
    }

    /// Sends `request` for a turn the engine handles without the model.
    async fn turn_without_model(&mut self, request: api::Request) {
        let (actions, conversation) = run_engine_turn(&self.send(request), vec![]).await;
        assert!(conversation.is_none(), "the model was run");
        self.apply(actions);
    }

    /// The task a tool call is in.
    fn task_of_call(&self, tool_call_id: &str) -> &str {
        let tool_call_id = self.id(tool_call_id);
        self.tasks
            .iter()
            .find(|task| {
                task.messages.iter().any(|m| {
                    matches!(&m.message, Some(api::message::Message::ToolCall(c))
                        if c.tool_call_id == tool_call_id)
                })
            })
            .map(|task| task.id.as_str())
            .unwrap_or_else(|| panic!("no call {tool_call_id}"))
    }

    /// Whether the root task ends with the agent's reply.
    fn reply_is_in_root(&self) -> bool {
        matches!(
            self.tasks[0]
                .messages
                .last()
                .and_then(|m| m.message.as_ref()),
            Some(api::message::Message::AgentOutput(_))
        )
    }
}

fn tool_call(id: &str, name: &str, input: serde_json::Value) -> crate::providers::ProviderEvent {
    crate::providers::ProviderEvent::ToolCall {
        id: id.into(),
        name: name.into(),
        input,
    }
}

fn then_done(event: crate::providers::ProviderEvent) -> Vec<crate::providers::ProviderEvent> {
    vec![event, crate::providers::ProviderEvent::Done]
}

fn read_finished(id: &str, output: &str) -> api::request::input::ToolCallResult {
    api::request::input::ToolCallResult {
        tool_call_id: id.into(),
        result: Some(
            api::request::input::tool_call_result::Result::ReadShellCommandOutput(
                api::ReadShellCommandOutputResult {
                    command: "du -sh .".into(),
                    result: Some(
                        api::read_shell_command_output_result::Result::CommandFinished(
                            api::ShellCommandFinished {
                                output: output.into(),
                                exit_code: 0,
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    }
}

fn write_still_running(id: &str, output: &str) -> api::request::input::ToolCallResult {
    api::request::input::ToolCallResult {
        tool_call_id: id.into(),
        result: Some(
            api::request::input::tool_call_result::Result::WriteToLongRunningShellCommand(
                api::WriteToLongRunningShellCommandResult {
                    result: Some(
                        api::write_to_long_running_shell_command_result::Result::LongRunningCommandSnapshot(
                            api::LongRunningShellCommandSnapshot {
                                output: output.into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    }
}

#[tokio::test]
async fn the_agent_can_wait_for_a_slow_command_to_finish() {
    // `du` is still running when the client stops waiting.
    let history = vec![user_query("disk usage?"), shell_call("tc-1", "du -sh .")];
    let mut client = FakeClient::new(history.clone());
    let conversation = client
        .turn(
            tool_results_request(history.clone(), vec![still_running("tc-1")]),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert!(result_contents(&conversation)[0].contains("block-7"));

    // The command goes to a CLI subagent, and the wait goes in its subtask.
    let subagents = client.subagent_calls();
    assert_eq!(subagents.len(), 1, "{:#?}", client.tasks);
    let (subagent, answered) = subagents[0];
    assert!(!answered);
    assert!(matches!(
        &subagent.metadata,
        Some(api::message::tool_call::subagent::Metadata::Cli(cli)) if cli.command_id == "block-7"
    ));
    let subtask_id = subagent.task_id.clone();
    let subtask = client.task(&subtask_id);
    assert_eq!(
        subtask.dependencies.as_ref().unwrap().parent_task_id,
        "task-1"
    );
    assert_eq!(client.task_of_call("tc-2"), subtask_id);
    // Under a fresh id: it leaves the history when the subagent ends.
    assert_ne!(client.id("tc-2"), "tc-2");

    // It finishes; the subagent ends with how it ended, and the reply goes to
    // the conversation.
    let conversation = client
        .turn(
            tool_results_request(vec![], vec![read_finished("tc-2", "45G\t.")]),
            says_done(),
        )
        .await;
    let contents = result_contents(&conversation);
    assert_eq!(contents.len(), 2, "{contents:#?}");
    assert!(contents[0].contains("still running"), "{contents:#?}");
    assert!(contents[1].contains("45G"), "{contents:#?}");
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);

    // Later turns no longer get the subtask, but still see how the command ended.
    let conversation = client
        .turn(follow_up_request(vec![], "thanks"), says_done())
        .await;
    let contents = result_contents(&conversation);
    assert_eq!(contents.len(), 2, "{contents:#?}");
    assert!(contents[1].contains("45G"), "{contents:#?}");
}

#[tokio::test]
async fn the_agent_answers_a_prompt_through_a_cli_subagent() {
    let history = vec![
        user_query("reset the config"),
        shell_call("tc-1", "./setup.sh"),
    ];
    let mut client = FakeClient::new(history.clone());

    // The script waits at its prompt; the agent answers it.
    client
        .turn(
            tool_results_request(history, vec![still_running("tc-1")]),
            then_done(tool_call(
                "tc-2",
                "write_to_long_running_shell_command",
                json!({ "command_id": "block-7", "input": "y" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    assert_eq!(client.task_of_call("tc-2"), subtask_id);

    // Still running after the answer: the agent keeps following it in the
    // same subagent, and its result is recorded there.
    let conversation = client
        .turn(
            tool_results_request(vec![], vec![write_still_running("tc-2", "Resetting...")]),
            then_done(tool_call(
                "tc-3",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert!(
        result_contents(&conversation)
            .last()
            .unwrap()
            .contains("Resetting...")
    );
    assert_eq!(client.subagent_calls().len(), 1, "{:#?}", client.tasks);
    assert_eq!(client.task_of_call("tc-3"), subtask_id);
    assert!(client.task(&subtask_id).messages.iter().any(|m| matches!(
        &m.message,
        Some(api::message::Message::ToolCallResult(r)) if r.tool_call_id == client.id("tc-2")
    )));

    // On the next step, that snapshot replays from the subtask as it read
    // when new (#122).
    let live = result_contents(&conversation)
        .into_iter()
        .find(|c| c.contains("Resetting..."))
        .unwrap()
        .to_string();
    let conversation = client
        .turn(
            tool_results_request(vec![], vec![read_finished("tc-3", "Config reset.")]),
            says_done(),
        )
        .await;
    let contents = result_contents(&conversation);
    let replayed = contents
        .iter()
        .find(|c| c.contains("Resetting..."))
        .unwrap();
    assert_eq!(*replayed, live, "{contents:#?}");
}

#[tokio::test]
async fn a_new_message_from_the_user_ends_the_subagent() {
    let history = vec![user_query("disk usage?"), shell_call("tc-1", "du -sh .")];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            says_done(),
        )
        .await;
    assert!(!client.subagent_calls()[0].1);

    let ending = client
        .turn(follow_up_request(vec![], "never mind"), says_done())
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
    let mut older = client.without_ended_subtasks();

    // From then on, the model sees the subtask where it was (#122).
    let later = client
        .turn(follow_up_request(vec![], "what next?"), says_done())
        .await;
    assert_repeats(&ending, &later);

    // Without the subtask, it sees it stopped following the command, as a
    // short record: the command_id, no hint repeated on every request.
    let conversation = older
        .turn(follow_up_request(vec![], "what next?"), says_done())
        .await;
    let contents = result_contents(&conversation);
    let ended = contents.last().unwrap();
    assert!(
        ended.contains("Stopped following command block-7"),
        "{contents:#?}"
    );
    assert!(
        !ended.contains("read_shell_command_output"),
        "{contents:#?}"
    );
}

/// The user's turns in the conversation the provider got.
fn user_turns(conversation: &crate::model::Conversation) -> Vec<&str> {
    conversation
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::User(text) => Some(text.as_str()),
            NeutralMsg::Assistant(_) | NeutralMsg::ToolResults(_) => None,
        })
        .collect()
}

/// `request` from a client that lists the tools for CLI subagents as Warp's
/// does (`get_supported_cli_agent_tools`), hand-back included.
fn offering_transfer(mut request: api::Request) -> api::Request {
    use api::ToolType as T;
    request.settings = Some(api::request::Settings {
        supported_cli_agent_tools: [
            T::WriteToLongRunningShellCommand,
            T::ReadShellCommandOutput,
            T::Grep,
            T::FileGlob,
            T::FileGlobV2,
            T::TransferShellCommandControlToUser,
            T::ReadFiles,
            T::SearchCodebase,
        ]
        .into_iter()
        .map(|t| t as i32)
        .collect(),
        ..Default::default()
    });
    request
}

/// The `transfer_shell_command_control_to_user` calls in `task`.
fn transfers(task: &api::Task) -> Vec<&str> {
    task.messages
        .iter()
        .filter_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(api::message::ToolCall {
                tool: Some(api::message::tool_call::Tool::TransferShellCommandControlToUser(t)),
                ..
            })) => Some(t.reason.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_subagent_that_stops_hands_the_command_to_the_user() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());

    // The model says it's done but the command keeps running.
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            vec![
                crate::providers::ProviderEvent::TextDelta("The server is up.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    // The card sits under the model's reply, so it doesn't repeat it.
    assert_eq!(
        transfers(client.task(&subtask_id)),
        vec!["It's still running, and the agent is done with it."]
    );
    assert!(
        !client.subagent_calls()[0].1,
        "the subagent waits for the user"
    );

    // The command finishes while the user has it; the subagent ends with that.
    let transfer_id = client
        .task(&subtask_id)
        .messages
        .iter()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .unwrap();
    let finished = api::request::input::ToolCallResult {
        tool_call_id: transfer_id,
        result: Some(
            api::request::input::tool_call_result::Result::TransferShellCommandControlToUser(
                api::TransferShellCommandControlToUserResult {
                    result: Some(
                        api::transfer_shell_command_control_to_user_result::Result::CommandFinished(
                            api::ShellCommandFinished {
                                output: "stopped".into(),
                                exit_code: 130,
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    };
    let conversation = client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![finished])),
            says_done(),
        )
        .await;
    assert!(
        result_contents(&conversation)
            .last()
            .unwrap()
            .contains("finished while the user had it"),
        "{conversation:#?}"
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
}

#[tokio::test]
async fn without_the_hand_back_tool_a_stopping_subagent_just_ends() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            tool_results_request(history, vec![still_running("tc-1")]),
            says_done(),
        )
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(transfers(&client.tasks[1]).is_empty());
}

/// The tools the provider was offered.
fn tool_names(conversation: &crate::model::Conversation) -> Vec<&str> {
    conversation
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

/// Whether `task` has the user's message `text`.
fn has_user_query(task: &api::Task, text: &str) -> bool {
    task.messages
        .iter()
        .any(|m| matches!(&m.message, Some(api::message::Message::UserQuery(q)) if q.query == text))
}

/// A message typed while the agent follows a command: the client sends it to
/// that command's subagent.
fn message_to_subagent(text: &str) -> api::Request {
    let mut request = offering_transfer(follow_up_request(vec![], text));
    if let Some(api::request::input::Type::UserInputs(inputs)) =
        &mut request.input.as_mut().unwrap().r#type
        && let Some(api::request::input::user_inputs::user_input::Input::UserQuery(query)) =
            &mut inputs.inputs[0].input
    {
        query.intended_agent = api::AgentType::Cli as i32;
    }
    request
}

#[tokio::test]
async fn a_message_to_the_subagent_stays_with_it() {
    let history = vec![
        user_query("reset the config"),
        shell_call("tc-1", "./setup.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user changes their mind while the agent follows the command. The
    // answer goes in the subagent, where the client can ask to approve it.
    let conversation = client
        .turn(
            message_to_subagent("answer n instead"),
            then_done(tool_call(
                "tc-3",
                "write_to_long_running_shell_command",
                json!({ "command_id": "block-7", "input": "n" }),
            )),
        )
        .await;
    assert!(
        user_turns(&conversation)
            .last()
            .unwrap()
            .contains("answer n instead")
    );
    assert!(
        !client.subagent_calls()[0].1,
        "the subagent should keep going"
    );
    assert_eq!(client.task_of_call("tc-3"), subtask_id);
    assert!(has_user_query(client.task(&subtask_id), "answer n instead"));
    // It's offered the agent's tools as well as a subagent's, so neither
    // the tools nor the system prompt change when it starts or ends (#122).
    let tools = tool_names(&conversation);
    assert!(
        tools.contains(&"transfer_shell_command_control_to_user"),
        "{tools:?}"
    );
    assert!(
        tools.contains(&"write_to_long_running_shell_command"),
        "{tools:?}"
    );
    assert!(tools.contains(&"run_shell_command"), "{tools:?}");

    // The script ends; the agent gets its tools back, and what the user said
    // in the subagent stays in the conversation.
    let conversation = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-3", "Cancelled.")],
            )),
            says_done(),
        )
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
    // The same tools as the subagent's (#122). A write from the main
    // conversation, which would wait for an approval nobody can give (#66),
    // is skipped instead.
    let tools = tool_names(&conversation);
    assert!(tools.contains(&"run_shell_command"), "{tools:?}");
    assert!(
        tools.contains(&"write_to_long_running_shell_command"),
        "{tools:?}"
    );
    let mut older = client.without_ended_subtasks();
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&conversation, &later);
    // Without the subtask, its summary keeps what the user said.
    let later = older
        .turn(follow_up_request(vec![], "thanks"), says_done())
        .await;
    let contents = result_contents(&later);
    assert!(
        contents.last().unwrap().contains("User: answer n instead"),
        "{contents:#?}"
    );
}

#[tokio::test]
async fn asking_about_a_running_command_starts_a_subagent_for_it() {
    use api::request::input::user_inputs::user_input::Input;
    let mut client = FakeClient::new(vec![user_query("hi"), agent_text("Hello.")]);

    // The user started a build themselves and asks about it while it runs.
    // The client sends the command with the message, and waits for the
    // server's subtask to replace the one it started.
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    request.input.as_mut().unwrap().r#type = Some(api::request::input::Type::UserInputs(
        api::request::input::UserInputs {
            inputs: vec![api::request::input::user_inputs::UserInput {
                input: Some(Input::CliAgentUserQuery(
                    api::request::input::CliAgentUserQuery {
                        user_query: Some(api::request::input::UserQuery {
                            query: "is it done yet?".into(),
                            intended_agent: api::AgentType::Cli as i32,
                            ..Default::default()
                        }),
                        running_command: Some(api::RunningShellCommand {
                            command: "npm run build".into(),
                            snapshot: Some(api::LongRunningShellCommandSnapshot {
                                output: "Building...".into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            }),
                        }),
                        run_shell_command_tool_call_id: String::new(),
                    },
                )),
            }],
        },
    ));
    let conversation = client
        .turn(
            request,
            then_done(tool_call(
                "tc-1",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let users = user_turns(&conversation);
    let asked = users.last().unwrap();
    assert!(
        asked.contains("The terminal can't run another command"),
        "{users:#?}"
    );
    assert!(asked.contains("npm run build"), "{users:#?}");
    assert!(asked.contains("Building..."), "{users:#?}");
    assert!(asked.contains("block-7"), "{users:#?}");
    assert!(asked.contains("is it done yet?"), "{users:#?}");

    // A subagent follows the command, with the message and the wait in it.
    let subagents = client.subagent_calls();
    assert_eq!(subagents.len(), 1, "{:#?}", client.tasks);
    assert!(matches!(
        &subagents[0].0.metadata,
        Some(api::message::tool_call::subagent::Metadata::Cli(cli)) if cli.command_id == "block-7"
    ));
    let subtask_id = subagents[0].0.task_id.clone();
    assert_eq!(
        client
            .task(&subtask_id)
            .dependencies
            .as_ref()
            .unwrap()
            .parent_task_id,
        "task-1"
    );
    assert!(has_user_query(client.task(&subtask_id), "is it done yet?"));
    assert_eq!(client.task_of_call("tc-1"), subtask_id);

    // The next step still has the question and the command.
    let conversation = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-1", "Built.")],
            )),
            says_done(),
        )
        .await;
    let users = user_turns(&conversation);
    let asked = users.last().unwrap();
    assert!(asked.contains("Building..."), "{users:#?}");
    assert!(asked.contains("is it done yet?"), "{users:#?}");
    // Kept in the subagent call as it read when new (#122).
    assert!(
        asked.contains("The terminal can't run another command"),
        "{users:#?}"
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );

    // And after the subagent ends, the question is still where it was.
    let mut older = client.without_ended_subtasks();
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&conversation, &later);
    // Without the subtask, it's in the subagent's summary.
    let later = older
        .turn(follow_up_request(vec![], "thanks"), says_done())
        .await;
    let contents = result_contents(&later);
    assert!(
        contents.last().unwrap().contains("User: is it done yet?"),
        "{contents:#?}"
    );
}

/// ⌘I on a command the user started: `query` about `command`, which has
/// printed `output` so far.
fn ask_about_running_command(query: &str, command: &str, output: &str) -> api::Request {
    use api::request::input::user_inputs::user_input::Input;
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    request.input.as_mut().unwrap().r#type = Some(api::request::input::Type::UserInputs(
        api::request::input::UserInputs {
            inputs: vec![api::request::input::user_inputs::UserInput {
                input: Some(Input::CliAgentUserQuery(
                    api::request::input::CliAgentUserQuery {
                        user_query: Some(api::request::input::UserQuery {
                            query: query.into(),
                            intended_agent: api::AgentType::Cli as i32,
                            ..Default::default()
                        }),
                        running_command: Some(api::RunningShellCommand {
                            command: command.into(),
                            snapshot: Some(api::LongRunningShellCommandSnapshot {
                                output: output.into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            }),
                        }),
                        run_shell_command_tool_call_id: String::new(),
                    },
                )),
            }],
        },
    ));
    request
}

#[tokio::test]
async fn a_conversation_that_starts_with_a_running_command_keeps_it() {
    // The first thing in the conversation is a question about a command the
    // user started.
    let mut client = FakeClient::new(vec![]);
    client
        .turn(
            ask_about_running_command("is it done yet?", "npm run build", "Building..."),
            then_done(tool_call(
                "tc-1",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let ending = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-1", "Built.")],
            )),
            says_done(),
        )
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );

    // Once the subagent has ended, the conversation reads as it did (#122):
    // it starts with the user's command and the question.
    let mut older = client.without_ended_subtasks();
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&ending, &later);
    let Some(NeutralMsg::User(first)) = later.messages.first() else {
        panic!("expected the user first: {:#?}", later.messages);
    };
    assert!(first.contains("npm run build"), "{first}");
    assert!(first.contains("is it done yet?"), "{first}");

    // Without the subtask, it still starts with the user's command, and the
    // question is in the subagent's summary.
    let conversation = older
        .turn(follow_up_request(vec![], "thanks"), says_done())
        .await;
    let Some(NeutralMsg::User(first)) = conversation.messages.first() else {
        panic!("expected the user first: {:#?}", conversation.messages);
    };
    assert!(first.contains("npm run build"), "{first}");
    assert!(first.contains("Building..."), "{first}");
    let contents = result_contents(&conversation);
    assert!(
        contents.last().unwrap().contains("User: is it done yet?"),
        "{contents:#?}"
    );
}

#[tokio::test]
async fn a_command_that_ends_closes_its_subagent_with_the_result() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            tool_results_request(history, vec![still_running("tc-1")]),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;

    // The command's result and the subagent's end go to the client together,
    // so a stream cut off after the result can't leave the subagent open.
    use futures::StreamExt as _;
    let request = client.send(tool_results_request(
        vec![],
        vec![read_finished("tc-2", "Built.")],
    ));
    let provider = FakeProvider {
        sent: Default::default(),
        reply: says_done(),
    };
    let events: Vec<_> = crate::engine::run_turn_with(&request, |_, _| Box::new(provider))
        .collect()
        .await;
    let batches: Vec<Vec<api::Message>> = events
        .into_iter()
        .filter_map(|event| match event.unwrap().r#type {
            Some(api::response_event::Type::ClientActions(actions)) => Some(
                actions
                    .actions
                    .into_iter()
                    .filter_map(|action| match action.action {
                        Some(api::client_action::Action::AddMessagesToTask(add)) => {
                            Some(add.messages)
                        }
                        _ => None,
                    })
                    .flatten()
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    let is_result = |m: &api::Message, subagent: bool| {
        matches!(&m.message, Some(api::message::Message::ToolCallResult(r))
            if matches!(r.result, Some(api::message::tool_call_result::Result::Subagent(_))) == subagent)
    };
    let batch = batches
        .iter()
        .find(|batch| batch.iter().any(|m| is_result(m, false)))
        .expect("the command's result");
    let recorded = batch.iter().position(|m| is_result(m, false)).unwrap();
    let ended = batch
        .iter()
        .position(|m| is_result(m, true))
        .expect("the subagent's end in the same batch");
    assert!(recorded < ended);
}

#[tokio::test]
async fn a_subagent_that_answers_after_its_tool_call_keeps_waiting_once() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user asks; the model reads first and writes after its call, in the
    // same step. That text goes with the call, so it isn't the answer yet.
    client
        .turn(
            message_to_subagent("how far along is it?"),
            vec![
                tool_call(
                    "tc-3",
                    "read_shell_command_output",
                    json!({ "command_id": "block-7", "wait_seconds": 0 }),
                ),
                crate::providers::ProviderEvent::TextDelta("Checking now.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let says = |text: &str| {
        vec![
            crate::providers::ProviderEvent::TextDelta(text.into()),
            crate::providers::ProviderEvent::Done,
        ]
    };
    let last_call = |client: &FakeClient| match client
        .task(&subtask_id)
        .messages
        .last()
        .and_then(|m| m.message.as_ref())
    {
        Some(api::message::Message::ToolCall(call)) => call.tool_call_id.clone(),
        other => panic!("expected a wait on the command, got {other:#?}"),
    };

    // The answer comes on the next step: the subagent keeps waiting.
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![still_running("tc-3")])),
            says("Still compiling."),
        )
        .await;
    assert!(transfers(client.task(&subtask_id)).is_empty());
    let wait_id = last_call(&client);

    // Answered once: when that wait comes back, the command is handed over.
    client
        .turn_without_model(offering_transfer(tool_results_request(
            vec![],
            vec![still_running(&wait_id)],
        )))
        .await;
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);
}

#[tokio::test]
async fn an_answer_cut_off_by_an_error_still_waits_for_the_real_one() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user asks; the model starts to say it'll check, and the provider
    // fails before its tool call. The client keeps the text.
    let request = client.send(message_to_subagent("how far along is it?"));
    let (actions, _) = run_fake_turn(
        &request,
        vec![
            crate::providers::ProviderEvent::TextDelta("I'll check.".into()),
            crate::providers::ProviderEvent::Error("connection reset".into()),
        ],
    )
    .await;
    client.apply(actions);

    // Picked up again: the model reads the output, then answers.
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![])),
            then_done(tool_call(
                "tc-3",
                "read_shell_command_output",
                json!({ "command_id": "block-7", "wait_seconds": 0 }),
            )),
        )
        .await;
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![still_running("tc-3")])),
            vec![
                crate::providers::ProviderEvent::TextDelta("About halfway.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    assert!(matches!(
        subtask.messages.last().and_then(|m| m.message.as_ref()),
        Some(api::message::Message::ToolCall(call))
            if call.tool_call_id.starts_with(crate::tools::ANSWERED_WAIT_ID_PREFIX)
    ));
}

#[tokio::test]
async fn a_command_handed_back_is_followed_not_handed_over_again() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    let says = |text: &str| {
        vec![
            crate::providers::ProviderEvent::TextDelta(text.into()),
            crate::providers::ProviderEvent::Done,
        ]
    };
    // The model stops while the build runs: the command goes to the user.
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            says("It's building."),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let transfer_id = client
        .task(&subtask_id)
        .messages
        .iter()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(call))
                if matches!(
                    call.tool,
                    Some(api::message::tool_call::Tool::TransferShellCommandControlToUser(_))
                ) =>
            {
                Some(call.tool_call_id.clone())
            }
            _ => None,
        })
        .expect("a hand-over");

    // The user gives it back while it still runs. The client doesn't answer
    // the hand-over; it resumes the conversation. The model acknowledges.
    let conversation = client
        .turn(
            resume_with(Some(build_block(None))),
            says("Got it, I'll keep watching."),
        )
        .await;
    let contents = result_contents(&conversation);
    assert!(
        contents
            .last()
            .unwrap()
            .contains("The user handed the command back to you."),
        "{contents:#?}"
    );
    // The hand-over has its result in the subtask now.
    assert!(client.task(&subtask_id).messages.iter().any(|m| matches!(
        &m.message,
        Some(api::message::Message::ToolCallResult(r)) if r.tool_call_id == transfer_id
    )));
    let subtask = client.task(&subtask_id);
    assert_eq!(transfers(subtask).len(), 1, "{subtask:#?}");
    assert!(matches!(
        subtask.messages.last().and_then(|m| m.message.as_ref()),
        Some(api::message::Message::ToolCall(api::message::ToolCall {
            tool: Some(api::message::tool_call::Tool::ReadShellCommandOutput(_)),
            ..
        }))
    ));
}

#[tokio::test]
async fn a_command_the_user_took_over_and_gave_back_is_followed() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user takes over while the agent waits (the client cancels the wait),
    // then gives the command back: the client resumes the conversation.
    client
        .turn(
            resume_with(Some(build_block(None))),
            vec![
                crate::providers::ProviderEvent::TextDelta("Back on it.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    assert!(matches!(
        subtask.messages.last().and_then(|m| m.message.as_ref()),
        Some(api::message::Message::ToolCall(api::message::ToolCall {
            tool: Some(api::message::tool_call::Tool::ReadShellCommandOutput(_)),
            ..
        }))
    ));
}

/// What the client sends when the user gives a command back, or when it exits
/// while the user has it: a resume with the command's block attached.
fn resume_with(block: Option<api::ExecutedShellCommand>) -> api::Request {
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    let input = request.input.as_mut().unwrap();
    input.r#type = Some(api::request::input::Type::ResumeConversation(
        api::request::input::ResumeConversation {},
    ));
    if let Some(block) = block {
        #[allow(deprecated)] // Still what the client attaches a block as.
        input
            .context
            .get_or_insert_with(Default::default)
            .executed_shell_commands
            .push(block);
    }
    request
}

/// The build's block: still running, or finished with an exit code.
fn build_block(exit_code: Option<i32>) -> api::ExecutedShellCommand {
    api::ExecutedShellCommand {
        command: "./build.sh".into(),
        output: "Build done.".into(),
        command_id: "block-7".into(),
        exit_code: exit_code.unwrap_or_default(),
        finished_ts: exit_code.map(|_| prost_types::Timestamp::default()),
        ..Default::default()
    }
}

/// A build the model handed to the user, with the hand-over still pending.
async fn handed_over_build() -> (FakeClient, String) {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            vec![
                crate::providers::ProviderEvent::TextDelta("It's building.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);
    (client, subtask_id)
}

#[tokio::test]
async fn a_command_that_exits_while_the_user_has_it_ends_its_subagent() {
    let (mut client, subtask_id) = handed_over_build().await;

    // The build exits while the user has it: the client resumes with its block.
    let conversation = client
        .turn(resume_with(Some(build_block(Some(0)))), says_done())
        .await;
    let contents = result_contents(&conversation);
    assert!(
        contents
            .iter()
            .any(|content| content.contains("The command finished while the user had it.")),
        "{contents:#?}"
    );
    assert!(
        !contents
            .iter()
            .any(|content| content.contains("handed the command back")),
        "{contents:#?}"
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);

    // Later requests repeat it, the hand-over's result in the subtask (#122).
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&conversation, &later);
}

#[tokio::test]
async fn a_command_the_user_took_over_and_ended_closes_its_subagent() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;

    // The user takes over while the agent waits (the client cancels the wait)
    // and stops the build: the client resumes with the finished block.
    let conversation = client
        .turn(resume_with(Some(build_block(Some(130)))), says_done())
        .await;
    let contents = result_contents(&conversation);
    assert!(contents.last().unwrap().contains("130"), "{contents:#?}");
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
}

#[tokio::test]
async fn a_resume_without_the_command_is_not_a_hand_back() {
    let (mut client, subtask_id) = handed_over_build().await;

    // A resume after an error, or the Resume button: no block attached.
    let conversation = client.turn(resume_with(None), says_done()).await;
    let contents = result_contents(&conversation);
    assert!(
        !contents
            .iter()
            .any(|content| content.contains("handed the command back")),
        "{contents:#?}"
    );
    assert!(
        !client
            .task(&subtask_id)
            .messages
            .iter()
            .any(|m| matches!(&m.message, Some(api::message::Message::ToolCallResult(_)))),
        "the hand-over is still the user's: {:#?}",
        client.task(&subtask_id)
    );
    // Nothing came back, so a reply with nothing more to do hands it over again.
    assert_eq!(transfers(client.task(&subtask_id)).len(), 2);
}

#[tokio::test]
async fn a_command_that_exits_with_no_call_to_answer_still_closes_its_subagent() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    // The wait returns and the provider fails before the model replies: the
    // subagent's latest call has its result.
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![still_running("tc-2")])),
            vec![crate::providers::ProviderEvent::Error(
                "connection reset".into(),
            )],
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user takes over and stops the build.
    let conversation = client
        .turn(resume_with(Some(build_block(Some(130)))), says_done())
        .await;
    assert!(
        matches!(conversation.messages.last(), Some(crate::model::NeutralMsg::User(text))
            if text.contains("The command finished while the user had it.") && text.contains("130")),
        "{:#?}",
        conversation.messages.last()
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
    assert!(transfers(client.task(&subtask_id)).is_empty());

    // Later requests tell the model how it ended where this one did, after
    // the subtask, though no call in it was answered with it (#122).
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&conversation, &later);
}

#[tokio::test]
async fn a_read_of_another_command_isnt_answered_with_this_ones_end() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    // The subagent reads an earlier command, not the build it follows.
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-3" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let read_id = client.id("tc-2");

    // The build exits while the user has it.
    client
        .turn(resume_with(Some(build_block(Some(0)))), says_done())
        .await;
    assert!(
        !client.task(&subtask_id).messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::ToolCallResult(r)) if r.tool_call_id == read_id
        )),
        "{:#?}",
        client.task(&subtask_id)
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
}

#[tokio::test]
async fn a_hand_back_that_fails_ends_the_subagent() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            vec![
                crate::providers::ProviderEvent::TextDelta("The server is up.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let transfer_id = client
        .task(&subtask_id)
        .messages
        .iter()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .unwrap();

    // The command is gone by the time the client hands it over.
    let gone = api::request::input::ToolCallResult {
        tool_call_id: transfer_id,
        result: Some(
            api::request::input::tool_call_result::Result::TransferShellCommandControlToUser(
                api::TransferShellCommandControlToUserResult {
                    result: Some(
                        api::transfer_shell_command_control_to_user_result::Result::Error(
                            api::ShellCommandError {
                                r#type: Some(api::shell_command_error::Type::CommandNotFound(())),
                            },
                        ),
                    ),
                },
            ),
        ),
    };
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![gone])),
            says_done(),
        )
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);
}

#[tokio::test]
async fn a_subagent_call_that_cant_be_used_leaves_a_note_and_keeps_waiting() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    // The subagent tries to run another command, which it isn't offered.
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "run_shell_command",
                json!({ "command": "curl localhost:3000" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let subtask = client.task(&subtask_id);
    // The note is in the subagent's reply, and it waits for the command
    // instead of handing it over.
    assert!(
        subtask.messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::AgentOutput(o)) if o.text.contains("Skipped a `run_shell_command` call")
        )),
        "{subtask:#?}"
    );
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    assert!(
        subtask.messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::ToolCall(api::message::ToolCall {
                tool: Some(api::message::tool_call::Tool::ReadShellCommandOutput(r)),
                ..
            })) if r.command_id == "block-7"
        )),
        "{subtask:#?}"
    );
    assert!(!client.subagent_calls()[0].1);
}

#[tokio::test]
async fn a_second_skipped_call_in_a_row_hands_the_command_over() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    let run_curl = |id: &str| {
        then_done(tool_call(
            id,
            "run_shell_command",
            json!({ "command": "curl localhost:3000" }),
        ))
    };
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            run_curl("tc-2"),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    // The engine's wait after the first skip.
    let wait_id = |client: &FakeClient| {
        client
            .task(&subtask_id)
            .messages
            .iter()
            .rev()
            .find_map(|m| match &m.message {
                Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
                _ => None,
            })
            .unwrap()
    };
    let first_wait = wait_id(&client);
    assert!(
        first_wait.starts_with(crate::tools::SKIPPED_WAIT_ID_PREFIX),
        "{first_wait}"
    );
    assert!(transfers(client.task(&subtask_id)).is_empty());

    // The wait returns with the command still running, and the model tries
    // the same call again: the command goes to the user.
    client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![still_running(&first_wait)],
            )),
            run_curl("tc-3"),
        )
        .await;
    let subtask = client.task(&subtask_id);
    assert_eq!(transfers(subtask).len(), 1, "{subtask:#?}");
    assert!(!client.subagent_calls()[0].1);
}

#[tokio::test]
async fn a_message_or_a_hand_back_after_a_skipped_call_starts_the_count_again() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    let run_curl = |id: &str| {
        then_done(tool_call(
            id,
            "run_shell_command",
            json!({ "command": "curl localhost:3000" }),
        ))
    };
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            run_curl("tc-2"),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let waits_after_a_skip = |client: &FakeClient| {
        matches!(
            client.task(&subtask_id).messages.last().and_then(|m| m.message.as_ref()),
            Some(api::message::Message::ToolCall(call))
                if call.tool_call_id.starts_with(crate::tools::SKIPPED_WAIT_ID_PREFIX)
        )
    };
    assert!(waits_after_a_skip(&client));

    // The user writes to the subagent; the model's next call is skipped too,
    // but it's the first since the message, so the agent keeps waiting.
    client
        .turn(message_to_subagent("try curl"), run_curl("tc-3"))
        .await;
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    assert!(!client.subagent_calls()[0].1);
    assert!(waits_after_a_skip(&client), "{subtask:#?}");

    // The same after the user takes the command over and gives it back.
    client
        .turn(resume_with(Some(build_block(None))), run_curl("tc-4"))
        .await;
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    assert!(!client.subagent_calls()[0].1);
    assert!(waits_after_a_skip(&client), "{subtask:#?}");
}

#[tokio::test]
async fn the_prompt_is_the_same_for_the_agent_and_its_subagent() {
    // #122: the system prompt and the tools stay the same when a subagent
    // starts and when the agent takes the conversation back.
    const HAND_OVER: &str = "hand it to them with `transfer_shell_command_control_to_user`";
    const ONE_AT_A_TIME: &str = "The terminal runs one command at a time.";
    let history = vec![user_query("disk usage?"), shell_call("tc-1", "du -sh .")];
    let mut client = FakeClient::new(history.clone());
    let following = client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            says_done(),
        )
        .await;
    assert!(
        following.system_prompt.contains(ONE_AT_A_TIME),
        "{}",
        following.system_prompt
    );
    assert!(
        following.system_prompt.contains(HAND_OVER),
        "{}",
        following.system_prompt
    );
    // It says what works while following a command.
    assert!(
        following.system_prompt.contains(
            "While you follow one, you can use only `read_files`, `search_codebase`, `grep`, \
             `file_glob`, `read_shell_command_output`, `write_to_long_running_shell_command`, \
             `transfer_shell_command_control_to_user`; other calls are skipped. \
             `write_to_long_running_shell_command`, `transfer_shell_command_control_to_user` \
             work only then."
        ),
        "{}",
        following.system_prompt
    );

    let agent = client
        .turn(
            offering_transfer(follow_up_request(vec![], "never mind")),
            says_done(),
        )
        .await;
    assert_eq!(agent.system_prompt, following.system_prompt);
    assert_eq!(tool_names(&agent), tool_names(&following));
}

/// The agent can't type into a running command, but the subagent that follows
/// it can, so the agent isn't told to avoid commands that ask for input.
#[tokio::test]
async fn the_agent_is_told_a_command_that_asks_for_input_can_be_answered() {
    const FINE_TO_RUN: &str =
        "A command that waits for input (a prompt, a password) is fine to run";
    const CANT_TYPE: &str = "you can't type into it";
    let mut client = FakeClient::new(vec![]);
    let conversation = client
        .turn(
            offering_transfer(follow_up_request(vec![], "run the installer")),
            says_done(),
        )
        .await;
    let prompt = &conversation.system_prompt;
    assert!(prompt.contains(FINE_TO_RUN), "{prompt}");
    assert!(!prompt.contains(CANT_TYPE), "{prompt}");

    // A client whose subagents can't write either: the agent asks the user.
    let mut request = offering_transfer(follow_up_request(vec![], "run the installer"));
    let settings = request.settings.as_mut().unwrap();
    let write = api::ToolType::WriteToLongRunningShellCommand as i32;
    settings
        .supported_cli_agent_tools
        .retain(|tool| *tool != write);
    let conversation = client.turn(request, says_done()).await;
    let prompt = &conversation.system_prompt;
    assert!(prompt.contains(CANT_TYPE), "{prompt}");
    assert!(!prompt.contains(FINE_TO_RUN), "{prompt}");
}

#[tokio::test]
async fn after_answering_the_user_the_subagent_keeps_following_the_command() {
    let history = vec![
        user_query("run the build and tell me when it's done"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user asks how it's going; the agent answers in text only.
    client
        .turn(
            message_to_subagent("how far along is it?"),
            vec![
                crate::providers::ProviderEvent::TextDelta(
                    "Still compiling. I'll tell you when it's done.".into(),
                ),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;

    // It goes back to waiting for the build instead of handing it over.
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    // A new wait, right after the answer.
    let wait = match subtask.messages.last().and_then(|m| m.message.as_ref()) {
        Some(api::message::Message::ToolCall(api::message::ToolCall {
            tool_call_id,
            tool: Some(api::message::tool_call::Tool::ReadShellCommandOutput(read)),
        })) => (tool_call_id.clone(), read.clone()),
        other => panic!("expected a wait on the command, got {other:#?}"),
    };
    assert_ne!(wait.0, client.id("tc-2"));
    assert_eq!(wait.1.command_id, "block-7");
    assert!(matches!(
        wait.1.delay,
        Some(api::message::tool_call::read_shell_command_output::Delay::OnCompletion(()))
    ));
    assert!(
        !client.subagent_calls()[0].1,
        "the subagent should keep going"
    );

    // When the build finishes, the agent reports it.
    client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished(&wait.0, "Build finished.")],
            )),
            says_done(),
        )
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    assert!(client.reply_is_in_root(), "{:#?}", client.tasks);
}

#[tokio::test]
async fn once_answered_a_command_still_running_is_handed_over_without_the_model() {
    let history = vec![
        user_query("start the dev server"),
        shell_call("tc-1", "./serve.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    client
        .turn(
            message_to_subagent("is it up?"),
            vec![
                crate::providers::ProviderEvent::TextDelta("Yes, it's serving.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let wait_id = match client
        .task(&subtask_id)
        .messages
        .last()
        .and_then(|m| m.message.as_ref())
    {
        Some(api::message::Message::ToolCall(call)) => call.tool_call_id.clone(),
        other => panic!("expected a wait on the command, got {other:#?}"),
    };

    // The wait comes back (the client caps it at two minutes) with the server
    // still running: nothing for the model to do, so it isn't run.
    client
        .turn_without_model(offering_transfer(tool_results_request(
            vec![],
            vec![still_running(&wait_id)],
        )))
        .await;
    let subtask = client.task(&subtask_id);
    assert!(
        subtask.messages.iter().any(|m| matches!(&m.message,
            Some(api::message::Message::ToolCallResult(result)) if result.tool_call_id == wait_id)),
        "the wait's result should be recorded: {subtask:#?}"
    );
    assert_eq!(transfers(subtask).len(), 1, "{subtask:#?}");
}

#[tokio::test]
async fn a_subagent_that_looks_first_still_answers_the_user_and_keeps_waiting() {
    let history = vec![
        user_query("run the build and tell me when it's done"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // The user asks; the agent says it'll check, and checks the output first.
    client
        .turn(
            message_to_subagent("how far along is it?"),
            vec![
                crate::providers::ProviderEvent::TextDelta("Let me check.".into()),
                tool_call(
                    "tc-3",
                    "read_shell_command_output",
                    json!({ "command_id": "block-7", "wait_seconds": 0 }),
                ),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let snapshot = api::request::input::ToolCallResult {
        tool_call_id: "tc-3".into(),
        result: Some(
            api::request::input::tool_call_result::Result::ReadShellCommandOutput(
                api::ReadShellCommandOutputResult {
                    command: "./build.sh".into(),
                    result: Some(
                        api::read_shell_command_output_result::Result::LongRunningCommandSnapshot(
                            api::LongRunningShellCommandSnapshot {
                                output: "  Compiling ui...".into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    };

    // Then answers, on the next step: it goes back to waiting, not handing over.
    client
        .turn(
            offering_transfer(tool_results_request(vec![], vec![snapshot])),
            vec![
                crate::providers::ProviderEvent::TextDelta("It's compiling the UI.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask = client.task(&subtask_id);
    assert!(transfers(subtask).is_empty(), "{subtask:#?}");
    let wait_id = match subtask.messages.last().and_then(|m| m.message.as_ref()) {
        Some(api::message::Message::ToolCall(api::message::ToolCall {
            tool_call_id,
            tool: Some(api::message::tool_call::Tool::ReadShellCommandOutput(_)),
        })) => tool_call_id.clone(),
        other => panic!("expected a wait on the command, got {other:#?}"),
    };

    // The answer stands: when that wait comes back with the command still
    // running, the command is handed over without running the model.
    let still = api::request::input::ToolCallResult {
        tool_call_id: wait_id,
        result: Some(
            api::request::input::tool_call_result::Result::ReadShellCommandOutput(
                api::ReadShellCommandOutputResult {
                    command: "./build.sh".into(),
                    result: Some(
                        api::read_shell_command_output_result::Result::LongRunningCommandSnapshot(
                            api::LongRunningShellCommandSnapshot {
                                output: "  Packaging...".into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ),
        ),
    };
    client
        .turn_without_model(offering_transfer(tool_results_request(vec![], vec![still])))
        .await;
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);
}

#[tokio::test]
async fn a_blank_reply_to_the_user_hands_the_command_over() {
    let history = vec![
        user_query("start the server"),
        shell_call("tc-1", "npm start"),
    ];
    let mut client = FakeClient::new(history.clone());
    client
        .turn(
            offering_transfer(tool_results_request(history, vec![still_running("tc-1")])),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    // Nothing comes back for the user's message: don't wait on the command
    // for an answer that isn't coming.
    client
        .turn(
            message_to_subagent("is it up?"),
            vec![crate::providers::ProviderEvent::Done],
        )
        .await;
    assert_eq!(transfers(client.task(&subtask_id)).len(), 1);
}

#[tokio::test]
async fn reading_a_command_that_is_gone_keeps_following_this_one() {
    let history = vec![user_query("disk usage?"), shell_call("tc-1", "du -sh .")];
    let mut client = FakeClient::new(history.clone());
    // The subagent follows block-7 but reads a command_id that isn't running.
    client
        .turn(
            tool_results_request(history, vec![still_running("tc-1")]),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-9" }),
            )),
        )
        .await;
    let gone = api::request::input::ToolCallResult {
        tool_call_id: "tc-2".into(),
        result: Some(
            api::request::input::tool_call_result::Result::ReadShellCommandOutput(
                api::ReadShellCommandOutputResult {
                    result: Some(api::read_shell_command_output_result::Result::Error(
                        api::ShellCommandError {
                            r#type: Some(api::shell_command_error::Type::CommandNotFound(())),
                        },
                    )),
                    ..Default::default()
                },
            ),
        ),
    };
    client
        .turn(
            tool_results_request(vec![], vec![gone]),
            then_done(tool_call(
                "tc-3",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert!(
        !client.subagent_calls()[0].1,
        "the subagent for block-7 should keep going"
    );
    assert_eq!(
        client.task_of_call("tc-3"),
        client.subagent_calls()[0].0.task_id
    );
}

#[tokio::test]
async fn without_the_hand_back_tool_a_subagent_ends_with_what_was_said() {
    let history = vec![
        user_query("run the build"),
        shell_call("tc-1", "./build.sh"),
    ];
    let mut client = FakeClient::new(history.clone());
    // A client that doesn't offer the hand-back tool.
    let no_transfer = |mut request: api::Request| {
        request.settings = None;
        request
    };
    client
        .turn(
            tool_results_request(history, vec![still_running("tc-1")]),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    client
        .turn(
            no_transfer(message_to_subagent("how far along is it?")),
            vec![
                crate::providers::ProviderEvent::TextDelta("Halfway.".into()),
                crate::providers::ProviderEvent::Done,
            ],
        )
        .await;
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let wait_id = match client
        .task(&subtask_id)
        .messages
        .last()
        .and_then(|m| m.message.as_ref())
    {
        Some(api::message::Message::ToolCall(call)) => call.tool_call_id.clone(),
        other => panic!("expected a wait, got {other:#?}"),
    };
    let still = api::request::input::ToolCallResult {
        tool_call_id: wait_id,
        ..write_still_running("", "Packaging...")
    };
    // The wait comes back with the build still running: the subagent ends
    // without running the model.
    client
        .turn_without_model(tool_results_request(vec![], vec![still]))
        .await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    let ended = client.tasks[0]
        .messages
        .iter()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCallResult(api::message::ToolCallResult {
                result: Some(api::message::tool_call_result::Result::Subagent(s)),
                ..
            })) => Some(s.payload.clone()),
            _ => None,
        })
        .unwrap();
    assert!(ended.contains("User: how far along is it?"), "{ended}");
    assert!(ended.contains("You: Halfway."), "{ended}");
}

// ---- read_files results (#63) ----

#[test]
fn read_files_results_show_the_files_contents() {
    use api::any_file_content::Content;
    use api::read_files_result::{AnyFilesSuccess, Result as R};
    let result = api::request::input::ToolCallResult {
        tool_call_id: "tc-1".into(),
        result: Some(api::request::input::tool_call_result::Result::ReadFiles(
            api::ReadFilesResult {
                result: Some(R::AnyFilesSuccess(AnyFilesSuccess {
                    files: vec![
                        api::AnyFileContent {
                            content: Some(Content::TextContent(api::FileContent {
                                file_path: "build.sh".into(),
                                content: "#!/bin/sh\ncargo build\n".into(),
                                line_range: None,
                            })),
                        },
                        api::AnyFileContent {
                            content: Some(Content::BinaryContent(api::BinaryFileContent {
                                file_path: "logo.png".into(),
                                data: vec![0x89, b'P', b'N', b'G'],
                            })),
                        },
                    ],
                })),
            },
        )),
    };

    let decoded = crate::tools::decode_input_result(&result);

    assert!(
        decoded.content.contains("===== build.sh ====="),
        "{}",
        decoded.content
    );
    assert!(
        decoded.content.contains("cargo build"),
        "{}",
        decoded.content
    );
    assert!(decoded.content.contains("logo.png"), "{}", decoded.content);
    assert!(
        decoded.content.contains("binary file, 4 bytes"),
        "{}",
        decoded.content
    );
    assert!(!decoded.is_error);
}

// ---- reasoning: shown, kept in the task, replayed ----

/// Applies the engine's actions to a task's `messages` the way the client
/// does (`app/src/ai/agent/task.rs`).
fn apply_actions(actions: &[api::client_action::Action], messages: &mut Vec<api::Message>) {
    use api::client_action::Action;
    use uncaged_agent_api::field_mask;
    for action in actions {
        let (message, mask, merge): (_, _, fn(_, _, _) -> _) = match action {
            Action::AddMessagesToTask(add) => {
                messages.extend(add.messages.iter().cloned());
                continue;
            }
            Action::AppendToMessageContent(append) => {
                (&append.message, &append.mask, field_mask::append)
            }
            Action::UpdateTaskMessage(update) => {
                (&update.message, &update.mask, field_mask::update)
            }
            _ => continue,
        };
        let (Some(message), Some(mask)) = (message, mask) else {
            panic!("an update without a message or mask: {action:?}");
        };
        let existing = messages
            .iter_mut()
            .find(|existing| existing.id == message.id)
            .expect("the updated message was added first");
        *existing = merge(existing, message, mask).unwrap();
    }
}

fn anthropic_thinking(signature: &str) -> crate::reasoning::ReasoningReplay {
    use crate::reasoning::{ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire};
    ReasoningReplay {
        origin: ReasoningOrigin::new(
            ReasoningWire::Anthropic,
            "https://api.anthropic.com",
            "claude-opus-5-5",
        ),
        payload: ReasoningPayload::AnthropicThinking {
            signature: signature.into(),
        },
    }
}

/// The reasoning messages in `messages`.
fn reasoning_messages(messages: &[api::Message]) -> Vec<&api::Message> {
    messages
        .iter()
        .filter(|m| matches!(m.message, Some(api::message::Message::AgentReasoning(_))))
        .collect()
}

#[tokio::test]
async fn reasoning_is_shown_kept_in_the_task_and_replayed_with_its_tool_call() {
    use prost::Message as _;

    use crate::providers::ProviderEvent;

    let replay = anthropic_thinking("EqQBCgIYAhIM1gbcDa9GJwZA");
    let reply = vec![
        ProviderEvent::ReasoningDelta("Let me ".into()),
        ProviderEvent::ReasoningDelta("look – first.".into()),
        ProviderEvent::ReasoningEnd(Some(replay.clone())),
        ProviderEvent::TextDelta("Listing.".into()),
        ProviderEvent::ToolCall {
            id: "toolu_1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "ls" }),
        },
        ProviderEvent::Done,
    ];
    let mut task = vec![user_query("list files")];
    let (actions, _) = run_fake_turn(&follow_up_request(task.clone(), "list files"), reply).await;

    // The reasoning streams into its own message, ahead of the reply.
    let added: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            api::client_action::Action::AddMessagesToTask(add) => add.messages[0].message.as_ref(),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            added[..],
            [
                api::message::Message::UserQuery(_),
                api::message::Message::AgentReasoning(r),
                api::message::Message::AgentOutput(_),
                api::message::Message::ToolCall(_),
            ] if r.reasoning == "Let me "
        ),
        "{actions:#?}"
    );
    assert!(
        actions.iter().any(|action| matches!(
            action,
            api::client_action::Action::AppendToMessageContent(_)
        )),
        "{actions:#?}"
    );
    apply_actions(&actions, &mut task);
    let shown = reasoning_messages(&task);
    assert_eq!(shown.len(), 1, "{task:#?}");
    let Some(api::message::Message::AgentReasoning(reasoning)) = &shown[0].message else {
        unreachable!();
    };
    assert_eq!(reasoning.reasoning, "Let me look – first.");
    assert!(reasoning.finished_duration.is_some());
    assert_eq!(shown[0].server_message_data, replay.to_server_data());
    assert!(!shown[0].request_id.is_empty());

    // The client stores the task encoded; the replay data survives a restore.
    let stored = api::Task {
        id: "task-1".into(),
        messages: task,
        ..Default::default()
    }
    .encode_to_vec();
    let restored = api::Task::decode(stored.as_slice()).unwrap().messages;

    // The tool's result comes back: the thinking goes with the tool call.
    let next = tool_results_request(restored, vec![shell_result("toolu_1", "a.txt")]);
    let (_, conversation) = run_fake_turn(&next, says_done()).await;
    assert_tool_calls_answered(&conversation.messages);
    let Some(NeutralMsg::Assistant(turn)) = conversation
        .messages
        .iter()
        .find(|m| matches!(m, NeutralMsg::Assistant(_)))
    else {
        panic!("no assistant turn: {:#?}", conversation.messages);
    };
    assert_eq!(turn.text(), "Listing.");
    assert_eq!(turn.tool_uses().next().unwrap().id, "toolu_1");
    assert_eq!(
        turn.reasoning().collect::<Vec<_>>(),
        vec![&crate::reasoning::Reasoning {
            text: "Let me look – first.".into(),
            replay,
        }]
    );
    assert!(
        matches!(turn.parts[0], crate::model::AssistantPart::Reasoning(_)),
        "the thinking came first: {turn:#?}"
    );
}

#[tokio::test]
async fn a_block_without_text_still_carries_its_replay_data() {
    use crate::providers::ProviderEvent;

    let replay = anthropic_thinking("EqQBomitted");
    let reply = vec![
        ProviderEvent::ReasoningEnd(Some(replay.clone())),
        ProviderEvent::TextDelta("Hi.".into()),
        ProviderEvent::Done,
    ];
    let mut task = vec![user_query("hello")];
    let (actions, _) = run_fake_turn(&follow_up_request(task.clone(), "hello"), reply).await;
    apply_actions(&actions, &mut task);

    let shown = reasoning_messages(&task);
    assert_eq!(shown.len(), 1, "{task:#?}");
    assert_eq!(shown[0].server_message_data, replay.to_server_data());

    task.push(user_query("again"));
    let (_, conversation) = run_fake_turn(&follow_up_request(task, "again"), says_done()).await;
    let replayed: Vec<_> = conversation
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::Assistant(turn) => Some(turn),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => None,
        })
        .flat_map(|turn| turn.reasoning())
        .collect();
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].text, "");
    assert_eq!(replayed[0].replay, replay);
}

#[tokio::test]
async fn an_unfinished_block_is_shown_finished_but_not_replayed() {
    use crate::providers::ProviderEvent;

    let reply = vec![
        ProviderEvent::ReasoningDelta("Hmm".into()),
        ProviderEvent::TextDelta("Hi.".into()),
        ProviderEvent::Done,
    ];
    let mut task = vec![user_query("hello")];
    let (actions, _) = run_fake_turn(&follow_up_request(task.clone(), "hello"), reply).await;
    apply_actions(&actions, &mut task);

    let shown = reasoning_messages(&task);
    assert_eq!(shown.len(), 1, "{task:#?}");
    let Some(api::message::Message::AgentReasoning(reasoning)) = &shown[0].message else {
        unreachable!();
    };
    assert!(reasoning.finished_duration.is_some());
    assert!(shown[0].server_message_data.is_empty());

    task.push(user_query("again"));
    let (_, conversation) = run_fake_turn(&follow_up_request(task, "again"), says_done()).await;
    assert!(
        conversation.messages.iter().all(|m| match m {
            NeutralMsg::Assistant(turn) => turn.reasoning().next().is_none(),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => true,
        }),
        "{:#?}",
        conversation.messages
    );
}

// ---- what was sent before stays the same (#122) ----

/// Asserts `later` sends everything `earlier` sent, unchanged: the system
/// prompt, the tools and every message. Anthropic binds thinking blocks to
/// all of them, and prompt caches stop at the first change (#121, #122).
fn assert_repeats(earlier: &crate::model::Conversation, later: &crate::model::Conversation) {
    assert_eq!(
        later.system_prompt, earlier.system_prompt,
        "the system prompt"
    );
    assert_eq!(
        format!("{:?}", later.tools),
        format!("{:?}", earlier.tools),
        "the tools"
    );
    let sent = earlier.messages.len();
    assert!(later.messages.len() >= sent, "{:#?}", later.messages);
    assert_eq!(
        format!("{:#?}", &later.messages[..sent]),
        format!("{:#?}", earlier.messages),
        "the messages sent before"
    );
}

/// A `run_shell_command` result for a build still running, with `lines`
/// lines of output.
fn build_still_running(id: &str, lines: usize) -> api::request::input::ToolCallResult {
    let output = (1..=lines)
        .map(|line| format!("compiling {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    api::request::input::ToolCallResult {
        tool_call_id: id.into(),
        result: Some(
            api::request::input::tool_call_result::Result::RunShellCommand(
                api::RunShellCommandResult {
                    command: "./build.sh".into(),
                    result: Some(
                        api::run_shell_command_result::Result::LongRunningCommandSnapshot(
                            api::LongRunningShellCommandSnapshot {
                                output,
                                command_id: "block-7".into(),
                                ..Default::default()
                            },
                        ),
                    ),
                    ..Default::default()
                },
            ),
        ),
    }
}

#[tokio::test]
async fn following_a_running_command_changes_nothing_sent_before() {
    // #122 1 and 2: a subagent starting changed the tools and the system
    // prompt, and a running command's result read differently from history.
    let mut client = FakeClient::new(vec![]);
    let asked = client
        .turn(
            offering_transfer(follow_up_request(vec![], "run the build")),
            then_done(tool_call(
                "tc-1",
                "run_shell_command",
                json!({ "command": "./build.sh" }),
            )),
        )
        .await;

    // The build is still running: a subagent follows it.
    let following = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![build_still_running("tc-1", 150)],
            )),
            then_done(tool_call(
                "tc-2",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert_eq!(client.subagent_calls().len(), 1);
    assert_repeats(&asked, &following);
    let contents = result_contents(&following);
    let snapshot = contents.last().unwrap();
    assert!(
        snapshot.contains("Its output so far (the last 100 of 150 lines):\ncompiling 51\n"),
        "{snapshot}"
    );
    assert!(!snapshot.contains("compiling 50\n"), "{snapshot}");
    assert!(
        snapshot.contains("The terminal can't run another command"),
        "{snapshot}"
    );

    // It finishes: the snapshot reads from the subtask as it did when new.
    let finished = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-2", "Built.")],
            )),
            says_done(),
        )
        .await;
    assert_repeats(&following, &finished);
}

#[tokio::test]
async fn a_call_that_works_only_in_a_subagent_is_skipped_with_why() {
    let request = offering_transfer(follow_up_request(vec![], "answer y"));
    let (actions, _) = run_fake_turn(
        &request,
        then_done(tool_call(
            "tc-1",
            "write_to_long_running_shell_command",
            json!({ "command_id": "block-7", "input": "y" }),
        )),
    )
    .await;
    let mut task = Vec::new();
    apply_actions(&actions, &mut task);
    let said: Vec<_> = task
        .iter()
        .filter_map(|m| match &m.message {
            Some(api::message::Message::AgentOutput(output)) => Some(output.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        said,
        [
            "(Skipped a `write_to_long_running_shell_command` call: it works only while you \
          follow a running command.)"
        ]
    );
    assert!(
        !task
            .iter()
            .any(|m| matches!(m.message, Some(api::message::Message::ToolCall(_)))),
        "{task:#?}"
    );
}

/// The user's `query` about the build running in their terminal, with its
/// output so far.
fn question_about_build(query: &str, output: &str) -> api::Request {
    use api::request::input::user_inputs::user_input::Input;
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    request.input.as_mut().unwrap().r#type = Some(api::request::input::Type::UserInputs(
        api::request::input::UserInputs {
            inputs: vec![api::request::input::user_inputs::UserInput {
                input: Some(Input::CliAgentUserQuery(
                    api::request::input::CliAgentUserQuery {
                        user_query: Some(api::request::input::UserQuery {
                            query: query.into(),
                            intended_agent: api::AgentType::Cli as i32,
                            ..Default::default()
                        }),
                        running_command: Some(api::RunningShellCommand {
                            command: "npm run build".into(),
                            snapshot: Some(api::LongRunningShellCommandSnapshot {
                                output: output.into(),
                                command_id: "block-7".into(),
                                ..Default::default()
                            }),
                        }),
                        run_shell_command_tool_call_id: String::new(),
                    },
                )),
            }],
        },
    ));
    request
}

#[tokio::test]
async fn a_question_about_a_running_command_reads_the_same_later() {
    // #122 1 and 6: the brief was shorter from history, and came before the
    // note and the attachments instead of after them.
    let mut client = FakeClient::new(vec![
        user_query_in("hi", context_in("/work/a", "main", "Rule A.", "")),
        agent_text("Hello."),
    ]);
    let mut request = question_about_build("is it done yet?", "Building...");
    request.input.as_mut().unwrap().context =
        Some(context_in("/work/b", "main", "Rule A.", "fn main() {}"));
    let asked = client
        .turn(
            request,
            then_done(tool_call(
                "tc-1",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let users = user_turns(&asked);
    let turn = users.last().unwrap();
    let at = |part: &str| {
        turn.find(part)
            .unwrap_or_else(|| panic!("no {part:?} in {turn}"))
    };
    assert!(at("The user is asking about this command") < at("[Environment now]"));
    assert!(at("[Environment now]") < at("[Attached selection]"));
    assert!(at("[Attached selection]") < at("is it done yet?"));
    assert!(
        turn.contains("The terminal can't run another command"),
        "{turn}"
    );

    let answered = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-1", "Built.")],
            )),
            says_done(),
        )
        .await;
    assert_repeats(&asked, &answered);
}

#[tokio::test]
async fn a_question_about_a_command_already_followed_keeps_its_fresh_output() {
    // The subagent following the command has older output: the question's
    // snapshot is the news. It's kept with the query, so later requests send
    // it where this one did, and the subagent's summary keeps it once it ends.
    let mut client = FakeClient::new(vec![user_query("hi"), agent_text("Hello.")]);
    client
        .turn(
            question_about_build("is it done yet?", "Building..."),
            says_done(),
        )
        .await;
    assert_eq!(client.subagent_calls().len(), 1);
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();

    let asked = client
        .turn(
            question_about_build("and now?", "Error: disk full"),
            then_done(tool_call(
                "tc-1",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert_eq!(client.subagent_calls().len(), 1, "{:#?}", client.tasks);
    let users = user_turns(&asked);
    let turn = users.last().unwrap();
    assert!(
        turn.starts_with("The user is asking about this command") && turn.ends_with("and now?"),
        "{turn}"
    );
    assert!(turn.contains("Error: disk full"), "{turn}");
    assert!(
        client.task(&subtask_id).messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::UserQuery(query))
                if query.query == "and now?"
                    && query.referenced_attachments.is_empty()
                    && m.server_message_data.contains("Error: disk full")
        )),
        "{:#?}",
        client.tasks
    );

    let read = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-1", "Failed.")],
            )),
            says_done(),
        )
        .await;
    assert_repeats(&asked, &read);
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );

    // Later requests repeat it (#122).
    let mut older = client.without_ended_subtasks();
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&read, &later);

    // Without the subtask, the subagent's summary keeps the output the user
    // asked about.
    let later = older
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    let contents = result_contents(&later);
    assert!(
        contents
            .iter()
            .any(|content| content.contains("User attached:\n")
                && content.contains("Error: disk full")
                && content.contains("User: and now?")),
        "{contents:#?}"
    );
}

#[tokio::test]
async fn a_hand_backs_attached_block_stays_in_the_conversation() {
    // #122 3: a resume has no user query to keep its attachments with.
    let (mut client, subtask_id) = handed_over_build().await;
    let handed_back = client
        .turn(
            resume_with(Some(build_block(None))),
            then_done(tool_call(
                "tc-5",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    assert!(
        user_turns(&handed_back)
            .last()
            .unwrap()
            .contains("[Attached terminal block]\n$ ./build.sh\nBuild done."),
        "{:#?}",
        handed_back.messages
    );
    // Kept as a resume the client doesn't show.
    assert!(
        client.task(&subtask_id).messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::SystemQuery(
                api::message::SystemQuery {
                    r#type: Some(api::message::system_query::Type::ResumeConversation(_)),
                    context: Some(_),
                }
            ))
        )),
        "{:#?}",
        client.tasks
    );

    let next = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-5", "Build done.")],
            )),
            says_done(),
        )
        .await;
    assert_repeats(&handed_back, &next);

    // The build is done and the subagent has ended: later requests repeat
    // the subtask, hand-back and all (#122).
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );
    let mut older = client.without_ended_subtasks();
    let later = client
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    assert_repeats(&next, &later);

    // Without the subtask, its summary keeps the block the user handed back.
    let later = older
        .turn(
            offering_transfer(follow_up_request(vec![], "thanks")),
            says_done(),
        )
        .await;
    let contents = result_contents(&later);
    assert!(
        contents.iter().any(|content| content
            .contains("User attached:\n[Attached terminal block]\n$ ./build.sh\nBuild done.")),
        "{contents:#?}"
    );
}

#[tokio::test]
async fn a_long_handed_back_block_shows_only_its_end_now_and_later() {
    // Every later request repeats the block, so like a running command's
    // result it keeps only the end of its output.
    let (mut client, _) = handed_over_build().await;
    let mut block = build_block(None);
    block.output = (1..=150)
        .map(|line| format!("compiling {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let handed_back = client
        .turn(
            resume_with(Some(block)),
            then_done(tool_call(
                "tc-5",
                "read_shell_command_output",
                json!({ "command_id": "block-7" }),
            )),
        )
        .await;
    let attached = user_turns(&handed_back).last().unwrap().to_string();
    assert!(
        attached.contains(
            "[Attached terminal block]\n$ ./build.sh\n(the last 100 of 150 lines)\ncompiling 51\n"
        ),
        "{attached}"
    );
    assert!(!attached.contains("compiling 50\n"), "{attached}");

    let next = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished("tc-5", "Build done.")],
            )),
            says_done(),
        )
        .await;
    assert_repeats(&handed_back, &next);
}

#[test]
fn a_running_commands_output_is_cut_to_its_last_lines_and_bytes() {
    let (shown, cut) = crate::tools::output_tail("one\ntwo\n");
    assert_eq!((shown.as_str(), cut), ("one\ntwo", None));

    // One very long line, ending in a character of more than one byte.
    let long = format!("{}é", "x".repeat(20_000));
    let (shown, cut) = crate::tools::output_tail(&long);
    assert!(shown.len() <= 16_000, "{}", shown.len());
    assert!(shown.ends_with("xé"), "{shown}");
    assert_eq!(
        cut.as_deref(),
        Some(format!("the last {} bytes", shown.len()).as_str())
    );
}

#[tokio::test]
async fn a_conversation_started_by_clone_keeps_its_prompt_and_its_first_turn() {
    // #122 5: a Clone repository request saved no context, so the system
    // prompt followed the terminal into the repository, and the URL left
    // later requests.
    let mut client = FakeClient::new(vec![]);
    let mut request = follow_up_request(vec![], "");
    let input = request.input.as_mut().unwrap();
    input.r#type = Some(api::request::input::Type::CloneRepository(
        api::request::input::CloneRepository {
            url: "https://example.com/repo.git".into(),
        },
    ));
    input.context = Some(context_in("/work", "", "", ""));
    let cloned = client
        .turn(
            request,
            then_done(tool_call(
                "tc-1",
                "run_shell_command",
                json!({ "command": "git clone https://example.com/repo.git && cd repo" }),
            )),
        )
        .await;
    assert!(
        matches!(&cloned.messages[0], NeutralMsg::User(text)
            if text == "https://example.com/repo.git"),
        "{:#?}",
        cloned.messages
    );
    // Kept as the system query the client restores as the clone.
    assert!(
        client.task("task-1").messages.iter().any(|m| matches!(
            &m.message,
            Some(api::message::Message::SystemQuery(api::message::SystemQuery {
                r#type: Some(api::message::system_query::Type::CloneRepository(clone)),
                context: Some(context),
            })) if clone.url == "https://example.com/repo.git"
                && context.directory.as_ref().unwrap().pwd == "/work"
        )),
        "{:#?}",
        client.tasks
    );

    // The terminal is in the repository now, with its own rules.
    let mut next = tool_results_request(vec![], vec![shell_result("tc-1", "Cloned.")]);
    next.input.as_mut().unwrap().context = Some(context_in("/work/repo", "main", "Repo.", ""));
    let after = client.turn(next, says_done()).await;
    assert_repeats(&cloned, &after);
    assert!(
        after.system_prompt.contains("- Working directory: /work\n"),
        "{}",
        after.system_prompt
    );
}

/// A `/tidy` skill run in `/work`, with `typed` after its name.
fn skill_request(typed: Option<&str>) -> api::Request {
    let mut request = follow_up_request(vec![], "");
    let input = request.input.as_mut().unwrap();
    input.r#type = Some(api::request::input::Type::InvokeSkill(
        api::request::input::InvokeSkill {
            skill: Some(api::Skill {
                descriptor: Some(api::SkillDescriptor {
                    name: "tidy".into(),
                    ..Default::default()
                }),
                content: Some(api::FileContent {
                    file_path: "/home/me/.agents/skills/tidy/SKILL.md".into(),
                    content: "# Tidy\nSort the imports first.".into(),
                    ..Default::default()
                }),
            }),
            user_query: typed.map(|typed| api::request::input::UserQuery {
                query: typed.into(),
                ..Default::default()
            }),
        },
    ));
    input.context = Some(context_in("/work", "", "", "let a = 1;"));
    request
}

#[tokio::test]
async fn skill_references_reach_the_model_and_replay_in_stable_order() {
    use api::attachment::Value;
    for typed in ["", "explain <block:42>"] {
        let mut request = skill_request(Some(typed));
        let Some(api::request::input::Type::InvokeSkill(skill)) =
            &mut request.input.as_mut().unwrap().r#type
        else {
            unreachable!()
        };
        let refs = &mut skill.user_query.as_mut().unwrap().referenced_attachments;
        refs.insert(
            "file".into(),
            api::Attachment {
                value: Some(Value::FilePathReference(api::FilePathReference {
                    file_path: "/work/notes with spaces.txt".into(),
                })),
            },
        );
        if !typed.is_empty() {
            refs.insert(
                "<block:42>".into(),
                api::Attachment {
                    value: Some(Value::ExecutedShellCommand(api::ExecutedShellCommand {
                        command: "cargo check".into(),
                        output: "example output".into(),
                        ..Default::default()
                    })),
                },
            );
        }
        let expected = refs.clone();
        let mut client = FakeClient::new(vec![]);
        let ran = client
            .turn(
                request,
                then_done(tool_call(
                    "tc-1",
                    "run_shell_command",
                    json!({ "command": "ls" }),
                )),
            )
            .await;
        let text = user_turns(&ran).join("\n");
        assert_eq!(text.matches("/work/notes with spaces.txt").count(), 1);
        if !typed.is_empty() {
            assert!(text.contains("cargo check") && text.contains("example output"));
            assert!(text.ends_with(typed));
            assert!(text.find("<block:42>") < text.find("/work/notes with spaces.txt"));
        }
        let saved = client
            .task("task-1")
            .messages
            .iter()
            .find_map(|message| {
                if let Some(api::message::Message::InvokeSkill(skill)) = &message.message {
                    return skill.user_query.as_ref();
                }
                None
            })
            .unwrap();
        assert_eq!(saved.referenced_attachments, expected);
        let next = tool_results_request(vec![], vec![shell_result("tc-1", "main.rs")]);
        let after = client.turn(next, says_done()).await;
        assert_repeats(&ran, &after);
    }
}

#[tokio::test]
async fn a_skill_the_user_runs_reaches_the_model_and_stays_in_the_conversation() {
    for typed in [Some("only src/main.rs"), None] {
        let mut client = FakeClient::new(vec![]);
        let ran = client
            .turn(
                skill_request(typed),
                then_done(tool_call(
                    "tc-1",
                    "run_shell_command",
                    json!({ "command": "ls" }),
                )),
            )
            .await;
        let turns = user_turns(&ran);
        assert_eq!(turns.len(), 1, "{turns:#?}");
        for expected in [
            "/tidy",
            "/home/me/.agents/skills/tidy/SKILL.md",
            "# Tidy\nSort the imports first.",
            "let a = 1;",
        ] {
            assert!(turns[0].contains(expected), "{expected}: {}", turns[0]);
        }
        if let Some(typed) = typed {
            assert!(turns[0].ends_with(typed), "{}", turns[0]);
        }

        // Kept as the message the client restores the skill from, with the
        // folder it ran in.
        assert!(
            client.task("task-1").messages.iter().any(|m| matches!(
                &m.message,
                Some(api::message::Message::InvokeSkill(api::message::InvokeSkill {
                    skill: Some(skill),
                    user_query: Some(query),
                })) if skill.descriptor.as_ref().unwrap().name == "tidy"
                    && query.query == typed.unwrap_or_default()
                    && query.context.as_ref().unwrap().directory.as_ref().unwrap().pwd == "/work"
            )),
            "{:#?}",
            client.tasks
        );

        // The next request says the same, though the terminal has moved.
        let mut next = tool_results_request(vec![], vec![shell_result("tc-1", "main.rs")]);
        next.input.as_mut().unwrap().context = Some(context_in("/elsewhere", "", "", ""));
        let after = client.turn(next, says_done()).await;
        assert_repeats(&ran, &after);
    }
}

#[tokio::test]
async fn text_after_a_tool_call_is_sent_back_after_it() {
    // #122 7: the engine kept one text message per turn, sent before the
    // turn's tool calls. (This checks the stored turn: Anthropic sends a
    // message's thinking only when it comes first, see
    // `anthropic::build_messages`.)
    use crate::model::AssistantPart;
    use crate::providers::ProviderEvent;

    let mut task = Vec::new();
    let replay = anthropic_thinking("sig-1");
    let reply = vec![
        ProviderEvent::TextDelta("First.".into()),
        ProviderEvent::ToolCall {
            id: "tc-1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "ls" }),
        },
        ProviderEvent::TextDelta("Meanwhile.".into()),
        ProviderEvent::ReasoningDelta("Then this.".into()),
        ProviderEvent::ReasoningEnd(Some(replay)),
        ProviderEvent::TextDelta("Then.".into()),
        ProviderEvent::Done,
    ];
    let (actions, _) = run_fake_turn(&follow_up_request(task.clone(), "go"), reply).await;
    apply_actions(&actions, &mut task);

    // The task keeps the parts in the order the model produced them.
    let kinds: Vec<_> = task
        .iter()
        .filter_map(|m| match &m.message {
            Some(api::message::Message::AgentOutput(output)) => Some(output.text.clone()),
            Some(api::message::Message::ToolCall(_)) => Some("call".into()),
            Some(api::message::Message::AgentReasoning(_)) => Some("thinking".into()),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["First.", "call", "Meanwhile.", "thinking", "Then."]);

    // And the next request sends the turn back in that order.
    let next = tool_results_request(task, vec![shell_result("tc-1", "a.txt")]);
    let (_, conversation) = run_fake_turn(&next, says_done()).await;
    let Some(NeutralMsg::Assistant(turn)) = conversation
        .messages
        .iter()
        .find(|m| matches!(m, NeutralMsg::Assistant(_)))
    else {
        panic!("{:#?}", conversation.messages);
    };
    let order: Vec<_> = turn
        .parts
        .iter()
        .map(|part| match part {
            AssistantPart::Text(text) => text.as_str(),
            AssistantPart::ToolUse(_) => "call",
            AssistantPart::Reasoning(_) => "thinking",
        })
        .collect();
    assert_eq!(order, ["First.", "call", "Meanwhile.", "thinking", "Then."]);
}

#[tokio::test]
async fn a_skipped_call_goes_back_as_the_model_made_it() {
    // A call the engine doesn't send the client is kept with its note, and
    // later requests replay it where it was, with an error result, so the
    // turn keeps the order the model made it in. (This checks the stored
    // turn: Anthropic sends a message's thinking only when it comes first,
    // see `anthropic::build_messages`.)
    use crate::model::AssistantPart;
    use crate::providers::ProviderEvent;

    let mut task = Vec::new();
    let reply = vec![
        ProviderEvent::ToolCall {
            id: "tc-1".into(),
            name: "write_to_long_running_shell_command".into(),
            input: json!({ "command_id": "block-7", "input": "y" }),
        },
        ProviderEvent::ReasoningDelta("That didn't work.".into()),
        ProviderEvent::ReasoningEnd(Some(anthropic_thinking("sig-1"))),
        ProviderEvent::TextDelta("Type y yourself.".into()),
        ProviderEvent::Done,
    ];
    let request = offering_transfer(follow_up_request(task.clone(), "answer y"));
    let (actions, _) = run_fake_turn(&request, reply).await;
    apply_actions(&actions, &mut task);
    assert!(
        !task
            .iter()
            .any(|m| matches!(m.message, Some(api::message::Message::ToolCall(_)))),
        "the client is sent no call: {task:#?}"
    );

    let (_, next) = run_fake_turn(
        &offering_transfer(follow_up_request(task, "ok")),
        says_done(),
    )
    .await;
    assert_tool_calls_answered(&next.messages);
    let at = next
        .messages
        .iter()
        .position(|m| matches!(m, NeutralMsg::Assistant(_)))
        .unwrap();
    let NeutralMsg::Assistant(turn) = &next.messages[at] else {
        unreachable!();
    };
    let order: Vec<_> = turn
        .parts
        .iter()
        .map(|part| match part {
            AssistantPart::Text(text) => text.as_str(),
            AssistantPart::ToolUse(call) => call.name.as_str(),
            AssistantPart::Reasoning(_) => "thinking",
        })
        .collect();
    assert_eq!(
        order,
        [
            "write_to_long_running_shell_command",
            "thinking",
            "Type y yourself."
        ]
    );
    let NeutralMsg::ToolResults(results) = &next.messages[at + 1] else {
        panic!("{:#?}", next.messages);
    };
    assert_eq!(results[0].id, "tc-1");
    assert!(results[0].is_error);
    assert_eq!(
        results[0].content,
        "The call was skipped: it works only while you follow a running command."
    );
}

#[test]
fn a_passive_suggestion_is_offered_only_its_own_tools() {
    // Its request lists only `suggest_prompt`, but the same list for
    // subagents as any other: none of those are offered.
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    request.settings.as_mut().unwrap().supported_tools = vec![api::ToolType::SuggestPrompt as i32];
    // Nor are the MCP tools the client sends with it.
    request.mcp_context = request_with_mcp(&[("a", "alpha", &["lookup"])]).mcp_context;
    request.input.as_mut().unwrap().r#type =
        Some(api::request::input::Type::GeneratePassiveSuggestions(
            api::request::input::GeneratePassiveSuggestions::default(),
        ));
    let registry = ToolRegistry::build(&request, false);
    let names: Vec<_> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["suggest_prompt"]);
    assert!(registry.cli_subagent_limits().is_none());
}

#[test]
fn only_the_system_queries_the_engine_saves_are_rendered() {
    // A hand-off's instructions from Warp's server are never shown, and its
    // context isn't the conversation's either.
    let handoff = message_with(api::message::Message::SystemQuery(
        api::message::SystemQuery {
            r#type: Some(api::message::system_query::Type::HandoffRehydration(
                api::message::HandoffRehydration {
                    instructions: "secret".into(),
                },
            )),
            context: Some(context_in("/elsewhere", "main", "", "attached")),
        },
    ));
    let mut request = follow_up_request(vec![handoff], "hi");
    request.input.as_mut().unwrap().context = Some(context_in("/work", "main", "", ""));
    let parsed = request_parse::parse(&request);
    let sent = format!("{:?}", parsed.messages);
    assert!(
        !sent.contains("attached") && !sent.contains("/elsewhere"),
        "{sent}"
    );
    let prompt = crate::system_prompt::build(
        &request,
        &ToolRegistry::build(&api::Request::default(), false),
    );
    assert!(prompt.contains("- Working directory: /work"), "{prompt}");
}

#[tokio::test]
async fn a_recorded_result_keeps_the_terminals_directory() {
    // The client offers the MCP servers of every directory saved this way.
    let history = vec![user_query("ls"), shell_call("tc-1", "ls")];
    let mut request = tool_results_request(history, vec![shell_result("tc-1", "a.txt")]);
    request.input.as_mut().unwrap().context = Some(context_in("/work/b", "main", "", ""));
    let (actions, _) = run_fake_turn(&request, says_done()).await;
    let mut task = Vec::new();
    apply_actions(&actions, &mut task);
    let directories: Vec<_> = task
        .iter()
        .filter_map(|m| match &m.message {
            Some(api::message::Message::ToolCallResult(result)) => {
                Some(result.context.as_ref()?.directory.as_ref()?.pwd.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(directories, ["/work/b"]);
}

#[tokio::test]
async fn a_called_mcp_tool_keeps_its_name_when_another_server_offers_one_by_it() {
    // Server a is alone in offering `lookup`, and the model calls it so. The
    // conversation moves to a directory whose server b offers a `lookup`
    // too: b's gets the alias, and a's keeps its name, past call and all.
    let with_mcp = |mut request: api::Request, servers: &[(&str, &str, &[&str])]| {
        request.mcp_context = request_with_mcp(servers).mcp_context;
        request
    };
    let mut client = FakeClient::new(vec![]);
    client
        .turn(
            with_mcp(
                follow_up_request(vec![], "look it up"),
                &[("a", "alpha", &["lookup"])],
            ),
            then_done(tool_call("tc-1", "lookup", json!({ "q": "x" }))),
        )
        .await;

    let both = with_mcp(
        follow_up_request(vec![], "and in b?"),
        &[("a", "alpha", &["lookup"]), ("b", "beta", &["lookup"])],
    );
    let sent = client.send(both.clone());
    let later = client.turn(both, says_done()).await;
    let replayed: Vec<_> = later
        .messages
        .iter()
        .filter_map(|m| match m {
            NeutralMsg::Assistant(turn) => Some(turn.tool_uses()),
            _ => None,
        })
        .flatten()
        .map(|call| call.name.as_str())
        .collect();
    assert_eq!(replayed, ["lookup"]);
    let registry = ToolRegistry::build(&sent, false);
    assert_eq!(
        mcp_call_of(registry.encode("lookup", &json!({}))),
        ("a".into(), "lookup".into())
    );
    let names = mcp_names_offered(&sent);
    let alias = names
        .iter()
        .find(|name| name.starts_with("beta__lookup"))
        .unwrap_or_else(|| panic!("no alias for b's lookup: {names:?}"));
    assert_eq!(
        mcp_call_of(registry.encode(alias, &json!({}))),
        ("b".into(), "lookup".into())
    );

    // Its server gone, the past call still goes back under its name.
    let gone = client.send(follow_up_request(vec![], "and now?"));
    let names = McpToolNames::from_request(&gone);
    let call = client.tasks[0]
        .messages
        .iter()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(decode_tool_call_named(&call, &names).name, "lookup");
}

#[tokio::test]
async fn a_subagents_skipped_call_keeps_the_models_id() {
    // A skipped call never reaches the client, so the id the model gave it
    // is the one it goes back with.
    let mut client = FakeClient::new(vec![]);
    client
        .turn(
            offering_transfer(follow_up_request(vec![], "run the build")),
            then_done(tool_call(
                "tc-1",
                "run_shell_command",
                json!({ "command": "./build.sh" }),
            )),
        )
        .await;
    client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![build_still_running("tc-1", 3)],
            )),
            then_done(tool_call(
                "toolu_9",
                "run_shell_command",
                json!({ "command": "ls" }),
            )),
        )
        .await;
    // The engine waits for the build again; it finishes.
    let subtask_id = client.subagent_calls()[0].0.task_id.clone();
    let wait_id = client
        .task(&subtask_id)
        .messages
        .iter()
        .rev()
        .find_map(|m| match &m.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .unwrap();
    let next = client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![read_finished(&wait_id, "Built.")],
            )),
            says_done(),
        )
        .await;

    // The skipped call goes back under the model's id, answered with why.
    let at = next
        .messages
        .iter()
        .position(|m| match m {
            NeutralMsg::Assistant(turn) => turn.tool_uses().any(|call| call.id == "toolu_9"),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => false,
        })
        .unwrap_or_else(|| panic!("{:#?}", next.messages));
    let NeutralMsg::ToolResults(results) = &next.messages[at + 1] else {
        panic!("{:#?}", next.messages);
    };
    let result = results.iter().find(|r| r.id == "toolu_9").unwrap();
    assert!(result.is_error);
    assert_eq!(
        result.content,
        "The call was skipped: it isn't available while you follow a running command."
    );
}

#[test]
fn a_subagents_mcp_call_is_skipped_with_why() {
    // A subagent is offered the agent's MCP tools, so the tools stay the
    // same, but can't call them while it follows a command.
    let mut request = request_with_mcp(&[("srv-1", "docs", &["search"])]);
    request.settings.as_mut().unwrap().supported_cli_agent_tools =
        vec![api::ToolType::ReadShellCommandOutput as i32];
    let registry = ToolRegistry::build(&request, true);
    assert!(registry.offers("search"));
    assert_eq!(
        registry.unavailable_here("search"),
        Some("it isn't available while you follow a running command")
    );
    assert!(registry.encode("search", &json!({})).is_none());
}

#[test]
fn a_skipped_call_goes_back_in_a_form_model_apis_accept() {
    // Kept as made, a name with a dot or arguments that aren't an object
    // would fail every later request of the conversation.
    let skipped = crate::tools::SkippedCall {
        id: "tc-1".into(),
        name: "notion.search".into(),
        input: json!("not an object"),
        why: "that tool isn't available or its arguments were invalid".into(),
    };
    let (call, result) = skipped.as_tool_call();
    assert_eq!(call.name, "notion_search");
    assert_eq!(call.input, json!({}));
    assert_eq!(result.id, "tc-1");
    assert!(skipped.note().contains("`notion.search`"));
}

#[tokio::test]
async fn a_conversation_started_by_a_question_about_a_command_keeps_its_environment() {
    // Its first context is saved in the subtask, which the client stops
    // sending once the subagent ends: the subagent's result keeps it.
    let mut client = FakeClient::new(vec![]);
    let mut question = question_about_build("is it done yet?", "Building...");
    question.input.as_mut().unwrap().context = Some(context_in("/work", "main", "", ""));
    let asked = client.turn(question, says_done()).await;
    assert!(
        asked.system_prompt.contains("/work"),
        "{}",
        asked.system_prompt
    );

    let mut takes_over = offering_transfer(follow_up_request(vec![], "thanks"));
    takes_over.input.as_mut().unwrap().context = Some(context_in("/elsewhere", "main", "", ""));
    client.turn(takes_over, says_done()).await;
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );

    let mut later = offering_transfer(follow_up_request(vec![], "and now?"));
    later.input.as_mut().unwrap().context = Some(context_in("/elsewhere", "main", "", ""));
    let later = client.turn(later, says_done()).await;
    assert_eq!(later.system_prompt, asked.system_prompt);
}

#[tokio::test]
async fn a_conversation_started_by_a_question_dropped_at_once_keeps_its_environment() {
    // The subagent ends in the turn that starts it: with nothing to say and
    // no hand-over to offer, its result is written before the client has
    // ever sent the subtask, and still keeps its first context.
    let no_hand_over = |mut request: api::Request| {
        let tools = &mut request.settings.as_mut().unwrap().supported_cli_agent_tools;
        tools.retain(|&t| t != api::ToolType::TransferShellCommandControlToUser as i32);
        request
    };
    let mut client = FakeClient::new(vec![]);
    let mut question = no_hand_over(question_about_build("is it done yet?", "Building..."));
    question.input.as_mut().unwrap().context = Some(context_in("/work", "main", "", ""));
    let asked = client
        .turn(question, vec![crate::providers::ProviderEvent::Done])
        .await;
    assert!(
        asked.system_prompt.contains("/work"),
        "{}",
        asked.system_prompt
    );
    assert!(
        client.subagent_calls()[0].1,
        "the subagent should have ended"
    );

    let mut later = no_hand_over(offering_transfer(follow_up_request(vec![], "and now?")));
    later.input.as_mut().unwrap().context = Some(context_in("/elsewhere", "main", "", ""));
    let later = client.turn(later, says_done()).await;
    assert_eq!(later.system_prompt, asked.system_prompt);
}

/// A passive-suggestion request for `git stat` failing, allowing `tools`.
fn passive_suggestion_request(tools: Vec<i32>) -> api::Request {
    use api::request::input::{GeneratePassiveSuggestions, generate_passive_suggestions as gps};
    let mut request = offering_transfer(follow_up_request(vec![], ""));
    request.input.as_mut().unwrap().r#type = Some(
        api::request::input::Type::GeneratePassiveSuggestions(GeneratePassiveSuggestions {
            trigger: Some(gps::Trigger::ShellCommandCompleted(
                gps::ShellCommandCompleted {
                    executed_shell_command: Some(api::ExecutedShellCommand {
                        command: "git stat".into(),
                        exit_code: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        }),
    );
    request.settings.as_mut().unwrap().supported_tools = tools;
    request
}

#[test]
fn a_passive_suggestion_with_an_empty_list_is_offered_no_tools() {
    // The client sends one when the user turned prompt suggestions off.
    let registry = ToolRegistry::build(&passive_suggestion_request(vec![]), false);
    let names: Vec<_> = registry.specs.iter().map(|s| s.name.as_str()).collect();
    assert!(names.is_empty(), "{names:?}");
}

#[tokio::test]
async fn a_passive_suggestion_offered_no_tools_doesnt_run_the_model() {
    // It could make no call, and its calls are all the client reads.
    let (actions, conversation) =
        run_engine_turn(&passive_suggestion_request(vec![]), says_done()).await;
    assert!(conversation.is_none(), "the model was run");
    assert!(actions.is_empty(), "{actions:#?}");
}

#[tokio::test]
async fn only_a_passive_suggestion_is_sent_as_one() {
    // Its system prompt and tools are its own, which decides what a
    // provider can send back of the conversation's turns.
    let suggest = vec![api::ToolType::SuggestPrompt as i32];
    let (_, passive) = run_engine_turn(&passive_suggestion_request(suggest), says_done()).await;
    assert!(passive.expect("the model was run").passive_suggestion);
    let (_, turn) = run_engine_turn(&follow_up_request(vec![], "hi"), says_done()).await;
    assert!(!turn.expect("the model was run").passive_suggestion);
}

#[tokio::test]
async fn a_passive_suggestion_while_a_subagent_follows_a_command_is_made() {
    // A background request: it leaves the subagent alone, and its call
    // reaches the client.
    let mut client = FakeClient::new(vec![]);
    client
        .turn(
            offering_transfer(follow_up_request(vec![], "run the build")),
            then_done(tool_call(
                "tc-1",
                "run_shell_command",
                json!({ "command": "./build.sh" }),
            )),
        )
        .await;
    client
        .turn(
            offering_transfer(tool_results_request(
                vec![],
                vec![build_still_running("tc-1", 3)],
            )),
            says_done(),
        )
        .await;
    assert_eq!(client.subagent_calls().len(), 1);
    let before = client.tasks.clone();

    let request = client.send(passive_suggestion_request(vec![
        api::ToolType::SuggestPrompt as i32,
    ]));
    let (actions, _) = run_fake_turn(
        &request,
        then_done(tool_call(
            "tc-9",
            "suggest_prompt",
            json!({ "prompt": "Fix the typo: git status" }),
        )),
    )
    .await;
    let mut added = Vec::new();
    apply_actions(&actions, &mut added);
    let suggested = added.iter().any(|m| {
        matches!(
            &m.message,
            Some(api::message::Message::ToolCall(api::message::ToolCall {
                tool: Some(api::message::tool_call::Tool::SuggestPrompt(_)),
                ..
            }))
        )
    });
    assert!(suggested, "{added:#?}");
    assert!(
        added
            .iter()
            .all(|m| crate::tools::SkippedCall::from_server_data(&m.server_message_data).is_none()),
        "{added:#?}"
    );
    let targets: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            api::client_action::Action::AddMessagesToTask(add) => Some(add.task_id.as_str()),
            _ => None,
        })
        .collect();
    assert!(targets.iter().all(|task| *task == "task-1"), "{targets:?}");
    assert_eq!(client.tasks, before);
}

#[test]
fn calling_one_mcp_installation_renames_no_other() {
    // Two installations of jira, each with `get.issue`: both get a suffix.
    // The model calls the first: the second keeps its name.
    let servers: &[(&str, &str, &[&str])] =
        &[("a", "jira", &["get.issue"]), ("b", "jira", &["get.issue"])];
    let before = request_with_mcp(servers);
    let names = McpToolNames::from_request(&before);
    let first = names.offered_name("a", "get.issue").unwrap().to_string();
    let second = names.offered_name("b", "get.issue").unwrap().to_string();

    let mut after = request_with_mcp(servers);
    let mut call = wire::tool_call_message(
        "m-1",
        "tc-1",
        api::message::tool_call::Tool::CallMcpTool(api::message::tool_call::CallMcpTool {
            name: "get.issue".into(),
            server_id: "a".into(),
            args: None,
        }),
        "req-1",
    );
    call.server_message_data = crate::tools::called_name_data(&first);
    after.task_context = Some(api::request::TaskContext {
        tasks: vec![api::Task {
            id: "task-1".into(),
            messages: vec![call],
            ..Default::default()
        }],
    });
    let names = McpToolNames::from_request(&after);
    assert_eq!(names.offered_name("a", "get.issue").unwrap(), first);
    assert_eq!(names.offered_name("b", "get.issue").unwrap(), second);
}

// ---- how large the conversation is (#139) ----

/// A provider that streams `reply`; `keeps_context` as a CLI agent does.
struct SizedProvider {
    reply: Vec<crate::providers::ProviderEvent>,
    keeps_context: bool,
}

impl crate::providers::Provider for SizedProvider {
    fn stream(
        &self,
        _: crate::model::Conversation,
    ) -> futures::stream::BoxStream<'static, crate::providers::ProviderEvent> {
        use futures::StreamExt as _;
        futures::stream::iter(self.reply.clone()).boxed()
    }

    fn sends_conversation(&self) -> bool {
        !self.keeps_context
    }
}

/// The usage a turn finishes with: (the estimate, the provider's count).
async fn finished_usage(
    request: &api::Request,
    reply: Vec<crate::providers::ProviderEvent>,
    keeps_context: bool,
) -> Option<(u32, u32)> {
    use futures::StreamExt as _;
    let provider = SizedProvider {
        reply,
        keeps_context,
    };
    let events: Vec<_> = crate::engine::run_turn_with(request, |_, _| Box::new(provider))
        .collect()
        .await;
    let Some(api::response_event::Type::Finished(finished)) =
        events.into_iter().last().unwrap().unwrap().r#type
    else {
        panic!("the turn didn't finish");
    };
    finished.conversation_usage_metadata.map(|usage| {
        let segments = &usage.context_window_segments;
        (
            segments.iter().map(|segment| segment.token_count).sum(),
            usage.total_input_tokens,
        )
    })
}

#[tokio::test]
async fn a_finished_turn_says_how_large_the_conversation_is() {
    use crate::providers::ProviderEvent;
    let request = follow_up_request(vec![user_query("list files")], "and hidden ones?");
    let reply = |text: usize, mut end: Vec<ProviderEvent>| {
        end.insert(0, ProviderEvent::TextDelta("a".repeat(text)));
        end
    };
    let (short, reported) = finished_usage(&request, reply(0, vec![ProviderEvent::Done]), false)
        .await
        .unwrap();
    assert_eq!(reported, 0, "nothing reported");
    let (long, _) = finished_usage(&request, reply(3500, vec![ProviderEvent::Done]), false)
        .await
        .unwrap();
    assert!((999..=1001).contains(&(long - short)), "the reply counts");

    // The provider's count, with the estimate scaled to it.
    let count = |input_tokens| ProviderEvent::Usage { input_tokens };
    let end = vec![count(short * 3 / 2), ProviderEvent::Done];
    let (scaled, reported) = finished_usage(&request, reply(0, end), false)
        .await
        .unwrap();
    assert_eq!(reported, short * 3 / 2);
    assert!(scaled.abs_diff(reported) <= 3, "{scaled} of {reported}");

    // A reply cut off counts too, whether or not the provider counted it; a request
    // that failed changes nothing.
    let cut_off = ProviderEvent::CutOff("cut off".into());
    let uncounted = reply(3500, vec![cut_off.clone()]);
    assert_eq!(
        finished_usage(&request, uncounted, false).await,
        Some((long, 0))
    );
    let counted = reply(0, vec![count(short), cut_off]);
    assert_eq!(
        finished_usage(&request, counted, false).await.unwrap().1,
        short
    );
    let failed = ProviderEvent::Error("no".into());
    assert_eq!(finished_usage(&request, vec![failed], false).await, None);
}

#[tokio::test]
async fn reasoning_counts_only_when_its_sent_back() {
    use crate::providers::ProviderEvent;
    use crate::reasoning::{ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire};
    let request = follow_up_request(vec![user_query("hi")], "again");
    let size = async |replay| {
        let reply = vec![
            ProviderEvent::ReasoningDelta("a".repeat(3500)),
            ProviderEvent::ReasoningEnd(replay),
            ProviderEvent::TextDelta("hello".into()),
            ProviderEvent::Done,
        ];
        finished_usage(&request, reply, false).await.unwrap().0
    };
    let replay = ReasoningReplay {
        origin: ReasoningOrigin::new(ReasoningWire::Anthropic, "", "m"),
        payload: ReasoningPayload::AnthropicThinking {
            signature: "s".into(),
        },
    };
    let (kept, dropped) = (size(Some(replay)).await, size(None).await);
    assert!((999..=1001).contains(&(kept - dropped)), "{kept} {dropped}");
}

#[tokio::test]
async fn an_agent_with_its_own_context_and_a_passive_suggestion_say_nothing() {
    let request = follow_up_request(vec![user_query("hi")], "again");
    assert_eq!(finished_usage(&request, says_done(), true).await, None);
    let passive = passive_suggestion_request(vec![api::ToolType::SuggestPrompt.into()]);
    assert_eq!(finished_usage(&passive, says_done(), false).await, None);
}
