use serde_json::{Value, json};

use super::{StreamState, build_messages};
use crate::model::{NeutralMsg, ToolResult, ToolUse};
use crate::providers::ProviderEvent;
use crate::providers::sse::SseDecoder;
use crate::reasoning::{
    Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};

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
