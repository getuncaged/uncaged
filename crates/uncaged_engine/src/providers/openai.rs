//! OpenAI-compatible Chat Completions provider (streaming, with tool calls).
//!
//! One implementation covers a lot of ground: hosted OpenAI, OpenRouter, and —
//! because they all speak the same Chat Completions dialect — local servers
//! like Ollama (`/v1`), LM Studio, llama.cpp's server, and vLLM. The only
//! difference is the base URL and whether an API key is needed.

use std::collections::BTreeMap;

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::sse::SseDecoder;
use super::{Provider, ProviderEvent, effort_fallback, replay_fallback, request_effort};
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg};
use crate::reasoning::{
    ChatTextField, Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
    details_text, merge_reasoning_detail,
};
use crate::replay_gate::GateWire;

#[derive(Clone)]
pub struct OpenAiProvider {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub max_tokens: u32,
    /// The saved choice and the model's levels; the level is resolved per request.
    pub effort: RequestEffort,
    /// How the effort is sent: `reasoning_effort`, OpenRouter's `reasoning`
    /// object, or never.
    pub effort_style: EffortStyle,
}

impl Provider for OpenAiProvider {
    fn stream(&self, conversation: Conversation) -> BoxStream<'static, ProviderEvent> {
        let (tx, rx) = mpsc::unbounded();
        let provider = self.clone();
        tokio::spawn(async move {
            if let Err(err) = provider.run(conversation, &tx).await {
                let _ = tx.unbounded_send(ProviderEvent::Error(err.to_string()));
            }
        });
        rx.boxed()
    }
}

impl OpenAiProvider {
    /// The Chat Completions request body. `effort` is the level to send, already
    /// past the replay gate; `None` leaves the body as it was before effort.
    fn request_body(&self, conversation: &Conversation, effort: Option<&str>) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": build_messages(conversation, &self.origin()),
            "stream": true,
            "max_tokens": self.max_tokens,
        });
        if let Some(effort) = effort {
            self.effort_style.insert(&mut body, effort);
        }
        let tools = build_tools(conversation);
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!("auto");
        }
        body
    }

    /// Who produces this provider's reasoning, and so whose reasoning it
    /// sends back.
    fn origin(&self) -> ReasoningOrigin {
        ReasoningOrigin::new(ReasoningWire::ChatCompletions, &self.base_url, &self.model)
    }

    async fn send(&self, body: &Value) -> anyhow::Result<reqwest::Response> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut builder = reqwest::Client::new()
            .post(url)
            .header("content-type", "application/json")
            .json(body);
        if let Some(key) = &self.api_key
            && !key.is_empty()
        {
            builder = builder.bearer_auth(key);
        }
        Ok(builder.send().await?)
    }

    async fn run(
        &self,
        conversation: Conversation,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<()> {
        let effort = request_effort(
            self.effort.level().as_deref(),
            GateWire::openai_compatible(&self.base_url),
            self.effort_style,
            &self.base_url,
            &self.model,
        );
        let mut body = self.request_body(&conversation, effort.as_deref());

        if replay_fallback::known_rejected(&self.base_url, &self.model) {
            strip_replay(&mut body);
        }
        let replayed = carries_replay(&body);

        // At most one retry for each fallback, the replay one first: an error
        // about a `reasoning…` field would also match the effort check.
        let mut replay_retried = false;
        let mut effort_retried = false;
        // Whether the last retry was the one without reasoning: if that one
        // succeeds, the reasoning was the problem.
        let mut retried_without_replay = false;
        let mut response = self.send(&body).await?;
        while !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if replayed && !replay_retried && replay_fallback::chat_may_reject_replay(status) {
                // The server may not take reasoning on messages: try without.
                strip_replay(&mut body);
                replay_retried = true;
                retried_without_replay = true;
            } else if effort.is_some()
                && !effort_retried
                && effort_fallback::rejects_effort(status, &text)
            {
                // The model doesn't take an effort setting: send it without.
                effort_fallback::remember_unsupported(&self.base_url, &self.model);
                effort_fallback::strip_effort(&mut body);
                effort_retried = true;
                retried_without_replay = false;
            } else {
                anyhow::bail!("OpenAI-compatible API error {status}: {text}");
            }
            response = self.send(&body).await?;
        }
        if retried_without_replay {
            replay_fallback::remember_rejected(&self.base_url, &self.model);
        }

        let mut decoder = SseDecoder::new();
        let mut stream = StreamState::new(self.origin());
        let mut bytes = response.bytes_stream();

        while let Some(chunk) = bytes.next().await {
            let chunk = chunk?;
            for payload in decoder.push(&chunk) {
                let mut events = Vec::new();
                let done = stream.on_payload(&payload, &mut events);
                for event in events {
                    let _ = tx.unbounded_send(event);
                }
                if done {
                    return Ok(());
                }
            }
        }

        let mut events = Vec::new();
        stream.finish(&mut events);
        for event in events {
            let _ = tx.unbounded_send(event);
        }
        Ok(())
    }
}

/// Raises Chat Completions stream chunks into [`ProviderEvent`]s.
struct StreamState {
    origin: ReasoningOrigin,
    tools: BTreeMap<i64, ToolAccum>,
    flushed: bool,
    /// The reasoning block in progress: reasoning streams before the reply,
    /// and the block ends when the reply's text or tool calls start.
    reasoning: Option<ReasoningAccum>,
}

#[derive(Default)]
struct ReasoningAccum {
    text_field: Option<ChatTextField>,
    details: Vec<Value>,
}

impl StreamState {
    fn new(origin: ReasoningOrigin) -> Self {
        Self {
            origin,
            tools: BTreeMap::new(),
            flushed: false,
            reasoning: None,
        }
    }

    /// Handles one `data:` payload, adding what it produced to `out`. Returns
    /// whether the stream is done.
    fn on_payload(&mut self, payload: &str, out: &mut Vec<ProviderEvent>) -> bool {
        if payload == "[DONE]" {
            self.finish(out);
            return true;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return false;
        };
        let Some(choice) = event.get("choices").and_then(|c| c.get(0)) else {
            return false;
        };
        if let Some(delta) = choice.get("delta") {
            self.on_reasoning(delta, out);
            if let Some(content) = delta.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                self.end_reasoning(out);
                out.push(ProviderEvent::TextDelta(content.to_string()));
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array)
                && !calls.is_empty()
            {
                self.end_reasoning(out);
                for call in calls {
                    accumulate_tool_call(call, &mut self.tools);
                }
            }
        }
        if choice
            .get("finish_reason")
            .map(|r| !r.is_null())
            .unwrap_or(false)
            && !self.flushed
        {
            self.end_reasoning(out);
            flush_tool_calls(&mut self.tools, out);
            self.flushed = true;
        }
        false
    }

    /// The stream ended: close what's open and finish the turn.
    fn finish(&mut self, out: &mut Vec<ProviderEvent>) {
        self.end_reasoning(out);
        if !self.flushed {
            flush_tool_calls(&mut self.tools, out);
        }
        out.push(ProviderEvent::Done);
    }

    /// Reads a delta's reasoning fields. Servers name the text differently:
    /// `reasoning_content` (DeepSeek, Kimi, vLLM, llama.cpp) or `reasoning`
    /// (OpenRouter, Ollama, LM Studio). OpenRouter also sends
    /// `reasoning_details`, the structured form it wants back.
    fn on_reasoning(&mut self, delta: &Value, out: &mut Vec<ProviderEvent>) {
        let text_of = |key| {
            delta
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let text = match (text_of("reasoning_content"), text_of("reasoning")) {
            (Some(text), _) => Some((ChatTextField::ReasoningContent, text)),
            (None, Some(text)) => Some((ChatTextField::Reasoning, text)),
            (None, None) => None,
        };
        let details = delta
            .get("reasoning_details")
            .and_then(Value::as_array)
            .filter(|details| !details.is_empty());
        if text.is_none() && details.is_none() {
            return;
        }

        let block = self.reasoning.get_or_insert_default();
        match text {
            Some((field, text)) => {
                block.text_field.get_or_insert(field);
                out.push(ProviderEvent::ReasoningDelta(text.to_string()));
            }
            None => {
                // Only the structured form: show its readable parts.
                let shown = details.map(|d| details_text(d)).unwrap_or_default();
                if !shown.is_empty() {
                    out.push(ProviderEvent::ReasoningDelta(shown));
                }
            }
        }
        for fragment in details.into_iter().flatten() {
            merge_reasoning_detail(&mut block.details, fragment);
        }
    }

    fn end_reasoning(&mut self, out: &mut Vec<ProviderEvent>) {
        if let Some(block) = self.reasoning.take() {
            out.push(ProviderEvent::ReasoningEnd(Some(ReasoningReplay {
                origin: self.origin.clone(),
                payload: ReasoningPayload::ChatCompletions {
                    text_field: block.text_field,
                    details: block.details,
                },
            })));
        }
    }
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    args: String,
}

fn accumulate_tool_call(call: &Value, accum: &mut BTreeMap<i64, ToolAccum>) {
    let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
    let entry = accum.entry(index).or_default();
    if let Some(id) = call.get("id").and_then(Value::as_str)
        && !id.is_empty()
    {
        entry.id = id.to_string();
    }
    if let Some(function) = call.get("function") {
        if let Some(name) = function.get("name").and_then(Value::as_str)
            && !name.is_empty()
        {
            entry.name = name.to_string();
        }
        if let Some(args) = function.get("arguments").and_then(Value::as_str) {
            entry.args.push_str(args);
        }
    }
}

fn flush_tool_calls(accum: &mut BTreeMap<i64, ToolAccum>, out: &mut Vec<ProviderEvent>) {
    for (_, tool) in std::mem::take(accum) {
        if tool.name.is_empty() {
            continue;
        }
        let input = if tool.args.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&tool.args).unwrap_or_else(|_| json!({}))
        };
        let id = if tool.id.is_empty() {
            crate::request_parse::new_id()
        } else {
            tool.id
        };
        out.push(ProviderEvent::ToolCall {
            id,
            name: tool.name,
            input,
        });
    }
}

fn build_tools(conversation: &Conversation) -> Vec<Value> {
    conversation
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.schema,
                }
            })
        })
        .collect()
}

/// Adds the reasoning `origin` (this connection's model) produced for this
/// turn to its assistant message, in the field it arrived in: OpenRouter's
/// `reasoning_details` as they came, otherwise the text as `reasoning_content`
/// or `reasoning`. Reasoning from another model is dropped.
fn add_reasoning(message: &mut Value, reasoning: &[Reasoning], origin: &ReasoningOrigin) {
    let mut texts: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut details = Vec::new();
    for block in reasoning {
        match block.payload_for(origin) {
            Some(ReasoningPayload::ChatCompletions {
                text_field,
                details: block_details,
            }) => {
                if !block_details.is_empty() {
                    details.extend(block_details.iter().cloned());
                } else if let Some(field) = text_field {
                    texts.entry(field.key()).or_default().push_str(&block.text);
                }
            }
            Some(
                ReasoningPayload::AnthropicThinking { .. }
                | ReasoningPayload::AnthropicRedactedThinking { .. },
            )
            | None => {}
        }
    }
    if !details.is_empty() {
        message["reasoning_details"] = Value::Array(details);
    }
    for (key, text) in texts {
        message[key] = json!(text);
    }
}

/// The message fields replayed reasoning travels in.
const REPLAY_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_details"];

/// Whether the request body sends reasoning back.
fn carries_replay(body: &Value) -> bool {
    body["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            REPLAY_FIELDS
                .iter()
                .any(|field| message.get(field).is_some())
        })
    })
}

/// Removes replayed reasoning from every message of the request body.
fn strip_replay(body: &mut Value) {
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    for message in messages {
        if let Some(message) = message.as_object_mut() {
            for field in REPLAY_FIELDS {
                message.remove(field);
            }
        }
    }
}

fn build_messages(conversation: &Conversation, origin: &ReasoningOrigin) -> Vec<Value> {
    let mut out = Vec::new();
    out.push(json!({ "role": "system", "content": conversation.system_prompt }));

    for message in &conversation.messages {
        match message {
            NeutralMsg::User(text) => out.push(json!({ "role": "user", "content": text })),
            NeutralMsg::Assistant {
                text,
                tool_uses,
                reasoning,
            } => {
                // A turn with no text or tool calls (only reasoning, from a
                // reply that ended early) isn't sent at all.
                if text.as_deref().is_none_or(str::is_empty) && tool_uses.is_empty() {
                    continue;
                }
                let mut msg = json!({ "role": "assistant" });
                msg["content"] = json!(text.clone().unwrap_or_default());
                if !tool_uses.is_empty() {
                    msg["tool_calls"] = Value::Array(
                        tool_uses
                            .iter()
                            .map(|call| {
                                json!({
                                    "id": call.id,
                                    "type": "function",
                                    "function": {
                                        "name": call.name,
                                        "arguments": call.input.to_string(),
                                    }
                                })
                            })
                            .collect(),
                    );
                }
                add_reasoning(&mut msg, reasoning, origin);
                out.push(msg);
            }
            NeutralMsg::ToolResults(results) => {
                for r in results {
                    out.push(json!({
                        "role": "tool",
                        "tool_call_id": r.id,
                        "content": r.content,
                    }));
                }
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "openai_tests.rs"]
mod tests;
