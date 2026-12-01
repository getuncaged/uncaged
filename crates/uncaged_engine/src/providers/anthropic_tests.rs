use serde_json::json;

use super::{AnthropicProvider, build_messages};
use crate::model::{Conversation, NeutralMsg, ToolResult, ToolSpec, ToolUse};
use crate::providers::request_effort;
use crate::replay_gate::{self, EffortShape, GateWire, LiveCheck, ReplayFamily, Verdict};

fn provider(model: &str, effort: Option<&str>) -> AnthropicProvider {
    AnthropicProvider {
        api_key: String::new(),
        model: model.into(),
        base_url: "https://api.anthropic.com".into(),
        max_tokens: 4096,
        effort: effort.map(str::to_string),
    }
}

fn conversation() -> Conversation {
    Conversation {
        system_prompt: "be brief".into(),
        messages: vec![NeutralMsg::User("hi".into())],
        tools: vec![ToolSpec {
            name: "read_files".into(),
            description: "Read files".into(),
            schema: json!({ "type": "object" }),
        }],
    }
}

/// The effort `run` would put on the request.
fn effort_for(provider: &AnthropicProvider) -> Option<String> {
    request_effort(
        provider.effort.as_deref(),
        GateWire::Anthropic,
        EffortShape::OutputConfigEffort,
        &provider.base_url,
        &provider.model,
    )
}

#[test]
fn with_default_the_body_is_unchanged() {
    let provider = provider("claude-sonnet-4-5", None);
    let conversation = conversation();
    let body = provider.request_body(&conversation, effort_for(&provider).as_deref());
    assert_eq!(
        body,
        json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 4096,
            "system": "be brief",
            "messages": build_messages(&conversation.messages),
            "tools": [{
                "name": "read_files",
                "description": "Read files",
                "input_schema": { "type": "object" },
            }],
            "stream": true,
        })
    );
}

#[test]
fn claude_is_sent_no_effort_until_output_config_passes_a_tool_loop() {
    // Even with a level chosen (from any source), the gate holds it back.
    let claude = provider("claude-opus-4-8", Some("high"));
    assert_eq!(effort_for(&claude), None);
    let body = claude.request_body(&conversation(), effort_for(&claude).as_deref());
    assert!(body.get("output_config").is_none());

    // Once the shape has passed for Claude on this wire, the level goes out as
    // `output_config.effort`, in the provider's own name.
    let passed = [LiveCheck {
        family: ReplayFamily::Claude,
        wire: GateWire::Anthropic,
        shape: EffortShape::OutputConfigEffort,
        verdict: Verdict::Passed,
        host: "test",
    }];
    assert!(replay_gate::allows_with(
        &passed,
        GateWire::Anthropic,
        &claude.model,
        EffortShape::OutputConfigEffort
    ));
    let body = claude.request_body(&conversation(), Some("xhigh"));
    assert_eq!(body["output_config"], json!({ "effort": "xhigh" }));
}

#[test]
fn a_model_that_needs_no_replay_is_sent_its_level() {
    let minimax = provider("MiniMax-M2", Some("low"));
    assert_eq!(effort_for(&minimax).as_deref(), Some("low"));
}

#[test]
fn tool_ids_from_other_providers_are_made_valid_and_still_pair() {
    let messages = vec![
        NeutralMsg::User("list files".into()),
        NeutralMsg::Assistant {
            text: None,
            tool_uses: vec![ToolUse {
                id: "run_shell_command:1".into(),
                name: "run_shell_command".into(),
                input: json!({ "command": "ls" }),
            }],
        },
        NeutralMsg::ToolResults(vec![ToolResult {
            id: "run_shell_command:1".into(),
            content: "a.txt".into(),
            is_error: false,
        }]),
    ];

    let built = build_messages(&messages);

    assert_eq!(built[1]["content"][0]["id"], "run_shell_command_1");
    assert_eq!(built[2]["content"][0]["tool_use_id"], "run_shell_command_1");
}
