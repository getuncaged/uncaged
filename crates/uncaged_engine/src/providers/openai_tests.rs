use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{OpenAiProvider, StreamState, build_messages};
use crate::config::Effort;
use crate::model::{Conversation, NeutralMsg, ToolResult, ToolUse};
use crate::providers::fake_server::FakeServer;
use crate::providers::sse::SseDecoder;
use crate::providers::{Provider as _, ProviderEvent, effort_fallback, replay_fallback};
use crate::reasoning::{
    ChatTextField, Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};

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

fn reasoning(text: &str, replay: Option<ReasoningReplay>) -> Reasoning {
    Reasoning {
        text: text.into(),
        replay: replay.unwrap(),
        after_tool_uses: 0,
        after_text: false,
    }
}

fn conversation(text: Option<&str>, reasoning: Vec<Reasoning>) -> Conversation {
    Conversation {
        system_prompt: "system".into(),
        messages: vec![
            NeutralMsg::User("list files".into()),
            NeutralMsg::Assistant {
                text: text.map(str::to_string),
                tool_uses: vec![ToolUse {
                    id: "call_1".into(),
                    name: "run_shell_command".into(),
                    input: json!({ "command": "ls" }),
                }],
                reasoning,
            },
            NeutralMsg::ToolResults(vec![ToolResult {
                id: "call_1".into(),
                content: "a.txt".into(),
                is_error: false,
            }]),
        ],
        tools: Vec::new(),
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

    let built = build_messages(&conversation, &deepseek());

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

    let built = build_messages(&conversation, &openrouter());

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

    let built = build_messages(&conversation, &ollama);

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
        let built = build_messages(&conversation, &other);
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

fn provider(server: &FakeServer, model: &str) -> OpenAiProvider {
    OpenAiProvider {
        base_url: server.base_url.clone(),
        api_key: None,
        model: model.into(),
        max_tokens: 1024,
        effort: Some(Effort::High),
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

#[tokio::test]
async fn a_rejected_reasoning_field_is_dropped_before_effort_is_blamed() {
    let server = FakeServer::start(vec![
        (400, UNKNOWN_FIELD),
        (200, SAYS_DONE),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = provider(&server, "kimi-k2-thinking");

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
        requests[0]["messages"][2]["reasoning_content"],
        "The user wants a listing."
    );
    assert!(
        requests[1]["messages"][2]
            .get("reasoning_content")
            .is_none()
    );
    assert_eq!(requests[1]["messages"][2]["content"], "Listing.");
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert!(replay_fallback::known_rejected(
        &server.base_url,
        "kimi-k2-thinking"
    ));
    assert!(!effort_fallback::known_unsupported(
        &server.base_url,
        "kimi-k2-thinking"
    ));

    // The next request to this model doesn't replay.
    run(&provider).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]["messages"][2]
            .get("reasoning_content")
            .is_none()
    );
}

#[tokio::test]
async fn when_effort_was_the_problem_the_effort_fallback_still_runs_and_replay_stays() {
    let server =
        FakeServer::start(vec![(400, NO_EFFORT), (400, NO_EFFORT), (200, SAYS_DONE)]).await;
    let provider = provider(&server, "deepseek-reasoner");

    let events = run(&provider).await;

    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[1]["messages"][2]
            .get("reasoning_content")
            .is_none()
    );
    assert_eq!(requests[1]["reasoning_effort"], "high");
    assert!(requests[2].get("reasoning_effort").is_none());
    // Only the retry without effort succeeded: the reasoning wasn't the
    // problem, so it is still sent next time.
    assert!(effort_fallback::known_unsupported(
        &server.base_url,
        "deepseek-reasoner"
    ));
    assert!(!replay_fallback::known_rejected(
        &server.base_url,
        "deepseek-reasoner"
    ));
}

#[tokio::test]
async fn the_fallbacks_retry_at_most_twice() {
    let server = FakeServer::start(vec![
        (400, NO_EFFORT),
        (400, NO_EFFORT),
        (400, NO_EFFORT),
        (200, SAYS_DONE),
    ])
    .await;
    let provider = provider(&server, "deepseek-chat");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(message)] if message.contains("400")),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn an_error_other_than_a_400_does_not_drop_the_reasoning() {
    let server = FakeServer::start(vec![(401, r#"{"error":"bad key"}"#)]).await;
    let provider = provider(&server, "deepseek-reasoner-401");

    let events = run(&provider).await;

    assert!(
        matches!(&events[..], [ProviderEvent::Error(_)]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(!replay_fallback::known_rejected(
        &server.base_url,
        "deepseek-reasoner-401"
    ));
}
