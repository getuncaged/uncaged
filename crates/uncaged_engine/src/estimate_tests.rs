use serde_json::json;

use super::*;
use crate::model::{AssistantTurn, ToolResult, ToolSpec, ToolUse};
use crate::reasoning::{ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire};

fn conversation() -> Conversation {
    Conversation {
        system_prompt: "s".repeat(350),
        messages: vec![
            NeutralMsg::User("u".repeat(35)),
            NeutralMsg::Assistant(AssistantTurn::new(
                Some("ok"),
                vec![ToolUse {
                    id: "1".into(),
                    name: "read".into(),
                    input: json!({"path": "a"}),
                }],
            )),
            NeutralMsg::ToolResults(vec![ToolResult {
                id: "1".into(),
                content: "r".repeat(3500),
                is_error: false,
            }]),
        ],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "d".repeat(70),
            schema: json!({}),
        }],
        passive_suggestion: false,
    }
}

fn total(usage: &ConversationUsageMetadata) -> u32 {
    let segments = &usage.context_window_segments;
    segments.iter().map(|segment| segment.token_count).sum()
}

#[test]
fn text_counts_by_the_kind_of_character() {
    assert_eq!(text(""), 0.);
    assert_eq!(text(&"a".repeat(35)).round(), 10.);
    assert_eq!(text("{}();1"), 3.);
    assert_eq!(text("éé"), 1.);
    assert_eq!(text("日本"), 3.);
    assert_eq!(text("🙂"), 1.5);
}

#[test]
fn every_part_of_the_request_and_the_reply_counts() {
    let mut estimate = ContextEstimate::of(&conversation(), |_| true);
    let before = estimate.usage(None);
    let sizes: Vec<u32> = before
        .context_window_segments
        .iter()
        .map(|segment| segment.token_count)
        .collect();
    assert_eq!(sizes[0], 100, "system prompt");
    assert!((33..=36).contains(&sizes[1]), "tools: {sizes:?}");
    assert!((1020..=1050).contains(&sizes[2]), "messages: {sizes:?}");
    assert_eq!(before.total_input_tokens, 0, "nothing reported");

    estimate.add_reply(&"a".repeat(350));
    estimate.add_call("read", &json!({"path": "b"}));
    let grown = total(&estimate.usage(None)) - total(&before);
    assert!((104..=112).contains(&grown), "{grown}");
}

#[test]
fn a_reported_size_scales_the_estimate_unless_it_cant_be_the_same_text() {
    let mut estimate = ContextEstimate::of(&conversation(), |_| true);
    estimate.add_reply(&"a".repeat(3500));
    let raw = f64::from(total(&estimate.usage(None)));
    let request = raw - 1000.;
    let scaled = |ratio: f64| {
        let reported = (request * ratio) as u32;
        let usage = estimate.usage(Some(reported));
        assert_eq!(usage.total_input_tokens, reported);
        f64::from(total(&usage)) / raw
    };
    // The reply is scaled along with the request it answers.
    for ratio in [0.6, 1., 1.5, 1.9] {
        assert!((scaled(ratio) - ratio).abs() < 0.01, "{ratio}");
    }
    // Such as a server that counts only what it hadn't cached.
    for ratio in [0.01, 0.4, 3.] {
        assert_eq!(scaled(ratio), 1., "{ratio}");
    }
}

#[test]
fn an_empty_conversation_and_a_count_of_nothing_are_no_trouble() {
    let usage = ContextEstimate::of(&Conversation::default(), |_| true).usage(Some(0));
    assert_eq!(total(&usage), 0);
}

#[test]
fn only_the_reasoning_a_request_sends_back_counts() {
    let thought = |model: &str| {
        AssistantPart::Reasoning(Reasoning {
            text: "a".repeat(3500),
            replay: ReasoningReplay {
                origin: ReasoningOrigin::new(ReasoningWire::Anthropic, "", model),
                payload: ReasoningPayload::AnthropicThinking {
                    signature: "s".into(),
                },
            },
        })
    };
    let conversation = Conversation {
        messages: vec![NeutralMsg::Assistant(AssistantTurn {
            parts: vec![
                thought("a"),
                thought("b"),
                AssistantPart::Text("a".repeat(35)),
            ],
        })],
        ..Default::default()
    };
    let size = |sends_back: fn(&Reasoning) -> bool| {
        total(&ContextEstimate::of(&conversation, sends_back).usage(None))
    };
    assert_eq!(size(|_| true), 2014);
    assert_eq!(size(|block| block.replay.origin.model == "b"), 1014);
    assert_eq!(size(|_| false), 14);
}

/// #139 review: a reply cut off while it was thinking isn't sent back at all.
#[test]
fn a_turn_of_only_reasoning_counts_nothing() {
    let turn = AssistantTurn {
        parts: vec![AssistantPart::Reasoning(Reasoning {
            text: "a".repeat(3500),
            replay: ReasoningReplay {
                origin: ReasoningOrigin::new(ReasoningWire::Anthropic, "", "a"),
                payload: ReasoningPayload::AnthropicThinking {
                    signature: "s".into(),
                },
            },
        })],
    };
    let conversation = Conversation {
        messages: vec![NeutralMsg::Assistant(turn)],
        ..Default::default()
    };
    let mut estimate = ContextEstimate::of(&conversation, |_| true);
    assert_eq!(total(&estimate.usage(None)), 0);

    // Nor while it streams, until something follows the reasoning.
    estimate.add_reasoning(&"a".repeat(3500));
    assert_eq!(total(&estimate.usage(None)), 0);
    estimate.add_reply(&"a".repeat(35));
    assert_eq!(total(&estimate.usage(None)), 1010);
}

#[test]
fn a_new_message_counts_as_it_will_in_the_conversation() {
    let texts = [
        "Why does this fail?",
        "$ cargo test",
        "error[E0308]: mismatched types",
    ];
    let sent = Conversation {
        messages: vec![NeutralMsg::User(texts.concat())],
        ..Default::default()
    };
    let estimate = ContextEstimate::of(&sent, |_| true);
    assert_eq!(message_tokens(texts), estimate.messages.ceil() as u32);
}
