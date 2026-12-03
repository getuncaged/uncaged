//! Model reasoning output: what the providers read from the stream, how a
//! block is kept in the task so it survives a restore, and which blocks are
//! replayed on later turns.
//!
//! Several backends expect the reasoning a model produced in a tool loop to be
//! sent back with the turn that produced it: Anthropic (`thinking` blocks and
//! their `signature`), DeepSeek and Kimi (`reasoning_content`), and OpenRouter
//! (`reasoning_details`). The engine is stateless between turns, so everything
//! needed for that lives in the task the client keeps:
//!
//! - the block's text is an `AgentReasoning` message, which the client renders;
//! - what is needed to send it back (who produced it, the Anthropic signature,
//!   OpenRouter's details) is a [`ReasoningReplay`] in that message's
//!   `server_message_data`. The `AgentReasoning` proto has no room for it (only
//!   `reasoning` and `finished_duration`), and `server_message_data` is the
//!   field the protocol reserves for an opaque payload the client keeps and
//!   sends back unchanged. It is stored with the task, so it survives the
//!   conversation being restored.
//!
//! A block is replayed only to the model, wire and base URL that produced it;
//! after a model switch the earlier blocks are dropped. Spec: specs/GH46
//! (phase 4), issue #80.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The wire a reasoning block arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningWire {
    /// The Anthropic Messages API.
    Anthropic,
    /// An OpenAI-compatible Chat Completions server (OpenAI, OpenRouter,
    /// DeepSeek, Kimi, Ollama, LM Studio, llama.cpp, vLLM, ...).
    ChatCompletions,
}

/// Who produced a reasoning block. A block is replayed only to this exact
/// wire, base URL and model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningOrigin {
    pub wire: ReasoningWire,
    pub base_url: String,
    pub model: String,
}

impl ReasoningOrigin {
    pub fn new(wire: ReasoningWire, base_url: &str, model: &str) -> Self {
        Self {
            wire,
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
        }
    }
}

/// The Chat Completions field a block's text arrived in, and is sent back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatTextField {
    /// `reasoning_content`: DeepSeek, Kimi, vLLM, llama.cpp.
    ReasoningContent,
    /// `reasoning`: OpenRouter, Ollama, LM Studio.
    Reasoning,
}

impl ChatTextField {
    pub fn key(self) -> &'static str {
        match self {
            ChatTextField::ReasoningContent => "reasoning_content",
            ChatTextField::Reasoning => "reasoning",
        }
    }
}

/// What a provider needs, beyond the block's text, to send a block back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReasoningPayload {
    /// An Anthropic `thinking` block. Its `thinking` text is the message's
    /// reasoning text; the signature is sent back unchanged with it.
    AnthropicThinking { signature: String },
    /// An Anthropic `redacted_thinking` block: encrypted, with no text.
    AnthropicRedactedThinking { data: String },
    /// Reasoning from a Chat Completions stream: the field its text arrived
    /// in, if any, and OpenRouter's `reasoning_details`, verbatim (with
    /// streamed fragments of one detail joined).
    ChatCompletions {
        text_field: Option<ChatTextField>,
        /// The text `text_field` carried, as received, when the block's shown
        /// text isn't only that: some was read out of `details`. `None` when
        /// the shown text is the field's exactly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field_text: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        details: Vec<Value>,
    },
}

/// A finished reasoning block's origin and payload, kept in the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasoningReplay {
    pub origin: ReasoningOrigin,
    pub payload: ReasoningPayload,
}

/// The key `server_message_data` holds a [`ReasoningReplay`] under. Versioned,
/// so a later format can tell old payloads apart.
const SERVER_DATA_KEY: &str = "uncaged_reasoning_v1";

impl ReasoningReplay {
    /// The `server_message_data` of the block's `AgentReasoning` message.
    pub fn to_server_data(&self) -> String {
        serde_json::json!({ SERVER_DATA_KEY: self }).to_string()
    }

    /// Reads back [`Self::to_server_data`]. Anything else (empty, another
    /// payload, a newer version) is `None`: that block isn't replayed.
    pub fn from_server_data(data: &str) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        let mut value: Value = serde_json::from_str(data).ok()?;
        serde_json::from_value(value.get_mut(SERVER_DATA_KEY)?.take()).ok()
    }
}

/// One reasoning block of an assistant turn, lowered from the task.
#[derive(Debug, Clone, PartialEq)]
pub struct Reasoning {
    /// The text shown to the user. For an Anthropic `thinking` block or a
    /// `reasoning_content` / `reasoning` block, this is also what is sent back.
    pub text: String,
    pub replay: ReasoningReplay,
    /// How many of the turn's tool calls the model made before this block, so
    /// a provider can send it back in its original place.
    pub after_tool_uses: usize,
    /// Whether the turn's text had started before this block.
    pub after_text: bool,
}

impl Reasoning {
    /// The payload to send back to `origin`, or `None` when another model,
    /// wire or base URL produced this block: it is dropped then.
    pub fn payload_for(&self, origin: &ReasoningOrigin) -> Option<&ReasoningPayload> {
        (&self.replay.origin == origin).then_some(&self.replay.payload)
    }
}

/// The reasoning formats this engine reads from the stream and sends back
/// unchanged, to the model that produced them, on every later turn.
///
/// This is the replay gate's hook (#74, [`crate::replay_gate`]). The gate
/// holds back effort from models that need their reasoning replayed in tool
/// loops unless replay exists for the format their family sends on that wire
/// ([`crate::replay_gate::replay_format`], checked with [`is_replayed`]) and a
/// tool loop has passed live for that family, wire and effort shape.
///
/// Which format a (model family, wire) pair uses: the Anthropic wire sends
/// `thinking` / `redacted_thinking`; OpenRouter sends `reasoning_details`;
/// DeepSeek and Kimi send `reasoning_content`; Ollama and LM Studio send
/// `reasoning`.
pub const REPLAYED_FORMATS: &[ReasoningFormat] = &[
    ReasoningFormat::AnthropicThinking,
    ReasoningFormat::AnthropicRedactedThinking,
    ReasoningFormat::ReasoningContent,
    ReasoningFormat::Reasoning,
    ReasoningFormat::ReasoningDetails,
];

/// A reasoning output format, as it arrives in a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningFormat {
    /// Anthropic `thinking` blocks, with their `signature`.
    AnthropicThinking,
    /// Anthropic `redacted_thinking` blocks.
    AnthropicRedactedThinking,
    /// Chat Completions `reasoning_content` (DeepSeek, Kimi).
    ReasoningContent,
    /// Chat Completions `reasoning` (OpenRouter, Ollama).
    Reasoning,
    /// OpenRouter's `reasoning_details`.
    ReasoningDetails,
}

/// Whether reasoning in `format` is replayed on later turns. The replay gate
/// asks this before it lets a model that needs replay be sent effort; it
/// still requires that model family and wire to pass a tool loop first.
pub fn is_replayed(format: ReasoningFormat) -> bool {
    REPLAYED_FORMATS.contains(&format)
}

/// Adds one streamed `reasoning_details` entry to `details`. OpenRouter
/// streams a detail in fragments that share its `index` and `type`; they are
/// joined into one entry (string fields concatenated, other fields taken from
/// the latest fragment that sets them), which is the shape a non-streamed
/// response carries and the one to send back. An entry without an index is
/// kept as it is.
pub fn merge_reasoning_detail(details: &mut Vec<Value>, fragment: &Value) {
    let Some(fragment_fields) = fragment.as_object() else {
        return;
    };
    let index = fragment_fields.get("index").and_then(Value::as_i64);
    let kind = fragment_fields.get("type").and_then(Value::as_str);
    let existing = index.and_then(|index| {
        details.iter_mut().rev().find(|detail| {
            detail.get("index").and_then(Value::as_i64) == Some(index)
                && detail.get("type").and_then(Value::as_str) == kind
        })
    });
    let Some(Value::Object(existing)) = existing else {
        details.push(fragment.clone());
        return;
    };
    for (key, value) in fragment_fields {
        match (key.as_str(), value) {
            ("text" | "summary" | "data", Value::String(more)) => match existing.get_mut(key) {
                Some(Value::String(text)) => text.push_str(more),
                Some(_) | None => {
                    existing.insert(key.clone(), value.clone());
                }
            },
            (_, Value::Null) => {}
            (_, Value::String(text)) if text.is_empty() => {}
            _ => {
                existing.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The readable text of streamed `reasoning_details` fragments, for display
/// when a stream sends no `reasoning` / `reasoning_content` text alongside.
pub fn details_text(fragments: &[Value]) -> String {
    fragments
        .iter()
        .filter_map(
            |fragment| match fragment.get("type").and_then(Value::as_str) {
                Some("reasoning.text") => fragment.get("text").and_then(Value::as_str),
                Some("reasoning.summary") => fragment.get("summary").and_then(Value::as_str),
                Some(_) | None => None,
            },
        )
        .collect()
}

#[cfg(test)]
#[path = "reasoning_tests.rs"]
mod tests;
