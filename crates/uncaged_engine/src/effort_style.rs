//! How a connection sends its effort level: the request shape each backend
//! expects, chosen per preset and overridable per connection. Spec:
//! specs/GH46 (part 2, #75).
//!
//! - **`reasoning_effort`** (a top-level string): OpenAI and most
//!   OpenAI-compatible servers.
//! - **`reasoning: {effort}`**: OpenRouter.
//! - **`output_config: {effort}`**: Anthropic.
//! - **Never send**: for a proxy or custom endpoint that rejects unknown
//!   parameters. It takes precedence over everything else, the replay gate
//!   included.
//!
//! A connection stores a style only when it differs from its preset's
//! ([`EffortStyle::preset_default`]), so a connection follows its preset until
//! it's changed by hand.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::replay_gate::EffortShape;

/// How a connection sends its effort level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffortStyle {
    /// A top-level `reasoning_effort` string.
    #[serde(rename = "reasoning_effort")]
    ReasoningEffort,
    /// OpenRouter's `reasoning: {effort}` object.
    #[serde(rename = "reasoning")]
    ReasoningObject,
    /// Anthropic's `output_config: {effort}`.
    #[serde(rename = "output_config")]
    OutputConfig,
    /// Send no effort parameter at all.
    #[serde(rename = "never")]
    Never,
}

impl EffortStyle {
    /// Every style, in the order the editor lists them.
    pub const ALL: [EffortStyle; 4] = [
        EffortStyle::ReasoningEffort,
        EffortStyle::ReasoningObject,
        EffortStyle::OutputConfig,
        EffortStyle::Never,
    ];

    /// The name stored in `connections.json` and `engine.json`.
    pub fn key(self) -> &'static str {
        match self {
            EffortStyle::ReasoningEffort => "reasoning_effort",
            EffortStyle::ReasoningObject => "reasoning",
            EffortStyle::OutputConfig => "output_config",
            EffortStyle::Never => "never",
        }
    }

    /// The style stored under `key`, if it names one.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|style| style.key() == key.trim())
    }

    /// How the style shows in the connection editor.
    pub fn label(self) -> &'static str {
        match self {
            EffortStyle::ReasoningEffort => "reasoning_effort",
            EffortStyle::ReasoningObject => "reasoning: {effort}",
            EffortStyle::OutputConfig => "output_config.effort",
            EffortStyle::Never => "Never send",
        }
    }

    /// The request shape the replay gate judges; `None` for [`EffortStyle::Never`],
    /// which sends nothing.
    pub fn shape(self) -> Option<EffortShape> {
        match self {
            EffortStyle::ReasoningEffort => Some(EffortShape::ReasoningEffort),
            EffortStyle::ReasoningObject => Some(EffortShape::ReasoningObject),
            EffortStyle::OutputConfig => Some(EffortShape::OutputConfigEffort),
            EffortStyle::Never => None,
        }
    }

    /// The path that carries the level, and every path this style sets
    /// (objects included), as rejections name them. Empty for
    /// [`EffortStyle::Never`].
    pub fn paths(self) -> (Option<&'static str>, &'static [&'static str]) {
        match self {
            EffortStyle::ReasoningEffort => (Some("reasoning_effort"), &["reasoning_effort"]),
            EffortStyle::ReasoningObject => {
                (Some("reasoning.effort"), &["reasoning", "reasoning.effort"])
            }
            EffortStyle::OutputConfig => (
                Some("output_config.effort"),
                &["output_config", "output_config.effort"],
            ),
            EffortStyle::Never => (None, &[]),
        }
    }

    /// The styles a connection over `wire` ("anthropic" | "openai_compatible" |
    /// "cli") can use. None for CLI agents, which take effort as their own
    /// session option.
    pub fn for_wire(wire: &str) -> &'static [EffortStyle] {
        match wire {
            "anthropic" => &[EffortStyle::OutputConfig, EffortStyle::Never],
            "cli" => &[],
            _ => &[
                EffortStyle::ReasoningEffort,
                EffortStyle::ReasoningObject,
                EffortStyle::Never,
            ],
        }
    }

    /// Whether a connection over `wire` can use this style.
    pub fn fits(self, wire: &str) -> bool {
        Self::for_wire(wire).contains(&self)
    }

    /// The style a connection from `preset` over `wire` uses unless it's
    /// changed: OpenRouter's `reasoning` object for OpenRouter,
    /// `output_config.effort` on the Anthropic wire, and `reasoning_effort` for
    /// every other OpenAI-compatible server. `None` for CLI agents.
    pub fn preset_default(preset: &str, wire: &str) -> Option<EffortStyle> {
        match wire {
            "anthropic" => Some(EffortStyle::OutputConfig),
            "cli" => None,
            _ if preset == "openrouter" => Some(EffortStyle::ReasoningObject),
            _ => Some(EffortStyle::ReasoningEffort),
        }
    }

    /// The style a connection uses: its own, when it fits the wire, else its
    /// preset's.
    pub fn resolve(saved: Option<EffortStyle>, preset: &str, wire: &str) -> Option<EffortStyle> {
        saved
            .filter(|style| style.fits(wire))
            .or_else(|| Self::preset_default(preset, wire))
    }

    /// The style a provider sends with: the configured one when it fits `wire`,
    /// else `default`.
    pub(crate) fn for_request(
        configured: Option<EffortStyle>,
        wire: &str,
        default: EffortStyle,
    ) -> EffortStyle {
        configured
            .filter(|style| style.fits(wire))
            .unwrap_or(default)
    }

    /// The style an OpenAI-compatible server at `base_url` takes when the config
    /// doesn't say (a hand-written `engine.json`, or the environment): its
    /// preset's, matched by URL as a seeded roster matches it, so OpenRouter gets
    /// its `reasoning` object.
    pub(crate) fn openai_compatible_default(base_url: &str) -> EffortStyle {
        let preset = crate::connections::match_openai_preset(base_url);
        Self::preset_default(preset.id, "openai_compatible").unwrap_or(EffortStyle::ReasoningEffort)
    }

    /// Put `level` on a request body in this style.
    pub(crate) fn insert(self, body: &mut Value, level: &str) {
        match self {
            EffortStyle::ReasoningEffort => body["reasoning_effort"] = json!(level),
            EffortStyle::ReasoningObject => body["reasoning"] = json!({ "effort": level }),
            EffortStyle::OutputConfig => body["output_config"] = json!({ "effort": level }),
            EffortStyle::Never => {}
        }
    }
}

/// A saved style, checked against the connection's wire: a style the wire
/// can't send is logged and dropped, so the connection uses its preset's
/// (product invariant 18).
pub(crate) fn checked(saved: Option<EffortStyle>, wire: &str, id: &str) -> Option<EffortStyle> {
    let style = saved?;
    if style.fits(wire) {
        Some(style)
    } else {
        tracing::warn!(
            "uncaged: connection {id} can't send effort as {}; using its preset's style",
            style.key()
        );
        None
    }
}

/// Reads a saved style leniently: a known name loads as that style; anything
/// else is logged and loads as `None` (the preset's style), so one bad value in
/// a hand-edited file doesn't stop the rest from loading (product invariant 18).
pub(crate) fn deserialize_style<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<EffortStyle>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let style = match &value {
        Value::Null => return Ok(None),
        Value::String(key) => EffortStyle::from_key(key),
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => None,
    };
    if style.is_none() {
        tracing::warn!(
            "uncaged: ignoring effort_style {value}, which isn't one of reasoning_effort, \
             reasoning, output_config or never"
        );
    }
    Ok(style)
}

#[cfg(test)]
#[path = "effort_style_tests.rs"]
mod tests;
