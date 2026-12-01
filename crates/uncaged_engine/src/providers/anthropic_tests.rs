use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{AnthropicProvider, StreamState, build_messages};
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg, ToolResult, ToolSpec, ToolUse};
use crate::providers::fake_server::FakeServer;
use crate::providers::sse::SseDecoder;
use crate::providers::{
    Provider as _, ProviderEvent, effort_fallback, replay_fallback, request_effort,
};
use crate::reasoning::{
    Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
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
            "messages": build_messages(&conversation.messages, &provider.origin()),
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

fn origin() -> ReasoningOrigin {
    ReasoningOrigin::new(
        ReasoningWire::Anthropic,
        "https://api.anthropic.com",
        "claude-opus-5-5",
    )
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
            reasoning: Vec::new(),
        },
        NeutralMsg::ToolResults(vec![ToolResult {
            id: "run_shell_command:1".into(),
            content: "a.txt".into(),
            is_error: false,
        }]),
    ];

    let built = build_messages(&messages, &origin());

    assert_eq!(built[1]["content"][0]["id"], "run_shell_command_1");
    assert_eq!(built[2]["content"][0]["tool_use_id"], "run_shell_command_1");
}

/// Feeds a recorded SSE stream through the decoder `chunk` bytes at a time,
/// as the network might split it.
fn parse(sse: &str, chunk: usize) -> Vec<ProviderEvent> {
    let mut decoder = SseDecoder::new();
    let mut stream = StreamState::new(origin());
    let mut out = Vec::new();
    for bytes in sse.as_bytes().chunks(chunk) {
        for payload in decoder.push(bytes) {
            let event: Value = serde_json::from_str(&payload).unwrap();
            if stream.on_event(&event, &mut out).unwrap() {
                return out;
            }
        }
    }
    out
}

/// A tool turn with summarized thinking, a redacted block, text and a tool
/// call, in the event shapes of Anthropic's streaming docs. The thinking text
/// has multi-byte characters, and the signature comes in two deltas.
const THINKING_TOOL_TURN: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"claude-opus-5-5","stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"I should list "}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"the files – naïvely."}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCgIYAhIM"}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"1gbcDa9GJwZA"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"EmwKAhgBEgy3va3pzix/LafPsn4a"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Listing."}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: content_block_start
data: {"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"toolu_1","name":"run_shell_command","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}

event: content_block_delta
data: {"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"\"ls\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":3}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":50}}

event: message_stop
data: {"type":"message_stop"}

"#;

fn thinking(signature: &str) -> Option<ReasoningReplay> {
    Some(ReasoningReplay {
        origin: origin(),
        payload: ReasoningPayload::AnthropicThinking {
            signature: signature.into(),
        },
    })
}

fn redacted(data: &str) -> Option<ReasoningReplay> {
    Some(ReasoningReplay {
        origin: origin(),
        payload: ReasoningPayload::AnthropicRedactedThinking { data: data.into() },
    })
}

#[test]
fn thinking_redacted_thinking_and_signatures_stream_as_reasoning() {
    let expected = vec![
        ProviderEvent::ReasoningDelta("I should list ".into()),
        ProviderEvent::ReasoningDelta("the files – naïvely.".into()),
        ProviderEvent::ReasoningEnd(thinking("EqQBCgIYAhIM1gbcDa9GJwZA")),
        ProviderEvent::ReasoningEnd(redacted("EmwKAhgBEgy3va3pzix/LafPsn4a")),
        ProviderEvent::TextDelta("Listing.".into()),
        ProviderEvent::ToolCall {
            id: "toolu_1".into(),
            name: "run_shell_command".into(),
            input: json!({ "command": "ls" }),
        },
        ProviderEvent::Done,
    ];
    // Whole, and split at every byte (inside the multi-byte characters too).
    for chunk in [THINKING_TOOL_TURN.len(), 7, 1] {
        assert_eq!(parse(THINKING_TOOL_TURN, chunk), expected, "chunk {chunk}");
    }
}

#[test]
fn an_omitted_thinking_block_still_ends_with_its_signature() {
    // `display: "omitted"`: one empty thinking delta, then the signature.
    let sse = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBomitted"}}
data: {"type":"content_block_stop","index":0}
data: {"type":"message_stop"}
"#;
    assert_eq!(
        parse(sse, sse.len()),
        vec![
            ProviderEvent::ReasoningEnd(thinking("EqQBomitted")),
            ProviderEvent::Done,
        ]
    );
}

#[test]
fn a_thinking_block_without_a_signature_ends_unreplayable() {
    let sse = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hmm."}}
data: {"type":"content_block_stop","index":0}
data: {"type":"message_stop"}
"#;
    assert_eq!(
        parse(sse, 5),
        vec![
            ProviderEvent::ReasoningDelta("Hmm.".into()),
            ProviderEvent::ReasoningEnd(None),
            ProviderEvent::Done,
        ]
    );
}

fn block(text: &str, replay: Option<ReasoningReplay>, after_tool_uses: usize) -> Reasoning {
    Reasoning {
        text: text.into(),
        replay: replay.unwrap(),
        after_tool_uses,
        after_text: false,
    }
}

fn call(id: &str) -> ToolUse {
    ToolUse {
        id: id.into(),
        name: "run_shell_command".into(),
        input: json!({ "command": "ls" }),
    }
}

fn result(id: &str) -> ToolResult {
    ToolResult {
        id: id.into(),
        content: "a.txt".into(),
        is_error: false,
    }
}

fn tool_turn(reasoning: Vec<Reasoning>) -> Vec<NeutralMsg> {
    vec![
        NeutralMsg::User("list files".into()),
        NeutralMsg::Assistant {
            text: Some("Listing.".into()),
            tool_uses: vec![call("toolu_1")],
            reasoning,
        },
        NeutralMsg::ToolResults(vec![result("toolu_1")]),
    ]
}

#[test]
fn a_tool_turn_sends_its_thinking_back_unchanged_and_first() {
    let messages = tool_turn(vec![
        block(
            "I should list the files – naïvely.",
            thinking("EqQBCgIYAhIM1gbcDa9GJwZA"),
            0,
        ),
        block("", redacted("EmwKAhgBEgy3va3pzix/LafPsn4a"), 0),
    ]);

    let built = build_messages(&messages, &origin());

    assert_eq!(
        built[1],
        json!({
            "role": "assistant",
            "content": [
                {
                    "type": "thinking",
                    "thinking": "I should list the files – naïvely.",
                    "signature": "EqQBCgIYAhIM1gbcDa9GJwZA",
                },
                { "type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix/LafPsn4a" },
                { "type": "text", "text": "Listing." },
                {
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "run_shell_command",
                    "input": { "command": "ls" },
                },
            ],
        })
    );
}

#[test]
fn thinking_between_tool_calls_and_after_text_keeps_its_place() {
    let mut after_text = block("progress", thinking("sig-2"), 0);
    after_text.after_text = true;
    let messages = vec![
        NeutralMsg::User("go".into()),
        NeutralMsg::Assistant {
            text: Some("Looking.".into()),
            tool_uses: vec![call("toolu_1"), call("toolu_2")],
            reasoning: vec![
                block("first", thinking("sig-1"), 0),
                after_text,
                block("between", thinking("sig-3"), 1),
            ],
        },
        NeutralMsg::ToolResults(vec![result("toolu_1"), result("toolu_2")]),
    ];

    let built = build_messages(&messages, &origin());

    let order: Vec<_> = built[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            b.get("signature")
                .or_else(|| b.get("text"))
                .or_else(|| b.get("id"))
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        order,
        ["sig-1", "Looking.", "sig-2", "toolu_1", "sig-3", "toolu_2"]
    );
}

#[test]
fn thinking_from_another_model_is_dropped() {
    let messages = tool_turn(vec![block("thought", thinking("sig"), 0)]);
    let other = ReasoningOrigin::new(
        ReasoningWire::Anthropic,
        "https://api.anthropic.com",
        "claude-sonnet-5-5",
    );

    let built = build_messages(&messages, &other);

    let types: Vec<_> = built[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["text", "tool_use"]);
}

#[test]
fn a_turn_with_only_reasoning_is_not_sent() {
    let messages = vec![
        NeutralMsg::User("hi".into()),
        NeutralMsg::Assistant {
            text: None,
            tool_uses: Vec::new(),
            reasoning: vec![block("thought", thinking("sig"), 0)],
        },
        NeutralMsg::User("hello?".into()),
    ];

    let built = build_messages(&messages, &origin());

    // The two user turns merge; no assistant turn holds only thinking.
    assert_eq!(built.len(), 1);
    assert_eq!(built[0]["role"], "user");
}

// ---- falling back when the API rejects replayed thinking ----

const BINDING_ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\"."}}"#;

const SAYS_DONE: &str = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Done."}}
data: {"type":"content_block_stop","index":0}
data: {"type":"message_stop"}
"#;

fn fake_provider(server: &FakeServer, model: &str) -> AnthropicProvider {
    AnthropicProvider {
        api_key: "test-key".into(),
        model: model.into(),
        base_url: server.base_url.clone(),
        max_tokens: 1024,
        effort: Some("high".into()),
        effort_style: EffortStyle::OutputConfig,
    }
}

/// A tool turn whose thinking `provider`'s model produced.
fn replaying_conversation(provider: &AnthropicProvider) -> Conversation {
    let mut thought = block("I should list the files.", thinking("sig-1"), 0);
    thought.replay.origin = provider.origin();
    Conversation {
        system_prompt: "system".into(),
        messages: tool_turn(vec![thought]),
        tools: Vec::new(),
    }
}

fn thinking_blocks(request: &Value) -> usize {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().unwrap())
        .filter(|b| b["type"] == "thinking" || b["type"] == "redacted_thinking")
        .count()
}

#[tokio::test]
async fn a_rejected_thinking_block_is_stripped_and_retried_once_without_touching_effort() {
    let server = FakeServer::start(vec![
        (400, BINDING_ERROR),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "claude-opus-5-5");

    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::TextDelta("Done.".into()),
            ProviderEvent::Done
        ]
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(thinking_blocks(&requests[0]), 1);
    assert_eq!(thinking_blocks(&requests[1]), 0);
    // Text and tool calls stay; effort stays too.
    assert_eq!(requests[1]["messages"][1]["content"][0]["type"], "text");
    assert_eq!(requests[1]["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(requests[1]["output_config"]["effort"], "high");
    assert!(!effort_fallback::known_unsupported(
        &server.base_url,
        "claude-opus-5-5"
    ));
    assert!(replay_fallback::known_rejected(
        &server.base_url,
        "claude-opus-5-5"
    ));

    // The next request to this model doesn't replay at all.
    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(thinking_blocks(&requests[2]), 0);
}

#[tokio::test]
async fn an_unrelated_400_keeps_the_thinking_and_fails() {
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: must be at most 128000"}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-opus-5-5");

    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("max_tokens")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(!replay_fallback::known_rejected(
        &server.base_url,
        "claude-opus-5-5"
    ));
    assert!(!effort_fallback::known_unsupported(
        &server.base_url,
        "claude-opus-5-5"
    ));
}
