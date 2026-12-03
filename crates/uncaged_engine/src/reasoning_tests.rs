use serde_json::json;

use super::*;

fn replay(payload: ReasoningPayload) -> ReasoningReplay {
    ReasoningReplay {
        origin: ReasoningOrigin::new(
            ReasoningWire::Anthropic,
            "https://api.anthropic.com/",
            "claude-opus-5-5",
        ),
        payload,
    }
}

#[test]
fn a_replay_round_trips_through_server_message_data() {
    for payload in [
        ReasoningPayload::AnthropicThinking {
            signature: "EqQBCgIYAhIM1gbcDa9GJwZA".into(),
        },
        ReasoningPayload::AnthropicRedactedThinking {
            data: "EmwKAhgBEgy3va3pzix/LafPsn4a".into(),
        },
        ReasoningPayload::ChatCompletions {
            text_field: Some(ChatTextField::ReasoningContent),
            field_text: None,
            details: Vec::new(),
        },
        ReasoningPayload::ChatCompletions {
            text_field: Some(ChatTextField::Reasoning),
            field_text: Some("From the field.".into()),
            details: vec![json!({ "type": "reasoning.text", "text": "Derived.", "index": 0 })],
        },
        ReasoningPayload::ChatCompletions {
            text_field: None,
            field_text: None,
            details: vec![json!({ "type": "reasoning.encrypted", "data": "x", "index": 0 })],
        },
    ] {
        let replay = replay(payload);
        let data = replay.to_server_data();
        assert_eq!(ReasoningReplay::from_server_data(&data), Some(replay));
    }
}

#[test]
fn other_server_data_is_not_a_replay() {
    for data in [
        "",
        "opaque server bytes",
        "{}",
        r#"{"uncaged_reasoning_v2":{}}"#,
        r#"{"uncaged_reasoning_v1":{"origin":null}}"#,
    ] {
        assert_eq!(ReasoningReplay::from_server_data(data), None, "{data}");
    }
}

#[test]
fn the_origin_ignores_a_trailing_slash_and_nothing_else() {
    let block = Reasoning {
        text: String::new(),
        replay: replay(ReasoningPayload::AnthropicRedactedThinking { data: "d".into() }),
        after_tool_uses: 0,
        after_text: false,
    };
    let same = ReasoningOrigin::new(
        ReasoningWire::Anthropic,
        "https://api.anthropic.com",
        "claude-opus-5-5",
    );
    assert!(block.payload_for(&same).is_some());
    for other in [
        ReasoningOrigin::new(
            ReasoningWire::Anthropic,
            "https://api.anthropic.com",
            "claude-sonnet-5-5",
        ),
        ReasoningOrigin::new(
            ReasoningWire::Anthropic,
            "https://proxy.example",
            "claude-opus-5-5",
        ),
        ReasoningOrigin::new(
            ReasoningWire::ChatCompletions,
            "https://api.anthropic.com",
            "claude-opus-5-5",
        ),
    ] {
        assert!(block.payload_for(&other).is_none(), "{other:?}");
    }
}

#[test]
fn streamed_detail_fragments_join_by_index_and_type() {
    let mut details = Vec::new();
    for fragment in [
        json!({ "type": "reasoning.text", "text": "Let me ", "signature": null, "id": "r1", "format": "anthropic-claude-v1", "index": 0 }),
        json!({ "type": "reasoning.text", "text": "check.", "signature": null, "index": 0 }),
        json!({ "type": "reasoning.text", "text": "", "signature": "sig-1", "index": 0 }),
        json!({ "type": "reasoning.encrypted", "data": "enc", "id": "r2", "format": "anthropic-claude-v1", "index": 1 }),
        json!({ "type": "reasoning.summary", "summary": "no index" }),
    ] {
        merge_reasoning_detail(&mut details, &fragment);
    }
    assert_eq!(
        details,
        vec![
            json!({ "type": "reasoning.text", "text": "Let me check.", "signature": "sig-1", "id": "r1", "format": "anthropic-claude-v1", "index": 0 }),
            json!({ "type": "reasoning.encrypted", "data": "enc", "id": "r2", "format": "anthropic-claude-v1", "index": 1 }),
            json!({ "type": "reasoning.summary", "summary": "no index" }),
        ]
    );
}

#[test]
fn details_text_shows_text_and_summaries_only() {
    let fragments = [
        json!({ "type": "reasoning.summary", "summary": "Plan: " }),
        json!({ "type": "reasoning.encrypted", "data": "secret" }),
        json!({ "type": "reasoning.text", "text": "look first." }),
    ];
    assert_eq!(details_text(&fragments), "Plan: look first.");
}

#[test]
fn every_format_the_engine_reads_is_replayed() {
    for format in [
        ReasoningFormat::AnthropicThinking,
        ReasoningFormat::AnthropicRedactedThinking,
        ReasoningFormat::ReasoningContent,
        ReasoningFormat::Reasoning,
        ReasoningFormat::ReasoningDetails,
    ] {
        assert!(is_replayed(format), "{format:?}");
    }
}
