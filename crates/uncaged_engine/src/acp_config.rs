//! The session config options a CLI agent advertises over the Agent Client
//! Protocol, as far as effort and model go. Spec: specs/GH46 (part 6, #79).
//!
//! An agent lists its options in the `configOptions` of its `session/new` result
//! (and again in every `session/set_config_option` result). Each one has an `id`,
//! a `name`, an optional `category` and a `type`; a `select` option also has a
//! `currentValue` and `options`, either flat (`{value, name}`) or grouped
//! (`{group, name, options: [{value, name}]}`). Options are changed with
//! `session/set_config_option {sessionId, configId, value}`. Shapes as in the ACP
//! v1 schema (`SessionConfigOption`, `SetSessionConfigOptionRequest`, schema
//! release 1.35.0); the engine doesn't depend on the `agent-client-protocol`
//! crate, so they're read from the raw JSON here.
//!
//! The option with category `thought_level` gives the agent's effort levels; the
//! one with category `model` selects its model. The first option of a category
//! wins, as the spec says to break ties by order. Categories are only hints, so
//! an agent without them simply has no levels.
//!
//! What each connection's agent last advertised is cached here, in memory, so the
//! picker can show the levels after the connection's first session. Claude Code
//! isn't covered: it takes `effort` through its Agent SDK options instead.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde_json::Value;

use crate::effort::{self, EffortInputs, EffortState};

/// The category of the option that sets the agent's thought (effort) level.
pub const THOUGHT_LEVEL: &str = "thought_level";
/// The category of the option that selects the agent's model.
pub const MODEL: &str = "model";

/// One `select` option the agent advertises.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectOption {
    /// The option's id, sent back as `configId`.
    pub id: String,
    /// The value the agent runs with until it's changed; `None` when the agent
    /// didn't say, so it can't be put back.
    pub current_value: Option<String>,
    /// The values the agent offers, in its order. For a thought level, without a
    /// value that itself means the agent's default, which is Default already.
    pub values: Vec<String>,
}

impl SelectOption {
    /// The levels it offers, in the fixed order, as the picker lists them.
    pub fn levels(&self) -> Vec<String> {
        effort::ordered(&self.values)
    }

    /// The agent's own spelling of `level`: its value of that name, ignoring case,
    /// else `level` itself (a manual name is sent verbatim).
    pub fn value_for(&self, level: &str) -> String {
        self.values
            .iter()
            .find(|value| value.as_str() == level)
            .or_else(|| {
                self.values
                    .iter()
                    .find(|value| value.eq_ignore_ascii_case(level))
            })
            .cloned()
            .unwrap_or_else(|| level.to_string())
    }
}

/// The options of one session that Uncaged acts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentConfig {
    /// The `thought_level` option, if the agent has one.
    pub thought_level: Option<SelectOption>,
    /// The `model` option, if the agent has one.
    pub model: Option<SelectOption>,
}

impl AgentConfig {
    /// Read a `configOptions` list (from `session/new` or
    /// `session/set_config_option`). Anything missing or malformed reads as no
    /// option.
    pub fn parse(config_options: Option<&Value>) -> Self {
        let options = config_options
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        AgentConfig {
            thought_level: first_select(options, THOUGHT_LEVEL, true),
            model: first_select(options, MODEL, false),
        }
    }
}

/// The first `select` option of `category`. `merge_default` drops values that
/// mean the agent's default.
fn first_select(options: &[Value], category: &str, merge_default: bool) -> Option<SelectOption> {
    options
        .iter()
        .filter(|option| option.get("category").and_then(Value::as_str) == Some(category))
        .find_map(|option| select_option(option, merge_default))
}

fn select_option(option: &Value, merge_default: bool) -> Option<SelectOption> {
    // `select` is the only type with values; a boolean or unknown type is ignored.
    match option.get("type").and_then(Value::as_str) {
        Some("select") => {}
        _ => return None,
    }
    let id = option.get("id")?.as_str()?.to_string();
    let current_value = option
        .get("currentValue")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut values = Vec::new();
    for entry in option.get("options")?.as_array()? {
        // A group holds its own flat list; a flat entry is a value.
        let entries = match entry.get("options").and_then(Value::as_array) {
            Some(grouped) => grouped.iter().collect::<Vec<_>>(),
            None => vec![entry],
        };
        for entry in entries {
            let Some(value) = entry.get("value").and_then(Value::as_str) else {
                continue;
            };
            let name = entry.get("name").and_then(Value::as_str).unwrap_or(value);
            if (merge_default && means_default(value, name)) || values.iter().any(|v| v == value) {
                continue;
            }
            values.push(value.to_string());
        }
    }
    Some(SelectOption {
        id,
        current_value,
        values,
    })
}

/// Whether an advertised value is the agent's own "default" (product invariant
/// 17: merged into Default rather than shown twice): its value or name is
/// "default", or its name reads e.g. "Default (medium)".
fn means_default(value: &str, name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    value.trim().eq_ignore_ascii_case("default")
        || name == "default"
        || name.starts_with("default (")
}

/// The value to set on the agent's thought-level option for the saved choice:
/// - the levels are the manual list when there is one, else the agent's;
/// - the level is the saved choice, stepped down if it isn't one of them
///   (product invariant 9);
/// - it's sent in the agent's own spelling.
///
/// `None` for Default, or when no level fits: nothing is set.
pub fn thought_level_value(
    option: &SelectOption,
    saved: Option<&str>,
    manual: &[String],
) -> Option<String> {
    let manual = effort::ordered(manual);
    let levels = if manual.is_empty() {
        option.levels()
    } else {
        manual
    };
    let level = effort::effective(saved, &levels)?;
    Some(option.value_for(&level))
}

/// What a connection's agent advertised at its last session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advertised {
    /// No session has run on this connection yet (since the app started).
    Unknown,
    /// The agent has no `thought_level` option, so no level can be set.
    NoLevels,
    /// The thought-level option's levels, in the fixed order.
    Levels(Vec<String>),
}

static ADVERTISED: LazyLock<Mutex<HashMap<String, Vec<String>>>> = LazyLock::new(Default::default);

/// Remember what `connection_id`'s agent advertised, for the picker.
pub fn remember(connection_id: &str, config: &AgentConfig) {
    // An empty list is how "no thought-level option" is stored.
    let levels = config
        .thought_level
        .as_ref()
        .map(SelectOption::levels)
        .unwrap_or_default();
    if let Ok(mut cache) = ADVERTISED.lock() {
        cache.insert(connection_id.to_string(), levels);
    }
}

/// What `connection_id`'s agent advertised at its last session.
pub fn advertised(connection_id: &str) -> Advertised {
    let Ok(cache) = ADVERTISED.lock() else {
        return Advertised::Unknown;
    };
    match cache.get(connection_id) {
        None => Advertised::Unknown,
        Some(levels) if levels.is_empty() => Advertised::NoLevels,
        Some(levels) => Advertised::Levels(levels.clone()),
    }
}

/// Whether a connection's effort goes to its agent as a session config option: a
/// CLI agent other than Claude Code, which keeps `effort` in its Agent SDK options
/// and its built-in levels.
pub fn uses_config_option(wire: &str, preset: &str) -> bool {
    wire == "cli" && preset != "claude-code"
}

/// Resolve `inputs` with what's known now. For a CLI agent other than Claude Code,
/// the levels are what its agent advertised at `connection_id`'s last session:
/// - before the first session, none (the manual field still shows);
/// - an agent with no `thought_level` option has none, manual field or not, since
///   there's no way to send one;
/// - otherwise the agent's, which the manual field replaces.
pub fn resolve_effort(inputs: &EffortInputs, connection_id: &str) -> EffortState {
    if !uses_config_option(inputs.wire, inputs.preset) || inputs.discovered.is_some() {
        return effort::resolve(inputs);
    }
    match advertised(connection_id) {
        Advertised::Unknown => effort::resolve(inputs),
        Advertised::NoLevels => effort::resolve(&EffortInputs {
            manual: &[],
            discovered: Some(&[]),
            ..inputs.clone()
        }),
        Advertised::Levels(levels) => effort::resolve(&EffortInputs {
            discovered: Some(&levels),
            ..inputs.clone()
        }),
    }
}

#[cfg(test)]
#[path = "acp_config_tests.rs"]
mod tests;
