//! Effort levels: their names and order, where a connection's levels come from,
//! and which level is sent once the model changes. Spec: specs/GH46 (part 1, #74).
//!
//! A connection's effort is a level name, or Default (`None`), which sends nothing.
//! Levels keep the provider's own names (`none`, `minimal`, `low`, …, `xhigh`,
//! `max`, or anything a user types into the manual field) and are only ever
//! listed in one order: Off < Minimal < Low < Medium < High < XHigh < Max, with
//! unknown names after them.
//!
//! The levels a model offers come from, in order:
//!   1. the connection's manual **Effort levels** field;
//!   2. levels discovered from the provider ([`crate::model_cache`]; #76, and
//!      later #78 and #79);
//!   3. the built-in table for the preset ([`crate::catalog::builtin_effort_levels`]).
//!
//! How a level is sent is the connection's [send style](crate::effort_style).
//! Whether it's actually sent is decided later, where the request is built, by
//! that style and the [replay gate](crate::replay_gate).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::catalog;
use crate::claude_thinking::{self, ThinkingCaps, ThinkingMode};
use crate::effort_style::EffortStyle;
use crate::rejections::Rejection;
use crate::replay_gate::{self, GateWire};

/// The rank of a known level name, low to high. `none` and `off` both mean
/// "reasoning off" and share a rank. Unknown names have none.
fn rank(level: &str) -> Option<u8> {
    match level.to_ascii_lowercase().as_str() {
        "none" | "off" => Some(0),
        "minimal" => Some(1),
        "low" => Some(2),
        "medium" => Some(3),
        "high" => Some(4),
        "xhigh" => Some(5),
        "max" => Some(6),
        _ => None,
    }
}

/// A level name as stored and sent: trimmed, and lowercase when it's a known
/// name. Unknown names are kept as typed, since they're sent verbatim. `None`
/// for a blank name.
pub fn normalize(level: &str) -> Option<String> {
    let level = level.trim();
    if level.is_empty() {
        None
    } else if rank(level).is_some() {
        Some(level.to_ascii_lowercase())
    } else {
        Some(level.to_string())
    }
}

/// How a level shows in the picker and editor: the provider's name,
/// capitalized. `none` and `off` both show as "Off".
pub fn label(level: &str) -> String {
    match level.to_ascii_lowercase().as_str() {
        "none" | "off" => "Off".to_string(),
        "xhigh" => "XHigh".to_string(),
        _ => {
            let mut chars = level.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// Normalize, de-duplicate and order a list of levels: known names in the fixed
/// order (one per rank, the first given wins), then unknown names as given.
pub fn ordered<S: AsRef<str>>(levels: &[S]) -> Vec<String> {
    let mut known: Vec<(u8, String)> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for level in levels.iter().filter_map(|level| normalize(level.as_ref())) {
        match rank(&level) {
            Some(r) if known.iter().all(|(seen, _)| *seen != r) => known.push((r, level)),
            Some(_) => {}
            None if !unknown.contains(&level) => unknown.push(level),
            None => {}
        }
    }
    known.sort_by_key(|(r, _)| *r);
    known
        .into_iter()
        .map(|(_, level)| level)
        .chain(unknown)
        .collect()
}

/// Parse the editor's **Effort levels** field: names separated by commas or
/// spaces, e.g. `low, medium, high`.
pub fn parse_levels(text: &str) -> Vec<String> {
    let names: Vec<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .collect();
    ordered(&names)
}

/// The **Effort levels** field's text for a stored list.
pub fn format_levels(levels: &[String]) -> String {
    levels.join(", ")
}

/// The level to send for a saved choice, given the levels the current model
/// supports (GH46 product invariant 9, GH100 invariant 1d):
/// - a supported choice is sent as it is (in the model's own spelling);
/// - Off (`none`/`off`) resolves to the model's own Off, or nothing;
/// - a choice that asks for reasoning never resolves to Off: it steps down to
///   the highest supported level below it that still asks for reasoning. On a
///   model whose only such level is the unranked on/off switch `on` (e.g.
///   `off, on`), it resolves to `on`;
/// - otherwise, or for Default, nothing.
///
/// Unknown names only ever match exactly.
pub fn effective(saved: Option<&str>, levels: &[String]) -> Option<String> {
    let saved = normalize(saved?)?;
    if levels.contains(&saved) {
        return Some(saved);
    }
    let ceiling = rank(&saved)?;
    if ceiling == 0 {
        return levels.iter().find(|level| rank(level) == Some(0)).cloned();
    }
    let stepped_down = levels
        .iter()
        .filter_map(|level| rank(level).map(|r| (r, level)))
        .filter(|(r, _)| (1..=ceiling).contains(r))
        .max_by_key(|(r, _)| *r)
        .map(|(_, level)| level.clone());
    stepped_down.or_else(|| only_switch_on(levels))
}

/// The model's `on` level when it's the only level that asks for reasoning
/// (an on/off switch such as LM Studio's `off, on`).
fn only_switch_on(levels: &[String]) -> Option<String> {
    let mut positive = levels.iter().filter(|level| rank(level) != Some(0));
    match (positive.next(), positive.next()) {
        (Some(level), None) if level.eq_ignore_ascii_case("on") => Some(level.clone()),
        _ => None,
    }
}

/// What an HTTP request's effort is resolved from: the connection's saved
/// choice and the current model's levels. The level is resolved each time a
/// request is built ([`RequestEffort::level`]), so what the request path learns
/// later (rejections, per-model controls) applies on the next request without
/// the config being written again (GH100 product invariant 14a).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestEffort {
    /// The saved choice; `None` is Default.
    pub choice: Option<String>,
    /// The current model's levels, in order.
    pub levels: Vec<String>,
}

impl RequestEffort {
    /// From an `engine.json` provider (GH100 product invariant 23):
    /// - `effort_choice` is the choice when present, whatever `effort` says;
    /// - otherwise `effort`, the level an earlier version wrote, is the choice;
    /// - the choice resolves against `effort_levels` when present, even empty;
    ///   when absent, it's sent as it is.
    pub fn from_config(
        effort_choice: Option<&str>,
        effort: Option<&str>,
        effort_levels: Option<&[String]>,
    ) -> Self {
        let choice = effort_choice.or(effort).and_then(normalize);
        let levels = match effort_levels {
            Some(levels) => ordered(levels),
            None => choice.iter().cloned().collect(),
        };
        RequestEffort { choice, levels }
    }

    /// A choice sent as it is, whatever the model: `level` is its only level.
    #[cfg(test)]
    pub fn exactly(level: Option<&str>) -> Self {
        Self::from_config(level, None, None)
    }

    /// The level this request carries before the send style, recorded
    /// rejections and the replay gate are applied.
    #[cfg(test)]
    pub fn level(&self) -> Option<String> {
        self.level_without(&[])
    }

    /// The level once the `rejected` values are taken off the model's levels:
    /// the next lower one that still asks for reasoning, or nothing (GH100
    /// product invariant 7).
    pub fn level_without(&self, rejected: &[String]) -> Option<String> {
        let levels: Vec<String> = self
            .levels
            .iter()
            .filter(|level| !rejected.contains(level))
            .cloned()
            .collect();
        effective(self.choice.as_deref(), &levels)
    }
}

/// Where a model's levels came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelSource {
    /// The connection's manual **Effort levels** field.
    Manual,
    /// The provider, through discovery (#76, #78, #79).
    Discovered,
    /// The preset's built-in table.
    BuiltIn,
}

/// What the effort of one connection resolves to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffortInputs<'a> {
    /// "anthropic" | "openai_compatible" | "cli".
    pub wire: &'a str,
    pub preset: &'a str,
    /// The connection's base URL; tells OpenRouter apart for the replay gate.
    pub base_url: &'a str,
    pub model: &'a str,
    /// The saved choice; `None` is Default.
    pub saved: Option<&'a str>,
    /// The manual **Effort levels** field. Non-empty overrides everything else.
    pub manual: &'a [String],
    /// Levels discovered from the provider for `model`. `None` when nothing was
    /// discovered; `Some(&[])` when the provider said the model has none.
    pub discovered: Option<&'a [String]>,
    /// How `model` thinks, when discovery learned it (Anthropic, #77). Decides
    /// the shape a level goes out in on the Anthropic wire, and so whether the
    /// replay gate holds it back.
    pub thinking: Option<&'a ThinkingCaps>,
    /// The connection's own send style; `None` uses the preset's
    /// ([`EffortStyle::preset_default`]).
    pub style: Option<EffortStyle>,
    /// The model rejected the effort parameter since its models were last
    /// refreshed, so requests leave effort out (product invariant 10).
    pub rejected: bool,
}

/// A connection's effort, resolved for its current model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffortState {
    /// The levels the current model supports, in order. Empty: no known levels.
    pub levels: Vec<String>,
    /// Where `levels` came from; `None` when there are none.
    pub source: Option<LevelSource>,
    /// The saved choice, kept across model switches.
    pub saved: Option<String>,
    /// The level the request carries, before the replay gate.
    pub effective: Option<String>,
    /// The saved choice isn't supported by the current model, so `effective` is
    /// a lower level, or nothing.
    pub adjusted: bool,
    /// The replay gate keeps `effective` out of the request for this model.
    pub held_back: bool,
    /// How the level is sent; `None` for CLI agents. With
    /// [`EffortStyle::Never`], nothing is sent whatever the level.
    pub style: Option<EffortStyle>,
    /// The model rejected the effort parameter since its models were last
    /// refreshed: requests to it leave effort out until the next refresh.
    pub rejected: bool,
}

/// The current model's levels and where they came from: the manual field, then
/// discovery, then the built-in table.
pub fn levels(inputs: &EffortInputs) -> (Vec<String>, Option<LevelSource>) {
    if !inputs.manual.is_empty() {
        let levels = ordered(inputs.manual);
        if !levels.is_empty() {
            return (levels, Some(LevelSource::Manual));
        }
    }
    if let Some(discovered) = inputs.discovered {
        let levels = ordered(discovered);
        let source = (!levels.is_empty()).then_some(LevelSource::Discovered);
        return (levels, source);
    }
    let levels = ordered(catalog::builtin_effort_levels(
        inputs.wire,
        inputs.preset,
        inputs.model,
    ));
    let source = (!levels.is_empty()).then_some(LevelSource::BuiltIn);
    (levels, source)
}

/// Resolve a connection's effort for its current model.
pub fn resolve(inputs: &EffortInputs) -> EffortState {
    let (levels, source) = levels(inputs);
    let saved = inputs.saved.and_then(normalize);
    let effective = effective(saved.as_deref(), &levels);
    let adjusted = saved.is_some() && effective != saved;
    let style = EffortStyle::resolve(inputs.style, inputs.preset, inputs.wire);
    // "Never send" isn't the gate holding effort back: nothing is sent either way.
    let shape = style.and_then(EffortStyle::shape);
    let held_back = match (
        effective.as_deref(),
        gate_wire(inputs.wire, inputs.base_url),
        shape,
    ) {
        // On the Anthropic wire the shape follows how the model thinks, and
        // falls back to what it was sent before #77 (`claude_thinking`).
        (Some(level), Some(GateWire::Anthropic), Some(_)) => claude_thinking::held_back(
            level,
            ThinkingMode::of(inputs.model, inputs.thinking),
            |shape| replay_gate::allows(GateWire::Anthropic, inputs.model, shape),
        ),
        (Some(_), Some(wire), Some(shape)) => !replay_gate::allows(wire, inputs.model, shape),
        (None, _, _) | (_, None, _) | (_, _, None) => false,
    };
    EffortState {
        levels,
        source,
        saved,
        effective,
        adjusted,
        held_back,
        style,
        rejected: inputs.rejected,
    }
}

/// The wire a connection's requests go out on, as the replay gate sees it.
/// `None` for CLI agents, which the gate doesn't cover.
fn gate_wire(wire: &str, base_url: &str) -> Option<GateWire> {
    match wire {
        "anthropic" => Some(GateWire::Anthropic),
        "cli" => None,
        _ => Some(GateWire::openai_compatible(base_url)),
    }
}

/// The user's **Send effort** or **Send reasoning back** for one model (GH100
/// product invariant 15). Deliberately not "Off", which is an effort level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    /// Send, subject to saved rejections.
    #[default]
    Auto,
    DontSend,
}

impl Control {
    pub fn is_auto(&self) -> bool {
        *self == Control::Auto
    }
}

/// What a per-model control is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subject {
    Effort,
    /// The reasoning sent back on later turns.
    Reasoning,
}

/// One model's controls. A missing control is **Auto** (invariant 19).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ModelControls {
    #[serde(skip_serializing_if = "Control::is_auto")]
    pub effort: Control,
    #[serde(skip_serializing_if = "Control::is_auto")]
    pub replay: Control,
}

impl ModelControls {
    pub fn is_auto(&self) -> bool {
        self.effort.is_auto() && self.replay.is_auto()
    }

    pub fn get(&self, subject: Subject) -> Control {
        match subject {
            Subject::Effort => self.effort,
            Subject::Reasoning => self.replay,
        }
    }

    pub fn set(&mut self, subject: Subject, control: Control) {
        match subject {
            Subject::Effort => self.effort = control,
            Subject::Reasoning => self.replay = control,
        }
    }

    /// Read one model's controls leniently: an unknown value is logged and is
    /// **Auto** (invariant 22).
    fn from_value(model: &str, value: &Value) -> Self {
        let control = |key: &str| match &value[key] {
            Value::Null => Control::Auto,
            other => serde_json::from_value(other.clone()).unwrap_or_else(|_| {
                tracing::warn!(
                    "uncaged: ignoring {key} control {other} for {model}, which isn't auto or \
                     dont_send"
                );
                Control::Auto
            }),
        };
        ModelControls {
            effort: control("effort"),
            replay: control("replay"),
        }
    }
}

impl<'de> Deserialize<'de> for ModelControls {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(ModelControls::from_value(
            "the model",
            &Value::deserialize(deserializer)?,
        ))
    }
}

/// Reads a connection's per-model controls leniently: an entry that isn't an
/// object is logged and dropped, and **Auto** entries aren't kept.
pub(crate) fn deserialize_model_controls<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ModelControls>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let Value::Object(entries) = value else {
        if !value.is_null() {
            tracing::warn!("uncaged: ignoring model_controls {value}, which isn't an object");
        }
        return Ok(BTreeMap::new());
    };
    Ok(entries
        .iter()
        .filter_map(|(model, controls)| {
            if !controls.is_object() {
                tracing::warn!("uncaged: ignoring the controls {controls} for {model}");
                return None;
            }
            let controls = ModelControls::from_value(model, controls);
            // Requests look a model up by its trimmed ID.
            let model = model.trim();
            (!controls.is_auto() && !model.is_empty()).then(|| (model.to_string(), controls))
        })
        .collect())
}

/// Something that keeps effort or the reasoning out of a model's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Withheld {
    /// The connection's send style is **Never send** (effort only).
    NeverSend,
    /// The user chose **Don't send** for this model.
    DontSend(Subject),
    /// A saved rejection, or one from this run.
    Rejected(Rejection),
    /// This conversation's refused thinking blocks (reasoning only).
    ConversationDropped,
}

impl Withheld {
    /// What this keeps out.
    pub fn subject(&self) -> Subject {
        match self {
            Withheld::NeverSend => Subject::Effort,
            Withheld::DontSend(subject) => *subject,
            Withheld::Rejected(rejection) if rejection.item.is_effort() => Subject::Effort,
            Withheld::Rejected(_) | Withheld::ConversationDropped => Subject::Reasoning,
        }
    }
}

/// What [`withheld`] decides from.
#[derive(Debug, Clone, Default)]
pub struct WithheldInputs<'a> {
    /// The connection's send style; `None` for a CLI agent.
    pub style: Option<EffortStyle>,
    pub controls: ModelControls,
    /// The rejections that apply to the model's requests.
    pub rejections: &'a [Rejection],
    /// The conversation dropped some of its thinking blocks.
    pub conversation_dropped: bool,
}

/// Everything that keeps effort or the reasoning out of a model's requests,
/// in order of precedence (GH100 product invariant 16): for effort, **Never
/// send**, **Don't send**, then saved rejections; for the reasoning, **Don't
/// send**, saved rejections, then the conversation's dropped blocks. **Never
/// send** doesn't affect the reasoning. The request builder and the editor
/// both read it, so they never disagree.
pub fn withheld(inputs: &WithheldInputs) -> Vec<Withheld> {
    let mut out = Vec::new();
    if inputs.style == Some(EffortStyle::Never) {
        out.push(Withheld::NeverSend);
    }
    if !inputs.controls.effort.is_auto() {
        out.push(Withheld::DontSend(Subject::Effort));
    }
    let rejected = |effort: bool| {
        inputs
            .rejections
            .iter()
            .filter(move |rejection| rejection.item.is_effort() == effort)
            .cloned()
            .map(Withheld::Rejected)
    };
    out.extend(rejected(true));
    if !inputs.controls.replay.is_auto() {
        out.push(Withheld::DontSend(Subject::Reasoning));
    }
    out.extend(rejected(false));
    if inputs.conversation_dropped {
        out.push(Withheld::ConversationDropped);
    }
    out
}

/// Reads a saved effort leniently: a string is a level name (blank is Default);
/// anything else is logged and loads as Default, so one bad value in a
/// hand-edited file doesn't stop the rest from loading (product invariant 18).
pub(crate) fn deserialize_effort<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Null => None,
        Value::String(level) => normalize(&level),
        other => {
            tracing::warn!("uncaged: ignoring effort {other}, which isn't a level name");
            None
        }
    })
}

/// Reads a saved list of effort levels leniently: a list of names loads as it
/// is; anything else is logged and loads as no levels (product invariant 18).
pub(crate) fn deserialize_levels<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let names = match &value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Object(_) => None,
    };
    Ok(names.unwrap_or_else(|| {
        tracing::warn!("uncaged: ignoring effort_levels {value}, which isn't a list of names");
        Vec::new()
    }))
}

/// Reads a saved list of effort levels whose absence means something: a list
/// of names loads as it is; `null` is absent; anything else is logged and loads
/// as absent (product invariant 18).
pub(crate) fn deserialize_optional_levels<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let names = match &value {
        Value::Null => return Ok(None),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Object(_) => None,
    };
    if names.is_none() {
        tracing::warn!("uncaged: ignoring effort_levels {value}, which isn't a list of names");
    }
    Ok(names)
}

#[cfg(test)]
#[path = "effort_tests.rs"]
mod tests;
