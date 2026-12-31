use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{OpenAiProvider, StreamState, build_messages};
use crate::catalog;
use crate::config::UncagedConfig;
use crate::connections::Connection;
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::model::{
    AssistantPart, AssistantTurn, Conversation, NeutralMsg, ToolResult, ToolSpec, ToolUse,
};
use crate::providers::fake_server::FakeServer;
use crate::providers::retry::{MISSING_REASONING_NOTE, Omissions};
use crate::providers::sse::SseDecoder;
use crate::providers::{self, Provider as _, ProviderEvent, request_effort};
use crate::reasoning::{
    ChatTextField, Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
use crate::rejections::{self, Omission, RejectedItem, Rejection, Target};

fn provider(base_url: &str, model: &str, effort: Option<&str>) -> OpenAiProvider {
    OpenAiProvider {
        base_url: base_url.into(),
        headers: Ok(Default::default()),
        api_key: None,
        model: model.into(),
        max_tokens: 4096,
        effort: RequestEffort::exactly(effort),
        effort_style: EffortStyle::ReasoningEffort,
        router: false,
        controls: Default::default(),
    }
}

fn with_style(mut provider: OpenAiProvider, style: EffortStyle) -> OpenAiProvider {
    provider.effort_style = style;
    provider
}

fn simple_conversation() -> Conversation {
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

/// The effort `run` would put on the request.
fn effort_for(provider: &OpenAiProvider) -> Option<String> {
    request_effort(
        &provider.effort,
        &Omissions::default(),
        provider.effort_style,
    )
}

#[test]
fn with_default_the_body_is_unchanged() {
    let provider = provider("http://localhost:1234/v1", "qwen", None);
    let body = provider.request_body(&simple_conversation(), effort_for(&provider).as_deref());
    assert_eq!(
        body,
        json!({
            "model": "qwen",
            "messages": [
                { "role": "system", "content": "be brief" },
                { "role": "user", "content": "hi" },
            ],
            "stream": true,
            "max_tokens": 4096,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_files",
                    "description": "Read files",
                    "parameters": { "type": "object" },
                },
            }],
            "tool_choice": "auto",
        })
    );
}

#[test]
fn openai_itself_is_sent_the_output_limit_under_its_current_name() {
    let limits = |base_url: &str| {
        let body = provider(base_url, "gpt-5", None).request_body(&simple_conversation(), None);
        (
            body.get("max_completion_tokens").cloned(),
            body.get("max_tokens").cloned(),
        )
    };
    assert_eq!(
        limits("https://api.openai.com/v1"),
        (Some(json!(4096)), None)
    );
    for base_url in ["https://openrouter.ai/api/v1", "http://localhost:1234/v1"] {
        assert_eq!(limits(base_url), (None, Some(json!(4096))), "{base_url}");
    }
}

#[test]
fn a_level_is_sent_as_reasoning_effort_in_the_providers_own_name() {
    let provider = provider("https://api.openai.com/v1", "gpt-5", Some("minimal"));
    let body = provider.request_body(&simple_conversation(), effort_for(&provider).as_deref());
    assert_eq!(body["reasoning_effort"], "minimal");

    // Unknown manual names are sent verbatim.
    let provider = self::provider("http://gpu:8000/v1", "my-model", Some("turbo"));
    assert_eq!(effort_for(&provider).as_deref(), Some("turbo"));
}

#[test]
fn every_model_is_sent_its_level_whatever_its_id() {
    // No model family is held back (GH100 product invariant 1): DeepSeek and
    // Kimi on any host, and every model on OpenRouter, in either style.
    let deepseek = provider("http://gpu:8000/v1", "deepseek-reasoner", Some("high"));
    let body = deepseek.request_body(&simple_conversation(), effort_for(&deepseek).as_deref());
    assert_eq!(body["reasoning_effort"], "high");

    let kimi = provider(
        "https://api.moonshot.ai/v1",
        "kimi-k2-thinking",
        Some("low"),
    );
    assert_eq!(effort_for(&kimi).as_deref(), Some("low"));

    for model in [
        "openai/gpt-5",
        "deepseek/deepseek-r1",
        "moonshotai/kimi-k2-thinking",
        "acme/x1",
    ] {
        // OpenRouter's preset sends the `reasoning` object (#75).
        let openrouter = with_style(
            provider("https://openrouter.ai/api/v1", model, Some("low")),
            EffortStyle::ReasoningObject,
        );
        let body =
            openrouter.request_body(&simple_conversation(), effort_for(&openrouter).as_deref());
        assert_eq!(body["reasoning"], json!({ "effort": "low" }), "{model}");
        let changed = with_style(openrouter, EffortStyle::ReasoningEffort);
        assert_eq!(effort_for(&changed).as_deref(), Some("low"), "{model}");
    }
}

#[test]
fn each_style_puts_its_own_field_on_the_body() {
    let base = provider("http://gpu:8000/v1", "qwen3", Some("high"));
    let fields = |body: &Value| {
        ["reasoning_effort", "reasoning", "output_config"]
            .into_iter()
            .filter(|field| body.get(field).is_some())
            .collect::<Vec<_>>()
    };

    let body = base.request_body(&simple_conversation(), Some("high"));
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(fields(&body), ["reasoning_effort"]);

    let object = with_style(base.clone(), EffortStyle::ReasoningObject);
    assert_eq!(effort_for(&object).as_deref(), Some("high"));
    let body = object.request_body(&simple_conversation(), Some("high"));
    assert_eq!(body["reasoning"], json!({ "effort": "high" }));
    assert_eq!(fields(&body), ["reasoning"]);

    // "Never send" sends nothing, and puts nothing on the body even if handed a
    // level.
    let never = with_style(base, EffortStyle::Never);
    assert_eq!(effort_for(&never), None);
    let body = never.request_body(&simple_conversation(), Some("high"));
    assert!(fields(&body).is_empty());
}

#[tokio::test]
async fn a_rejected_reasoning_object_is_retried_without_it() {
    let server = FakeServer::start(vec![
        (
            400,
            r#"{"error":{"message":"Unrecognized request argument supplied: reasoning","code":400}}"#,
        ),
        (200, STOPS),
    ])
    .await;
    let provider = with_style(
        provider(&server.base_url, "gh75-retry-model", Some("high")),
        EffortStyle::ReasoningObject,
    );

    let events: Vec<ProviderEvent> = provider.stream(simple_conversation()).collect().await;
    assert!(
        matches!(events.as_slice(), [ProviderEvent::Done]),
        "{events:?}"
    );
    let bodies = server.requests();
    assert_eq!(bodies.len(), 2, "one retry");
    assert_eq!(bodies[0]["reasoning"], json!({ "effort": "high" }));
    assert!(bodies[1].get("reasoning").is_none());
    assert!(bodies[1].get("reasoning_effort").is_none());
    assert_eq!(bodies[1]["model"], "gh75-retry-model");
    assert_eq!(
        records(&server, "reasoning", "gh75-retry-model"),
        [RejectedItem::EffortField {
            path: "reasoning".into()
        }],
        "the object's name rejects the whole object"
    );
}

// ---- reasoning (#80) ----

fn origin(base_url: &str, model: &str) -> ReasoningOrigin {
    ReasoningOrigin::new(ReasoningWire::ChatCompletions, base_url, model)
}

fn deepseek() -> ReasoningOrigin {
    origin("https://api.deepseek.com", "deepseek-reasoner")
}

fn openrouter() -> ReasoningOrigin {
    origin("https://openrouter.ai/api/v1", "anthropic/claude-opus-5.5")
}

/// Feeds a recorded SSE stream through the decoder `chunk` bytes at a time.
fn parse(origin: ReasoningOrigin, sse: &str, chunk: usize) -> Vec<ProviderEvent> {
    let mut decoder = SseDecoder::new();
    let mut stream = StreamState::new(origin);
    let mut out = Vec::new();
    for bytes in sse.as_bytes().chunks(chunk) {
        for payload in decoder.push(bytes) {
            if stream.on_payload(&payload, &mut out) {
                return out;
            }
        }
    }
    stream.finish(&mut out);
    out
}

fn chat_replay(
    origin: ReasoningOrigin,
    text_field: Option<ChatTextField>,
    details: Vec<Value>,
) -> Option<ReasoningReplay> {
    Some(ReasoningReplay {
        origin,
        payload: ReasoningPayload::ChatCompletions {
            text_field,
            field_text: None,
            details,
        },
    })
}

fn ls_call(id: &str) -> ProviderEvent {
    ProviderEvent::ToolCall {
        id: id.into(),
        name: "run_shell_command".into(),
        input: json!({ "command": "ls" }),
    }
}

/// DeepSeek's thinking mode: `reasoning_content` deltas, then the reply.
const DEEPSEEK_TOOL_TURN: &str = r#"data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":null,"reasoning_content":""},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":null,"reasoning_content":"The user wants "},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":null,"reasoning_content":"a listing – ok."},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Listing.","reasoning_content":null},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"run_shell_command","arguments":"{\"command\":"}}]},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]},"finish_reason":null}]}

data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;

#[test]
fn reasoning_content_streams_as_one_reasoning_block() {
    let expected = vec![
        ProviderEvent::ReasoningDelta("The user wants ".into()),
        ProviderEvent::ReasoningDelta("a listing – ok.".into()),
        ProviderEvent::ReasoningEnd(chat_replay(
            deepseek(),
            Some(ChatTextField::ReasoningContent),
            Vec::new(),
        )),
        ProviderEvent::TextDelta("Listing.".into()),
        ls_call("call_1"),
        ProviderEvent::Done,
    ];
    for chunk in [DEEPSEEK_TOOL_TURN.len(), 13, 1] {
        assert_eq!(
            parse(deepseek(), DEEPSEEK_TOOL_TURN, chunk),
            expected,
            "chunk {chunk}"
        );
    }
}

/// OpenRouter: a `reasoning` string alongside `reasoning_details`, whose
/// text detail streams in fragments (signature last) followed by an
/// encrypted one; then a tool call with no text.
const OPENROUTER_TOOL_TURN: &str = r#"data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"Let me ","reasoning_details":[{"type":"reasoning.text","text":"Let me ","signature":null,"id":"rd-1","format":"anthropic-claude-v1","index":0}]},"finish_reason":null}]}

data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"check.","reasoning_details":[{"type":"reasoning.text","text":"check.","signature":null,"format":"anthropic-claude-v1","index":0}]},"finish_reason":null}]}

data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[{"type":"reasoning.text","text":"","signature":"sig-abc","format":"anthropic-claude-v1","index":0}]},"finish_reason":null}]}

data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[{"type":"reasoning.encrypted","data":"enc-xyz","id":"rd-2","format":"anthropic-claude-v1","index":1}]},"finish_reason":null}]}

data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[],"tool_calls":[{"index":0,"id":"toolu_9","type":"function","function":{"name":"run_shell_command","arguments":"{\"command\":\"ls\"}"}}]},"finish_reason":null}]}

data: {"id":"gen-1","choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[]},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;

fn openrouter_details() -> Vec<Value> {
    vec![
        json!({ "type": "reasoning.text", "text": "Let me check.", "signature": "sig-abc", "id": "rd-1", "format": "anthropic-claude-v1", "index": 0 }),
        json!({ "type": "reasoning.encrypted", "data": "enc-xyz", "id": "rd-2", "format": "anthropic-claude-v1", "index": 1 }),
    ]
}

#[test]
fn reasoning_details_are_kept_whole_and_the_reasoning_text_is_shown() {
    let expected = vec![
        ProviderEvent::ReasoningDelta("Let me ".into()),
        ProviderEvent::ReasoningDelta("check.".into()),
        ProviderEvent::ReasoningEnd(chat_replay(
            openrouter(),
            Some(ChatTextField::Reasoning),
            openrouter_details(),
        )),
        ls_call("toolu_9"),
        ProviderEvent::Done,
    ];
    for chunk in [OPENROUTER_TOOL_TURN.len(), 11] {
        assert_eq!(
            parse(openrouter(), OPENROUTER_TOOL_TURN, chunk),
            expected,
            "chunk {chunk}"
        );
    }
}

#[test]
fn a_block_whose_text_did_not_all_come_from_its_field_keeps_that_fields_text_apart() {
    // Text, then a details-only chunk whose readable text is shown too: the
    // block's text isn't the field's alone, so the field's goes back on its
    // own.
    let mixed = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"From the field. \",",
        "\"reasoning_details\":[{\"type\":\"reasoning.text\",\"text\":\"From the field. \",\"index\":0}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_details\":",
        "[{\"type\":\"reasoning.text\",\"text\":\"Derived.\",\"index\":0}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (shown, end) = reasoning_block(&parse(openrouter(), mixed, mixed.len()));
    assert_eq!(shown, "From the field. Derived.");
    assert!(
        matches!(end, ReasoningPayload::ChatCompletions {
            text_field: Some(ChatTextField::Reasoning),
            field_text: Some(ref text),
            ref details,
        } if text == "From the field. " && !details.is_empty()),
        "{end:?}"
    );
}

/// A parsed stream's reasoning block: the text shown, and how it goes back.
fn reasoning_block(events: &[ProviderEvent]) -> (String, ReasoningPayload) {
    let shown = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::ReasoningDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let end = events
        .iter()
        .find_map(|event| match event {
            ProviderEvent::ReasoningEnd(Some(replay)) => Some(replay.payload.clone()),
            _ => None,
        })
        .expect("a reasoning block");
    (shown, end)
}

#[test]
fn details_alone_show_their_readable_text() {
    let sse = r#"data: {"choices":[{"index":0,"delta":{"reasoning_details":[{"type":"reasoning.summary","summary":"Plan it.","index":0}]},"finish_reason":null}]}
data: {"choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":"stop"}]}
data: [DONE]
"#;
    assert_eq!(
        parse(openrouter(), sse, sse.len()),
        vec![
            ProviderEvent::ReasoningDelta("Plan it.".into()),
            ProviderEvent::ReasoningEnd(chat_replay(
                openrouter(),
                None,
                vec![json!({ "type": "reasoning.summary", "summary": "Plan it.", "index": 0 })],
            )),
            ProviderEvent::TextDelta("Done.".into()),
            ProviderEvent::Done,
        ]
    );
}

#[test]
fn a_reasoning_field_without_a_done_marker_still_ends() {
    // Ollama names it `reasoning`; this stream is cut before `[DONE]`.
    let ollama = origin("http://localhost:11434/v1", "qwen3");
    let sse = r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"Thinking..."},"finish_reason":null}]}
"#;
    assert_eq!(
        parse(ollama.clone(), sse, 4),
        vec![
            ProviderEvent::ReasoningDelta("Thinking...".into()),
            ProviderEvent::ReasoningEnd(chat_replay(
                ollama,
                Some(ChatTextField::Reasoning),
                Vec::new()
            )),
            ProviderEvent::Done,
        ]
    );
}

// ---- a reply cut off by the output limit (#124) ----

/// A reply stopped by `max_tokens`: `chunks`, then `finish_reason` `"length"`,
/// then `[DONE]`.
fn cut_off_by_the_limit(chunks: &str) -> String {
    format!(
        "{chunks}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"length\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

/// Text, then a tool call whose arguments stop partway.
const TEXT_THEN_A_CUT_CALL: &str = r#"data: {"choices":[{"index":0,"delta":{"content":"Writing it."},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"run_shell_command","arguments":"{\"command\":\"cat > no"}}]},"finish_reason":null}]}

"#;

#[test]
fn a_tool_call_cut_off_by_the_output_limit_is_not_run_and_the_reply_fails() {
    let sse = cut_off_by_the_limit(TEXT_THEN_A_CUT_CALL);
    for chunk in [sse.len(), 7, 1] {
        let events = parse(deepseek(), &sse, chunk);
        assert!(
            matches!(&events[..], [ProviderEvent::TextDelta(text), ProviderEvent::CutOff(message)]
                if text == "Writing it."
                    && message.contains("output limit")
                    && message.contains("tool call wasn't run")),
            "chunk {chunk}: {events:?}"
        );
    }
}

#[test]
fn a_call_cut_off_before_its_arguments_is_not_run_with_empty_ones() {
    // Before #124 its arguments parsed to `{}`, and a tool with no required
    // arguments would have run.
    let sse = cut_off_by_the_limit(
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"run_shell_command","arguments":"{\"command\":\"ls\"}"}},{"index":1,"id":"call_2","type":"function","function":{"name":"read_files","arguments":""}}]},"finish_reason":null}]}

"#,
    );
    let events = parse(deepseek(), &sse, sse.len());
    assert!(
        matches!(&events[..], [ProviderEvent::CutOff(message)]
            if message.contains("tool calls weren't run")),
        "{events:?}"
    );
}

#[test]
fn a_reply_cut_off_while_reasoning_fails_after_its_reasoning() {
    // Before #124 it ended with no text, no call and no error.
    let sse = cut_off_by_the_limit(
        r#"data: {"choices":[{"index":0,"delta":{"content":null,"reasoning_content":"Let me think about"},"finish_reason":null}]}

"#,
    );
    let events = parse(deepseek(), &sse, 5);
    assert!(
        matches!(&events[..], [
            ProviderEvent::ReasoningDelta(text),
            // Cut off, so it can't be sent back.
            ProviderEvent::ReasoningEnd(None),
            ProviderEvent::CutOff(message),
        ] if text == "Let me think about"
            && message.contains("output limit")
            && !message.contains("wasn't run")),
        "{events:?}"
    );
}

#[test]
fn reasoning_that_finished_before_the_cut_off_is_kept() {
    let sse = cut_off_by_the_limit(
        r#"data: {"choices":[{"index":0,"delta":{"content":null,"reasoning_content":"Short plan."},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"content":"Here is the long"},"finish_reason":null}]}

"#,
    );
    let events = parse(deepseek(), &sse, sse.len());
    assert!(
        matches!(&events[..], [
            ProviderEvent::ReasoningDelta(_),
            ProviderEvent::ReasoningEnd(replay),
            ProviderEvent::TextDelta(_),
            ProviderEvent::CutOff(message),
        ] if *replay == chat_replay(deepseek(), Some(ChatTextField::ReasoningContent), Vec::new())
            && message.contains("output limit")),
        "{events:?}"
    );
}

#[test]
fn a_cut_off_reply_without_a_done_marker_still_fails() {
    let sse = cut_off_by_the_limit(TEXT_THEN_A_CUT_CALL).replace("data: [DONE]\n\n", "");
    let events = parse(deepseek(), &sse, sse.len());
    assert!(
        matches!(events.last(), Some(ProviderEvent::CutOff(message))
            if message.contains("tool call wasn't run")),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::ToolCall { .. } | ProviderEvent::Done)),
        "{events:?}"
    );
}

fn reasoning(text: &str, replay: Option<ReasoningReplay>) -> Reasoning {
    Reasoning {
        text: text.into(),
        replay: replay.unwrap(),
    }
}

fn conversation(text: Option<&str>, reasoning: Vec<Reasoning>) -> Conversation {
    Conversation {
        system_prompt: "system".into(),
        messages: vec![
            NeutralMsg::User("list files".into()),
            NeutralMsg::Assistant({
                let mut turn = AssistantTurn::new(
                    text,
                    vec![ToolUse {
                        id: "call_1".into(),
                        name: "run_shell_command".into(),
                        input: json!({ "command": "ls" }),
                    }],
                );
                turn.parts
                    .extend(reasoning.into_iter().map(AssistantPart::Reasoning));
                turn
            }),
            NeutralMsg::ToolResults(vec![ToolResult {
                id: "call_1".into(),
                content: "a.txt".into(),
                is_error: false,
            }]),
        ],
        tools: Vec::new(),
        ..Default::default()
    }
}

#[test]
fn reasoning_content_goes_back_on_the_tool_turn() {
    let conversation = conversation(
        Some("Listing."),
        vec![reasoning(
            "The user wants a listing – ok.",
            chat_replay(
                deepseek(),
                Some(ChatTextField::ReasoningContent),
                Vec::new(),
            ),
        )],
    );

    let built = build_messages(&conversation, &deepseek(), &Omissions::default());

    assert_eq!(
        built[2],
        json!({
            "role": "assistant",
            "content": "Listing.",
            "reasoning_content": "The user wants a listing – ok.",
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": { "name": "run_shell_command", "arguments": "{\"command\":\"ls\"}" },
            }],
        })
    );
    assert_eq!(built[3]["role"], "tool");
}

#[test]
fn a_tool_turn_without_tokens_keeps_the_same_origins_reasoning_content_field() {
    let mut history = conversation(None, vec![]);
    let plain = build_messages(&history, &deepseek(), &Omissions::default());
    assert!(plain[2].get("reasoning_content").is_none());

    history.push_reasoning(
        "Next.",
        chat_replay(deepseek(), Some(ChatTextField::ReasoningContent), vec![]).unwrap(),
    );
    history.push_assistant_text("Done.");
    let built = build_messages(&history, &deepseek(), &Omissions::default());
    assert_eq!(built[2]["reasoning_content"], "");
    assert!(built[3].get("reasoning_content").is_none());
    assert_eq!(built[4]["reasoning_content"], "Next.");

    let withheld = Omissions {
        omit_replay: true,
        ..Default::default()
    };
    for messages in [
        build_messages(&history, &deepseek(), &withheld),
        build_messages(&history, &openrouter(), &Omissions::default()),
    ] {
        assert!(
            messages
                .iter()
                .all(|m| m.get("reasoning_content").is_none())
        );
    }
}

#[test]
fn restored_tool_turn_replays_reasoning_content_alongside_proxy_details() {
    let details = json!([{"type": "reasoning.text", "text": "Check files."}]);
    let replay = chat_replay(
        deepseek(),
        Some(ChatTextField::ReasoningContent),
        details.as_array().unwrap().clone(),
    )
    .unwrap();
    let restored = ReasoningReplay::from_server_data(&replay.to_server_data());
    let conversation = conversation(None, vec![reasoning("Check files.", restored)]);

    let built = build_messages(&conversation, &deepseek(), &Omissions::default());
    assert_eq!(built[2]["reasoning_content"], "Check files.");
    assert_eq!(built[2]["reasoning_details"], details);
    assert_eq!(built[2]["tool_calls"][0]["id"], built[3]["tool_call_id"]);
    assert!(built[3].get("reasoning_content").is_none());

    let omissions = Omissions {
        replay_fields: vec!["messages[].reasoning_content".into()],
        ..Default::default()
    };
    let built = build_messages(&conversation, &deepseek(), &omissions);
    assert!(built[2].get("reasoning_content").is_none());
    assert_eq!(built[2]["reasoning_details"], details);
}

#[test]
fn reasoning_details_go_back_as_they_came() {
    let conversation = conversation(
        None,
        vec![reasoning(
            "Let me check.",
            chat_replay(
                openrouter(),
                Some(ChatTextField::Reasoning),
                openrouter_details(),
            ),
        )],
    );

    let built = build_messages(&conversation, &openrouter(), &Omissions::default());

    assert_eq!(
        built[2]["reasoning_details"],
        Value::Array(openrouter_details())
    );
    // The details carry the text; it isn't sent twice.
    assert!(built[2].get("reasoning").is_none(), "{:#}", built[2]);
}

#[test]
fn a_reasoning_field_goes_back_under_its_own_name() {
    let ollama = origin("http://localhost:11434/v1", "qwen3");
    let conversation = conversation(
        Some("Listing."),
        vec![reasoning(
            "Thinking...",
            chat_replay(ollama.clone(), Some(ChatTextField::Reasoning), Vec::new()),
        )],
    );

    let built = build_messages(&conversation, &ollama, &Omissions::default());

    assert_eq!(built[2]["reasoning"], "Thinking...");
    assert!(built[2].get("reasoning_content").is_none());
}

#[test]
fn reasoning_from_another_model_or_server_is_dropped() {
    let conversation = conversation(
        Some("Listing."),
        vec![reasoning(
            "The user wants a listing.",
            chat_replay(
                deepseek(),
                Some(ChatTextField::ReasoningContent),
                Vec::new(),
            ),
        )],
    );

    for other in [
        origin("https://api.deepseek.com", "deepseek-chat"),
        origin("https://openrouter.ai/api/v1", "deepseek-reasoner"),
    ] {
        let built = build_messages(&conversation, &other, &Omissions::default());
        assert!(built[2].get("reasoning_content").is_none(), "{other:?}");
        assert_eq!(built[2]["content"], "Listing.");
    }
}

// ---- falling back when a server rejects replayed reasoning ----

const SAYS_DONE: &str = r#"data: {"choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":"stop"}]}
data: [DONE]
"#;

const UNKNOWN_FIELD: &str = r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_content","type":"invalid_request_error"}}"#;

const NO_EFFORT: &str = r#"{"error":{"message":"reasoning_effort is not supported with this model","type":"invalid_request_error"}}"#;

/// The fallback tests' provider: a vLLM-style `reasoning_content` server with
/// effort at High, so the effort fallback has something to take off.
fn fake_provider(server: &FakeServer, model: &str) -> OpenAiProvider {
    OpenAiProvider {
        base_url: server.base_url.clone(),
        headers: Ok(Default::default()),
        api_key: None,
        model: model.into(),
        max_tokens: 1024,
        effort: RequestEffort::exactly(Some("high")),
        effort_style: EffortStyle::ReasoningEffort,
        router: false,
        controls: Default::default(),
    }
}

/// A tool turn whose `reasoning_content` `provider`'s model produced.
fn replaying_conversation(provider: &OpenAiProvider) -> Conversation {
    conversation(
        Some("Listing."),
        vec![reasoning(
            "The user wants a listing.",
            chat_replay(
                provider.origin(),
                Some(ChatTextField::ReasoningContent),
                Vec::new(),
            ),
        )],
    )
}

async fn run(provider: &OpenAiProvider) -> Vec<ProviderEvent> {
    provider
        .stream(replaying_conversation(provider))
        .collect()
        .await
}

/// What `server` recorded for `model` in `style`, saved or from this run.
fn records(server: &FakeServer, style: &str, model: &str) -> Vec<RejectedItem> {
    let endpoint = rejections::endpoint_key("openai_compatible", &server.base_url);
    rejections::lookup(Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some(style),
        model,
    })
    .into_iter()
    .map(|rejection| rejection.item)
    .collect()
}

/// How many turns at `server` leaving out `omission` rescued.
fn rescued(server: &FakeServer, model: &str, omission: Omission) -> usize {
    let endpoint = rejections::endpoint_key("openai_compatible", &server.base_url);
    rejections::rescued_turns(
        Target {
            endpoint: &endpoint,
            wire: "openai_compatible",
            style: Some("reasoning_effort"),
            model,
        },
        omission,
    )
}

fn effort_omission() -> Omission {
    Omission::Effort {
        style: "reasoning_effort".into(),
    }
}

fn reasoning_content(request: &Value) -> Option<&str> {
    request["messages"][2]["reasoning_content"].as_str()
}

fn error_body(message: &str) -> String {
    json!({"error": {"message": message, "type": "invalid_request_error"}}).to_string()
}

const BAD_REQUEST: &str = r#"{"error":{"message":"Bad request","type":"invalid_request_error"}}"#;

const MISSING_REASONING: &str = r#"{"error":{"message":"thinking is enabled but reasoning_content is missing in assistant tool call message at index 2","type":"invalid_request_error"}}"#;

/// A finish reason, then `[DONE]`: a normal end.
const STOPS: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

#[tokio::test]
async fn a_rejected_reasoning_field_is_left_out_and_effort_stays() {
    // GH100 success 2.
    let server = FakeServer::start(vec![
        (400, UNKNOWN_FIELD),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "qwq-32b");
    let events = run(&provider).await;
    assert_eq!(
        events,
        vec![
            ProviderEvent::TextDelta("Done.".into()),
            ProviderEvent::Done
        ]
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        reasoning_content(&requests[0]),
        Some("The user wants a listing.")
    );
    assert_eq!(reasoning_content(&requests[1]), None);
    assert_eq!(requests[1]["messages"][2]["content"], "Listing.");
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert_eq!(
        records(&server, "reasoning_effort", "qwq-32b"),
        [RejectedItem::ReplayField {
            path: "messages[].reasoning_content".into()
        }]
    );
    // The next request leaves only that field out.
    run(&provider).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(reasoning_content(&requests[2]), None);
    assert_eq!(requests[2]["reasoning_effort"], "high");
}

#[tokio::test]
async fn a_reply_cut_off_by_the_output_limit_ends_the_turn_and_is_not_sent_again() {
    let cut_off = cut_off_by_the_limit(TEXT_THEN_A_CUT_CALL);
    let server = FakeServer::start(vec![(200, cut_off.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "cut-off-model");
    let events = run(&provider).await;
    assert!(
        matches!(&events[..], [ProviderEvent::TextDelta(_), ProviderEvent::CutOff(message)]
            if message.contains("tool call wasn't run")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn when_effort_was_the_problem_only_effort_is_left_out() {
    // GH100 success 3: two requests where main sent three, the reasoning kept.
    let server =
        FakeServer::start(vec![(400, NO_EFFORT), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "qwen3-thinking");

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].get("reasoning_effort").is_none());
    assert_eq!(
        reasoning_content(&requests[1]),
        Some("The user wants a listing.")
    );
    assert_eq!(
        records(&server, "reasoning_effort", "qwen3-thinking"),
        [RejectedItem::EffortField {
            path: "reasoning_effort".into()
        }]
    );
    run(&provider).await;
    let requests = server.requests();
    assert!(requests[2].get("reasoning_effort").is_none());
    assert!(reasoning_content(&requests[2]).is_some());
}

/// `fake_provider`, choosing `choice` from `levels`.
fn choosing(server: &FakeServer, model: &str, choice: &str, levels: &[&str]) -> OpenAiProvider {
    let levels: Vec<String> = levels.iter().map(|level| level.to_string()).collect();
    OpenAiProvider {
        effort: RequestEffort::from_config(Some(choice), None, Some(&levels)),
        ..fake_provider(server, model)
    }
}

fn value_error(value: &str) -> String {
    error_body(&format!(
        "Unsupported value: 'reasoning_effort' does not support '{value}' with this model."
    ))
}

#[tokio::test]
async fn a_rejected_value_steps_down_and_only_that_value_is_recorded() {
    // GH100 success 5a; a rejected `xhigh` is never recorded as a field.
    let xhigh = value_error("xhigh");
    let server = FakeServer::start(vec![
        (400, xhigh.as_str()),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = choosing(
        &server,
        "gh106-steps",
        "xhigh",
        &["low", "medium", "high", "xhigh"],
    );

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests[0]["reasoning_effort"], "xhigh");
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert!(reasoning_content(&requests[1]).is_some());
    assert_eq!(
        records(&server, "reasoning_effort", "gh106-steps"),
        [RejectedItem::EffortValue {
            path: "reasoning_effort".into(),
            value: "xhigh".into()
        }]
    );
    // Later turns start from the highest level not yet rejected.
    run(&provider).await;
    assert_eq!(server.requests()[2]["reasoning_effort"], "high");
}

#[tokio::test]
async fn the_last_retry_after_a_rejected_value_leaves_effort_out() {
    // GH100 success 5b.
    let (xhigh, high) = (value_error("xhigh"), value_error("high"));
    let server = FakeServer::start(vec![
        (400, xhigh.as_str()),
        (400, high.as_str()),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = choosing(&server, "gh106-last", "xhigh", &["low", "high", "xhigh"]);

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert!(requests[2].get("reasoning_effort").is_none());
    assert!(reasoning_content(&requests[2]).is_some(), "reasoning stays");
    assert_eq!(records(&server, "reasoning_effort", "gh106-last").len(), 2);
}

#[tokio::test]
async fn an_unnamed_error_tries_without_effort_then_without_both_and_records_nothing() {
    // GH100 success 5c.
    let server = FakeServer::start(vec![
        (400, BAD_REQUEST),
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "gh106-unnamed");

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].get("reasoning_effort").is_none());
    assert!(reasoning_content(&requests[1]).is_some());
    assert!(requests[2].get("reasoning_effort").is_none());
    assert_eq!(reasoning_content(&requests[2]), None);
    assert!(records(&server, "reasoning_effort", "gh106-unnamed").is_empty());
    assert_eq!(
        rescued(&server, "gh106-unnamed", effort_omission()),
        0,
        "a trial that left out both counts toward neither"
    );
}

#[tokio::test]
async fn retries_stop_at_two() {
    let server = FakeServer::start(vec![
        (400, BAD_REQUEST),
        (400, BAD_REQUEST),
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "qwq-32b-preview");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("400")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn a_trial_identical_to_a_sent_body_is_skipped() {
    // No effort and no reasoning: leaving either out changes nothing.
    let server = FakeServer::start(vec![(400, BAD_REQUEST), (200, SAYS_DONE)]).await;
    let provider = OpenAiProvider {
        effort: RequestEffort::exactly(None),
        ..fake_provider(&server, "gh106-skip")
    };
    let events: Vec<_> = provider.stream(simple_conversation()).collect().await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn without_effort_the_first_trial_leaves_out_the_reasoning_and_counts() {
    // GH100 success 5h, counting side.
    let server = FakeServer::start(vec![
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = OpenAiProvider {
        effort: RequestEffort::exactly(None),
        ..fake_provider(&server, "gh106-replay-trial")
    };
    run(&provider).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(reasoning_content(&requests[1]), None);
    let replay = rescued(&server, "gh106-replay-trial", Omission::Replay);
    assert_eq!(replay, 1);
    run(&provider).await;
    assert_eq!(rescued(&server, "gh106-replay-trial", Omission::Replay), 2);
    assert!(records(&server, "reasoning_effort", "gh106-replay-trial").is_empty());
}

#[tokio::test]
async fn a_named_reasoning_rejection_then_an_effort_trial_counts_toward_effort_only() {
    let server = FakeServer::start(vec![
        (400, UNKNOWN_FIELD),
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "gh106-mixed");

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].get("reasoning_effort").is_none());
    assert_eq!(reasoning_content(&requests[2]), None);
    assert_eq!(rescued(&server, "gh106-mixed", effort_omission()), 1);
    assert_eq!(rescued(&server, "gh106-mixed", Omission::Replay), 0);
    assert_eq!(
        records(&server, "reasoning_effort", "gh106-mixed"),
        [RejectedItem::ReplayField {
            path: "messages[].reasoning_content".into()
        }]
    );
}

#[tokio::test]
async fn missing_reasoning_is_tried_once_without_effort_and_never_counts() {
    // GH100 success 5d.
    let server = FakeServer::start(vec![
        (400, MISSING_REASONING),
        (200, SAYS_DONE),
        (400, MISSING_REASONING),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "gh106-missing");
    for _ in 0..2 {
        let events = run(&provider).await;
        assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[1].get("reasoning_effort").is_none());
    assert!(reasoning_content(&requests[1]).is_some());
    assert!(records(&server, "reasoning_effort", "gh106-missing").is_empty());
    assert_eq!(rescued(&server, "gh106-missing", effort_omission()), 0);
}

#[tokio::test]
async fn missing_reasoning_that_leaving_out_effort_does_not_fix_is_shown_with_a_note() {
    let server = FakeServer::start(vec![(400, MISSING_REASONING), (400, MISSING_REASONING)]).await;
    let provider = fake_provider(&server, "gh106-missing-note");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)]
            if message.contains("reasoning_content is missing")
                && message.contains(MISSING_REASONING_NOTE)),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_failed_missing_reasoning_trial_is_shown_and_not_tried_again() {
    // The trial without effort gets an unnamed 400: no third request
    // restores effort and strips the reasoning.
    let server = FakeServer::start(vec![
        (400, MISSING_REASONING),
        (400, BAD_REQUEST),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "gh106-missing-then-unnamed");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)]
            if message.contains(MISSING_REASONING_NOTE)),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 2);
    assert!(records(&server, "reasoning_effort", "gh106-missing-then-unnamed").is_empty());
}

#[tokio::test]
async fn a_value_refused_on_another_field_is_shown_and_nothing_is_recorded() {
    let temperature = json!({"detail": [{
        "loc": ["body", "temperature"],
        "msg": "invalid value 'high'",
        "type": "value_error",
        "input": "high",
    }]})
    .to_string();
    let server = FakeServer::start(vec![(422, temperature.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-temperature");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, "reasoning_effort", "gh106-temperature").is_empty());
}

#[tokio::test]
async fn an_error_other_than_a_400_changes_nothing() {
    let server = FakeServer::start(vec![(401, r#"{"error":"bad key"}"#)]).await;
    let provider = fake_provider(&server, "deepseek-reasoner-401");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, "reasoning_effort", "deepseek-reasoner-401").is_empty());
}

#[tokio::test]
async fn a_429_that_calls_itself_an_invalid_request_is_not_retried() {
    // The status wins over the type, from HTTP or inside the stream.
    let limited = r#"{"error":{"message":"Rate limit reached for reasoning_effort","type":"invalid_request_error"}}"#;
    let server = FakeServer::start(vec![(429, limited), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-429");
    let events = run(&provider).await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, "reasoning_effort", "gh106-429").is_empty());

    let in_stream = format!(
        "data: {}\n\n",
        json!({"error": {
            "code": 429,
            "type": "invalid_request_error",
            "message": "Rate limit reached for reasoning_effort"
        }})
    );
    let server = FakeServer::start(vec![(200, in_stream.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-429-in-stream");
    let events = run(&provider).await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(records(&server, "reasoning_effort", "gh106-429-in-stream").is_empty());
}

fn in_stream_error(code: u16, message: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"error": {"code": code, "message": message}})
    )
}

#[tokio::test]
async fn an_in_stream_validation_error_before_output_is_retried() {
    // GH100 success 5e.
    let error = in_stream_error(
        400,
        "Unrecognized request argument supplied: reasoning_content",
    );
    let server = FakeServer::start(vec![(200, error.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-in-stream");

    let events = run(&provider).await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::TextDelta("Done.".into()),
            ProviderEvent::Done
        ]
    );
    assert_eq!(server.requests().len(), 2);
    assert_eq!(
        records(&server, "reasoning_effort", "gh106-in-stream"),
        [RejectedItem::ReplayField {
            path: "messages[].reasoning_content".into()
        }]
    );
}

#[tokio::test]
async fn an_in_stream_server_error_or_one_after_output_is_shown() {
    let overloaded = in_stream_error(502, "Upstream error");
    let server = FakeServer::start(vec![(200, overloaded.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-502");
    let events = run(&provider).await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("Upstream")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);

    let after_output = format!(
        "data: {}\n\n{}",
        json!({"choices": [{"index": 0, "delta": {"content": "Hel"}}]}),
        in_stream_error(
            400,
            "Unrecognized request argument supplied: reasoning_content"
        ),
    );
    let server = FakeServer::start(vec![(200, after_output.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-after-output");
    let events = run(&provider).await;
    assert!(
        matches!(
            &events[..],
            [ProviderEvent::TextDelta(_), ProviderEvent::Error(_)]
        ),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1, "no retry once output started");
    assert!(records(&server, "reasoning_effort", "gh106-after-output").is_empty());
}

#[tokio::test]
async fn a_finish_reason_of_error_is_an_error() {
    let finish_error = format!(
        "data: {}\n\n",
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "error",
            "error": {"code": 400, "message": "Unrecognized request argument supplied: reasoning_content"}}]})
    );
    let server = FakeServer::start(vec![(200, finish_error.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-finish-error");
    let events = run(&provider).await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_stream_without_a_finish_reason_ends_the_turn_but_records_nothing() {
    // GH100 success 5g.
    let server = FakeServer::start(vec![(400, UNKNOWN_FIELD), (200, "data: [DONE]\n\n")]).await;
    let provider = fake_provider(&server, "gh106-unconfirmed");
    let events = run(&provider).await;
    assert_eq!(events, vec![ProviderEvent::Done]);
    assert_eq!(server.requests().len(), 2);
    assert!(records(&server, "reasoning_effort", "gh106-unconfirmed").is_empty());
}

#[tokio::test]
async fn each_rejection_goes_to_its_own_list_by_whether_it_was_routed() {
    // The first error names its upstream; the second doesn't.
    let routed = json!({"error": {
        "message": "Unrecognized request argument supplied: reasoning_content",
        "metadata": {"provider_name": "SomeUpstream"},
    }})
    .to_string();
    let server = FakeServer::start(vec![
        (400, routed.as_str()),
        (400, NO_EFFORT),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "gh106-routed");

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let endpoint = rejections::endpoint_key("openai_compatible", &server.base_url);
    let target = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model: "gh106-routed",
    };
    let saved: Vec<RejectedItem> = crate::model_cache::load()
        .rejections_for(target)
        .map(|rejection| rejection.item.clone())
        .collect();
    assert_eq!(
        saved,
        [RejectedItem::EffortField {
            path: "reasoning_effort".into()
        }]
    );
    assert_eq!(
        records(&server, "reasoning_effort", "gh106-routed").len(),
        2
    );

    // A restart forgets the routed one: the reasoning goes back again.
    rejections::forget_session_for(&endpoint);
    assert_eq!(
        records(&server, "reasoning_effort", "gh106-routed").len(),
        1
    );
}

#[tokio::test]
async fn a_router_connection_keeps_what_it_rejected_for_this_run() {
    // GH100 success 5x, request side.
    let server = FakeServer::start(vec![
        (400, NO_EFFORT),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = OpenAiProvider {
        router: true,
        ..fake_provider(&server, "gh106-router")
    };
    run(&provider).await;
    let endpoint = rejections::endpoint_key("openai_compatible", &server.base_url);
    let target = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model: "gh106-router",
    };
    assert_eq!(crate::model_cache::load().rejections_for(target).count(), 0);
    // Left out for the rest of the session…
    run(&provider).await;
    assert!(server.requests()[2].get("reasoning_effort").is_none());
    // …and sent again after a restart.
    rejections::forget_session_for(&endpoint);
    run(&provider).await;
    assert_eq!(server.requests()[3]["reasoning_effort"], "high");
}

#[tokio::test]
async fn a_rejected_reasoning_details_goes_back_as_the_text_received() {
    // GH100 product invariant 11.
    let error = error_body("Unrecognized request argument supplied: reasoning_details");
    let server = FakeServer::start(vec![(400, error.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-details");
    let details = vec![json!({"type": "reasoning.encrypted", "data": "xyz"})];
    let conversation = conversation(
        Some("Listing."),
        vec![
            reasoning(
                "Text as received.",
                chat_replay(
                    provider.origin(),
                    Some(ChatTextField::Reasoning),
                    details.clone(),
                ),
            ),
            reasoning(
                "Shown from details only.",
                chat_replay(provider.origin(), None, details),
            ),
        ],
    );

    let events: Vec<_> = provider.stream(conversation).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert!(
        requests[0]["messages"][2]
            .get("reasoning_details")
            .is_some()
    );
    let retried = &requests[1]["messages"][2];
    assert!(retried.get("reasoning_details").is_none());
    assert_eq!(retried["reasoning"], "Text as received.");
}

#[tokio::test]
async fn rejected_details_send_back_the_fields_own_text_after_a_details_only_chunk() {
    // GH100 success 5q, with a details-only chunk before the genuine
    // `reasoning_content` in the same block.
    let error = error_body("Unrecognized request argument supplied: reasoning_details");
    let server = FakeServer::start(vec![(400, error.as_str()), (200, SAYS_DONE)]).await;
    let provider = fake_provider(&server, "gh106-details-first");
    let turn = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_details\":",
        "[{\"type\":\"reasoning.text\",\"text\":\"Derived. \",\"index\":0}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Genuine.\",",
        "\"reasoning_details\":[{\"type\":\"reasoning.text\",\"text\":\"Genuine.\",\"index\":0}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (shown, payload) = reasoning_block(&parse(provider.origin(), turn, 7));
    assert_eq!(shown, "Derived. Genuine.");
    let conversation = conversation(
        Some("Listing."),
        vec![reasoning(
            &shown,
            Some(ReasoningReplay {
                origin: provider.origin(),
                payload,
            }),
        )],
    );

    let events: Vec<_> = provider.stream(conversation).collect().await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    // LiteLLM can return both fields. DeepSeek needs the original text
    // on the first tool follow-up, even when the details are accepted.
    assert_eq!(requests[0]["messages"][2]["reasoning_content"], "Genuine.");
    assert!(
        requests[0]["messages"][2]
            .get("reasoning_details")
            .is_some()
    );
    let retried = &requests[1]["messages"][2];
    assert!(retried.get("reasoning_details").is_none());
    assert_eq!(retried["reasoning_content"], "Genuine.");
}

/// The `reasoning_effort` an `engine.json` OpenAI-compatible provider sends,
/// with `fields` added to it, to a fresh fake server.
async fn effort_sent_by(fields: Value) -> Option<String> {
    let server = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    let mut provider = json!({
        "kind": "openai_compatible",
        "base_url": server.base_url,
        "model": "gh104-qwq",
    });
    provider
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let config: UncagedConfig =
        serde_json::from_value(json!({"enabled": true, "provider": provider})).unwrap();
    let events: Vec<_> = providers::build(&config, "c", None, &Default::default())
        .stream(conversation(None, Vec::new()))
        .collect()
        .await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    server.requests()[0]["reasoning_effort"]
        .as_str()
        .map(str::to_string)
}

#[tokio::test]
async fn an_engine_json_provider_resolves_its_effort_when_the_request_is_built() {
    // GH100 success 5i, and product invariant 23.
    let levels = json!(["low", "medium", "high"]);
    let cases = [
        (
            json!({"effort": "high"}),
            Some("high"),
            "an earlier version's config",
        ),
        (
            json!({"effort": "high", "effort_levels": levels}),
            Some("high"),
            "effort next to levels, with no effort_choice",
        ),
        (
            json!({"effort_choice": "medium", "effort": "high", "effort_levels": levels}),
            Some("medium"),
            "effort_choice wins over effort",
        ),
        (
            json!({"effort_choice": "xhigh", "effort": "high", "effort_levels": levels}),
            Some("high"),
            "the choice steps down against the levels",
        ),
        (
            json!({"effort": "high", "effort_levels": []}),
            None,
            "empty levels are the model's own: nothing is sent",
        ),
        (
            json!({"effort_choice": "low"}),
            Some("low"),
            "a hand-edited choice with no levels is sent as it is",
        ),
        (
            json!({"effort": "high", "effort_levels": "high"}),
            Some("high"),
            "malformed levels load as absent",
        ),
    ];
    for (fields, expected, why) in cases {
        assert_eq!(effort_sent_by(fields).await.as_deref(), expected, "{why}");
    }
}

#[tokio::test]
async fn a_saved_rejection_leaves_its_item_out_at_its_own_endpoint_until_forgotten() {
    // GH100 success 6, request side; the endpoint is the config's own, normalized.
    let server =
        FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let elsewhere = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    let model = "gh106-saved";
    let endpoint = rejections::endpoint_key("openai_compatible", &server.base_url);
    let target = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model,
    };
    let item = RejectedItem::EffortField {
        path: "reasoning_effort".into(),
    };
    rejections::record(Rejection::new(target, item.clone()), false);
    let config = |base_url: &str| -> UncagedConfig {
        serde_json::from_value(json!({"enabled": true, "provider": {
            "kind": "openai_compatible",
            "base_url": base_url,
            "model": model,
            "effort_choice": "high",
            "effort_levels": ["low", "high"],
            "effort": "high",
        }}))
        .unwrap()
    };
    let send = |base_url: String| async move {
        let events: Vec<_> = providers::build(&config(&base_url), "c", None, &Default::default())
            .stream(conversation(None, Vec::new()))
            .collect()
            .await;
        assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    };
    send(server.base_url.clone()).await;
    send(format!("{}/", server.base_url)).await;
    for request in server.requests() {
        assert!(request.get("reasoning_effort").is_none(), "{request}");
    }
    // The same model behind another endpoint is still sent its level.
    send(elsewhere.base_url.clone()).await;
    assert_eq!(elsewhere.requests()[0]["reasoning_effort"], "high");

    // **Try again** brings it back.
    assert!(rejections::forget(target, &item).unwrap());
    send(server.base_url.clone()).await;
    assert_eq!(server.requests()[2]["reasoning_effort"], "high");
}

#[tokio::test]
async fn each_dont_send_control_leaves_out_only_its_own_item() {
    use crate::effort::{Control, ModelControls};
    let server = FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let no_effort = OpenAiProvider {
        controls: ModelControls {
            effort: Control::DontSend,
            replay: Control::Auto,
        },
        ..fake_provider(&server, "gh107-controls")
    };
    run(&no_effort).await;
    let no_reasoning = OpenAiProvider {
        controls: ModelControls {
            effort: Control::Auto,
            replay: Control::DontSend,
        },
        ..fake_provider(&server, "gh107-controls")
    };
    run(&no_reasoning).await;
    let requests = server.requests();
    assert!(requests[0].get("reasoning_effort").is_none());
    assert!(reasoning_content(&requests[0]).is_some());
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert_eq!(reasoning_content(&requests[1]), None);
}

#[tokio::test]
async fn the_replay_filter_agrees_with_the_request() {
    use crate::effort::{Control, ModelControls};
    let server = FakeServer::start(vec![(200, SAYS_DONE); 3]).await;
    let provider = fake_provider(&server, "gh139-replay");
    let history = replaying_conversation(&provider);
    let blocks: Vec<Reasoning> = history
        .messages
        .iter()
        .filter_map(|message| match message {
            NeutralMsg::Assistant(turn) => Some(&turn.parts),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => None,
        })
        .flatten()
        .filter_map(|part| match part {
            AssistantPart::Reasoning(block) => Some(block.clone()),
            AssistantPart::Text(_) | AssistantPart::ToolUse(_) => None,
        })
        .collect();
    assert!(!blocks.is_empty());
    let another_model = fake_provider(&server, "gh139-replay-other");
    let dont_send = OpenAiProvider {
        controls: ModelControls {
            effort: Control::Auto,
            replay: Control::DontSend,
        },
        ..provider.clone()
    };
    for (index, (provider, sent)) in [(provider, true), (another_model, false), (dont_send, false)]
        .into_iter()
        .enumerate()
    {
        let sends_back = provider.replay_filter();
        assert!(blocks.iter().all(|block| sends_back(block) == sent));
        let _: Vec<_> = provider.stream(history.clone()).collect().await;
        let request = &server.requests()[index];
        let said = reasoning_content(request).is_some_and(|text| !text.is_empty());
        assert_eq!(said, sent, "{index}");
    }
}

/// A provider built from `conn` as a request would be: its saved choice, the
/// current model's levels and its send style, with nothing discovered.
fn from_connection(conn: &Connection) -> OpenAiProvider {
    let state = conn.effort_state(&Default::default());
    OpenAiProvider {
        base_url: conn.base_url.clone(),
        headers: Ok(Default::default()),
        api_key: None,
        model: conn.model.clone(),
        max_tokens: 1024,
        effort: RequestEffort::from_config(
            state.saved.as_deref(),
            state.effective.as_deref(),
            Some(&state.levels),
        ),
        effort_style: state.style.unwrap(),
        router: conn.is_router(),
        controls: Default::default(),
    }
}

#[tokio::test]
async fn renaming_a_model_changes_nothing() {
    // GH100 success 0, on a named preset with ID-only discovery and on a
    // generic connection: a familiar-looking ID and an opaque one offer the
    // same menu, send the same request and send back the same reasoning.
    for (preset, familiar) in [
        ("openai", "gpt-5-example"),
        ("xai", "grok-4-fast"),
        (catalog::CUSTOM_PRESET_ID, "deepseek-reasoner"),
    ] {
        let server = FakeServer::start(vec![(200, SAYS_DONE); 4]).await;
        let mut menus = Vec::new();
        for model in [familiar, "acme-x1"] {
            let mut conn = Connection::from_preset(catalog::preset_by_id(preset), preset.into());
            conn.base_url = server.base_url.clone();
            conn.model = model.into();
            for saved in [Some("high"), None] {
                conn.effort = saved.map(str::to_string);
                let provider = from_connection(&conn);
                run(&provider).await;
            }
            menus.push(conn.effort_state(&Default::default()).levels);
        }
        assert_eq!(menus[0], menus[1], "{preset}");
        assert!(menus[0].contains(&"high".to_string()), "{preset}");

        let mut requests = server.requests();
        assert_eq!(requests.len(), 4, "{preset}");
        for request in &mut requests {
            request.as_object_mut().unwrap().remove("model");
        }
        let (high, default) = (&requests[0], &requests[1]);
        assert_eq!(high, &requests[2], "{preset}: High");
        assert_eq!(default, &requests[3], "{preset}: Default");
        assert_eq!(high["reasoning_effort"], "high", "{preset}");
        assert_eq!(
            reasoning_content(high),
            Some("The user wants a listing."),
            "{preset}"
        );
        assert!(default.get("reasoning_effort").is_none(), "{preset}");
        assert_eq!(
            reasoning_content(default),
            Some("The user wants a listing."),
            "{preset}"
        );
    }
}

#[test]
fn split_summary_and_content_replay_only_original_content() {
    let summary = json!({"reasoning":"Summary", "reasoning_details":openrouter_details()});
    let content = json!({"reasoning_content":"Original"});
    for deltas in [[&summary, &content], [&content, &summary]] {
        let mut stream = String::new();
        for delta in deltas {
            let payload = json!({"choices":[{"index":0,"delta":delta}]});
            stream.push_str(&format!("data: {payload}\n\n"));
        }
        stream.push_str(STOPS);
        let (_, payload) = reasoning_block(&parse(deepseek(), &stream, 7));
        assert!(matches!(payload, ReasoningPayload::ChatCompletions {
            text_field: Some(ChatTextField::ReasoningContent),
            field_text: Some(ref text), ref details,
        } if text == "Original" && !details.is_empty()));
    }
}

#[test]
fn tool_history_fills_serialized_gaps_without_copying_foreign_text() {
    for replay in [
        chat_replay(openrouter(), Some(ChatTextField::ReasoningContent), vec![]),
        chat_replay(deepseek(), None, openrouter_details()),
    ] {
        let mut history = conversation(None, vec![reasoning("Do not copy.", replay)]);
        history.tools = simple_conversation().tools;
        history.push_assistant_text("Final.");
        history.messages.push(NeutralMsg::User("Next?".into()));
        history.push_reasoning(
            "Genuine.",
            chat_replay(deepseek(), Some(ChatTextField::ReasoningContent), vec![]).unwrap(),
        );
        history.push_assistant_text("Next.");
        let messages = build_messages(&history, &deepseek(), &Omissions::default());
        assert_eq!(messages[2]["reasoning_content"], "");
        assert_eq!(messages[4]["reasoning_content"], "");
        assert_eq!(messages[6]["reasoning_content"], "Genuine.");
        assert!(
            !serde_json::to_string(&messages)
                .unwrap()
                .contains("Do not copy.")
        );
        history.messages.push(NeutralMsg::User("Again?".into()));
        history.push_assistant_text("Done.");
        let longer = build_messages(&history, &deepseek(), &Omissions::default());
        assert_eq!(
            serde_json::to_vec(&messages).unwrap(),
            serde_json::to_vec(&longer[..messages.len()]).unwrap()
        );
        assert_eq!(longer[8]["reasoning_content"], "");
    }
}

#[tokio::test]
async fn first_tool_followup_repairs_explicit_content_requirement_once() {
    let required = r#"{"error":{"message":"The reasoning_content in the thinking mode must be passed back to the API.","type":"invalid_request_error"}}"#;
    for effort in [None, Some("high")] {
        let server = FakeServer::start(vec![(400, required), (200, SAYS_DONE)]).await;
        let mut provider = fake_provider(&server, "first-followup");
        provider.effort = RequestEffort::exactly(effort);
        let events: Vec<_> = provider.stream(conversation(None, vec![])).collect().await;
        assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0]["messages"][2]
                .get("reasoning_content")
                .is_none()
        );
        let mut expected = requests[0].clone();
        expected["messages"][2]["reasoning_content"] = json!("");
        assert_eq!(requests[1], expected);
        assert!(records(&server, "reasoning_effort", "first-followup").is_empty());
    }
}

#[tokio::test]
async fn failed_repair_stops_with_history_note() {
    let server = FakeServer::start(vec![(400, MISSING_REASONING), (400, MISSING_REASONING)]).await;
    let provider = fake_provider(&server, "repair-failure");
    let events: Vec<_> = provider.stream(conversation(None, vec![])).collect().await;
    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains(MISSING_REASONING_NOTE))
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn missing_history_never_reintroduces_a_rejected_field() {
    let server = FakeServer::start(vec![
        (400, UNKNOWN_FIELD),
        (400, MISSING_REASONING),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = fake_provider(&server, "rejected-before-required");
    let events = run(&provider).await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(reasoning_content(&requests[0]).is_some());
    for request in &requests[1..] {
        assert!(request["messages"][2].get("reasoning_content").is_none());
    }
}

// ---- the request's size (#139) ----

#[test]
fn a_size_sent_unasked_is_read_with_or_without_choices() {
    let text = r#"data: {"choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}],"usage":null}

"#;
    let stop = |usage: &str| {
        format!(
            "{text}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]{usage}}}\n\n"
        )
    };
    let usage = r#","usage":{"prompt_tokens":1234,"completion_tokens":2}"#;
    let own_chunk = format!(
        "{}data: {{\"choices\":[]{usage}}}\n\ndata: [DONE]\n\n",
        stop("")
    );
    let hi = ProviderEvent::TextDelta("Hi".into());
    let size = ProviderEvent::Usage { input_tokens: 1234 };
    for sse in [stop(usage), own_chunk] {
        for chunk in [sse.len(), 3] {
            assert_eq!(
                parse(deepseek(), &sse, chunk),
                [hi.clone(), size.clone(), ProviderEvent::Done],
                "{sse}"
            );
        }
    }
    let unsaid = stop("");
    assert_eq!(
        parse(deepseek(), &unsaid, unsaid.len()),
        [hi, ProviderEvent::Done]
    );
}

#[test]
fn a_cut_off_reply_still_has_its_size() {
    let sse = format!(
        "{TEXT_THEN_A_CUT_CALL}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"length\"}}],\"usage\":{{\"prompt_tokens\":7}}}}\n\ndata: [DONE]\n\n"
    );
    let events = parse(deepseek(), &sse, sse.len());
    assert!(
        matches!(
            &events[..],
            [
                ProviderEvent::TextDelta(_),
                ProviderEvent::Usage { input_tokens: 7 },
                ProviderEvent::CutOff(_)
            ]
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn go_request_has_one_managed_session_and_client_identity() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let base = crate::headers::GO_BASE;
    let mut client = provider(base, "glm-5.3-flash", None);
    let rules: crate::StoredHeaders =
        serde_json::from_str(r#"{"X-OpenCode-Session":"${SESSION_UUID}"}"#).unwrap();
    client.headers = rules.resolve(base, crate::headers::profile(base), &Default::default());
    let req = client.request(&json!({})).unwrap().build().unwrap();
    assert_eq!(req.url().as_str(), format!("{base}/chat/completions"));
    assert_eq!(
        req.headers().get_all("x-opencode-session").iter().count(),
        1
    );
    assert!(
        req.headers()["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("Uncaged-Engine/")
    );
}

#[tokio::test]
async fn configured_session_survives_retry_and_redacts_echoed_headers() {
    let server = FakeServer::start(vec![(400, NO_EFFORT), (200, SAYS_DONE)]).await;
    let mut client = fake_provider(&server, "gh136");
    let rules: crate::StoredHeaders =
        serde_json::from_str(r#"{"x-test":"${SESSION_UUID}"}"#).unwrap();
    client.headers = rules.resolve(&server.base_url, None, &Default::default());
    client.api_key = Some("secret-sentinel".into());
    assert!(matches!(
        run(&client).await.last(),
        Some(ProviderEvent::Done)
    ));
    let requests = server.headers();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["x-test"], requests[1]["x-test"]);
    assert_eq!(requests[0]["authorization"], "Bearer secret-sentinel");
    let session = requests[0]["x-test"].to_str().unwrap();
    let echo = format!("reset in 10 minutes, secret-sentinel {session}");
    let sse = format!("data: {{\"error\":{{\"message\":\"{echo}\"}}}}\n\n");
    let after_output = format!(
        "data: {}\n\n{sse}",
        json!({"choices":[{"index":0,"delta":{"content":"Hello"}}]})
    );
    for (status, body) in [
        (429, echo.as_str()),
        (200, sse.as_str()),
        (200, after_output.as_str()),
    ] {
        let failure = FakeServer::start(vec![(status, body)]).await;
        client.base_url = failure.base_url.clone();
        let events = run(&client).await;
        let Some(ProviderEvent::Error(message)) = events.last() else {
            panic!("{events:?}")
        };
        assert!(message.contains("reset in 10 minutes"));
        assert!(!message.contains("secret-sentinel") && !message.contains(session));
    }
}

/// #173: a secret header goes out as saved, isn't sent on by a redirect, and never shows
/// in an error that repeats it.
#[tokio::test]
async fn a_secret_header_is_sent_and_never_shown_or_redirected() {
    let echo = r#"bad team te\u0061m-sentinel, or team-sentinel. retry later"#;
    let sse = "data: {\"error\":{\"message\":\"no team-sentinel here\"}}\n\n";
    for (status, body) in [
        (200, SAYS_DONE),
        (403, echo),
        (200, sse),
        (307, "/redirected"),
    ] {
        let server = FakeServer::start(vec![(status, body), (200, SAYS_DONE)]).await;
        let mut client = fake_provider(&server, "gh173");
        let rules: crate::StoredHeaders = serde_json::from_value(json!({
            "X-Team":{"secret":"team-sentinel","destination":server.base_url}
        }))
        .unwrap();
        client.headers = rules.resolve(&server.base_url, None, &Default::default());
        let events = run(&client).await;
        let sent = server.headers();
        assert_eq!(sent.len(), 1, "{status}");
        assert_eq!(sent[0]["x-team"], "team-sentinel");
        if body == SAYS_DONE {
            assert!(matches!(events.last(), Some(ProviderEvent::Done)));
        } else {
            assert!(matches!(events.last(), Some(ProviderEvent::Error(_))));
        }
        assert!(!format!("{events:?}").contains("team-sentinel"));
    }
}

/// #173 review: a URL edited by hand can have more than one spelling. The request goes to
/// the one its headers were checked for.
#[test]
fn a_request_with_headers_goes_to_the_checked_url() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut client = provider("", "chat", None);
    let rules: crate::StoredHeaders = serde_json::from_value(json!({
        "X-Team":{"secret":"sentinel","destination":"https://example.org/v1"}
    }))
    .unwrap();
    for base in [
        "https://example.org/v1",
        "https://example.org/v1 ",
        " https://EXAMPLE.org:443/v1//",
        r"https://example.org/v1\",
        "https://example.org/other/../v1",
    ] {
        client.base_url = base.into();
        client.headers = rules.resolve(base, None, &Default::default());
        let request = client.request(&json!({})).unwrap().build().unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://example.org/v1/chat/completions"
        );
        assert_eq!(request.headers()["x-team"], "sentinel");
    }
}

#[tokio::test]
async fn invalid_headers_stop_before_network_and_redirects_are_not_followed() {
    let server = FakeServer::start(vec![(307, "/redirected"), (200, SAYS_DONE)]).await;
    let mut client = fake_provider(&server, "gh136-redirect");
    let invalid: crate::StoredHeaders = serde_json::from_str(r#"{"x":"private-value"}"#).unwrap();
    client.headers = invalid.resolve(&server.base_url, None, &Default::default());
    assert!(
        matches!(run(&client).await.as_slice(), [ProviderEvent::Error(e)] if e.contains("headers[0]") && !e.contains("private-value"))
    );
    assert!(server.requests().is_empty());
    client.headers = crate::StoredHeaders::default().resolve(
        &server.base_url,
        crate::headers::profile(crate::headers::GO_BASE),
        &Default::default(),
    );
    assert!(matches!(
        run(&client).await.as_slice(),
        [ProviderEvent::Error(_)]
    ));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn custom_session_from_config_is_stable_across_engine_turns_and_header_errors_are_terminal() {
    use crate::proto::api;
    let server = FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let config = |value: &str| {
        serde_json::from_value::<UncagedConfig>(json!({
            "enabled":true, "provider":{
                "kind":"openai_compatible","base_url":server.base_url,"model":"chat",
                "headers":{"X-Conversation-ID":value}
            }
        }))
        .unwrap()
    };
    let options = crate::RunOptions::default();
    let request = api::Request {
        metadata: Some(api::request::Metadata {
            conversation_id: "copyable-debug-id".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    for _ in 0..2 {
        let stream = crate::run_turn(&config("${SESSION_UUID}"), &request, &options);
        assert_eq!(options.sessions.snapshot().len(), 1);
        let events: Vec<_> = stream.collect().await;
        assert!(events.iter().all(Result::is_ok));
    }
    let sent = server.headers();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["x-conversation-id"], sent[1]["x-conversation-id"]);
    assert_ne!(sent[0]["x-conversation-id"], "copyable-debug-id");
    assert!(!sent[0].contains_key("x-opencode-session"));

    let events: Vec<_> = crate::run_turn(&config("private-sentinel"), &request, &options)
        .collect()
        .await;
    assert!(events.iter().all(Result::is_ok));
    let finished = events.last().unwrap().as_ref().unwrap();
    assert_eq!(
        finished,
        &crate::wire::finished_error("Connection headers[0]: unsupported header source", None)
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn local_placeholder_key_keeps_recovery_instructions_readable() {
    let server = FakeServer::start(vec![(404, "model not found, try ollama pull llama3")]).await;
    let mut client = fake_provider(&server, "gh136-placeholder");
    client.api_key = Some("ollama".into());
    let events = run(&client).await;
    assert!(
        matches!(events.last(), Some(ProviderEvent::Error(message)) if message.contains("ollama pull llama3"))
    );
}

#[tokio::test]
async fn a_moved_chat_endpoint_stops_even_without_extra_headers() {
    let server = FakeServer::start(vec![(308, "/private?token=hidden"), (200, SAYS_DONE)]).await;
    let mut client = fake_provider(&server, "moved-chat");
    client.api_key = Some("test-key".into());
    assert!(
        matches!(run(&client).await.as_slice(), [ProviderEvent::Error(message)]
        if message.contains("308") && message.contains(&server.base_url)
        && !message.contains("private") && !message.contains("hidden"))
    );
    assert_eq!(server.requests().len(), 1);
}
