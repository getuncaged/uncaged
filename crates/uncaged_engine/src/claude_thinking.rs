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
//!   reasoning view (#80) shows. On a model whose report lists `adaptive`,
//!   `max_tokens` is raised to at least [`ADAPTIVE_MAX_TOKENS`], since the
//!   thinking counts against it. A model with no report keeps the connection's
//!   value: servers that cap output lower would reject the raise.
//! - **Budget-only models** (Haiku 4.5, Sonnet 4.5, Opus 4.5 and older):
//!   `thinking: {type: "enabled", budget_tokens}`, Low/Medium/High mapped to
//!   1024/2048/4096 (agreed on #49), with `max_tokens` raised to at least
//!   `budget_tokens + 4096` (the budget has to be below `max_tokens`).
//! - **Off** is offered only when the model can turn thinking off
//!   (`thinking.types.disabled`), and sends `thinking: {type: "disabled"}`.
//!   Where disabling is a 400 (Opus 5.5, Sonnet 5.5, Fable), Off sends nothing.
//! - **Unknown capabilities** (never reported): every ID is treated the same
//!   (GH100 product invariant 3). Adaptive thinking is tried first, then
//!   `output_config.effort` alone, then a budget, each ruled out by what the
//!   server rejected; Off sends `thinking: {type: "disabled"}`.
//!
//! The adaptive and budget shapes sit behind one switch,
//! [`ANTHROPIC_THINKING_SHAPES`], which is on: the Claude tool-loop check passed
//! (GH100 product invariant 20, #110). Turning it off again takes the adaptive
//! and budget shapes off the wire, whatever the model's ID: an adaptive model
//! (and a budget-only one that takes `output_config.effort`, like Opus 4.5)
//! gets `output_config.effort` alone, and any other budget-only model gets
//! nothing for a positive level. Off still sends `thinking: {type: "disabled"}`
//! where the model can take it, as since part 7.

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
    /// Anthropic's `thinking: {type: "disabled"}`, for Off.
    DisabledThinking,
}

/// Whether requests on the Anthropic wire may use the adaptive and budget
/// thinking shapes (GH100 product invariant 20, maintainer decision on #101).
/// While it's off, those shapes are skipped for every model on the wire,
/// whatever its ID.
///
/// On since #110's tool-loop check, at High on the Anthropic API with the
/// working directory and branch changing midway: an adaptive model needed one
/// binding retry in 20 tool requests, where the system prompt changed, and a
/// budget-only one (Haiku 4.5) none. The threshold was at most 1 in 20.
pub const ANTHROPIC_THINKING_SHAPES: bool = true;

/// How far `max_tokens` must stay above a thinking budget, so the reply still
/// has room after the thinking.
pub const BUDGET_HEADROOM: u32 = 4096;

/// The least `max_tokens` adaptive thinking is sent with, on a model whose
/// report lists `adaptive`: the thinking counts against it, and at High and up
/// it can spend most of the default 8192. Claude Code's default, and below
/// every adaptive Claude model's output limit; a server that reports a model
/// as adaptive is trusted to serve that model's limit.
pub const ADAPTIVE_MAX_TOKENS: u32 = 32_000;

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
    /// budget-only models). `None` leaves the levels to the built-in table,
    /// while the thinking types still decide the shapes (GH100 invariant 3).
    pub fn offered_levels(&self, reported: Option<Vec<String>>) -> Option<Vec<String>> {
        let mode = ThinkingMode::of(Some(self));
        let mut levels = match mode {
            ThinkingMode::Budget { .. } => {
                Some(BUDGETS.iter().map(|(level, _)| level.to_string()).collect())
            }
            ThinkingMode::Adaptive { .. } | ThinkingMode::NoThinking | ThinkingMode::Unknown => {
                reported
            }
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
    /// model whose report says it doesn't think.
    NoThinking,
    /// Never reported, whatever the ID (GH100 product invariant 3): every shape
    /// is tried in order, adaptive thinking first, until one isn't rejected.
    Unknown,
}

impl ThinkingMode {
    /// The mode a model's last known capabilities give. Never obtained
    /// (`None`): [`ThinkingMode::Unknown`], whatever the model's ID.
    pub fn of(caps: Option<&ThinkingCaps>) -> Self {
        let Some(caps) = caps else {
            return ThinkingMode::Unknown;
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

    /// Whether Off has a shape: the report lists `disabled`, or there's no
    /// report, so it's tried (and a refusal recorded, invariant 9).
    fn can_disable(self) -> bool {
        match self {
            ThinkingMode::Adaptive { can_disable } | ThinkingMode::Budget { can_disable, .. } => {
                can_disable
            }
            ThinkingMode::NoThinking => false,
            ThinkingMode::Unknown => true,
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
    /// `thinking: {type: "enabled", budget_tokens}`, with `max_tokens` raised
    /// ([`Self::output_floor`]).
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

    /// Whether this is one of the thinking shapes [`ANTHROPIC_THINKING_SHAPES`]
    /// holds back.
    fn is_thinking_shape(&self) -> bool {
        match self {
            ClaudeEffort::Adaptive(_) | ClaudeEffort::Budget(_) => true,
            ClaudeEffort::OutputConfig(_) | ClaudeEffort::Disabled => false,
        }
    }

    /// The least `max_tokens` this goes out with on a model in `mode`; 0 leaves
    /// the configured limit alone. A higher configured limit stays. The request
    /// builder and the editor both ask this, so they never disagree.
    pub fn output_floor(&self, mode: ThinkingMode) -> u32 {
        match (self, mode) {
            (ClaudeEffort::Adaptive(_), ThinkingMode::Adaptive { .. }) => ADAPTIVE_MAX_TOKENS,
            // Only on a model reported adaptive: with no report, adaptive is
            // tried on every ID, and a server capping output lower would
            // reject the raise with a 400 no shape answers.
            (
                ClaudeEffort::Adaptive(_),
                ThinkingMode::Budget { .. } | ThinkingMode::NoThinking | ThinkingMode::Unknown,
            ) => 0,
            (ClaudeEffort::Budget(tokens), _) => tokens + BUDGET_HEADROOM,
            (ClaudeEffort::OutputConfig(_) | ClaudeEffort::Disabled, _) => 0,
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
            }
            ClaudeEffort::Disabled => body["thinking"] = json!({ "type": "disabled" }),
        }
    }
}

/// The ways `level` can go out for a model in `mode`, best first: a model's
/// own thinking shape, then what it was sent before #77. Empty when nothing is
/// sent for the level.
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
        // Invariant 3's order: what the server rejects rules out the shapes
        // that send it ([`ClaudeEffort::sends_any`]), which picks the next.
        ThinkingMode::Unknown => {
            let budget = budget_tokens(&level).map(ClaudeEffort::Budget);
            [
                ClaudeEffort::Adaptive(level.clone()),
                ClaudeEffort::OutputConfig(level),
            ]
            .into_iter()
            .chain(budget)
            .collect()
        }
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

/// What a request carries for `level` on a model in `mode`, with nothing
/// refused: [`to_send`] with no rejections.
#[cfg(test)]
pub fn choose(level: &str, mode: ThinkingMode, thinking_shapes: bool) -> Option<ClaudeEffort> {
    to_send(level, mode, thinking_shapes, &[], &[])
}

/// What a request carries for `level` on a model in `mode`: what the model
/// can take ([`choose_excluding`]), less the thinking shapes unless
/// `thinking_shapes` ([`ANTHROPIC_THINKING_SHAPES`] outside tests). The request
/// builder and the editor both ask this, so they never disagree.
pub fn to_send(
    level: &str,
    mode: ThinkingMode,
    thinking_shapes: bool,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
) -> Option<ClaudeEffort> {
    first_candidate(level, mode, rejected_shapes, rejected_fields, |effort| {
        thinking_shapes || !effort.is_thinking_shape()
    })
}

/// What the model can take for `level` in `mode`: the first of its
/// [`candidates`] a server hasn't refused, skipping the shapes it refused and
/// the shapes that send a field it rejected (GH100 product invariants 3 and 8).
/// The switch isn't applied: that's [`to_send`].
pub fn choose_excluding(
    level: &str,
    mode: ThinkingMode,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
) -> Option<ClaudeEffort> {
    first_candidate(level, mode, rejected_shapes, rejected_fields, |_| true)
}

/// Whether the switch alone keeps `level` off the request: the model can take
/// it, but only in a thinking shape `thinking_shapes` (the switch,
/// [`ANTHROPIC_THINKING_SHAPES`], outside tests) holds back. For example, a
/// budget-only model that doesn't take `output_config.effort`, such as Haiku 4.5.
pub fn held_by_switch(
    level: &str,
    mode: ThinkingMode,
    thinking_shapes: bool,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
) -> bool {
    choose_excluding(level, mode, rejected_shapes, rejected_fields).is_some()
        && to_send(
            level,
            mode,
            thinking_shapes,
            rejected_shapes,
            rejected_fields,
        )
        .is_none()
}

/// Whether rejections alone keep `level` off the request: the model has a way
/// to send it, and the server refused every one (a refused `thinking.type:
/// disabled` for Off, say), though other levels may still go out.
pub fn rejected_out(
    level: &str,
    mode: ThinkingMode,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
) -> bool {
    !candidates(level, mode).is_empty()
        && choose_excluding(level, mode, rejected_shapes, rejected_fields).is_none()
}

/// Whether the model has no way at all to take `level`, rejections aside: Off
/// for a model that can't disable thinking, or a hand-added level a budget-only
/// model has no budget for and no `output_config.effort` to carry.
pub fn not_taken(level: &str, mode: ThinkingMode) -> bool {
    candidates(level, mode).is_empty()
}

fn first_candidate(
    level: &str,
    mode: ThinkingMode,
    rejected_shapes: &[EffortShape],
    rejected_fields: &[String],
    allowed: impl Fn(&ClaudeEffort) -> bool,
) -> Option<ClaudeEffort> {
    candidates(level, mode).into_iter().find(|effort| {
        allowed(effort)
            && !rejected_shapes.contains(&effort.shape())
            && !effort.sends_any(rejected_fields)
    })
}

#[cfg(test)]
#[path = "claude_thinking_tests.rs"]
mod tests;
