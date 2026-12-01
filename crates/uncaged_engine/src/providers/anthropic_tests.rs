use serde_json::json;

use super::{AnthropicProvider, build_messages};
use crate::effort_style::EffortStyle;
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
        effort_style: EffortStyle::OutputConfig,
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
        provider.effort_style,
        &provider.base_url,
        &provider.model,
    )
}

#[test]
fn never_send_sends_nothing_even_where_the_shape_passed() {
    // Claude on the Anthropic wire has passed the replay gate, but a connection
    // set to never send effort gets none.
    let mut claude = provider("claude-sonnet-4-5", Some("high"));
    assert_eq!(effort_for(&claude).as_deref(), Some("high"));
    claude.effort_style = EffortStyle::Never;
    assert_eq!(effort_for(&claude), None);
    let body = claude.request_body(&conversation(), effort_for(&claude).as_deref());
    assert!(body.get("output_config").is_none());
    // Even handed a level, the style puts nothing on the body.
    let body = claude.request_body(&conversation(), Some("high"));
    assert!(body.get("output_config").is_none());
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
fn claude_keeps_getting_output_config_effort() {
    // `output_config.effort` is recorded as passed for Claude on this wire, so the
    // level goes out as before, in the provider's own name.
    let claude = provider("claude-opus-4-8", Some("xhigh"));
    assert_eq!(effort_for(&claude).as_deref(), Some("xhigh"));
    let body = claude.request_body(&conversation(), effort_for(&claude).as_deref());
    assert_eq!(body["output_config"], json!({ "effort": "xhigh" }));
}

#[test]
fn without_a_pass_claude_would_be_sent_no_effort() {
    // The gate itself: with no recorded check, or a failed one, nothing is sent.
    let claude = provider("claude-opus-4-8", Some("high"));
    assert!(!replay_gate::allows_with(
        &[],
        GateWire::Anthropic,
        &claude.model,
        EffortShape::OutputConfigEffort
    ));
    let failed = [LiveCheck {
        family: ReplayFamily::Claude,
        wire: GateWire::Anthropic,
        shape: EffortShape::OutputConfigEffort,
        verdict: Verdict::Failed,
        host: "test",
    }];
    assert!(!replay_gate::allows_with(
        &failed,
        GateWire::Anthropic,
        &claude.model,
        EffortShape::OutputConfigEffort
    ));
}

#[test]
fn deepseek_and_kimi_on_the_anthropic_wire_stay_held_back() {
    for model in ["deepseek-chat", "kimi-k2-thinking"] {
        assert_eq!(effort_for(&provider(model, Some("high"))), None, "{model}");
    }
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
