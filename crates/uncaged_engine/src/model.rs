//! Provider-neutral conversation model.
//!
//! Warp's protocol and each LLM provider speak different dialects. Rather than
//! translate N protocols × M providers, everything funnels through these
//! neutral types: the request parser lowers a `uncaged_agent_api::Request`
//! into a `Conversation`, and each provider raises a `Conversation` into its
//! own wire format. The result events go the other way.

use serde_json::Value;

use crate::reasoning::{Reasoning, ReasoningReplay};

/// A single turn in the neutral conversation, already coalesced so that an
/// assistant turn carries both its text and any tool calls, and tool results
/// are grouped — the shape both Anthropic and OpenAI expect.
#[derive(Debug, Clone)]
pub enum NeutralMsg {
    /// Something the user (or Warp, on the user's behalf) said.
    User(String),
    /// What the model produced last turn: prose, tool calls and the reasoning
    /// blocks to send back with them.
    Assistant(AssistantTurn),
    /// Results of tool calls the client executed locally, paired by id.
    ToolResults(Vec<ToolResult>),
}

/// An assistant turn's parts, in the order the model produced them. A
/// provider that keeps that order (Anthropic) sends them back as they are:
/// the turn the model made is the one it gets back (#122).
#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub parts: Vec<AssistantPart>,
}

#[derive(Debug, Clone)]
pub enum AssistantPart {
    Text(String),
    ToolUse(ToolUse),
    Reasoning(Reasoning),
}

impl AssistantTurn {
    /// A turn of `text` (if any), then `tool_uses`.
    #[cfg(test)]
    pub fn new(text: Option<&str>, tool_uses: Vec<ToolUse>) -> Self {
        let mut parts: Vec<AssistantPart> = text
            .map(|text| AssistantPart::Text(text.to_string()))
            .into_iter()
            .collect();
        parts.extend(tool_uses.into_iter().map(AssistantPart::ToolUse));
        Self { parts }
    }

    /// All of the turn's text, joined.
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::Text(text) => Some(text.as_str()),
                AssistantPart::ToolUse(_) | AssistantPart::Reasoning(_) => None,
            })
            .collect()
    }

    pub fn tool_uses(&self) -> impl Iterator<Item = &ToolUse> {
        self.parts.iter().filter_map(|part| match part {
            AssistantPart::ToolUse(call) => Some(call),
            AssistantPart::Text(_) | AssistantPart::Reasoning(_) => None,
        })
    }

    pub fn reasoning(&self) -> impl Iterator<Item = &Reasoning> {
        self.parts.iter().filter_map(|part| match part {
            AssistantPart::Reasoning(reasoning) => Some(reasoning),
            AssistantPart::Text(_) | AssistantPart::ToolUse(_) => None,
        })
    }

    /// Whether the turn has text or a tool call to send. One with only
    /// reasoning (a reply that ended early) isn't sent at all.
    pub fn is_sendable(&self) -> bool {
        self.parts.iter().any(|part| match part {
            AssistantPart::Text(text) => !text.is_empty(),
            AssistantPart::ToolUse(_) => true,
            AssistantPart::Reasoning(_) => false,
        })
    }
}

/// A request from the model to invoke a tool. `id` must round-trip so the
/// matching result can be paired on the next turn.
#[derive(Debug, Clone)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// The outcome of a tool call, rendered to text for the model.
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub id: String,
    pub content: String,
    pub is_error: bool,
}

/// A tool the model is allowed to call this turn, with a JSON Schema for args.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema object describing the tool's parameters.
    pub schema: Value,
}

/// The full neutral input to a provider: system prompt, history, and allowed tools.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    pub system_prompt: String,
    pub messages: Vec<NeutralMsg>,
    pub tools: Vec<ToolSpec>,
    /// A passive suggestion: it goes with its own system prompt and tools,
    /// not the ones the conversation's turns were made with.
    pub passive_suggestion: bool,
}

impl Conversation {
    /// Appends a user/assistant/tool message, coalescing with the previous one
    /// where the provider APIs require it (consecutive user text merges;
    /// assistant text + tool calls share one turn; tool results group).
    pub fn push_user(&mut self, text: impl Into<String>) {
        let text = text.into();
        if let Some(NeutralMsg::User(existing)) = self.messages.last_mut() {
            existing.push('\n');
            existing.push_str(&text);
        } else {
            self.messages.push(NeutralMsg::User(text));
        }
    }

    /// Adds text to the assistant turn, joined to the text it ends with.
    pub fn push_assistant_text(&mut self, text: impl Into<String>) {
        let text = text.into();
        let turn = self.assistant_turn();
        match turn.parts.last_mut() {
            Some(AssistantPart::Text(existing)) => existing.push_str(&text),
            Some(AssistantPart::ToolUse(_) | AssistantPart::Reasoning(_)) | None => {
                turn.parts.push(AssistantPart::Text(text))
            }
        }
    }

    pub fn push_tool_use(&mut self, tool_use: ToolUse) {
        self.assistant_turn()
            .parts
            .push(AssistantPart::ToolUse(tool_use));
    }

    /// Adds a reasoning block to the assistant turn, after what the turn
    /// already has (the task keeps messages in the order the model produced
    /// them).
    pub fn push_reasoning(&mut self, text: impl Into<String>, replay: ReasoningReplay) {
        let text = text.into();
        self.assistant_turn()
            .parts
            .push(AssistantPart::Reasoning(Reasoning { text, replay }));
    }

    /// The assistant turn the conversation ends with, started if it doesn't.
    fn assistant_turn(&mut self) -> &mut AssistantTurn {
        if !matches!(self.messages.last(), Some(NeutralMsg::Assistant(_))) {
            self.messages
                .push(NeutralMsg::Assistant(AssistantTurn::default()));
        }
        match self.messages.last_mut() {
            Some(NeutralMsg::Assistant(turn)) => turn,
            Some(NeutralMsg::User(_) | NeutralMsg::ToolResults(_)) | None => {
                unreachable!("an assistant turn was just pushed")
            }
        }
    }

    pub fn push_tool_result(&mut self, result: ToolResult) {
        match self.messages.last_mut() {
            Some(NeutralMsg::ToolResults(results)) => results.push(result),
            _ => self.messages.push(NeutralMsg::ToolResults(vec![result])),
        }
    }
}

/// Text sent as the result of a tool call whose real result was never recorded.
pub const MISSING_TOOL_RESULT: &str =
    "(No result was recorded for this tool call. It may have been cancelled or interrupted.)";

/// Make every tool call answered, as OpenAI-compatible and Anthropic backends
/// require: each assistant turn with tool calls is followed by exactly one
/// result per call, in call order. A call with no recorded result gets its
/// result from `skipped` (calls the engine never sent the client), or else
/// [`MISSING_TOOL_RESULT`]; a result that answers no call in the turn before
/// it is dropped. Without this, one lost result makes every later request in
/// the conversation fail.
pub fn answer_tool_calls(messages: Vec<NeutralMsg>, skipped: &[ToolResult]) -> Vec<NeutralMsg> {
    let mut out = Vec::with_capacity(messages.len());
    let mut messages = messages.into_iter().peekable();
    while let Some(message) = messages.next() {
        match message {
            NeutralMsg::Assistant(turn) if turn.tool_uses().next().is_some() => {
                let mut recorded =
                    match messages.next_if(|m| matches!(m, NeutralMsg::ToolResults(_))) {
                        Some(NeutralMsg::ToolResults(results)) => results,
                        Some(NeutralMsg::User(_) | NeutralMsg::Assistant(_)) | None => Vec::new(),
                    };
                let results = turn
                    .tool_uses()
                    .map(|call| match recorded.iter().position(|r| r.id == call.id) {
                        Some(found) => recorded.swap_remove(found),
                        None => match skipped.iter().find(|r| r.id == call.id) {
                            Some(result) => result.clone(),
                            None => {
                                tracing::warn!(
                                    "uncaged: tool call {} has no recorded result; sending a placeholder",
                                    call.id
                                );
                                ToolResult {
                                    id: call.id.clone(),
                                    content: MISSING_TOOL_RESULT.to_string(),
                                    is_error: true,
                                }
                            }
                        },
                    })
                    .collect();
                for orphan in &recorded {
                    tracing::warn!(
                        "uncaged: dropping result {} that answers no tool call",
                        orphan.id
                    );
                }
                out.push(NeutralMsg::Assistant(turn));
                out.push(NeutralMsg::ToolResults(results));
            }
            NeutralMsg::ToolResults(results) => {
                for orphan in &results {
                    tracing::warn!(
                        "uncaged: dropping result {} that answers no tool call",
                        orphan.id
                    );
                }
            }
            message @ (NeutralMsg::User(_) | NeutralMsg::Assistant(_)) => out.push(message),
        }
    }
    out
}
