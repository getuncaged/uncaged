//! Field-mask updates for streamed messages.
//!
//! `UpdateTaskMessage` and `AppendToMessageContent` client actions carry a
//! partial [`Message`] and a [`FieldMask`] naming the fields to take from it.
//! Only the paths the agent engine produces are supported; any other path is
//! rejected with [`FieldMaskError::UnsupportedPath`].
//!
//! Supported paths:
//! - `agent_output.text`: the text of an agent output message. `uncaged_engine`
//!   streams model text as appends to it.
//! - `agent_reasoning.reasoning`: the text of an agent reasoning message.
//!   `uncaged_engine` streams the model's reasoning as appends to it.
//! - `agent_reasoning.finished_duration`: how long the model reasoned. Not a
//!   string, so an append replaces it like an update does.
//! - `server_message_data`: the message's opaque payload. `uncaged_engine`
//!   stores what it needs to replay a reasoning block there once the block ends.

use std::fmt;

use prost_types::FieldMask;

use crate::{message, Message};

/// Errors that can occur when applying a field mask operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldMaskError {
    /// The mask names a path this module does not support.
    UnsupportedPath(String),
}

impl fmt::Display for FieldMaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FieldMaskError::UnsupportedPath(path) => {
                write!(f, "Unsupported field mask path: {path}")
            }
        }
    }
}

impl std::error::Error for FieldMaskError {}

/// A supported field mask path on [`Message`].
#[derive(Debug, Clone, Copy)]
enum MessagePath {
    /// `agent_output.text`
    AgentOutputText,
    /// `agent_reasoning.reasoning`
    AgentReasoningText,
    /// `agent_reasoning.finished_duration`
    AgentReasoningFinishedDuration,
    /// `server_message_data`
    ServerMessageData,
}

impl MessagePath {
    fn parse(path: &str) -> Result<Self, FieldMaskError> {
        match path {
            "agent_output.text" => Ok(Self::AgentOutputText),
            "agent_reasoning.reasoning" => Ok(Self::AgentReasoningText),
            "agent_reasoning.finished_duration" => Ok(Self::AgentReasoningFinishedDuration),
            "server_message_data" => Ok(Self::ServerMessageData),
            other => Err(FieldMaskError::UnsupportedPath(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Update,
    Append,
}

/// Returns a copy of `destination` with each masked field replaced by its
/// value in `source`.
pub fn update(
    destination: &Message,
    source: &Message,
    mask: &FieldMask,
) -> Result<Message, FieldMaskError> {
    apply(destination, source, mask, Operation::Update)
}

/// Returns a copy of `destination` with each masked string field extended by
/// its value in `source`.
pub fn append(
    destination: &Message,
    source: &Message,
    mask: &FieldMask,
) -> Result<Message, FieldMaskError> {
    apply(destination, source, mask, Operation::Append)
}

fn apply(
    destination: &Message,
    source: &Message,
    mask: &FieldMask,
    operation: Operation,
) -> Result<Message, FieldMaskError> {
    let paths = mask
        .paths
        .iter()
        .map(|path| MessagePath::parse(path))
        .collect::<Result<Vec<_>, _>>()?;

    let mut result = destination.clone();
    for path in paths {
        match path {
            MessagePath::AgentOutputText => {
                // A source that is not an agent output contributes the empty
                // string, as proto field defaults do.
                let source_text =
                    if let Some(message::Message::AgentOutput(output)) = &source.message {
                        output.text.as_str()
                    } else {
                        ""
                    };
                let output = agent_output_mut(&mut result);
                merge_string(&mut output.text, source_text, operation);
            }
            MessagePath::AgentReasoningText => {
                let source_text = source_reasoning(source).map_or("", |r| r.reasoning.as_str());
                let reasoning = agent_reasoning_mut(&mut result);
                merge_string(&mut reasoning.reasoning, source_text, operation);
            }
            MessagePath::AgentReasoningFinishedDuration => {
                let source_duration = source_reasoning(source).and_then(|r| r.finished_duration);
                agent_reasoning_mut(&mut result).finished_duration = source_duration;
            }
            MessagePath::ServerMessageData => merge_string(
                &mut result.server_message_data,
                &source.server_message_data,
                operation,
            ),
        }
    }
    Ok(result)
}

fn merge_string(destination: &mut String, source: &str, operation: Operation) {
    match operation {
        Operation::Update => *destination = source.to_owned(),
        Operation::Append => destination.push_str(source),
    }
}

/// The agent reasoning `source` holds, if any. A source that holds something
/// else contributes the field defaults, as proto does.
fn source_reasoning(source: &Message) -> Option<&message::AgentReasoning> {
    if let Some(message::Message::AgentReasoning(reasoning)) = &source.message {
        Some(reasoning)
    } else {
        None
    }
}

/// Returns the agent output of `message`, first replacing whatever else the
/// `message` oneof held with an empty agent output (setting a oneof member
/// clears the others).
fn agent_output_mut(message: &mut Message) -> &mut message::AgentOutput {
    if !matches!(message.message, Some(message::Message::AgentOutput(_))) {
        message.message = Some(message::Message::AgentOutput(
            message::AgentOutput::default(),
        ));
    }
    let Some(message::Message::AgentOutput(output)) = &mut message.message else {
        unreachable!("the agent output was just set");
    };
    output
}

/// Returns the agent reasoning of `message`, first replacing whatever else the
/// `message` oneof held with an empty agent reasoning.
fn agent_reasoning_mut(message: &mut Message) -> &mut message::AgentReasoning {
    if !matches!(message.message, Some(message::Message::AgentReasoning(_))) {
        message.message = Some(message::Message::AgentReasoning(
            message::AgentReasoning::default(),
        ));
    }
    let Some(message::Message::AgentReasoning(reasoning)) = &mut message.message else {
        unreachable!("the agent reasoning was just set");
    };
    reasoning
}

#[cfg(test)]
#[path = "field_mask_tests.rs"]
mod tests;
