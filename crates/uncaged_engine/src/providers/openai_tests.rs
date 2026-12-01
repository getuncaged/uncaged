use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::OpenAiProvider;
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg, ToolSpec};
use crate::providers::{Provider, ProviderEvent, request_effort};
use crate::replay_gate::GateWire;

fn provider(base_url: &str, model: &str, effort: Option<&str>) -> OpenAiProvider {
    OpenAiProvider {
        base_url: base_url.into(),
        api_key: None,
        model: model.into(),
        max_tokens: 4096,
        effort: effort.map(str::to_string),
        effort_style: EffortStyle::ReasoningEffort,
    }
}

fn with_style(mut provider: OpenAiProvider, style: EffortStyle) -> OpenAiProvider {
    provider.effort_style = style;
    provider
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
fn effort_for(provider: &OpenAiProvider) -> Option<String> {
    request_effort(
        provider.effort.as_deref(),
        GateWire::openai_compatible(&provider.base_url),
        provider.effort_style,
        &provider.base_url,
        &provider.model,
    )
}

#[test]
fn with_default_the_body_is_unchanged() {
    let provider = provider("http://localhost:1234/v1", "qwen", None);
    let body = provider.request_body(&conversation(), effort_for(&provider).as_deref());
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
    let body = provider.request_body(&conversation(), effort_for(&provider).as_deref());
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
    let body = deepseek.request_body(&conversation(), effort_for(&deepseek).as_deref());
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

    let body = base.request_body(&conversation(), Some("high"));
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(fields(&body), ["reasoning_effort"]);

    let object = with_style(base.clone(), EffortStyle::ReasoningObject);
    assert_eq!(effort_for(&object).as_deref(), Some("high"));
    let body = object.request_body(&conversation(), Some("high"));
    assert_eq!(body["reasoning"], json!({ "effort": "high" }));
    assert_eq!(fields(&body), ["reasoning"]);

    // "Never send" sends nothing, and puts nothing on the body even if handed a
    // level.
    let never = with_style(base, EffortStyle::Never);
    assert_eq!(effort_for(&never), None);
    let body = never.request_body(&conversation(), Some("high"));
    assert!(fields(&body).is_empty());
}

/// A server on localhost that answers each request in turn with the next of
/// `replies` (status and body), and records the JSON bodies it was sent.
async fn fake_server(replies: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let recorded = bodies.clone();
    tokio::spawn(async move {
        for (status, reply) in replies {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let body = read_request_body(&mut socket).await;
            recorded
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
            let (reason, content_type) = match status {
                200 => ("OK", "text/event-stream"),
                _ => ("Bad Request", "application/json"),
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{address}/v1"), bodies)
}

/// Read one HTTP request and return its body.
async fn read_request_body(socket: &mut TcpStream) -> Vec<u8> {
    let mut received = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let read = socket.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return Vec::new();
        }
        received.extend_from_slice(&chunk[..read]);
        if let Some(end) = received.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = String::from_utf8_lossy(&received[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while received.len() < header_end + length {
        let read = socket.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            break;
        }
        received.extend_from_slice(&chunk[..read]);
    }
    received[header_end..].to_vec()
}

#[tokio::test]
async fn a_rejected_reasoning_object_is_retried_without_it() {
    // reqwest needs a TLS crypto provider even for plain HTTP; the app installs
    // one at startup. An `Err` means one is installed already.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (base_url, bodies) = fake_server(vec![
        (
            400,
            r#"{"error":{"message":"Unrecognized request argument supplied: reasoning","code":400}}"#,
        ),
        (200, "data: [DONE]\n\n"),
    ])
    .await;
    let provider = with_style(
        provider(&base_url, "gh75-retry-model", Some("high")),
        EffortStyle::ReasoningObject,
    );

    let events: Vec<ProviderEvent> = provider.stream(conversation()).collect().await;
    assert!(
        matches!(events.as_slice(), [ProviderEvent::Done]),
        "{events:?}"
    );
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2, "one retry");
    assert_eq!(bodies[0]["reasoning"], json!({ "effort": "high" }));
    assert!(bodies[1].get("reasoning").is_none());
    assert!(bodies[1].get("reasoning_effort").is_none());
    assert_eq!(bodies[1]["model"], "gh75-retry-model");
}
