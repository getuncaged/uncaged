use serde_json::json;

use super::OpenAiProvider;
use crate::model::{Conversation, NeutralMsg, ToolSpec};
use crate::providers::request_effort;
use crate::replay_gate::{EffortShape, GateWire};

fn provider(base_url: &str, model: &str, effort: Option<&str>) -> OpenAiProvider {
    OpenAiProvider {
        base_url: base_url.into(),
        api_key: None,
        model: model.into(),
        max_tokens: 4096,
        effort: effort.map(str::to_string),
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
fn effort_for(provider: &OpenAiProvider) -> Option<String> {
    request_effort(
        provider.effort.as_deref(),
        GateWire::openai_compatible(&provider.base_url),
        EffortShape::ReasoningEffort,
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

    // Every reasoning model on OpenRouter waits for part 2's shape.
    let openrouter = provider("https://openrouter.ai/api/v1", "openai/gpt-5", Some("low"));
    assert_eq!(effort_for(&openrouter), None);
}
