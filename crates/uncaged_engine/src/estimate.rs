//! An estimate of how many tokens text takes (#139), for showing how full a
//! context window is. No provider's tokenizer is available for every model, so it
//! goes by the kinds of characters, erring high. Where the provider reports a
//! request's real size, the estimate is scaled to it.

use serde_json::Value;

use crate::model::{AssistantPart, Conversation, NeutralMsg};
use crate::proto::api::response_event::stream_finished::{
    ContextWindowSegment, ContextWindowSegmentType, ConversationUsageMetadata,
};
use crate::reasoning::Reasoning;

/// What a message's role and separators take.
const PER_MESSAGE: f64 = 4.;
/// What a tool's definition takes beside its name, description and schema.
const PER_TOOL: f64 = 12.;

/// How far the estimate can be off. A count further away isn't of the same text,
/// as from a server that leaves out what it had cached.
const PLAUSIBLE_RATIO: std::ops::RangeInclusive<f64> = 0.5..=2.0;

/// Tokens in `text`: English runs at about 3.5 letters a token, digits and
/// punctuation at 2, and other scripts at up to 1.5 tokens a character.
fn text(text: &str) -> f64 {
    text.chars()
        .map(|c| match c.len_utf8() {
            1 if c.is_ascii_alphabetic() || c.is_ascii_whitespace() => 1. / 3.5,
            1 | 2 => 0.5,
            _ => 1.5,
        })
        .sum()
}

fn json(value: &Value) -> f64 {
    text(&value.to_string())
}

/// About how many tokens a message from the user takes, by the texts it's made of.
pub fn message_tokens<'a>(texts: impl IntoIterator<Item = &'a str>) -> u32 {
    let tokens = PER_MESSAGE + texts.into_iter().map(text).sum::<f64>();
    // `as` saturates.
    tokens.ceil() as u32
}

/// What a request takes, by part, with the reply added as it streams in.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ContextEstimate {
    system_prompt: f64,
    tools: f64,
    messages: f64,
    reply: f64,
    /// Whether the reply has more than reasoning, without which it isn't sent back
    /// (`AssistantTurn::is_sendable`).
    reply_is_sendable: bool,
}

impl ContextEstimate {
    /// `sends_back` tells the reasoning requests carry from what they leave out.
    pub fn of(conversation: &Conversation, sends_back: impl Fn(&Reasoning) -> bool) -> Self {
        let is_sent = |message: &&NeutralMsg| match message {
            NeutralMsg::Assistant(turn) => turn.is_sendable(),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => true,
        };
        let messages = conversation.messages.iter().filter(is_sent).map(|message| {
            PER_MESSAGE
                + match message {
                    NeutralMsg::User(said) => text(said),
                    NeutralMsg::Assistant(turn) => turn
                        .parts
                        .iter()
                        .map(|part| match part {
                            AssistantPart::Text(said) => text(said),
                            AssistantPart::ToolUse(call) => text(&call.name) + json(&call.input),
                            // A signature or encrypted thinking isn't text to count: the
                            // reported size covers it.
                            AssistantPart::Reasoning(block) if sends_back(block) => {
                                text(&block.text)
                            }
                            AssistantPart::Reasoning(_) => 0.,
                        })
                        .sum(),
                    NeutralMsg::ToolResults(results) => results
                        .iter()
                        .map(|result| PER_MESSAGE + text(&result.content))
                        .sum(),
                }
        });
        let tools = conversation
            .tools
            .iter()
            .map(|tool| PER_TOOL + text(&tool.name) + text(&tool.description) + json(&tool.schema));
        ContextEstimate {
            system_prompt: text(&conversation.system_prompt),
            tools: tools.sum(),
            messages: messages.sum(),
            reply: 0.,
            reply_is_sendable: false,
        }
    }

    /// Part of the reply, which later requests send back.
    pub fn add_reply(&mut self, said: &str) {
        self.reply += text(said);
        self.reply_is_sendable |= !said.is_empty();
    }

    /// Reasoning in the reply that later requests send back with the rest of it.
    pub fn add_reasoning(&mut self, thought: &str) {
        self.reply += text(thought);
    }

    pub fn add_call(&mut self, name: &str, input: &Value) {
        self.reply += text(name) + json(input);
        self.reply_is_sendable = true;
    }

    /// The conversation's size for the client, scaled to `reported`, the
    /// request's own size by the provider's count, if it sent one.
    pub fn usage(&self, reported: Option<u32>) -> ConversationUsageMetadata {
        let request = self.system_prompt + self.tools + self.messages;
        let scale = reported
            .map(|reported| f64::from(reported) / request.max(1.))
            .filter(|ratio| PLAUSIBLE_RATIO.contains(ratio))
            .unwrap_or(1.);
        let reply = if self.reply_is_sendable {
            self.reply
        } else {
            0.
        };
        let segment = |segment_type: ContextWindowSegmentType, tokens: f64| ContextWindowSegment {
            segment_type: segment_type.into(),
            // `as` saturates.
            token_count: (tokens * scale).round() as u32,
        };
        ConversationUsageMetadata {
            total_input_tokens: reported.unwrap_or_default(),
            context_window_segments: vec![
                segment(ContextWindowSegmentType::SystemPrompt, self.system_prompt),
                segment(ContextWindowSegmentType::ToolDefinitions, self.tools),
                segment(
                    ContextWindowSegmentType::ConversationHistory,
                    self.messages + reply,
                ),
            ],
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[path = "estimate_tests.rs"]
mod tests;
