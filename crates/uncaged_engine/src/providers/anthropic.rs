//! Anthropic Messages API provider (streaming, with tool use).

use std::collections::HashMap;

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::sse::SseDecoder;
use super::{Provider, ProviderEvent, claude_effort, effort_fallback, replay_fallback};
use crate::claude_thinking::ClaudeEffort;
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg};
use crate::reasoning::{
    Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
use crate::replay_gate::LiveCheck;

#[derive(Clone)]
pub struct AnthropicProvider {
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub max_tokens: u32,
    /// The saved choice and the model's levels; the level is resolved per request.
    pub effort: RequestEffort,
    /// Whether the effort is sent (`output_config`, in the shape the model's
    /// thinking takes; see [`crate::claude_thinking`]), or never.
    pub effort_style: EffortStyle,
    /// The replay gate's record of live checks:
    /// [`crate::replay_gate::LIVE_CHECKS`] outside tests.
    pub live_checks: &'static [LiveCheck],
}

impl Provider for AnthropicProvider {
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

impl AnthropicProvider {
    /// The Messages request body. `effort` is what to send for the level,
    /// already past the replay gate; `None` leaves the body as it was before
    /// effort.
    fn request_body(&self, conversation: &Conversation, effort: Option<&ClaudeEffort>) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": conversation.system_prompt,
            "messages": build_messages(&conversation.messages, &self.origin()),
            "tools": build_tools(conversation),
            "stream": true,
        });
        if let Some(effort) = effort {
            effort.insert(&mut body);
        }
        body
    }

    /// What this request carries for the configured level, if anything.
    fn effort(&self) -> Option<ClaudeEffort> {
        claude_effort(
            self.effort.level().as_deref(),
            self.effort_style,
            &self.base_url,
            &self.model,
            self.live_checks,
        )
    }

    /// Who produces this provider's reasoning, and so whose reasoning it
    /// sends back.
    fn origin(&self) -> ReasoningOrigin {
        ReasoningOrigin::new(ReasoningWire::Anthropic, &self.base_url, &self.model)
    }

    async fn send(&self, body: &Value) -> anyhow::Result<reqwest::Response> {
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        Ok(reqwest::Client::new()
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(body)
            .send()
            .await?)
    }

    async fn run(
        &self,
        conversation: Conversation,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<()> {
        let effort = self.effort();
        let mut body = self.request_body(&conversation, effort.as_ref());
        if replay_fallback::known_rejected(&self.base_url, &self.model) {
            strip_replay(&mut body);
        }
        let replayed = carries_replay(&body);

        // At most one retry for each fallback, the replay one first: its
        // error mentions `thinking`, which the effort check would also match.
        let mut replay_retried = false;
        let mut effort_retried = false;
        let mut response = self.send(&body).await?;
        while !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if replayed
                && !replay_retried
                && replay_fallback::anthropic_rejects_replay(status, &text)
            {
                // A replayed thinking block was refused (preserved thinking's
                // history check): send the history without any.
                replay_fallback::remember_rejected(&self.base_url, &self.model);
                strip_replay(&mut body);
                replay_retried = true;
            } else if effort.is_some()
                && !effort_retried
                && effort_fallback::rejects_effort(status, &text)
            {
                // The model doesn't take this effort setting: send it as
                // before effort, without `thinking` or `output_config.effort`
                // and with the configured `max_tokens`.
                effort_fallback::remember_unsupported(&self.base_url, &self.model);
                effort_fallback::strip_effort(&mut body);
                body["max_tokens"] = json!(self.max_tokens);
                effort_retried = true;
            } else {
                anyhow::bail!("Anthropic API error {status}: {text}");
            }
            response = self.send(&body).await?;
        }

        let mut decoder = SseDecoder::new();
        let mut stream = StreamState::new(self.origin());
        let mut bytes = response.bytes_stream();

        while let Some(chunk) = bytes.next().await {
            let chunk = chunk?;
            for payload in decoder.push(&chunk) {
                let Ok(event) = serde_json::from_str::<Value>(&payload) else {
                    continue;
                };
                let mut events = Vec::new();
                let finished = stream.on_event(&event, &mut events);
                for event in events {
                    let _ = tx.unbounded_send(event);
                }
                if finished? {
                    return Ok(());
                }
            }
        }
        let _ = tx.unbounded_send(ProviderEvent::Done);
        Ok(())
    }
}

/// Raises Anthropic stream events into [`ProviderEvent`]s, one content block
/// at a time.
struct StreamState {
    origin: ReasoningOrigin,
    /// The content blocks in progress, by index.
    blocks: HashMap<i64, Block>,
}

/// A content block in progress.
enum Block {
    /// Streamed `tool_use` input JSON.
    ToolUse(ToolAccum),
    /// A `thinking` block. Its text streams out as it arrives; the signature
    /// arrives (in one or more `signature_delta`s) just before it stops.
    Thinking { signature: String },
    /// A `redacted_thinking` block: it arrives whole in its start event.
    RedactedThinking { data: String },
}

impl StreamState {
    fn new(origin: ReasoningOrigin) -> Self {
        Self {
            origin,
            blocks: HashMap::new(),
        }
    }

    /// Handles one stream event, adding what it produced to `out`. Returns
    /// whether the message is complete.
    fn on_event(&mut self, event: &Value, out: &mut Vec<ProviderEvent>) -> anyhow::Result<bool> {
        let index = event.get("index").and_then(Value::as_i64).unwrap_or(0);
        let str_field = |value: Option<&Value>, key: &str| {
            value
                .and_then(|v| v.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        match event.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let block = event.get("content_block");
                match block.and_then(|b| b.get("type")).and_then(Value::as_str) {
                    Some("tool_use") => {
                        self.blocks.insert(
                            index,
                            Block::ToolUse(ToolAccum {
                                id: str_field(block, "id"),
                                name: str_field(block, "name"),
                                json: String::new(),
                            }),
                        );
                    }
                    Some("thinking") => {
                        // The start event carries empty fields; anything in
                        // them is the block's first chunk.
                        let thinking = str_field(block, "thinking");
                        if !thinking.is_empty() {
                            out.push(ProviderEvent::ReasoningDelta(thinking));
                        }
                        self.blocks.insert(
                            index,
                            Block::Thinking {
                                signature: str_field(block, "signature"),
                            },
                        );
                    }
                    Some("redacted_thinking") => {
                        self.blocks.insert(
                            index,
                            Block::RedactedThinking {
                                data: str_field(block, "data"),
                            },
                        );
                    }
                    Some(_) | None => {}
                }
            }
            Some("content_block_delta") => {
                let delta = event.get("delta");
                match delta.and_then(|d| d.get("type")).and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) =
                            delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                        {
                            out.push(ProviderEvent::TextDelta(text.to_string()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let (Some(Block::ToolUse(accum)), Some(partial)) = (
                            self.blocks.get_mut(&index),
                            delta
                                .and_then(|d| d.get("partial_json"))
                                .and_then(Value::as_str),
                        ) {
                            accum.json.push_str(partial);
                        }
                    }
                    Some("thinking_delta") => {
                        let thinking = str_field(delta, "thinking");
                        if !thinking.is_empty() {
                            out.push(ProviderEvent::ReasoningDelta(thinking));
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(Block::Thinking { signature }) = self.blocks.get_mut(&index) {
                            signature.push_str(&str_field(delta, "signature"));
                        }
                    }
                    Some(_) | None => {}
                }
            }
            Some("content_block_stop") => match self.blocks.remove(&index) {
                Some(Block::ToolUse(accum)) => {
                    let input = if accum.json.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&accum.json).unwrap_or_else(|_| json!({}))
                    };
                    out.push(ProviderEvent::ToolCall {
                        id: accum.id,
                        name: accum.name,
                        input,
                    });
                }
                Some(Block::Thinking { signature }) => {
                    // Without a signature the block can't be sent back: the
                    // API rejects a thinking block it can't verify.
                    let replay = (!signature.is_empty()).then(|| ReasoningReplay {
                        origin: self.origin.clone(),
                        payload: ReasoningPayload::AnthropicThinking { signature },
                    });
                    out.push(ProviderEvent::ReasoningEnd(replay));
                }
                Some(Block::RedactedThinking { data }) => {
                    let replay = (!data.is_empty()).then(|| ReasoningReplay {
                        origin: self.origin.clone(),
                        payload: ReasoningPayload::AnthropicRedactedThinking { data },
                    });
                    out.push(ProviderEvent::ReasoningEnd(replay));
                }
                None => {}
            },
            Some("message_stop") => {
                out.push(ProviderEvent::Done);
                return Ok(true);
            }
            Some("error") => {
                let message = event
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown Anthropic stream error");
                anyhow::bail!("{message}");
            }
            Some(_) | None => {}
        }
        Ok(false)
    }
}

struct ToolAccum {
    id: String,
    name: String,
    json: String,
}

fn build_tools(conversation: &Conversation) -> Vec<Value> {
    conversation
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.schema,
            })
        })
        .collect()
}

/// A tool-call id in the form Anthropic accepts (`^[a-zA-Z0-9_-]+$`). Other
/// providers issue ids like Kimi's `run_shell_command:1`, which stay in the
/// conversation's history; without this, switching that conversation to an
/// Anthropic connection would fail with a 400.
fn tool_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The content block that sends `reasoning` back to `origin`, unchanged, or
/// `None` if another model produced it (or it isn't an Anthropic block).
fn reasoning_block(reasoning: &Reasoning, origin: &ReasoningOrigin) -> Option<Value> {
    match reasoning.payload_for(origin)? {
        ReasoningPayload::AnthropicThinking { signature } => Some(json!({
            "type": "thinking",
            "thinking": reasoning.text,
            "signature": signature,
        })),
        ReasoningPayload::AnthropicRedactedThinking { data } => Some(json!({
            "type": "redacted_thinking",
            "data": data,
        })),
        ReasoningPayload::ChatCompletions { .. } => None,
    }
}

fn is_replayed_block(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking")
    )
}

/// Whether the request body sends thinking blocks back.
fn carries_replay(body: &Value) -> bool {
    body["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            message["content"]
                .as_array()
                .is_some_and(|content| content.iter().any(is_replayed_block))
        })
    })
}

/// Removes every thinking and redacted thinking block from the request body,
/// keeping text and tool calls. Removing all of them is always valid; the
/// API rejects removing only some.
fn strip_replay(body: &mut Value) {
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    for message in messages {
        if let Some(content) = message["content"].as_array_mut() {
            content.retain(|block| !is_replayed_block(block));
        }
    }
}

/// Lower neutral messages into Anthropic's role/content-block format, merging
/// consecutive same-role turns (Anthropic requires strict alternation).
///
/// An assistant turn's thinking blocks go back with it, in the order and
/// place the model produced them, when `origin` (this connection's model)
/// produced them; blocks from another model are dropped.
fn build_messages(messages: &[NeutralMsg], origin: &ReasoningOrigin) -> Vec<Value> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();

    let mut push = |role: &str, mut blocks: Vec<Value>| {
        if let Some((last_role, last_blocks)) = out.last_mut()
            && last_role == role
        {
            last_blocks.append(&mut blocks);
            return;
        }
        out.push((role.to_string(), blocks));
    };

    for message in messages {
        match message {
            NeutralMsg::User(text) => {
                push("user", vec![json!({ "type": "text", "text": text })]);
            }
            NeutralMsg::Assistant {
                text,
                tool_uses,
                reasoning,
            } => {
                let text = text.as_deref().filter(|text| !text.is_empty());
                // A turn with no text or tool calls (only reasoning, from a
                // reply that ended early) isn't sent at all.
                if text.is_none() && tool_uses.is_empty() {
                    continue;
                }
                let reasoning_before = |position: usize| {
                    reasoning
                        .iter()
                        .filter(move |r| r.after_tool_uses == position)
                        .filter_map(|r| reasoning_block(r, origin))
                };
                // Before the first tool call, thinking keeps its place around
                // the text too.
                let mut blocks: Vec<Value> = reasoning
                    .iter()
                    .filter(|r| r.after_tool_uses == 0 && !r.after_text)
                    .filter_map(|r| reasoning_block(r, origin))
                    .collect();
                if let Some(text) = text {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                blocks.extend(
                    reasoning
                        .iter()
                        .filter(|r| r.after_tool_uses == 0 && r.after_text)
                        .filter_map(|r| reasoning_block(r, origin)),
                );
                for (position, call) in tool_uses.iter().enumerate() {
                    if position > 0 {
                        blocks.extend(reasoning_before(position));
                    }
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tool_id(&call.id),
                        "name": call.name,
                        "input": call.input,
                    }));
                }
                // Reasoning after the last tool call stays at the end.
                blocks.extend(
                    reasoning
                        .iter()
                        .filter(|r| r.after_tool_uses > 0 && r.after_tool_uses >= tool_uses.len())
                        .filter_map(|r| reasoning_block(r, origin)),
                );
                push("assistant", blocks);
            }
            NeutralMsg::ToolResults(results) => {
                let blocks = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": tool_id(&r.id),
                            "content": r.content,
                            "is_error": r.is_error,
                        })
                    })
                    .collect();
                push("user", blocks);
            }
        }
    }

    out.into_iter()
        .map(|(role, content)| json!({ "role": role, "content": content }))
        .collect()
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
