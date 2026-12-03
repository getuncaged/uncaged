//! Effort with thinking for Claude models on the Anthropic wire. Spec:
//! specs/GH46 (part 4, #77).
//!
//! What a level turns into depends on how the model thinks, from the
//! `capabilities.thinking.types` discovery stored ([`ThinkingCaps`], #76):
//!
//! - **Adaptive models** (Opus 4.6 and later, Sonnet 4.6 and later, Haiku 5.5,
//!   Fable): `thinking: {type: "adaptive", display: "summarized"}` with
//!   `output_config: {effort}`. `display` defaults to `"omitted"` on current
//!   models, which streams thinking with empty text; summarized is what the
//!   reasoning view (#80) shows. A model is assumed adaptive only when its
//!   capabilities were never obtained, and only if its ID names Claude.
//! - **Budget-only models** (Haiku 4.5, Sonnet 4.5, Opus 4.5 and older):
//!   `thinking: {type: "enabled", budget_tokens}`, Low/Medium/High mapped to
//!   1024/2048/4096 (agreed on #49), with `max_tokens` raised to at least
//!   `budget_tokens + 4096` (the budget has to be below `max_tokens`).
//! - **Off** is offered only when the model can turn thinking off
//!   (`thinking.types.disabled`), and sends `thinking: {type: "disabled"}`.
//!   Where disabling is a 400 (Opus 5.5, Sonnet 5.5, Fable), Off sends nothing.
//!   Turning thinking off produces no reasoning to replay, so the replay gate
//!   doesn't hold it back.
//!
//! The adaptive and budget shapes are new request shapes, so the
//! [replay gate](crate::replay_gate) decides whether they go out. Until one has
//! passed, a model keeps what it was sent before this part: an adaptive model
//! (and a budget-only one that takes `output_config.effort`, like Opus 4.5)
//! gets `output_config.effort` alone, which has a recorded pass; any other
//! budget-only model gets nothing.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How a request carries the effort level. Serialized in rejection records
/// ([`crate::rejections`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortShape {
    /// Anthropic's `output_config: {effort}`.
    OutputConfigEffort,
    /// A top-level `reasoning_effort` (OpenAI Chat Completions).
    ReasoningEffort,
    /// OpenRouter's `reasoning: {effort}` object (#75).
    ReasoningObject,
    /// Anthropic's `thinking: {type: "adaptive", display: "summarized"}` with
    /// `output_config: {effort}`, for adaptive Claude models (#77).
    AdaptiveThinking,
    /// Anthropic's `thinking: {type: "enabled", budget_tokens}`, for
    /// budget-only Claude models (#77).
    BudgetThinking,
    /// Anthropic's `thinking: {type: "disabled"}`, for Off. Only ever recorded,
    /// when a model refuses it: it turns reasoning off, so the replay gate
    /// never judges it.
    DisabledThinking,
}

/// How far `max_tokens` must stay above a thinking budget, so the reply still
/// has room after the thinking.
pub const BUDGET_HEADROOM: u32 = 4096;

/// What discovery learned about a Claude model's thinking (Anthropic's
/// `GET /v1/models` capabilities).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingCaps {
    /// The thinking types the model supports (`capabilities.thinking.types`):
    /// `adaptive`, `enabled`, `disabled`, … Empty when the model doesn't think.
    #[serde(default)]
    pub types: Vec<String>,
    /// The model takes `output_config.effort` (`capabilities.effort`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_effort: bool,
}

impl ThinkingCaps {
    fn supports(&self, kind: &str) -> bool {
        self.types.iter().any(|t| t == kind)
    }

    /// The levels a model with these capabilities offers, given the effort
    /// levels the provider reported for it (`None` when it didn't say):
    /// - adaptive: the reported levels;
    /// - budget-only: Low/Medium/High, which map to budgets;
    /// - otherwise the reported levels;
    ///
    /// plus Off where thinking can be turned off and it's sent (adaptive and
    /// budget-only models). `None` leaves the levels to the built-in table.
    pub fn offered_levels(&self, reported: Option<Vec<String>>) -> Option<Vec<String>> {
        let mode = ThinkingMode::of("", Some(self));
        let mut levels = match mode {
            ThinkingMode::Budget { .. } => {
                Some(BUDGETS.iter().map(|(level, _)| level.to_string()).collect())
            }
            ThinkingMode::Adaptive { .. } | ThinkingMode::NoThinking => reported,
        }?;
        if mode.can_disable() {
            levels.push("off".to_string());
        }
        Some(crate::effort::ordered(&levels))
    }
}

/// How a model on the Anthropic wire takes thinking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingMode {
    /// `thinking: {type: "adaptive"}` with `output_config.effort`.
    Adaptive { can_disable: bool },
    /// `thinking: {type: "enabled", budget_tokens}` only. `takes_effort`: the
    /// model also takes `output_config.effort`.
    Budget {
        can_disable: bool,
        takes_effort: bool,
    },
    /// No thinking is sent: `output_config.effort` alone, as before #77. For a
    /// model that doesn't think, and for other models on the wire (an
    /// Anthropic-compatible server's own) whose capabilities aren't known.
    NoThinking,
}

impl ThinkingMode {
    /// The mode of `model`, from its last known capabilities. Never obtained
    /// (`None`): adaptive for a Claude model, else no thinking.
    pub fn of(model: &str, caps: Option<&ThinkingCaps>) -> Self {
        let Some(caps) = caps else {
            return if model.to_ascii_lowercase().contains("claude") {
                ThinkingMode::Adaptive { can_disable: false }
            } else {
                ThinkingMode::NoThinking
            };
        };
        let can_disable = caps.supports("disabled");
        if caps.supports("adaptive") {
            ThinkingMode::Adaptive { can_disable }
        } else if caps.supports("enabled") {
            ThinkingMode::Budget {
                can_disable,
                takes_effort: caps.takes_effort,
            }
        } else {
            ThinkingMode::NoThinking
        }
    }

    fn can_disable(self) -> bool {
        match self {
            ThinkingMode::Adaptive { can_disable } | ThinkingMode::Budget { can_disable, .. } => {
                can_disable
            }
            ThinkingMode::NoThinking => false,
        }
    }
}

/// Budget-only models' levels and their `budget_tokens` (#49).
const BUDGETS: [(&str, u32); 3] = [("low", 1024), ("medium", 2048), ("high", 4096)];

/// The thinking budget for `level` on a budget-only model. Levels outside
/// Low/Medium/High (typed into the manual field) map to the nearest one;
/// unknown names have none.
pub fn budget_tokens(level: &str) -> Option<u32> {
    let level = match level.trim().to_ascii_lowercase().as_str() {
        "minimal" | "low" => "low",
        "medium" => "medium",
        "high" | "xhigh" | "max" => "high",
        _ => return None,
    };
    BUDGETS
        .iter()
        .find(|(name, _)| *name == level)
        .map(|(_, tokens)| *tokens)
}

fn is_off(level: &str) -> bool {
    matches!(level.trim().to_ascii_lowercase().as_str(), "off" | "none")
}

/// What a Messages request carries for an effort level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeEffort {
    /// `output_config: {effort}` alone (what was sent before #77).
    OutputConfig(String),
    /// `thinking: {type: "adaptive", display: "summarized"}` with
    /// `output_config: {effort}`.
    Adaptive(String),
    /// `thinking: {type: "enabled", budget_tokens}`, with `max_tokens` raised.
    Budget(u32),
    /// `thinking: {type: "disabled"}`.
    Disabled,
}

impl ClaudeEffort {
    /// This request shape, as rejections record it.
    pub fn shape(&self) -> EffortShape {
        match self {
            ClaudeEffort::OutputConfig(_) => EffortShape::OutputConfigEffort,
            ClaudeEffort::Adaptive(_) => EffortShape::AdaptiveThinking,
            ClaudeEffort::Budget(_) => EffortShape::BudgetThinking,
            ClaudeEffort::Disabled => EffortShape::DisabledThinking,
        }
    }

    /// The shape the replay gate judges; `None` for [`ClaudeEffort::Disabled`],
    /// which turns reasoning off and so has nothing to replay.
    pub fn gated_shape(&self) -> Option<EffortShape> {
        match self {
            ClaudeEffort::Disabled => None,
            ClaudeEffort::OutputConfig(_) | ClaudeEffort::Adaptive(_) | ClaudeEffort::Budget(_) => {
                Some(self.shape())
            }
        }
    }

    /// Every path in the request body this shape sets, objects included.
    pub fn fields(&self) -> &'static [&'static str] {
        match self {
            ClaudeEffort::OutputConfig(_) => &["output_config", "output_config.effort"],
            ClaudeEffort::Adaptive(_) => &[
                "thinking",
                "thinking.type",
                "thinking.display",
                "output_config",
                "output_config.effort",
            ],
            ClaudeEffort::Budget(_) => &["thinking", "thinking.type", "thinking.budget_tokens"],
            ClaudeEffort::Disabled => &["thinking", "thinking.type"],
        }
    }

    /// The path that carries the level, and the level, when the shape sends
    /// one by name: `output_config.effort`. A budget sends tokens instead.
    pub fn level(&self) -> Option<(&'static str, &str)> {
        match self {
            ClaudeEffort::OutputConfig(level) | ClaudeEffort::Adaptive(level) => {
                Some(("output_config.effort", level))
            }
            ClaudeEffort::Budget(_) | ClaudeEffort::Disabled => None,
        }
    }

    /// The thinking type this shape sends, if any.
    pub fn thinking_type(&self) -> Option<&'static str> {
        match self {
            ClaudeEffort::Adaptive(_) => Some("adaptive"),
            ClaudeEffort::Budget(_) => Some("enabled"),
            ClaudeEffort::Disabled => Some("disabled"),
            ClaudeEffort::OutputConfig(_) => None,
        }
    }

    /// Whether this shape needs a field a rejection named: the field itself, or
    /// one under it (`thinking` covers `thinking.type`). An optional field
    /// ([`OPTIONAL_FIELDS`]) is left out instead, so it never rules a shape out
    /// (GH100 tech §1b).
    pub fn sends_any(&self, rejected_fields: &[String]) -> bool {
        self.fields()
            .iter()
            .filter(|path| !OPTIONAL_FIELDS.contains(path))
            .any(|path| rejected_fields.iter().any(|field| covers(field, path)))
    }

    /// [`Self::fields`], without the optional ones `rejected_fields` leaves out.
    pub fn fields_without(&self, rejected_fields: &[String]) -> Vec<&'static str> {
        self.fields()
            .iter()
            .copied()
            .filter(|path| !left_out(path, rejected_fields))
            .collect()
    }

    /// Put this on a request body, without the optional fields
    /// `rejected_fields` leaves out.
    pub(crate) fn insert_without(&self, body: &mut Value, rejected_fields: &[String]) {
        self.insert(body);
        for path in OPTIONAL_FIELDS {
            if left_out(path, rejected_fields)
                && let Some((object, key)) = path.split_once('.')
                && let Some(object) = body.get_mut(object).and_then(Value::as_object_mut)
            {
                object.remove(key);
            }
        }
    }

    /// Put this on a request body.
    fn insert(&self, body: &mut Value) {
        match self {
            ClaudeEffort::OutputConfig(level) => {
                body["output_config"] = json!({ "effort": level });
            }
            ClaudeEffort::Adaptive(level) => {
                body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
                body["output_config"] = json!({ "effort": level });
            }
            ClaudeEffort::Budget(tokens) => {
                body["thinking"] = json!({ "type": "enabled", "budget_tokens": tokens });
                let floor = tokens + BUDGET_HEADROOM;
                let max_tokens = body["max_tokens"].as_u64().unwrap_or_default();
                if max_tokens < u64::from(floor) {
                    body["max_tokens"] = json!(floor);
                }
            }
            ClaudeEffort::Disabled => body["thinking"] = json!({ "type": "disabled" }),
        }
    }
}

/// The ways `level` can go out for a model in `mode`, best first, before the
/// replay gate: a model's own thinking shape, then what it was sent before
/// #77. Empty when nothing is sent for the level.
pub fn candidates(level: &str, mode: ThinkingMode) -> Vec<ClaudeEffort> {
    if is_off(level) {
        return if mode.can_disable() {
            vec![ClaudeEffort::Disabled]
        } else {
            Vec::new()
        };
    }
    let level = level.trim().to_string();
    match mode {
        ThinkingMode::Adaptive { .. } => vec![
            ClaudeEffort::Adaptive(level.clone()),
            ClaudeEffort::OutputConfig(level),
        ],
        ThinkingMode::Budget { takes_effort, .. } => budget_tokens(&level)
            .map(ClaudeEffort::Budget)
            .into_iter()
            .chain(takes_effort.then_some(ClaudeEffort::OutputConfig(level)))
            .collect(),
        ThinkingMode::NoThinking => vec![ClaudeEffort::OutputConfig(level)],
    }
}

/// Fields a shape sends that it works without: a rejection of one leaves just
/// that field out (`display` defaults on the server).
const OPTIONAL_FIELDS: &[&str] = &["thinking.display"];

/// Whether `path` is an optional field a rejection leaves out.
fn left_out(path: &str, rejected_fields: &[String]) -> bool {
    OPTIONAL_FIELDS.contains(&path) && rejected_fields.iter().any(|field| covers(field, path))
}

/// Whether a rejected `field` covers `path`: it is `path`, or an object above it.
pub fn covers(field: &str, path: &str) -> bool {
    path == field
        || path
            .strip_prefix(field)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// What a request carries for `level` on a model in `mode`: the first of its
/// [`candidates`] whose shape `allows` (the replay gate) lets through.
pub fn choose(
    level: &str,
    mode: ThinkingMode,
    allows: impl Fn(EffortShape) -> bool,
) -> Option<ClaudeEffort> {
    choose_excluding(level, mode, allows, &[], &[])
}

/// [`choose`], skipping the shapes a server refused and the shapes that send
/// a field it rejected (GH100 product invariants 3 and 8).
pub fn choose_excluding(
    level: &str,
    mode: ThinkingMode,
    allows: impl Fn(EffortShape) -> bool,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
) -> Option<ClaudeEffort> {
    candidates(level, mode).into_iter().find(|effort| {
        effort.gated_shape().is_none_or(&allows)
            && !rejected_shapes.contains(&effort.shape())
            && !effort.sends_any(rejected_fields)
    })
}

/// Whether the replay gate keeps `level` off the request for a model in
/// `mode`: something would be sent for it, but no shape has passed.
pub fn held_back(level: &str, mode: ThinkingMode, allows: impl Fn(EffortShape) -> bool) -> bool {
    !candidates(level, mode).is_empty() && choose(level, mode, allows).is_none()
}

#[cfg(test)]
#[path = "claude_thinking_tests.rs"]
mod tests;
