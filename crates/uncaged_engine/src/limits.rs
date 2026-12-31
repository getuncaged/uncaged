//! How many tokens a model takes and answers with, per connection and model
//! (#139): the user's overrides, and the limits in effect.
//!
//! The output limit goes out with every request. The context window isn't sent:
//! it says how much conversation fits beside the reply.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The limits a user set for one model on one connection. `None` isn't set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ModelLimits {
    /// The model's whole context: the conversation and the reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// The most the model may answer with, its reasoning included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u32>,
}

impl ModelLimits {
    pub fn is_empty(&self) -> bool {
        self.context_window.is_none() && self.max_output.is_none()
    }

    /// Read one model's limits leniently: a value that isn't a positive whole
    /// number of tokens is logged and isn't set.
    fn from_value(model: &str, value: &Value) -> Self {
        let tokens = |key: &str| match &value[key] {
            Value::Null => None,
            other => {
                let tokens = other
                    .as_u64()
                    .and_then(|tokens| u32::try_from(tokens).ok())
                    .filter(|tokens| *tokens > 0);
                if tokens.is_none() {
                    tracing::warn!(
                        "uncaged: ignoring {key} {other} for {model}, which isn't a number of \
                         tokens"
                    );
                }
                tokens
            }
        };
        ModelLimits {
            context_window: tokens("context_window"),
            max_output: tokens("max_output"),
        }
    }
}

/// Reads a connection's per-model limits leniently: an entry that isn't an
/// object is logged and dropped, and empty entries aren't kept.
pub(crate) fn deserialize_model_limits<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ModelLimits>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let Value::Object(entries) = value else {
        if !value.is_null() {
            tracing::warn!("uncaged: ignoring model_limits {value}, which isn't an object");
        }
        return Ok(BTreeMap::new());
    };
    Ok(entries
        .iter()
        .filter_map(|(model, limits)| {
            if !limits.is_object() {
                tracing::warn!("uncaged: ignoring the limits {limits} for {model}");
                return None;
            }
            let limits = ModelLimits::from_value(model, limits);
            // Requests look a model up by its trimmed ID.
            let model = model.trim();
            (!limits.is_empty() && !model.is_empty()).then(|| (model.to_string(), limits))
        })
        .collect())
}

/// Where a limit comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    /// The user set it for this model.
    Override,
    /// The connection's server reported it for this model.
    Discovered,
    /// The connection's own `max_tokens`.
    ConnectionDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub tokens: u32,
    pub source: LimitSource,
}

/// The limits in effect for one model on one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenLimits {
    /// `None` when nothing says how large it is.
    pub context_window: Option<Limit>,
    /// The output limit requests really carry: above `source`'s own value when
    /// the model's thinking needs more room.
    pub max_output: Limit,
}

impl TokenLimits {
    /// How much of the window the conversation can fill: what's left beside the
    /// reply and a margin for the estimate being off (1,024 tokens or 2% of the
    /// window, whichever is more). 0 when the reply leaves no room, and `None`
    /// when the window is unknown.
    pub fn usable_input(&self) -> Option<u32> {
        let window = self.context_window?.tokens;
        let margin = (window / 50).max(1_024);
        Some(
            window
                .saturating_sub(self.max_output.tokens)
                .saturating_sub(margin),
        )
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
