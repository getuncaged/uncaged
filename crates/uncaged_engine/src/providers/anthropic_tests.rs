use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{AnthropicProvider, StreamState, build_messages};
use crate::catalog;
use crate::claude_thinking::{
    self, ADAPTIVE_MAX_TOKENS, ClaudeEffort, EffortShape, ThinkingCaps, ThinkingMode,
};
use crate::config::UncagedConfig;
use crate::connections::Connection;
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::limits::ModelLimits;
use crate::model::{
    AssistantPart, AssistantTurn, Conversation, NeutralMsg, ToolResult, ToolSpec, ToolUse,
    answer_tool_calls,
};
use crate::model_cache::{self, EffortSpec, ModelInfo};
use crate::providers::fake_server::FakeServer;
use crate::providers::retry::Omissions;
use crate::providers::sse::SseDecoder;
use crate::providers::{self, Provider as _, ProviderEvent, replay_fallback};
use crate::reasoning::{
    Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
use crate::rejections::{self, RejectedItem, Target};

fn provider(model: &str, effort: Option<&str>) -> AnthropicProvider {
    AnthropicProvider {
        api_key: String::new(),
        model: model.into(),
        base_url: "https://api.anthropic.com".into(),
        max_tokens: 4096,
        effort: RequestEffort::exactly(effort),
        effort_style: EffortStyle::OutputConfig,
        thinking_shapes: SHAPES_ON,
        conversation_id: format!("conversation-{model}"),
        controls: Default::default(),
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
        ..Default::default()
    }
}

fn caps(types: &[&str], takes_effort: bool) -> ThinkingCaps {
    ThinkingCaps {
        types: types.iter().map(|t| t.to_string()).collect(),
        takes_effort,
    }
}

/// What `provider` sends for its level on a model in `mode`, with the
/// thinking shapes switched on or off.
fn effort_in(
    provider: &AnthropicProvider,
    mode: ThinkingMode,
    thinking_shapes: bool,
) -> Option<ClaudeEffort> {
    let level = provider.effort.level()?;
    claude_thinking::choose(&level, mode, thinking_shapes)
}

/// The request body `provider` builds for its level on a model in `mode`.
fn body_in(provider: &AnthropicProvider, mode: ThinkingMode, thinking_shapes: bool) -> Value {
    provider.request_body(
        &conversation(),
        effort_in(provider, mode, thinking_shapes).as_ref(),
    )
}

/// The thinking shapes switched on, as they ship since #110's check.
const SHAPES_ON: bool = true;
/// The thinking shapes switched off, as they shipped before #110.
const SHAPES_OFF: bool = false;

const ADAPTIVE: ThinkingMode = ThinkingMode::Adaptive { can_disable: false };
const ADAPTIVE_CAN_DISABLE: ThinkingMode = ThinkingMode::Adaptive { can_disable: true };
const BUDGET: ThinkingMode = ThinkingMode::Budget {
    can_disable: true,
    takes_effort: false,
};

#[test]
fn never_send_sends_nothing_whatever_the_switch() {
    // A connection set to never send effort gets none, thinking shapes or not.
    let mut claude = provider("claude-sonnet-4-5", Some("high"));
    assert_eq!(claude.effort(), Some(ClaudeEffort::Adaptive("high".into())));
    claude.effort_style = EffortStyle::Never;
    for shapes in [SHAPES_ON, SHAPES_OFF] {
        claude.thinking_shapes = shapes;
        assert_eq!(claude.effort(), None);
    }
    let body = claude.request_body(&conversation(), claude.effort().as_ref());
    assert!(body.get("output_config").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn with_default_the_body_is_unchanged() {
    let mut provider = provider("claude-sonnet-4-5", None);
    provider.thinking_shapes = SHAPES_ON;
    let conversation = conversation();
    let body = provider.request_body(&conversation, provider.effort().as_ref());
    assert_eq!(
        body,
        json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 4096,
            "system": "be brief",
            "messages": build_messages(&conversation.messages, &provider.origin(), &Omissions::default()),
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
fn with_the_switch_off_claude_keeps_getting_output_config_effort() {
    // With the thinking shapes switched off, the level goes out as before #110,
    // in the provider's own name, without `thinking`.
    let mut claude = provider("claude-opus-4-8", Some("xhigh"));
    claude.thinking_shapes = SHAPES_OFF;
    assert_eq!(
        claude.effort(),
        Some(ClaudeEffort::OutputConfig("xhigh".into()))
    );
    let body = claude.request_body(&conversation(), claude.effort().as_ref());
    assert_eq!(body["output_config"], json!({ "effort": "xhigh" }));
    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], 4096);
}

#[test]
fn deepseek_kimi_and_other_ids_get_the_level_like_claude() {
    // No family is held back: with no known capabilities, every ID gets
    // adaptive thinking at the level first.
    for model in [
        "claude-opus-4-8",
        "deepseek-chat",
        "kimi-k2-thinking",
        "MiniMax-M2",
        "acme-x1",
    ] {
        let provider = provider(model, Some("high"));
        assert_eq!(
            provider.effort(),
            Some(ClaudeEffort::Adaptive("high".into())),
            "{model}"
        );
        let body = provider.request_body(&conversation(), provider.effort().as_ref());
        assert_eq!(
            body["output_config"],
            json!({ "effort": "high" }),
            "{model}"
        );
        assert_eq!(body["thinking"]["type"], "adaptive", "{model}");
    }
}

// ---- thinking per model class (#77) ----

#[test]
fn an_adaptive_model_gets_summarized_adaptive_thinking_once_the_switch_is_on() {
    let claude = provider("claude-opus-4-8", Some("xhigh"));
    let body = body_in(&claude, ADAPTIVE_CAN_DISABLE, SHAPES_ON);
    assert_eq!(
        body["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(body["output_config"], json!({ "effort": "xhigh" }));
    // The floor for adaptive thinking reads the model cache, where this
    // model has no report; the fake-server tests below cover it.
    assert_eq!(
        body["max_tokens"], 4096,
        "with no report in the cache, max_tokens stays"
    );
}

#[test]
fn while_the_switch_is_off_an_adaptive_model_keeps_output_config_effort() {
    let claude = provider("claude-sonnet-5", Some("medium"));
    let today = body_in(&claude, ADAPTIVE_CAN_DISABLE, SHAPES_OFF);
    assert_eq!(today["output_config"], json!({ "effort": "medium" }));
    assert!(today.get("thinking").is_none());
    // Once the switch is on, adaptive thinking is sent.
    let on = body_in(&claude, ADAPTIVE_CAN_DISABLE, SHAPES_ON);
    assert_eq!(on["thinking"]["type"], "adaptive");
}

#[test]
fn a_budget_only_model_gets_a_thinking_budget_and_room_for_it() {
    for (level, budget, max_tokens) in [
        ("low", 1024, 5120),
        ("medium", 2048, 6144),
        ("high", 4096, 8192),
    ] {
        let haiku = provider("claude-haiku-4-5", Some(level));
        let body = body_in(&haiku, BUDGET, SHAPES_ON);
        assert_eq!(
            body["thinking"],
            json!({ "type": "enabled", "budget_tokens": budget }),
            "{level}"
        );
        assert_eq!(body["max_tokens"], max_tokens, "{level}: budget + 4096");
        assert!(body.get("output_config").is_none(), "{level}");
    }
    // A `max_tokens` already above the budget plus headroom stays.
    let mut haiku = provider("claude-haiku-4-5", Some("high"));
    haiku.max_tokens = 16000;
    assert_eq!(body_in(&haiku, BUDGET, SHAPES_ON)["max_tokens"], 16000);
}

#[test]
fn while_the_switch_is_off_a_budget_only_model_gets_nothing() {
    let haiku = provider("claude-haiku-4-5", Some("high"));
    let body = body_in(&haiku, BUDGET, SHAPES_OFF);
    assert_eq!(body, haiku.request_body(&conversation(), None));
    // A budget-only model that takes `output_config.effort` (Opus 4.5) keeps it.
    let opus = provider("claude-opus-4-5", Some("high"));
    let takes_effort = ThinkingMode::of(Some(&caps(&["enabled"], true)));
    let body = body_in(&opus, takes_effort, SHAPES_OFF);
    assert_eq!(body["output_config"], json!({ "effort": "high" }));
    assert!(body.get("thinking").is_none());
    // Once the switch is on, both get the budget.
    let body = body_in(&opus, takes_effort, SHAPES_ON);
    assert_eq!(body["thinking"]["budget_tokens"], 4096);
    assert!(body.get("output_config").is_none());
}

#[test]
fn with_no_capability_report_claude_and_opaque_ids_are_sent_the_same() {
    // GH100 product invariant 3 and success 5p: never discovered, or
    // discovered without capabilities. The provider reads the model cache, and
    // nothing is known for these models.
    for model in ["claude-sonnet-5-5", "acme-x1"] {
        let mut high = provider(model, Some("high"));
        // Adaptive thinking is tried first…
        assert_eq!(
            high.effort(),
            Some(ClaudeEffort::Adaptive("high".into())),
            "{model}"
        );
        // …or with the switch off, `output_config.effort` alone.
        high.thinking_shapes = SHAPES_OFF;
        let body = high.request_body(&conversation(), high.effort().as_ref());
        assert_eq!(
            body["output_config"],
            json!({ "effort": "high" }),
            "{model}"
        );
        assert!(body.get("thinking").is_none(), "{model}");
        // Off sends the disabled shape, which the switch doesn't hold.
        for shapes in [SHAPES_ON, SHAPES_OFF] {
            let mut off = provider(model, Some("off"));
            off.thinking_shapes = shapes;
            let body = off.request_body(&conversation(), off.effort().as_ref());
            assert_eq!(body["thinking"], json!({ "type": "disabled" }), "{model}");
            assert!(body.get("output_config").is_none(), "{model}");
        }
    }
    // Known capabilities win, so a model known to be budget-only stays so.
    let known = ThinkingMode::of(Some(&caps(&["enabled"], false)));
    assert!(matches!(known, ThinkingMode::Budget { .. }));
}

#[test]
fn off_disables_thinking_only_where_the_model_can() {
    let off = |model: &str| provider(model, Some("off"));
    // Adaptive and can turn thinking off (Opus 4.8): `thinking: disabled`, no
    // effort, whether the switch is on or off.
    for shapes in [SHAPES_OFF, SHAPES_ON] {
        let body = body_in(&off("claude-opus-4-8"), ADAPTIVE_CAN_DISABLE, shapes);
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        assert!(body.get("output_config").is_none());
    }
    // Adaptive where disabling is a 400 (Opus 5.5): nothing.
    let opus = off("claude-opus-5-5");
    assert_eq!(
        body_in(&opus, ADAPTIVE, SHAPES_ON),
        opus.request_body(&conversation(), None)
    );
    // Budget-only that can turn it off: `thinking: disabled`.
    let haiku = off("claude-haiku-4-5");
    assert_eq!(
        body_in(&haiku, BUDGET, SHAPES_OFF)["thinking"],
        json!({ "type": "disabled" })
    );
    // Budget-only that can't: nothing.
    let cannot = ThinkingMode::Budget {
        can_disable: false,
        takes_effort: false,
    };
    assert_eq!(
        body_in(&haiku, cannot, SHAPES_ON),
        haiku.request_body(&conversation(), None)
    );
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
        NeutralMsg::Assistant(AssistantTurn::new(
            None,
            vec![ToolUse {
                id: "run_shell_command:1".into(),
                name: "run_shell_command".into(),
                input: json!({ "command": "ls" }),
            }],
        )),
        NeutralMsg::ToolResults(vec![ToolResult {
            id: "run_shell_command:1".into(),
            content: "a.txt".into(),
            is_error: false,
        }]),
    ];

    let built = build_messages(&messages, &origin(), &Omissions::default());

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
        ProviderEvent::Usage { input_tokens: 10 },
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

/// A reply stopped by `max_tokens`: `blocks`, then `message_delta` saying
/// why, then `message_stop`.
fn cut_off_by_max_tokens(blocks: &str) -> String {
    format!(
        "{blocks}data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"max_tokens\",\"stop_sequence\":null}},\"usage\":{{\"output_tokens\":8192}}}}\ndata: {{\"type\":\"message_stop\"}}\n"
    )
}

#[test]
fn a_tool_call_cut_off_by_max_tokens_is_not_run_and_the_reply_fails() {
    let sse = cut_off_by_max_tokens(
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"run_shell_command","input":{}}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"cargo te"}}
data: {"type":"content_block_stop","index":0}
"#,
    );
    for chunk in [sse.len(), 7, 1] {
        let events = parse(&sse, chunk);
        assert!(
            matches!(&events[..], [ProviderEvent::CutOff(message)]
                if message.contains("output limit") && message.contains("tool call wasn't run")),
            "chunk {chunk}: {events:?}"
        );
    }
}

#[test]
fn a_tool_call_cut_off_without_its_block_stop_is_counted_and_not_run() {
    // As the API streams it (checked live, #120): the cut-off block gets no
    // `content_block_stop`.
    let sse = cut_off_by_max_tokens(
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"run_shell_command","input":{}}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"cat > notes"}}
"#,
    );
    let events = parse(&sse, sse.len());
    assert!(
        matches!(&events[..], [ProviderEvent::CutOff(message)]
            if message.contains("tool call wasn't run")),
        "{events:?}"
    );
}

#[test]
fn thinking_cut_off_without_its_block_stop_still_ends() {
    let sse = cut_off_by_max_tokens(
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think about"}}
"#,
    );
    let events = parse(&sse, sse.len());
    assert!(
        matches!(&events[..], [
            ProviderEvent::ReasoningDelta(_),
            ProviderEvent::ReasoningEnd(None),
            ProviderEvent::CutOff(message),
        ] if message.contains("output limit") && !message.contains("wasn't run")),
        "{events:?}"
    );
}

#[test]
fn a_reply_of_only_thinking_cut_off_by_max_tokens_fails_after_its_thinking() {
    let sse = cut_off_by_max_tokens(
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hmm."}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBcut"}}
data: {"type":"content_block_stop","index":0}
"#,
    );
    let events = parse(&sse, sse.len());
    assert!(
        matches!(&events[..], [
            ProviderEvent::ReasoningDelta(_),
            ProviderEvent::ReasoningEnd(replay),
            ProviderEvent::CutOff(message),
        ] if *replay == thinking("EqQBcut")
            && message.contains("output limit")
            && !message.contains("wasn't run")),
        "{events:?}"
    );
}

/// Interleaved thinking: a thinking block before each of two tool calls, as
/// Anthropic streams a reply that explains each call before making it.
const INTERLEAVED: &str = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"First ls."}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBfirst"}}
data: {"type":"content_block_stop","index":0}
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"run_shell_command","input":{}}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls\"}"}}
data: {"type":"content_block_stop","index":1}
data: {"type":"content_block_start","index":2,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":2,"delta":{"type":"thinking_delta","thinking":"Then pwd."}}
data: {"type":"content_block_delta","index":2,"delta":{"type":"signature_delta","signature":"EqQBsecond"}}
data: {"type":"content_block_stop","index":2}
data: {"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"toolu_2","name":"run_shell_command","input":{}}}
data: {"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"pwd\"}"}}
data: {"type":"content_block_stop","index":3}
"#;

fn shell_call(id: &str, command: &str) -> ProviderEvent {
    ProviderEvent::ToolCall {
        id: id.into(),
        name: "run_shell_command".into(),
        input: json!({ "command": command }),
    }
}

#[test]
fn thinking_between_tool_calls_keeps_its_place_while_the_calls_are_held() {
    // Review of #120: the engine places each thinking block by the tool calls
    // that came before it, so holding the calls mustn't move the thinking.
    let sse = format!(
        "{INTERLEAVED}data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}}}}\ndata: {{\"type\":\"message_stop\"}}\n"
    );
    let expected = vec![
        ProviderEvent::ReasoningDelta("First ls.".into()),
        ProviderEvent::ReasoningEnd(thinking("EqQBfirst")),
        shell_call("toolu_1", "ls"),
        ProviderEvent::ReasoningDelta("Then pwd.".into()),
        ProviderEvent::ReasoningEnd(thinking("EqQBsecond")),
        shell_call("toolu_2", "pwd"),
        ProviderEvent::Done,
    ];
    for chunk in [sse.len(), 7, 1] {
        assert_eq!(parse(&sse, chunk), expected, "chunk {chunk}");
    }
}

#[test]
fn a_reply_cut_off_after_its_calls_keeps_its_thinking_and_runs_none() {
    let sse = cut_off_by_max_tokens(INTERLEAVED);
    let events = parse(&sse, sse.len());
    assert!(
        matches!(&events[..], [
            ProviderEvent::ReasoningDelta(_),
            ProviderEvent::ReasoningEnd(first),
            ProviderEvent::ReasoningDelta(_),
            ProviderEvent::ReasoningEnd(second),
            ProviderEvent::CutOff(message),
        ] if *first == thinking("EqQBfirst")
            && *second == thinking("EqQBsecond")
            && message.contains("tool calls weren't run")),
        "{events:?}"
    );
}

fn block(text: &str, replay: Option<ReasoningReplay>) -> AssistantPart {
    AssistantPart::Reasoning(Reasoning {
        text: text.into(),
        replay: replay.unwrap(),
    })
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

/// A turn of `reasoning`, then text, then a tool call.
fn tool_turn(reasoning: Vec<AssistantPart>) -> Vec<NeutralMsg> {
    let mut parts = reasoning;
    parts.push(AssistantPart::Text("Listing.".into()));
    parts.push(AssistantPart::ToolUse(call("toolu_1")));
    vec![
        NeutralMsg::User("list files".into()),
        NeutralMsg::Assistant(AssistantTurn { parts }),
        NeutralMsg::ToolResults(vec![result("toolu_1")]),
    ]
}

#[test]
fn a_tool_turn_sends_its_thinking_back_unchanged_and_first() {
    let messages = tool_turn(vec![
        block(
            "I should list the files – naïvely.",
            thinking("EqQBCgIYAhIM1gbcDa9GJwZA"),
        ),
        block("", redacted("EmwKAhgBEgy3va3pzix/LafPsn4a")),
    ]);

    let built = build_messages(&messages, &origin(), &Omissions::default());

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

fn block_order(built: &Value) -> Vec<String> {
    built["content"]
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
        .collect()
}

#[test]
fn thinking_between_tool_calls_and_after_text_keeps_its_place() {
    let messages = vec![
        NeutralMsg::User("go".into()),
        NeutralMsg::Assistant(AssistantTurn {
            parts: vec![
                block("first", thinking("sig-1")),
                AssistantPart::Text("Looking.".into()),
                block("progress", thinking("sig-2")),
                AssistantPart::ToolUse(call("toolu_1")),
                block("between", thinking("sig-3")),
                AssistantPart::ToolUse(call("toolu_2")),
            ],
        }),
        NeutralMsg::ToolResults(vec![result("toolu_1"), result("toolu_2")]),
    ];

    let built = build_messages(&messages, &origin(), &Omissions::default());

    assert_eq!(
        block_order(&built[1]),
        ["sig-1", "Looking.", "sig-2", "toolu_1", "sig-3", "toolu_2"]
    );
}

#[test]
fn text_after_a_tool_call_stays_after_it() {
    // #122: a reply streamed as thinking, text, tool call, thinking, text
    // goes back in that order, or the turn the model signed changes on the
    // next request.
    let messages = vec![
        NeutralMsg::User("go".into()),
        NeutralMsg::Assistant(AssistantTurn {
            parts: vec![
                block("first", thinking("sig-0")),
                AssistantPart::Text("First.".into()),
                AssistantPart::ToolUse(call("toolu_1")),
                block("then", thinking("sig-1")),
                AssistantPart::Text("Then.".into()),
            ],
        }),
        NeutralMsg::ToolResults(vec![result("toolu_1")]),
    ];

    let built = build_messages(&messages, &origin(), &Omissions::default());

    assert_eq!(
        block_order(&built[1]),
        ["sig-0", "First.", "toolu_1", "sig-1", "Then."]
    );
}

#[test]
fn a_message_that_would_start_with_text_sends_no_thinking() {
    // A text-only turn and a turn with thinking, merged into one message
    // when a stray result between them is dropped: Anthropic would refuse
    // the thinking after the text, so it doesn't go.
    let messages = answer_tool_calls(
        vec![
            NeutralMsg::User("go".into()),
            NeutralMsg::Assistant(AssistantTurn {
                parts: vec![AssistantPart::Text("Before.".into())],
            }),
            NeutralMsg::ToolResults(vec![result("toolu_stray")]),
            NeutralMsg::Assistant(AssistantTurn {
                parts: vec![
                    block("then", thinking("sig-1")),
                    AssistantPart::Text("After.".into()),
                ],
            }),
        ],
        &[],
    );

    let built = build_messages(&messages, &origin(), &Omissions::default());

    assert_eq!(block_order(&built[1]), ["Before.", "After."]);
}

#[test]
fn thinking_from_another_model_is_dropped() {
    let messages = tool_turn(vec![block("thought", thinking("sig"))]);
    let other = ReasoningOrigin::new(
        ReasoningWire::Anthropic,
        "https://api.anthropic.com",
        "claude-sonnet-5-5",
    );

    let built = build_messages(&messages, &other, &Omissions::default());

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
        NeutralMsg::Assistant(AssistantTurn {
            parts: vec![block("thought", thinking("sig"))],
        }),
        NeutralMsg::User("hello?".into()),
    ];

    let built = build_messages(&messages, &origin(), &Omissions::default());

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
        effort: RequestEffort::exactly(Some("high")),
        effort_style: EffortStyle::OutputConfig,
        thinking_shapes: SHAPES_ON,
        conversation_id: format!("conversation-{model}"),
        controls: Default::default(),
    }
}

/// A tool turn whose thinking `provider`'s model produced.
fn replaying_conversation(provider: &AnthropicProvider) -> Conversation {
    let mut replay = thinking("sig-1").unwrap();
    replay.origin = provider.origin();
    Conversation {
        system_prompt: "system".into(),
        messages: tool_turn(vec![block("I should list the files.", Some(replay))]),
        tools: Vec::new(),
        ..Default::default()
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

/// What `server` recorded for `model`, saved or from this run.
fn records(server: &FakeServer, model: &str) -> Vec<RejectedItem> {
    let endpoint = rejections::endpoint_key("anthropic", &server.base_url);
    rejections::lookup(Target {
        endpoint: &endpoint,
        wire: "anthropic",
        style: Some("output_config"),
        model,
    })
    .into_iter()
    .map(|rejection| rejection.item)
    .collect()
}

#[tokio::test]
async fn a_refused_thinking_block_stays_out_of_its_conversation_once_the_retry_completes() {
    // GH100 product invariant 10.
    let server = FakeServer::start(vec![
        (400, BINDING_ERROR),
        (200, SAYS_DONE),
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
    assert!(
        records(&server, "claude-opus-5-5").is_empty(),
        "nothing saved: it's this conversation's"
    );

    // The next request in this conversation leaves the block out…
    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done));
    assert_eq!(thinking_blocks(&server.requests()[2]), 0);

    // …and another conversation still sends its own.
    let other = AnthropicProvider {
        conversation_id: "another-conversation".into(),
        ..provider.clone()
    };
    other
        .stream(replaying_conversation(&other))
        .collect::<Vec<_>>()
        .await;
    assert_eq!(thinking_blocks(&server.requests()[3]), 1);
}

#[tokio::test]
async fn a_passive_suggestion_sends_no_thinking_and_leaves_the_conversations_alone() {
    // Its system prompt and tools aren't the ones the blocks were made
    // with, so Anthropic would refuse them all, and the retry would drop
    // them from the conversation's own requests too.
    let server = FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-gh122-passive");

    let passive = Conversation {
        passive_suggestion: true,
        ..replaying_conversation(&provider)
    };
    let events: Vec<_> = provider.stream(passive).collect().await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done));
    provider
        .stream(replaying_conversation(&provider))
        .collect::<Vec<_>>()
        .await;

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "one request each, no retry");
    assert_eq!(thinking_blocks(&requests[0]), 0);
    assert_eq!(requests[0]["messages"][1]["content"][0]["type"], "text");
    assert_eq!(requests[0]["output_config"]["effort"], "high");
    assert_eq!(thinking_blocks(&requests[1]), 1, "the conversation's own");
}

#[tokio::test]
async fn a_failed_binding_retry_leaves_the_conversation_unchanged() {
    let server = FakeServer::start(vec![
        (400, BINDING_ERROR),
        (
            529,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded test-key"}}"#,
        ),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "claude-gh106-binding-fails");

    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("Overloaded") && !message.contains(&provider.api_key)),
        "{events:?}"
    );

    provider
        .stream(replaying_conversation(&provider))
        .collect::<Vec<_>>()
        .await;
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(thinking_blocks(&requests[2]), 1, "still sent");
}

#[tokio::test]
async fn an_unrelated_400_keeps_the_thinking_and_fails() {
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: must be at most 128000"}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-gh106-unrelated");

    let events: Vec<_> = provider
        .stream(replaying_conversation(&provider))
        .collect()
        .await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("max_tokens")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, "claude-gh106-unrelated").is_empty());
}

// ---- a refused thinking shape (#77, GH100 invariant 9) ----

const THINKING_ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking.type: adaptive thinking is not supported on this model"}}"#;

fn plain_conversation() -> Conversation {
    Conversation {
        system_prompt: "system".into(),
        messages: vec![NeutralMsg::User("hi".into())],
        tools: Vec::new(),
        ..Default::default()
    }
}

/// Discovery said `model` on `server` thinks with `types`.
fn discovered(server: &FakeServer, model: &str, types: &[&str], takes_effort: bool) {
    let server_key = model_cache::server_key("anthropic", &server.base_url);
    model_cache::modify_at(&model_cache::cache_path(), |cache| {
        cache.record_success(
            &server.base_url,
            &server_key,
            vec![ModelInfo {
                id: model.into(),
                effort: Some(EffortSpec {
                    levels: Some(vec!["low".into(), "medium".into(), "high".into()]),
                    thinking: Some(caps(types, takes_effort)),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            1,
        )
    })
    .unwrap();
}

#[tokio::test]
async fn a_refused_thinking_type_moves_on_to_the_next_shape_and_records_only_it() {
    let server = FakeServer::start(vec![
        (400, THINKING_ERROR),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    // Never discovered, so adaptive thinking is tried first; the thinking
    // shapes are on here.
    let provider = AnthropicProvider {
        thinking_shapes: SHAPES_ON,
        ..fake_provider(&server, "claude-gh77-adaptive-retry")
    };

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["thinking"]["type"], "adaptive");
    assert_eq!(requests[0]["output_config"]["effort"], "high");
    // The next shape for the level: `output_config.effort` alone.
    assert!(requests[1].get("thinking").is_none());
    assert_eq!(requests[1]["output_config"]["effort"], "high");
    assert_eq!(
        records(&server, "claude-gh77-adaptive-retry"),
        [RejectedItem::EffortShape {
            shape: EffortShape::AdaptiveThinking
        }]
    );

    // The next request starts from that shape.
    provider
        .stream(plain_conversation())
        .collect::<Vec<_>>()
        .await;
    let requests = server.requests();
    assert!(requests[2].get("thinking").is_none());
    assert_eq!(requests[2]["output_config"]["effort"], "high");
}

#[tokio::test]
async fn a_rejected_effort_field_is_retried_without_it_and_recorded_by_path() {
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"output_config.effort: This model does not support the effort parameter."}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-gh106-no-effort");

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests[0]["output_config"]["effort"], "high");
    assert!(requests[1].get("output_config").is_none());
    assert_eq!(
        records(&server, "claude-gh106-no-effort"),
        [RejectedItem::EffortField {
            path: "output_config.effort".into()
        }]
    );
}

#[tokio::test]
async fn a_rejected_display_keeps_adaptive_thinking_without_it() {
    // GH100 product invariant 8 / tech §1b: `display` is optional.
    let model = "claude-gh106-no-display";
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking.display: Extra inputs are not permitted"}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let provider = AnthropicProvider {
        thinking_shapes: SHAPES_ON,
        ..fake_provider(&server, model)
    };

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests[0]["thinking"]["display"], "summarized");
    assert_eq!(requests[1]["thinking"], json!({ "type": "adaptive" }));
    assert_eq!(requests[1]["output_config"]["effort"], "high");
    assert_eq!(
        records(&server, model),
        [RejectedItem::EffortField {
            path: "thinking.display".into()
        }]
    );

    // Later requests keep adaptive thinking, without `display`.
    provider
        .stream(plain_conversation())
        .collect::<Vec<_>>()
        .await;
    assert_eq!(
        server.requests()[2]["thinking"],
        json!({ "type": "adaptive" })
    );
}

#[tokio::test]
async fn a_model_reported_adaptive_gets_room_to_think_and_answer() {
    // #120 review: the thinking counts against `max_tokens`.
    let model = "claude-gh120-adaptive-room";
    let server = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    discovered(&server, model, &["adaptive"], true);
    let provider = fake_provider(&server, model);

    provider
        .stream(plain_conversation())
        .collect::<Vec<_>>()
        .await;

    let request = &server.requests()[0];
    assert_eq!(request["thinking"]["type"], "adaptive");
    assert_eq!(request["max_tokens"], ADAPTIVE_MAX_TOKENS);
}

#[tokio::test]
async fn the_limit_the_editor_shows_is_the_one_sent() {
    for (model, types) in [
        ("claude-gh139-adaptive", &["adaptive"][..]),
        ("claude-gh139-budget", &["enabled"][..]),
    ] {
        let server = FakeServer::start(vec![(200, SAYS_DONE)]).await;
        discovered(&server, model, types, true);
        let preset = catalog::preset_by_id("anthropic");
        let mut conn = Connection {
            base_url: server.base_url.clone(),
            model: model.into(),
            effort: Some("high".into()),
            ..Connection::from_preset(preset, server.base_url.clone())
        };
        conn.model_limits.insert(
            model.into(),
            ModelLimits {
                max_output: Some(5000),
                ..Default::default()
            },
        );
        let config = UncagedConfig {
            enabled: true,
            provider: conn.to_provider(),
        };

        providers::build(&config, "gh139", None, &Default::default())
            .stream(plain_conversation())
            .collect::<Vec<_>>()
            .await;

        let sent = server.requests()[0]["max_tokens"].clone();
        assert_eq!(sent, conn.limits_for(model).max_output.tokens, "{model}");
        assert!(sent.as_u64() > Some(5000), "{model}: raised for thinking");
    }
}

#[tokio::test]
async fn adaptive_thinking_with_no_report_keeps_the_connections_max_tokens() {
    // Adaptive is tried on every unreported ID, and a server capping output
    // lower would reject a raise with a 400 no shape answers.
    let server = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    let provider = unreported(&server, "claude-gh120-unreported-room", "high");

    provider
        .stream(plain_conversation())
        .collect::<Vec<_>>()
        .await;

    let request = &server.requests()[0];
    assert_eq!(request["thinking"]["type"], "adaptive");
    assert_eq!(request["max_tokens"], 1024);
}

#[tokio::test]
async fn a_connection_set_above_the_adaptive_floor_keeps_its_max_tokens() {
    let model = "claude-gh120-adaptive-own-room";
    let server = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    discovered(&server, model, &["adaptive"], true);
    let provider = AnthropicProvider {
        max_tokens: 64_000,
        ..fake_provider(&server, model)
    };

    provider
        .stream(plain_conversation())
        .collect::<Vec<_>>()
        .await;

    assert_eq!(server.requests()[0]["max_tokens"], 64_000);
}

#[tokio::test]
async fn a_partial_report_sends_disabled_at_off_and_adaptive_at_high() {
    // GH100 success 5p (#119 review): thinking types without effort levels.
    let model = "claude-gh119-partial";
    let server = FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let server_key = model_cache::server_key("anthropic", &server.base_url);
    model_cache::modify_at(&model_cache::cache_path(), |cache| {
        cache.record_success(
            &server.base_url,
            &server_key,
            vec![ModelInfo {
                id: model.into(),
                effort: Some(EffortSpec {
                    thinking: Some(caps(&["adaptive", "disabled"], false)),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            1,
        )
    })
    .unwrap();

    let off = AnthropicProvider {
        thinking_shapes: SHAPES_OFF,
        ..unreported(&server, model, "off")
    };
    off.stream(plain_conversation()).collect::<Vec<_>>().await;
    let high = unreported(&server, model, "high");
    high.stream(plain_conversation()).collect::<Vec<_>>().await;

    let requests = server.requests();
    assert_eq!(requests[0]["thinking"], json!({ "type": "disabled" }));
    assert!(requests[0].get("output_config").is_none());
    assert_eq!(
        requests[1]["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(requests[1]["output_config"], json!({ "effort": "high" }));
    // The report is what's read: an unreported model keeps the connection's.
    assert_eq!(requests[1]["max_tokens"], ADAPTIVE_MAX_TOKENS);
}

#[tokio::test]
async fn a_budget_constraint_is_a_trial_that_puts_max_tokens_back() {
    let model = "claude-gh77-budget-retry";
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"`max_tokens` must be greater than `thinking.budget_tokens`"}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    discovered(&server, model, &["enabled"], false);
    let provider = AnthropicProvider {
        thinking_shapes: SHAPES_ON,
        ..fake_provider(&server, model)
    };

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["thinking"],
        json!({ "type": "enabled", "budget_tokens": 4096 })
    );
    assert_eq!(requests[0]["max_tokens"], 8192);
    assert!(requests[1].get("thinking").is_none());
    assert!(requests[1].get("output_config").is_none());
    assert_eq!(requests[1]["max_tokens"], 1024);
    assert!(
        records(&server, model).is_empty(),
        "a trial records nothing"
    );
    // Low still sends its budget (GH100 success 5j).
    AnthropicProvider {
        effort: RequestEffort::exactly(Some("low")),
        ..provider
    }
    .stream(plain_conversation())
    .collect::<Vec<_>>()
    .await;
    assert_eq!(
        server.requests()[2]["thinking"],
        json!({ "type": "enabled", "budget_tokens": 1024 })
    );
}

#[tokio::test]
async fn a_refused_disabled_thinking_is_recorded_and_high_still_goes_out() {
    // GH100 product invariant 9, with the thinking shapes switched off.
    let model = "claude-gh106-disabled";
    let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking.type: disabled is not supported for this model"}}"#;
    let server = FakeServer::start(vec![(400, error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    discovered(&server, model, &["adaptive", "disabled"], true);
    let off = AnthropicProvider {
        effort: RequestEffort::exactly(Some("off")),
        thinking_shapes: SHAPES_OFF,
        ..fake_provider(&server, model)
    };

    let events: Vec<_> = off.stream(plain_conversation()).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests[0]["thinking"], json!({ "type": "disabled" }));
    assert!(
        requests[1].get("thinking").is_none(),
        "Off has no shape left"
    );
    assert_eq!(
        records(&server, model),
        [RejectedItem::EffortShape {
            shape: EffortShape::DisabledThinking
        }]
    );
    // High isn't affected: the switch still keeps it to `output_config.effort`.
    let high = AnthropicProvider {
        thinking_shapes: SHAPES_OFF,
        ..fake_provider(&server, model)
    };
    high.stream(plain_conversation()).collect::<Vec<_>>().await;
    let requests = server.requests();
    assert_eq!(requests[2]["output_config"]["effort"], "high");
    assert!(requests[2].get("thinking").is_none());
}

#[tokio::test]
async fn a_stream_that_ends_before_message_stop_is_an_error() {
    let cut_off = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hal"}}
"#;
    let server = FakeServer::start(vec![(200, cut_off)]).await;
    let provider = fake_provider(&server, "claude-gh106-cut-off");
    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;
    assert!(
        matches!(&events[..], [ProviderEvent::TextDelta(_), ProviderEvent::Error(message)]
            if message.contains("ended early")),
        "{events:?}"
    );
}

#[tokio::test]
async fn an_in_stream_error_is_retried_only_when_it_is_a_validation_failure() {
    let overloaded = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let server = FakeServer::start(vec![(200, overloaded), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-gh106-overloaded");
    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("Overloaded")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);

    let invalid = "data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"output_config.effort: This model does not support the effort parameter.\"}}\n\n";
    let server = FakeServer::start(vec![(200, invalid), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "claude-gh106-in-stream");
    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].get("output_config").is_none());
}

#[tokio::test]
async fn an_error_after_a_held_tool_call_ends_the_turn_without_running_it() {
    // Review of #120: a held call is output, so a validation error after it
    // isn't retried (and recorded) as if nothing had come.
    let sse = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_files\",\"input\":{}}}\n\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"output_config.effort: This model does not support the effort parameter.\"}}\n\n";
    let model = "claude-gh120-error-after-call";
    let server = FakeServer::start(vec![(200, sse), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, model);

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("output_config.effort")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, model).is_empty());
}

#[tokio::test]
async fn a_stream_that_ends_after_a_held_call_shows_what_followed_and_runs_nothing() {
    // Review of #120: text held after a call isn't lost when the stream ends
    // early.
    let sse = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_files\",\"input\":{}}}\n\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Reading.\"}}\n\n";
    let server = FakeServer::start(vec![(200, sse)]).await;
    let provider = fake_provider(&server, "claude-gh120-early-end-after-call");

    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

    assert!(
        matches!(&events[..], [ProviderEvent::TextDelta(text), ProviderEvent::Error(message)]
            if text == "Reading." && message.contains("ended early")),
        "{events:?}"
    );
}

// ---- no capability report: every ID alike (#109, GH100 invariant 3) ----

/// A Claude ID and an opaque one: with no capability report, each is sent the
/// same (GH100 success 5p).
const UNREPORTED: [&str; 2] = ["claude-gh109-x", "acme-gh109-x1"];

fn anthropic_error(message: &str) -> String {
    json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
        .to_string()
}

fn field(path: &str) -> RejectedItem {
    RejectedItem::EffortField { path: path.into() }
}

fn shape(shape: EffortShape) -> RejectedItem {
    RejectedItem::EffortShape { shape }
}

/// `model` on `server` at `level`, with the thinking shapes switched on.
fn unreported(server: &FakeServer, model: &str, level: &str) -> AnthropicProvider {
    AnthropicProvider {
        effort: RequestEffort::exactly(Some(level)),
        thinking_shapes: SHAPES_ON,
        ..fake_provider(server, model)
    }
}

/// `request`'s `key`, or `null` when it's not there.
fn at(request: &Value, key: &str) -> Value {
    request.get(key).cloned().unwrap_or(Value::Null)
}

#[tokio::test]
async fn with_no_capability_report_each_rejection_leads_to_the_next_shape() {
    // GH100 product invariant 3's table, success 4 and 5p.
    let extra_thinking = json!({"detail": [{
        "loc": ["body", "thinking"],
        "msg": "Extra inputs are not permitted",
        "type": "extra_forbidden",
    }]})
    .to_string();
    let effort_alone = (Value::Null, json!({ "effort": "high" }));
    let budget = (
        json!({ "type": "enabled", "budget_tokens": 4096 }),
        Value::Null,
    );
    let cases = [
        (
            400,
            anthropic_error("Unrecognized request argument supplied: thinking"),
            effort_alone.clone(),
            field("thinking"),
        ),
        (422, extra_thinking, effort_alone.clone(), field("thinking")),
        (
            400,
            THINKING_ERROR.to_string(),
            effort_alone.clone(),
            shape(EffortShape::AdaptiveThinking),
        ),
        (
            400,
            anthropic_error("thinking.type: Input should be 'enabled' or 'disabled'"),
            effort_alone.clone(),
            shape(EffortShape::AdaptiveThinking),
        ),
        (
            400,
            anthropic_error("output_config: Extra inputs are not permitted"),
            budget,
            field("output_config"),
        ),
        (
            400,
            anthropic_error("thinking.display: Extra inputs are not permitted"),
            (json!({ "type": "adaptive" }), json!({ "effort": "high" })),
            field("thinking.display"),
        ),
    ];
    for model in UNREPORTED {
        for (status, error, (thinking, output_config), recorded) in &cases {
            let server =
                FakeServer::start(vec![(*status, error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
            let provider = unreported(&server, model, "high");

            let events: Vec<_> = provider.stream(plain_conversation()).collect().await;

            assert_eq!(
                events.last(),
                Some(&ProviderEvent::Done),
                "{model}, {error}: {events:?}"
            );
            let requests = server.requests();
            assert_eq!(requests.len(), 2, "{model}, {error}");
            assert_eq!(
                requests[0]["thinking"],
                json!({ "type": "adaptive", "display": "summarized" }),
                "adaptive first"
            );
            assert_eq!(at(&requests[1], "thinking"), *thinking, "{model}, {error}");
            assert_eq!(
                at(&requests[1], "output_config"),
                *output_config,
                "{model}, {error}"
            );
            assert_eq!(
                records(&server, model),
                std::slice::from_ref(recorded),
                "{model}, {error}"
            );

            // Later turns start from that shape, so the level keeps reaching
            // the server.
            provider
                .stream(plain_conversation())
                .collect::<Vec<_>>()
                .await;
            let next = &server.requests()[2];
            assert_eq!(at(next, "thinking"), *thinking, "{model}, {error}");
            assert_eq!(
                at(next, "output_config"),
                *output_config,
                "{model}, {error}"
            );
        }
    }
}

#[tokio::test]
async fn with_no_capability_report_a_rejected_output_config_effort_leaves_a_budget_and_off() {
    // GH100 success 5o.
    let error =
        anthropic_error("output_config.effort: This model does not support the effort parameter.");
    for model in UNREPORTED {
        let server =
            FakeServer::start(vec![(400, &error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;

        let events: Vec<_> = unreported(&server, model, "high")
            .stream(plain_conversation())
            .collect()
            .await;

        assert_eq!(
            events.last(),
            Some(&ProviderEvent::Done),
            "{model}: {events:?}"
        );
        let requests = server.requests();
        assert_eq!(requests[0]["thinking"]["type"], "adaptive");
        assert_eq!(
            requests[1]["thinking"],
            json!({ "type": "enabled", "budget_tokens": 4096 })
        );
        assert!(requests[1].get("output_config").is_none(), "{model}");
        assert_eq!(records(&server, model), [field("output_config.effort")]);

        unreported(&server, model, "off")
            .stream(plain_conversation())
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            server.requests()[2]["thinking"],
            json!({ "type": "disabled" }),
            "{model}: Off can still disable"
        );
    }
}

#[tokio::test]
async fn with_no_capability_report_a_refused_off_leaves_high_its_adaptive_thinking() {
    // GH100 success 5f, with the thinking shapes on.
    let error = anthropic_error("thinking.type: disabled is not supported for this model");
    for model in UNREPORTED {
        let server =
            FakeServer::start(vec![(400, &error), (200, SAYS_DONE), (200, SAYS_DONE)]).await;

        let events: Vec<_> = unreported(&server, model, "off")
            .stream(plain_conversation())
            .collect()
            .await;

        assert_eq!(
            events.last(),
            Some(&ProviderEvent::Done),
            "{model}: {events:?}"
        );
        let requests = server.requests();
        assert_eq!(requests[0]["thinking"], json!({ "type": "disabled" }));
        assert!(requests[1].get("thinking").is_none(), "{model}");
        assert_eq!(
            records(&server, model),
            [shape(EffortShape::DisabledThinking)]
        );

        unreported(&server, model, "high")
            .stream(plain_conversation())
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            server.requests()[2]["thinking"]["type"],
            "adaptive",
            "{model}"
        );
    }
}

#[tokio::test]
async fn after_a_signature_retry_adaptive_thinking_is_still_sent() {
    // GH100 success 5u: a refused block is the history's, not `thinking`'s.
    for model in UNREPORTED {
        let server = FakeServer::start(vec![
            (400, BINDING_ERROR),
            (200, SAYS_DONE),
            (200, SAYS_DONE),
        ])
        .await;
        let provider = unreported(&server, model, "high");

        let events: Vec<_> = provider
            .stream(replaying_conversation(&provider))
            .collect()
            .await;

        assert_eq!(
            events.last(),
            Some(&ProviderEvent::Done),
            "{model}: {events:?}"
        );
        let requests = server.requests();
        assert_eq!(thinking_blocks(&requests[0]), 1);
        assert_eq!(
            thinking_blocks(&requests[1]),
            0,
            "the refused block is left out"
        );
        assert_eq!(requests[1]["thinking"]["type"], "adaptive", "{model}");
        assert!(records(&server, model).is_empty(), "{model}");

        provider
            .stream(replaying_conversation(&provider))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            server.requests()[2]["thinking"]["type"],
            "adaptive",
            "{model}: the next turn too"
        );
    }
}

#[tokio::test]
async fn renaming_a_model_changes_nothing_on_the_anthropic_wire_without_capabilities() {
    // GH100 success 0, third setup: the same menu, request shape and reasoning
    // sent back for a familiar-looking ID and an opaque one.
    let menu = |model: &str| {
        let mut conn = crate::connections::Connection::from_preset(
            crate::catalog::preset_by_id("anthropic"),
            "gh109-rename".into(),
        );
        conn.model = model.into();
        conn.effort = Some("high".into());
        model_cache::ModelCache::default()
            .inspect(&conn, model)
            .levels
    };
    assert_eq!(menu("claude-x"), menu("acme-x1"));
    assert_eq!(menu("acme-x1"), ["low", "medium", "high", "xhigh", "max"]);

    for thinking_shapes in [SHAPES_OFF, SHAPES_ON] {
        let mut sent = Vec::new();
        for model in ["claude-x", "acme-x1"] {
            let server = FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE)]).await;
            let high = AnthropicProvider {
                thinking_shapes,
                ..fake_provider(&server, model)
            };
            let default = AnthropicProvider {
                effort: RequestEffort::exactly(None),
                ..high.clone()
            };
            for provider in [&high, &default] {
                provider
                    .stream(replaying_conversation(provider))
                    .collect::<Vec<_>>()
                    .await;
            }
            let mut requests = server.requests();
            for request in &mut requests {
                request["model"] = json!("renamed");
            }
            sent.push(requests);
        }
        assert_eq!(sent[0], sent[1], "switch on: {thinking_shapes}");
        assert_eq!(thinking_blocks(&sent[0][0]), 1, "the reasoning goes back");
        // Default carries neither field.
        assert!(sent[0][1].get("thinking").is_none());
        assert!(sent[0][1].get("output_config").is_none());
    }
}

// ---- the request's size, and the end of the window (#139) ----

/// Events with this `message_start` usage, then a reply that stops with
/// `stop_reason` and `message_delta`'s usage.
fn counted(start: &str, stop_reason: &str, delta: &str) -> Vec<ProviderEvent> {
    let sse = format!(
        r#"data: {{"type":"message_start","message":{{"id":"m","usage":{start}}}}}
data: {{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","id":"toolu_1","name":"run_shell_command","input":{{}}}}}}
data: {{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":"{{\"command\":\"ls\"}}"}}}}
data: {{"type":"content_block_stop","index":0}}
data: {{"type":"message_delta","delta":{{"stop_reason":"{stop_reason}"}},"usage":{delta}}}
data: {{"type":"message_stop"}}
"#
    );
    let events = parse(&sse, sse.len());
    assert_eq!(events, parse(&sse, 5), "however it's split");
    events
}

#[test]
fn the_requests_size_includes_what_was_cached_and_comes_just_before_the_end() {
    let start = r#"{"input_tokens":10,"cache_read_input_tokens":5000,"cache_creation_input_tokens":200,"output_tokens":1}"#;
    let size = |input_tokens| ProviderEvent::Usage { input_tokens };
    // `message_delta` repeats it only on newer versions, as the total.
    for (delta, expected) in [
        (r#"{"output_tokens":9}"#, 5210),
        (
            r#"{"input_tokens":12,"cache_read_input_tokens":6000,"output_tokens":9}"#,
            6012,
        ),
    ] {
        let events = counted(start, "tool_use", delta);
        assert_eq!(
            events,
            [
                shell_call("toolu_1", "ls"),
                size(expected),
                ProviderEvent::Done
            ]
        );
    }
    for missing in ["{}", "null", r#"{"input_tokens":0}"#] {
        let events = counted(missing, "tool_use", "{}");
        assert_eq!(events, [shell_call("toolu_1", "ls"), ProviderEvent::Done]);
    }
}

#[test]
fn a_reply_that_filled_the_window_runs_no_call_and_says_so() {
    let start = r#"{"input_tokens":199000}"#;
    let events = counted(start, "model_context_window_exceeded", "{}");
    assert!(
        matches!(&events[..], [ProviderEvent::Usage { input_tokens: 199_000 }, ProviderEvent::CutOff(message)]
            if message.contains("context window") && message.contains("tool call wasn't run")),
        "{events:?}"
    );
}

#[test]
fn the_replay_filter_leaves_out_other_models_and_dropped_blocks() {
    let provider = provider("claude-gh139-replay", None);
    let block = |model: &str, signature: &str| Reasoning {
        text: "Hmm.".into(),
        replay: ReasoningReplay {
            origin: ReasoningOrigin::new(ReasoningWire::Anthropic, &provider.base_url, model),
            payload: ReasoningPayload::AnthropicThinking {
                signature: signature.into(),
            },
        },
    };
    let own = block(&provider.model, "gh139-sig");
    assert!(provider.replay_filter()(&own));
    assert!(!provider.replay_filter()(&block(
        "claude-other",
        "gh139-sig"
    )));
    replay_fallback::drop_blocks(
        &provider.conversation_id,
        vec![replay_fallback::block_id("gh139-sig")],
    );
    assert!(!provider.replay_filter()(&own));
}

#[tokio::test]
async fn a_moved_messages_endpoint_ends_the_turn_without_contacting_the_target() {
    let other = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    let location = format!("{}/private?token=hidden#fragment", other.base_url);
    let server = FakeServer::start(vec![(307, &location)]).await;
    let provider = fake_provider(&server, "moved-messages");
    let events: Vec<_> = provider.stream(plain_conversation()).collect().await;
    assert!(matches!(&events[..], [ProviderEvent::Error(message)]
        if message.contains(&other.base_url) && message.contains("307")
        && !message.contains("private") && !message.contains("hidden")));
    assert_eq!(server.requests().len(), 1);
    assert!(other.requests().is_empty());
}

#[tokio::test]
async fn anthropic_errors_keep_the_explanation_before_and_after_output() {
    let error =
        r#"{"type":"error","error":{"type":"authentication_error","message":"expired test-key"}}"#;
    let stream = format!("data: {error}\n\n");
    let after_text = format!(
        "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"Hello\"}}}}\n\n{stream}"
    );
    for (status, body, started) in [
        (401, error, false),
        (200, stream.as_str(), false),
        (200, after_text.as_str(), true),
    ] {
        let server = FakeServer::start(vec![(status, body)]).await;
        let provider = fake_provider(&server, "messages-diagnostic");
        let events: Vec<_> = provider.stream(plain_conversation()).collect().await;
        assert!(matches!(events.last(), Some(ProviderEvent::Error(message))
            if message.contains("expired") && !message.contains(&provider.api_key)));
        assert_eq!(
            matches!(events.first(), Some(ProviderEvent::TextDelta(t)) if t == "Hello"),
            started
        );
        assert_eq!(server.requests().len(), 1);
    }
}
