use futures::StreamExt as _;
use serde_json::{Value, json};

use super::{OpenAiProvider, StreamState, build_messages};
use crate::config::UncagedConfig;
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg, ToolResult, ToolSpec, ToolUse};
use crate::providers::fake_server::FakeServer;
use crate::providers::sse::SseDecoder;
use crate::providers::{
    self, Provider as _, ProviderEvent, effort_fallback, replay_fallback, request_effort,
};
use crate::reasoning::{
    ChatTextField, Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
use crate::replay_gate::GateWire;

fn provider(base_url: &str, model: &str, effort: Option<&str>) -> OpenAiProvider {
    OpenAiProvider {
        base_url: base_url.into(),
        api_key: None,
        model: model.into(),
        max_tokens: 4096,
        effort: RequestEffort::exactly(effort),
        effort_style: EffortStyle::ReasoningEffort,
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
    }
}

/// The effort `run` would put on the request.
fn effort_for(provider: &OpenAiProvider) -> Option<String> {
    request_effort(
        provider.effort.level().as_deref(),
        GateWire::openai_compatible(&provider.base_url),
        provider.effort_style,
        &provider.base_url,
        &provider.model,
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
fn a_level_is_sent_as_reasoning_effort_in_the_providers_own_name() {
    let provider = provider("https://api.openai.com/v1", "gpt-5", Some("minimal"));
    let body = provider.request_body(&simple_conversation(), effort_for(&provider).as_deref());
    assert_eq!(body["reasoning_effort"], "minimal");

    // Unknown manual names are sent verbatim.
    let provider = self::provider("http://gpu:8000/v1", "my-model", Some("turbo"));
    assert_eq!(effort_for(&provider).as_deref(), Some("turbo"));
}

#[test]
fn models_that_need_replay_are_sent_no_effort_until_their_shape_passes() {
    // DeepSeek on a custom connection, matched by its ID, even with a level set.
    let deepseek = provider("http://gpu:8000/v1", "deepseek-reasoner", Some("high"));
    assert_eq!(effort_for(&deepseek), None);
    let body = deepseek.request_body(&simple_conversation(), effort_for(&deepseek).as_deref());
    assert!(body.get("reasoning_effort").is_none());

    let kimi = provider(
        "https://api.moonshot.ai/v1",
        "kimi-k2-thinking",
        Some("low"),
    );
    assert_eq!(effort_for(&kimi), None);

    // Every reasoning model on OpenRouter waits for a live check of its shape:
    // the `reasoning` object OpenRouter's preset sends (#75), and
    // `reasoning_effort` on a connection changed to it.
    for model in [
        "openai/gpt-5",
        "deepseek/deepseek-r1",
        "moonshotai/kimi-k2-thinking",
    ] {
        for style in [EffortStyle::ReasoningObject, EffortStyle::ReasoningEffort] {
            let openrouter = with_style(
                provider("https://openrouter.ai/api/v1", model, Some("low")),
                style,
            );
            assert_eq!(effort_for(&openrouter), None, "{model} {style:?}");
        }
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
        (200, "data: [DONE]\n\n"),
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

/// The fallback tests use reasoning models outside the replay gate's families
/// (a vLLM-style `reasoning_content` server for Qwen's reasoners), so effort is
/// sent and the effort fallback has something to take off. DeepSeek and Kimi
/// are held back by the gate until their live checks are recorded (#74).
fn fake_provider(server: &FakeServer, model: &str) -> OpenAiProvider {
    OpenAiProvider {
        base_url: server.base_url.clone(),
        api_key: None,
        model: model.into(),
        max_tokens: 1024,
        effort: RequestEffort::exactly(Some("high")),
        effort_style: EffortStyle::ReasoningEffort,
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
    assert!(replay_fallback::known_rejected(&server.base_url, "qwq-32b"));
    assert!(!effort_fallback::known_unsupported(
        &server.base_url,
        "qwq-32b"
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
    let provider = fake_provider(&server, "qwen3-thinking");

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
        "qwen3-thinking"
    ));
    assert!(!replay_fallback::known_rejected(
        &server.base_url,
        "qwen3-thinking"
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
    let provider = fake_provider(&server, "qwq-32b-preview");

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
    let provider = fake_provider(&server, "deepseek-reasoner-401");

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
    let events: Vec<_> = providers::build(&config, "c", None)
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
async fn a_model_on_the_old_rejection_list_still_gets_no_effort_from_its_own_endpoint() {
    let server =
        FakeServer::start(vec![(200, SAYS_DONE), (200, SAYS_DONE), (200, SAYS_DONE)]).await;
    let elsewhere = FakeServer::start(vec![(200, SAYS_DONE)]).await;
    let model = "gh104-rejected";
    crate::model_cache::record_effort_rejection(&server.base_url, model);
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
    // The rejection's endpoint is the config's own base URL, normalized.
    for base_url in [server.base_url.clone(), format!("{}/", server.base_url)] {
        let events: Vec<_> = providers::build(&config(&base_url), "c", None)
            .stream(conversation(None, Vec::new()))
            .collect()
            .await;
        assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    }
    for request in server.requests() {
        assert!(request.get("reasoning_effort").is_none(), "{request}");
    }
    // The same model behind another endpoint is still sent its level.
    let events: Vec<_> = providers::build(&config(&elsewhere.base_url), "c", None)
        .stream(conversation(None, Vec::new()))
        .collect()
        .await;
    assert_eq!(events.last(), Some(&ProviderEvent::Done), "{events:?}");
    assert_eq!(elsewhere.requests()[0]["reasoning_effort"], "high");
}
