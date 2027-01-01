//! The saved-connections roster.
//!
//! Uncaged's engine runs exactly one backend at a time (see
//! [`crate::config::UncagedConfig`]). But users want to keep several set up —
//! a local model for offline work, an API key for heavy lifting, a CLI login —
//! and flip between them. This module is that roster.
//!
//! It lives in its own file (`~/.uncaged/connections.json`) and is the source
//! of truth for the settings gallery. The **active** connection is *projected*
//! into `engine.json` via [`crate::config::save`], so the engine itself never
//! has to know the roster exists — it just reads the single active provider as
//! before. Nothing here talks to the network; keys stay on the user's machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::catalog::{Preset, Wire};
use crate::config::{AcpEffort, ProviderConfig, UncagedConfig};
use crate::effort::{Control, EffortInputs, EffortState, ModelControls, RequestEffort, Subject};
use crate::effort_style::EffortStyle;
use crate::headers::HeaderEdits;
use crate::limits::{Limit, LimitSource, ModelLimits, TokenLimits};
use crate::model_cache::{DiscoveredEffort, ModelCache};
use crate::{acp_config, catalog, config, effort, effort_style, limits, model_cache};

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connection(..)")
    }
}

impl std::fmt::Debug for ConnectionFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectionFields(..)")
    }
}

const DEFAULT_MAX_TOKENS: u32 = 8192;

/// One saved, fully-editable connection. Seeded from a [`Preset`] but the user
/// can change every field afterwards.
#[derive(Clone, Serialize, Deserialize)]
pub struct Connection {
    /// Stable per-connection id (also used as the roster key).
    pub id: String,
    /// The catalog preset this came from (for the card icon / re-seed).
    pub preset: String,
    /// User-facing name, e.g. "My Claude".
    pub label: String,
    /// Wire protocol: "anthropic" | "openai_compatible" | "cli".
    pub wire: String,
    /// API base URL (empty for CLI agents).
    #[serde(default)]
    pub base_url: String,
    /// API key, if this provider needs one. Stored locally only.
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "crate::StoredHeaders::is_empty")]
    pub headers: crate::StoredHeaders,
    /// The model id / name.
    #[serde(default)]
    pub model: String,
    /// argv for a CLI agent (empty for HTTP providers).
    #[serde(default)]
    pub cli_command: Vec<String>,
    /// The output limit of every model without its own in `model_limits`.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// How hard the model should think: a level name in the provider's own
    /// words, or `None` (Default), which sends nothing. Kept across model
    /// switches; what's sent is resolved for the current model
    /// ([`Connection::effort_state`]).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "effort::deserialize_effort"
    )]
    pub effort: Option<String>,
    /// The editor's manual **Effort levels**. When non-empty, they're the levels
    /// this connection offers, replacing discovered and built-in ones.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "effort::deserialize_levels"
    )]
    pub effort_levels: Vec<String>,
    /// How effort is sent, when it differs from the preset's
    /// ([`EffortStyle::preset_default`]); `None` follows the preset. Lets a
    /// custom endpoint that rejects the parameter never be sent it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "effort_style::deserialize_style"
    )]
    pub effort_style: Option<EffortStyle>,
    /// The user's **Send effort** and **Send reasoning back**, by model ID
    /// (GH100 product invariant 15). A model without an entry is **Auto**.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "effort::deserialize_model_controls"
    )]
    pub model_controls: BTreeMap<String, ModelControls>,
    /// The user's **Context window** and **Maximum output**, by model ID (#139).
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "limits::deserialize_model_limits"
    )]
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// Whether this provider requires an API key (drives the "Needs key" badge).
    #[serde(default)]
    pub needs_key: bool,
    /// Whether this runs on the user's own machine (drives the "Local" badge).
    #[serde(default)]
    pub local: bool,
}

fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

fn wire_str(w: Wire) -> &'static str {
    match w {
        Wire::Anthropic => "anthropic",
        Wire::OpenAiCompatible => "openai_compatible",
        Wire::Cli => "cli",
    }
}

impl Connection {
    /// Build a fresh connection from a catalog preset.
    pub fn from_preset(preset: &Preset, id: String) -> Self {
        Connection {
            id,
            preset: preset.id.to_string(),
            label: preset.label.to_string(),
            wire: wire_str(preset.wire).to_string(),
            base_url: preset.base_url.to_string(),
            api_key: None,
            headers: Default::default(),
            model: preset.model.to_string(),
            cli_command: preset.cli_command.iter().map(|s| s.to_string()).collect(),
            max_tokens: DEFAULT_MAX_TOKENS,
            effort: None,
            effort_levels: Vec::new(),
            effort_style: None,
            model_controls: BTreeMap::new(),
            model_limits: BTreeMap::new(),
            needs_key: preset.needs_key,
            local: preset.local,
        }
    }

    /// How this connection sends effort: its own style when it fits the wire,
    /// else its preset's. `None` for CLI agents.
    pub fn resolved_effort_style(&self) -> Option<EffortStyle> {
        EffortStyle::resolve(self.effort_style, &self.preset, &self.wire)
    }

    /// Is this connection fully configured enough to run?
    pub fn usable(&self) -> bool {
        match self.wire.as_str() {
            "cli" => !self.cli_command.is_empty(),
            wire => {
                if self.model.trim().is_empty() {
                    return false;
                }
                // Anthropic falls back to its public API endpoint when the base
                // URL is blank; an OpenAI-compatible server has no such default.
                if wire != "anthropic" && self.base_url.trim().is_empty() {
                    return false;
                }
                if self.needs_key && self.api_key.as_deref().unwrap_or("").trim().is_empty() {
                    return false;
                }
                true
            }
        }
    }

    /// A short status word for the connection row.
    pub fn status(&self) -> &'static str {
        if self.usable() {
            "Ready"
        } else if self.needs_key && self.api_key.as_deref().unwrap_or("").trim().is_empty() {
            "Needs key"
        } else {
            "Incomplete"
        }
    }

    /// This connection's effort, resolved for its current model: the levels it
    /// offers, the level to send and whether the saved choice was stepped down.
    /// The levels come in part 1's order: the manual field, then discovered levels,
    /// then the built-in table. Discovered levels are what an HTTP provider reported
    /// for the model (`discovered`, from the
    /// [model cache](crate::model_cache::ModelCache::effort_state), which also says
    /// how the model thinks and whether it rejected effort since the last refresh),
    /// or for a CLI agent other than Claude Code, what its agent advertised at the
    /// connection's last session ([`acp_config::resolve_effort`], #79).
    pub fn effort_state(&self, discovered: &DiscoveredEffort) -> EffortState {
        acp_config::resolve_effort(
            &EffortInputs {
                wire: &self.wire,
                preset: &self.preset,
                saved: self.effort.as_deref(),
                manual: &self.effort_levels,
                discovered: discovered.levels.as_deref(),
                style: self.effort_style,
                rejected: discovered.rejected,
            },
            &self.id,
        )
    }

    /// The user's controls for `model`; **Auto** when it has none.
    pub fn controls_for(&self, model: &str) -> ModelControls {
        self.model_controls
            .get(model.trim())
            .copied()
            .unwrap_or_default()
    }

    /// The output limit set for `model`, before its thinking raises it.
    fn configured_max_output(&self, model: &str) -> Limit {
        let own = self
            .model_limits
            .get(model.trim())
            .and_then(|limits| limits.max_output);
        match own {
            Some(tokens) => Limit {
                tokens,
                source: LimitSource::Override,
            },
            None => Limit {
                tokens: self.max_tokens,
                source: LimitSource::ConnectionDefault,
            },
        }
    }

    /// The token limits in effect for `model` on this connection.
    pub fn limits_for(&self, model: &str) -> TokenLimits {
        self.limits_in(&model_cache::load(), model)
    }

    /// [`Self::limits_for`], with what `cache` knows about the model.
    pub fn limits_in(&self, cache: &ModelCache, model: &str) -> TokenLimits {
        let configured = self.configured_max_output(model);
        let floor = cache.inspect(self, model).output_floor;
        TokenLimits {
            context_window: self
                .model_limits
                .get(model.trim())
                .and_then(|limits| limits.context_window)
                .map(|tokens| Limit {
                    tokens,
                    source: LimitSource::Override,
                })
                .or_else(|| {
                    let tokens = cache
                        .limits_reported(&self.id, &self.wire, &self.base_url, model)
                        .context_window?;
                    Some(Limit {
                        tokens,
                        source: LimitSource::Discovered,
                    })
                }),
            max_output: Limit {
                tokens: configured.tokens.max(floor),
                ..configured
            },
        }
    }

    /// Whether this connection's endpoint is a router whose rejections are kept
    /// for this run of the app only: the `openrouter` preset or an OpenRouter
    /// host (GH100 product invariant 12a).
    pub fn is_router(&self) -> bool {
        self.preset == "openrouter" || is_openrouter_host(&self.base_url)
    }

    /// Whether this connection's effort goes to its agent as an ACP session config
    /// option: a CLI agent other than Claude Code (#79).
    pub fn effort_via_config_option(&self) -> bool {
        acp_config::uses_config_option(&self.wire, &self.preset)
    }

    /// Project this connection onto the engine's single-provider config shape.
    ///
    /// An HTTP connection carries its saved effort choice and the current
    /// model's levels, which each request resolves (GH100 product invariant
    /// 14a), plus the level they resolve to now, for earlier versions. A CLI
    /// agent gets the resolved level. The style it's sent in goes along;
    /// recorded rejections are applied where each request is built.
    pub fn to_provider(&self) -> ProviderConfig {
        self.provider_with(&model_cache::load())
    }

    /// [`Self::to_provider`], with the effort levels `cache` knows.
    fn provider_with(&self, cache: &ModelCache) -> ProviderConfig {
        let state = cache.effort_state(self);
        let effort_choice = state.saved.clone();
        let effort_levels = Some(state.levels.clone());
        let effort = state.effective;
        let effort_style = self.resolved_effort_style();
        let model_controls = self.controls_for(&self.model);
        // Each request raises it when the model's thinking needs more room.
        let max_tokens = self.configured_max_output(&self.model).tokens;
        match self.wire.as_str() {
            "anthropic" => ProviderConfig::Anthropic {
                api_key: self.api_key.clone().unwrap_or_default(),
                model: self.model.clone(),
                base_url: if self.base_url.trim().is_empty() {
                    config::ANTHROPIC_DEFAULT_BASE_URL.to_string()
                } else {
                    self.base_url.clone()
                },
                max_tokens,
                effort_choice: effort_choice.clone(),
                effort_levels: effort_levels.clone(),
                effort: effort.clone(),
                effort_style,
                model_controls,
            },
            // A CLI agent other than Claude Code resolves its choice against the levels
            // it advertises when its session starts (#79).
            "cli" if self.effort_via_config_option() => ProviderConfig::Acp {
                command: self.cli_command.clone(),
                model: Some(self.model.clone()).filter(|m| !m.trim().is_empty()),
                effort: self.effort.clone(),
                effort_via: AcpEffort::ConfigOption,
                effort_levels: self.effort_levels.clone(),
                connection_id: Some(self.id.clone()),
            },
            "cli" => ProviderConfig::Acp {
                command: self.cli_command.clone(),
                model: Some(self.model.clone()).filter(|m| !m.trim().is_empty()),
                effort,
                effort_via: AcpEffort::ClaudeCodeOptions,
                effort_levels: Vec::new(),
                connection_id: None,
            },
            // openai_compatible and anything else.
            _ => ProviderConfig::OpenAiCompatible {
                headers: self.headers.clone(),
                base_url: self.base_url.clone(),
                api_key: self.api_key.clone().filter(|k| !k.trim().is_empty()),
                model: self.model.clone(),
                max_tokens,
                label: Some(self.label.clone()),
                router: self.is_router(),
                effort_choice,
                effort_levels,
                effort,
                effort_style,
                model_controls,
            },
        }
    }
}

/// The persisted roster: an ordered list plus the id of the active connection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Roster {
    #[serde(default)]
    pub active_id: Option<String>,
    #[serde(default)]
    pub connections: Vec<Connection>,
}

impl Roster {
    /// The active connection, if any.
    pub fn active(&self) -> Option<&Connection> {
        let id = self.active_id.as_deref()?;
        self.connections.iter().find(|c| c.id == id)
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// A readable, unique id for a new connection seeded from `base`:
    /// "custom", "custom-2", "custom-3", ...
    fn unique_id(&self, base: &str) -> String {
        let base = if base.trim().is_empty() {
            "model"
        } else {
            base
        };
        first_free(base, "-", |candidate| self.get(candidate).is_some())
    }

    /// A unique label for a new connection, so several connections from one
    /// preset (custom endpoints) stay distinguishable: "Custom", "Custom 2", ...
    fn unique_label(&self, base: &str) -> String {
        first_free(base, " ", |candidate| {
            self.connections.iter().any(|c| c.label == candidate)
        })
    }

    /// The first connection created from a given preset, if any.
    fn find_by_preset(&self, preset_id: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.preset == preset_id)
    }

    /// Collapse duplicate connections that share a preset — the active one wins,
    /// else the first seen — preserving order and `active_id`. Presets that
    /// [allow multiple](catalog::allows_multiple) connections are exempt
    /// (several custom endpoints are legitimate). Returns whether any
    /// duplicate was removed. This repairs rosters dirtied before the
    /// one-connection-per-preset rule existed.
    fn dedupe_by_preset(&mut self) -> bool {
        use std::collections::HashMap;
        let active = self.active_id.clone();
        // Decide which id to keep for each non-custom preset (active wins).
        let mut keep: HashMap<String, String> = HashMap::new();
        for c in &self.connections {
            if catalog::allows_multiple(&c.preset) {
                continue;
            }
            let is_active = active.as_deref() == Some(c.id.as_str());
            if is_active || !keep.contains_key(&c.preset) {
                keep.insert(c.preset.clone(), c.id.clone());
            }
        }
        let before = self.connections.len();
        self.connections.retain(|c| {
            catalog::allows_multiple(&c.preset)
                || keep.get(&c.preset).map(String::as_str) == Some(c.id.as_str())
        });
        // Defensive: if the active id was somehow dropped, repoint to a survivor.
        if let Some(a) = &active
            && !self.connections.iter().any(|c| &c.id == a)
        {
            self.active_id = self
                .connections
                .iter()
                .find(|c| c.usable())
                .or_else(|| self.connections.first())
                .map(|c| c.id.clone());
        }
        self.connections.len() != before
    }
}

/// The on-disk roster path (`$UNCAGED_CONNECTIONS` or
/// `~/.uncaged/connections.json`).
pub fn roster_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("UNCAGED_CONNECTIONS") {
        return PathBuf::from(explicit);
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".uncaged")
        .join("connections.json")
}

/// Read the roster from disk. A missing file is an empty roster; a file that
/// can't be read or parsed is an error, so that nothing ever writes over it.
pub(crate) fn read() -> anyhow::Result<Roster> {
    let path = roster_path();
    let contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Roster::default()),
        Err(err) => anyhow::bail!("{} couldn't be read: {err}", path.display()),
    };
    let mut roster = serde_json::from_str::<Roster>(&contents).map_err(|err| {
        anyhow::anyhow!(
            "{} couldn't be read at {}:{}. Fix or remove the file; Uncaged won't overwrite it.",
            path.display(),
            err.line(),
            err.column()
        )
    })?;
    // A hand-edited style the connection's wire can't send falls back to the
    // preset's (product invariant 18).
    for conn in &mut roster.connections {
        conn.effort_style = effort_style::checked(conn.effort_style, &conn.wire, &conn.id);
    }
    Ok(roster)
}

/// Read the roster for display. A file that can't be read shows as empty (and
/// is logged); it is left as it is on disk.
pub fn load() -> Roster {
    read().unwrap_or_else(|err| {
        tracing::warn!("uncaged: {err}");
        Roster::default()
    })
}

fn write(roster: &Roster) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(roster)?;
    crate::fsutil::write_private_atomic(&roster_path(), json.as_bytes())
}

/// Seed an empty roster from an existing `engine.json`, and collapse
/// duplicates left by older versions. Returns whether anything changed.
fn seed_and_repair(roster: &mut Roster) -> bool {
    if !roster.connections.is_empty() {
        // Self-heal any pre-existing duplicates (one connection per preset).
        return roster.dedupe_by_preset();
    }
    let Some(existing) = config::read_persisted() else {
        return false;
    };
    let conn = connection_from_config(&existing, roster);
    roster.active_id = Some(conn.id.clone());
    roster.connections.push(conn);
    true
}

/// Change the roster: under the roster lock, read it (failing if the file is
/// unreadable), apply `change`, write it and project the active connection into
/// `engine.json`. Nothing is written if `change` fails.
fn modify<T>(change: impl FnOnce(&mut Roster) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = crate::fsutil::FileLock::acquire(&roster_path())?;
    let mut roster = read()?;
    seed_and_repair(&mut roster);
    let value = change(&mut roster)?;
    write(&roster)?;
    project(&roster)?;
    Ok(value)
}

/// Read the roster, first-run-seeding it from an existing `engine.json` so a
/// setup made by hand (or by the `uncaged-setup` script) shows up in the UI.
/// Never rewrites `engine.json`, and never writes over a roster file that
/// couldn't be read.
pub fn load_or_seed() -> Roster {
    let mut roster = match read() {
        Ok(roster) => roster,
        Err(err) => {
            tracing::warn!("uncaged: {err}");
            return Roster::default();
        }
    };
    let was_empty = roster.connections.is_empty();
    if seed_and_repair(&mut roster) {
        // Persist the repair under the lock. A seeded roster needs no projection
        // (it came from `engine.json`); a deduplicated one does.
        let persisted = if was_empty {
            crate::fsutil::FileLock::acquire(&roster_path()).and_then(|_lock| {
                let mut on_disk = read()?;
                seed_and_repair(&mut on_disk);
                write(&on_disk)
            })
        } else {
            modify(|_| Ok(()))
        };
        if let Err(err) = persisted {
            tracing::warn!("uncaged: couldn't save the connections roster: {err}");
        }
    }
    roster
}

/// Push a connection built from `preset`, with a unique id and label, and make
/// it active if `activate`. Returns its id.
fn push_new(
    roster: &mut Roster,
    preset: &Preset,
    edit: impl FnOnce(&mut Connection) -> anyhow::Result<()>,
    activate: impl FnOnce(&Connection, bool) -> bool,
) -> anyhow::Result<String> {
    let id = roster.unique_id(preset.id);
    let mut conn = Connection::from_preset(preset, id.clone());
    edit(&mut conn)?;
    if conn.label.trim().is_empty() || conn.label == preset.label {
        conn.label = roster.unique_label(preset.label);
    }
    let first = roster.connections.is_empty();
    let make_active = activate(&conn, first);
    roster.connections.push(conn);
    if make_active {
        roster.active_id = Some(id.clone());
    }
    Ok(id)
}

/// Add a new connection from a catalog preset. Becomes active if it's the first
/// one. Returns the new connection's id.
pub fn add(preset_id: &str) -> anyhow::Result<String> {
    let preset = catalog::preset_by_id(preset_id);
    modify(|roster| push_new(roster, preset, |_| Ok(()), |_, first| first))
}

/// The fields the connection editor saves.
#[derive(Clone, Default)]
pub struct ConnectionFields {
    pub label: String,
    pub base_url: String,
    pub model: String,
    /// `Some(non-empty)` sets the key, `Some("")` keeps the stored one (none for a
    /// new connection), and `None` clears it.
    pub api_key: Option<String>,
    /// argv for a CLI agent (ignored for HTTP providers).
    pub cli_command: Vec<String>,
    /// The effort choice; `None` is Default.
    pub effort: Option<String>,
    /// The manual **Effort levels**; empty for none.
    pub effort_levels: Vec<String>,
    /// How effort is sent; `None` follows the preset. A style the same as the
    /// preset's is stored as `None`, so the connection keeps following it.
    pub effort_style: Option<EffortStyle>,
    /// The token limits to change, by model ID: each replaces that model's, and
    /// an empty one clears them. Other models keep theirs (ignored for CLI
    /// agents, which send their own requests).
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// The output limit of every model without its own. `None` keeps the
    /// connection's (ignored for CLI agents too).
    pub max_tokens: Option<u32>,
    /// The changes to the extra request headers. `None` keeps them (ignored for
    /// connections that aren't OpenAI-compatible, which have none).
    pub headers: Option<HeaderEdits>,
}

/// What [`add_configured`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub id: String,
    /// Whether the new connection is now the active one. It is only when it can
    /// run, so saving an incomplete one never stops the running model.
    pub active: bool,
}

/// Add a connection from a preset with the editor's fields, in one write. The
/// editor opened by Connect works on an unsaved draft and calls this on Save,
/// so cancelling it leaves the roster untouched (#41).
pub fn add_configured(preset_id: &str, fields: ConnectionFields) -> anyhow::Result<Added> {
    let preset = catalog::preset_by_id(preset_id);
    modify(|roster| {
        let id = push_new(
            roster,
            preset,
            |conn| apply_fields(conn, fields).map(|_| ()),
            |conn, _| conn.usable(),
        )?;
        let active = roster.active_id.as_deref() == Some(id.as_str());
        Ok(Added { id, active })
    })
}

/// Connect a preset, but never create a duplicate: if a connection for that
/// preset already exists, return its id instead of adding a second row, and
/// switch to it if it can run (switching to one that can't would stop the
/// running model, #45). Presets that [allow multiple](catalog::allows_multiple)
/// connections always add. This is what the "Connect" buttons call for presets
/// that need no setup.
pub fn connect_or_focus(preset_id: &str) -> anyhow::Result<String> {
    let preset = catalog::preset_by_id(preset_id);
    modify(|roster| {
        if !catalog::allows_multiple(preset_id)
            && let Some(existing) = roster.find_by_preset(preset_id)
        {
            let id = existing.id.clone();
            if existing.usable() {
                roster.active_id = Some(id.clone());
            }
            return Ok(id);
        }
        push_new(roster, preset, |_| Ok(()), |_, first| first)
    })
}

/// What [`update`] did besides writing the given fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// The stored API key was dropped because the URL now points at a different
    /// server and no new key was entered.
    pub key_cleared: bool,
}

/// Overwrite a connection's editable fields from the editor.
///
/// Refuses (writing nothing) to move a connection that needs a key to a
/// different server without a new key: the stored key is never sent to
/// another server, so the result couldn't run.
pub fn update(id: &str, fields: ConnectionFields) -> anyhow::Result<UpdateOutcome> {
    modify(|roster| {
        let Some(conn) = roster.connections.iter_mut().find(|c| c.id == id) else {
            anyhow::bail!("That connection no longer exists.");
        };
        apply_fields(conn, fields)
    })
}

/// Write the editor's fields onto `conn`.
fn apply_fields(conn: &mut Connection, fields: ConnectionFields) -> anyhow::Result<UpdateOutcome> {
    let mut outcome = UpdateOutcome::default();
    conn.label = fields.label.trim().to_string();
    conn.model = fields.model.trim().to_string();
    conn.effort = fields.effort.as_deref().and_then(effort::normalize);
    conn.effort_levels = effort::ordered(&fields.effort_levels);
    conn.effort_style = own_style(fields.effort_style, &conn.preset, &conn.wire);
    // A CLI agent is customized through its command line (its editable lever),
    // not a URL/key: store the edited argv and keep base_url empty. An HTTP
    // provider is the mirror image — the URL is its base_url and it has no
    // command. Routing by the connection's own wire keeps each path from
    // clobbering the other's field.
    if conn.wire == "cli" {
        conn.cli_command = fields.cli_command;
        return Ok(outcome);
    }
    if let Some(max_tokens) = fields.max_tokens.filter(|tokens| *tokens > 0) {
        conn.max_tokens = max_tokens;
    }
    for (model, limits) in fields.model_limits {
        let model = model.trim();
        if limits.is_empty() {
            conn.model_limits.remove(model);
        } else if !model.is_empty() {
            conn.model_limits.insert(model.to_string(), limits);
        }
    }
    let base_url = fields.base_url.trim().to_string();
    // A stored key belongs to the server it was entered for. If the URL now
    // points somewhere else, drop it rather than send it there; a key typed
    // with the new URL is kept below.
    let keep_stored_key = matches!(&fields.api_key, Some(k) if k.trim().is_empty());
    let effective = |url: &str| {
        if url.trim().is_empty() && conn.wire == "anthropic" {
            config::ANTHROPIC_DEFAULT_BASE_URL.to_string()
        } else {
            url.trim().to_string()
        }
    };
    let moved = base_url != conn.base_url.trim()
        && !same_server(&effective(&conn.base_url), &effective(&base_url));
    if keep_stored_key && conn.api_key.is_some() && moved {
        if conn.needs_key {
            anyhow::bail!(
                "Enter the API key for the new server. A saved key is only sent to the server \
                 it was entered for."
            );
        }
        conn.api_key = None;
        outcome.key_cleared = true;
    }
    if conn.wire == "openai_compatible" {
        conn.headers = conn
            .headers
            .edited(fields.headers.as_ref(), &conn.base_url, &base_url)?;
    }
    conn.base_url = base_url;
    match fields.api_key {
        Some(k) if !k.trim().is_empty() => conn.api_key = Some(k.trim().to_string()),
        Some(_) => {}
        None => conn.api_key = None,
    }
    Ok(outcome)
}

/// `base` if it isn't `taken`, else the first free `{base}{sep}{n}` for n >= 2.
fn first_free(base: &str, sep: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}{sep}{n}"))
        .find(|candidate| !taken(candidate))
        .expect("an unbounded range always has a free candidate")
}

/// Whether two base URLs point at the same server: equal scheme, host and port
/// (default ports normalized). A URL that doesn't parse never matches, so a
/// stored key is dropped rather than risked.
pub(crate) fn same_server(a: &str, b: &str) -> bool {
    let origin = |url: &str| reqwest::Url::parse(url.trim()).ok().map(|u| u.origin());
    let (Some(a), Some(b)) = (origin(a), origin(b)) else {
        return false;
    };
    a.is_tuple() && a == b
}

/// Set how hard a connection's model should think: a level name, or `None`
/// (Default), which sends nothing.
pub fn set_effort(id: &str, effort: Option<&str>) -> anyhow::Result<()> {
    modify(|roster| {
        if let Some(conn) = roster.connections.iter_mut().find(|c| c.id == id) {
            conn.effort = effort.and_then(effort::normalize);
        }
        Ok(())
    })
}

/// Set connection `id`'s **Send effort** or **Send reasoning back** for
/// `model`. **Auto** removes the entry; saved rejections are kept either way
/// (GH100 product invariant 16).
pub fn set_model_control(
    id: &str,
    model: &str,
    subject: Subject,
    control: Control,
) -> anyhow::Result<()> {
    let model = model.trim().to_string();
    modify(|roster| {
        let Some(conn) = roster.connections.iter_mut().find(|c| c.id == id) else {
            anyhow::bail!("That connection no longer exists.");
        };
        let mut controls = conn.controls_for(&model);
        controls.set(subject, control);
        if controls.is_auto() {
            conn.model_controls.remove(&model);
        } else {
            conn.model_controls.insert(model, controls);
        }
        Ok(())
    })
}

/// Switch a connection to another model, leaving every other field as it is.
/// The saved effort is kept, so switching back restores it; what's sent is
/// resolved for the new model (product invariant 9).
pub fn set_model(id: &str, model: &str) -> anyhow::Result<()> {
    modify(|roster| {
        let Some(conn) = roster.connections.iter_mut().find(|c| c.id == id) else {
            anyhow::bail!("That connection no longer exists.");
        };
        conn.model = model.trim().to_string();
        Ok(())
    })
}

/// Remove a connection. If it was active, the first remaining usable connection
/// (or the first remaining, or none) becomes active.
pub fn remove(id: &str) -> anyhow::Result<()> {
    modify(|roster| {
        roster.connections.retain(|c| c.id != id);
        if roster.active_id.as_deref() == Some(id) {
            roster.active_id = roster
                .connections
                .iter()
                .find(|c| c.usable())
                .or_else(|| roster.connections.first())
                .map(|c| c.id.clone());
        }
        Ok(())
    })
}

/// Make a connection the active one and project it into `engine.json`.
pub fn set_active(id: &str) -> anyhow::Result<()> {
    modify(|roster| {
        if roster.get(id).is_some() {
            roster.active_id = Some(id.to_string());
        }
        Ok(())
    })
}

/// Sync `engine.json` to the roster's active connection: enable + write it if
/// it's usable, otherwise put the engine to sleep (so an unconfigured provider
/// doesn't half-activate).
fn project(roster: &Roster) -> anyhow::Result<()> {
    match roster.active() {
        Some(conn) if conn.usable() => config::save(&UncagedConfig {
            enabled: true,
            provider: conn.to_provider(),
        }),
        _ => config::disable(),
    }
}

/// Whether two provider configs, as JSON, are the same model on the same backend. A
/// blank value is no value: a config written by hand can have `"api_key": ""`.
fn same_backend(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let set = |value: &&Value| match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => true,
    };
    ["kind", "base_url", "model", "api_key", "command"]
        .iter()
        .all(|key| a.get(*key).filter(set) == b.get(*key).filter(set))
}

// Compare the typed rules before any conversion to Value can discard duplicate keys.
fn matching_headers(provider: &ProviderConfig, conn: &Connection) -> bool {
    match provider {
        ProviderConfig::OpenAiCompatible {
            headers, base_url, ..
        } => {
            let active = headers.validate(base_url);
            let saved = conn.headers.validate(&conn.base_url);
            matches!((active, saved), (Ok(a), Ok(b)) if a == b)
        }
        ProviderConfig::Anthropic { .. } | ProviderConfig::Acp { .. } => true,
    }
}

/// Whether `config` runs `conn`, rather than a provider set up by hand, by a script
/// or by `UNCAGED_PROVIDER`.
fn runs(config: &UncagedConfig, conn: &Connection) -> bool {
    config.enabled
        && matching_headers(&config.provider, conn)
        && describes_same_backend(&config.provider, conn)
}

/// [`same_backend`] for a connection. Effort isn't compared, so this doesn't read the
/// model cache: the model picker asks each time it's drawn.
fn describes_same_backend(provider: &ProviderConfig, conn: &Connection) -> bool {
    let json = |provider: &ProviderConfig| serde_json::to_value(provider).ok();
    json(provider)
        .zip(json(&conn.provider_with(&ModelCache::default())))
        .is_some_and(|(provider, conn)| {
            provider
                .as_object()
                .zip(conn.as_object())
                .is_some_and(|(provider, conn)| same_backend(provider, conn))
        })
}

/// Whether `provider` has `conn`'s headers exactly as saved. Unlike [`matching_headers`],
/// that includes headers this version can't use, which are kept and projected as they are.
fn has_saved_headers(provider: &ProviderConfig, conn: &Connection) -> bool {
    match provider {
        ProviderConfig::OpenAiCompatible { headers, .. } => headers.is_saved_as(&conn.headers),
        ProviderConfig::Anthropic { .. } | ProviderConfig::Acp { .. } => true,
    }
}

/// The active connection, if it's the one that answers: not when the engine runs a
/// provider set up by hand, by a script or by `UNCAGED_PROVIDER`. Its output limit and
/// effort are the ones requests use, which can be set by hand in `engine.json`.
pub fn answering_connection() -> Option<Connection> {
    let config = config::active()?;
    let roster = load_or_seed();
    let mut conn = roster
        .active()
        .filter(|conn| !config::is_provider_from_env() && runs(&config, conn))
        .cloned()?;
    let model = conn.model.trim().to_string();
    if let Some(RequestEffort { choice, levels }) = request_effort(&config.provider) {
        // Without levels nothing is sent; a connection would look for them elsewhere.
        conn.effort = choice.filter(|_| !levels.is_empty());
        conn.effort_levels = levels;
    }
    match config.provider {
        ProviderConfig::Anthropic {
            max_tokens,
            effort_style,
            model_controls,
            ..
        }
        | ProviderConfig::OpenAiCompatible {
            max_tokens,
            effort_style,
            model_controls,
            ..
        } => {
            if conn.configured_max_output(&model).tokens != max_tokens {
                let limits = conn.model_limits.entry(model.clone()).or_default();
                limits.max_output = Some(max_tokens);
            }
            conn.effort_style = effort_style;
            conn.model_controls.insert(model, model_controls);
        }
        ProviderConfig::Acp { .. } => {}
    }
    Some(conn)
}

/// What answers the agent's requests.
#[derive(Clone, Debug)]
pub enum Answering {
    /// The saved connection with this ID.
    Saved(String),
    /// A provider set up by hand, by a script or by `UNCAGED_PROVIDER`, described as the
    /// connection it would be.
    Outside(Box<Connection>),
}

/// What answers the agent's requests, `None` while the engine is off. `engine.json` can
/// have a saved connection that isn't the active one. A provider set by `UNCAGED_PROVIDER`
/// is always from outside: a saved connection's effort and limits don't apply to it.
pub fn answering(roster: &Roster) -> Option<Answering> {
    let config = config::active()?;
    let answers = |conn: &&Connection| {
        describes_same_backend(&config.provider, conn)
            && (matching_headers(&config.provider, conn)
                || has_saved_headers(&config.provider, conn))
    };
    let saved = roster
        .active()
        .into_iter()
        .chain(&roster.connections)
        .filter(|_| !config::is_provider_from_env())
        .find(answers);
    Some(match saved {
        Some(conn) => Answering::Saved(conn.id.clone()),
        None => Answering::Outside(Box::new(connection_from_config(&config, roster))),
    })
}

/// The effort an HTTP provider's requests ask for; `None` for a CLI agent.
fn request_effort(provider: &ProviderConfig) -> Option<RequestEffort> {
    match provider {
        ProviderConfig::Anthropic {
            effort_choice,
            effort_levels,
            effort,
            ..
        }
        | ProviderConfig::OpenAiCompatible {
            effort_choice,
            effort_levels,
            effort,
            ..
        } => Some(RequestEffort::from_config(
            effort_choice.as_deref(),
            effort.as_deref(),
            effort_levels.as_deref(),
        )),
        ProviderConfig::Acp { .. } => None,
    }
}

/// Update the effort levels in `engine.json` after discovery changed what connection
/// `id`'s model supports, if it's the active one. Nothing else in the file comes from
/// discovery, which also runs unasked, so nothing else is touched: not a switch made by
/// hand or by a script, nor an output limit or effort choice set by hand. Nor does it
/// turn the engine off, which projecting an unusable connection does: one seeded from a
/// config for a server that takes no key still answers. Reads the roster under its lock
/// but never writes it.
pub(crate) fn reproject_if_active(id: &str) -> anyhow::Result<()> {
    let _lock = crate::fsutil::FileLock::acquire(&roster_path())?;
    let roster = read()?;
    let path = config::config_path();
    // Read once: a script can replace the file at any moment, and doesn't take the lock.
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(config) = serde_json::from_str::<UncagedConfig>(&contents) else {
        return Ok(());
    };
    let Some(conn) = roster
        .active()
        .filter(|conn| conn.id == id && conn.usable() && runs(&config, conn))
    else {
        return Ok(());
    };
    let mut file: Value = serde_json::from_str(&contents)?;
    let saved = conn.to_provider();
    let projected = serde_json::to_value(&saved)?;
    let (Some(current), Some(wanted), Some(provider), Some(projected)) = (
        request_effort(&config.provider),
        request_effort(&saved),
        file.get_mut("provider").and_then(Value::as_object_mut),
        projected.as_object(),
    ) else {
        return Ok(());
    };
    let is_untouched = !has_effort(provider) || current.choice == wanted.choice;
    if is_untouched && set_effort_fields(provider, projected) {
        return write_config_file(&path, &file);
    }
    // The file can have been edited since it was loaded.
    config::reload();
    Ok(())
}

/// The fields of a provider config that say how much effort to ask for. Discovery can
/// change them, as the levels are the model's.
const EFFORT_KEYS: [&str; 3] = ["effort_choice", "effort_levels", "effort"];

fn is_http(provider: &Map<String, Value>) -> bool {
    matches!(
        provider.get("kind").and_then(Value::as_str),
        Some("anthropic" | "openai_compatible")
    )
}

fn has_effort(provider: &Map<String, Value>) -> bool {
    EFFORT_KEYS.iter().any(|key| provider.contains_key(*key))
}

/// Give `provider` the effort fields of `projected`. One without any also gets how the
/// connection sends effort, or whether it does, unless it says so itself: a level alone
/// would be sent to a model that's set not to get one. Returns whether that changed it.
fn set_effort_fields(provider: &mut Map<String, Value>, projected: &Map<String, Value>) -> bool {
    let mut changed = false;
    if !has_effort(provider) {
        for key in ["effort_style", "model_controls"] {
            let Some(value) = projected.get(key) else {
                continue;
            };
            let Some(own) = provider.get_mut(key) else {
                provider.insert(key.to_string(), value.clone());
                changed = true;
                continue;
            };
            // Each control stands alone: setting one says nothing about the other.
            if let Some((own, controls)) = own.as_object_mut().zip(value.as_object()) {
                for (control, value) in controls {
                    if !own.contains_key(control) {
                        own.insert(control.clone(), value.clone());
                        changed = true;
                    }
                }
            }
        }
    }
    for key in EFFORT_KEYS {
        if provider.get(key) == projected.get(key) {
            continue;
        }
        changed = true;
        match projected.get(key) {
            Some(value) => provider.insert(key.to_string(), value.clone()),
            None => provider.remove(key),
        };
    }
    changed
}

/// Write `engine.json` with the keys this version doesn't model, which
/// [`config::save`] would drop.
fn write_config_file(path: &Path, file: &Value) -> anyhow::Result<()> {
    crate::fsutil::write_private_atomic(path, serde_json::to_string_pretty(file)?.as_bytes())?;
    config::reload();
    Ok(())
}

/// Fill in the effort fields of a config 0.3.9 or earlier wrote, before a run's
/// first request, so it sends the saved choice with this version's levels, as
/// the picker shows (GH100 #108 review). Those versions wrote only the level
/// they resolved from their prefix tables, and nothing when it resolved to
/// none: `gpt-4o` at High has no `effort`, so the picker would say High while
/// requests sent nothing.
///
/// Only that case is touched: an enabled HTTP config with the same wire, base
/// URL, model and key as the roster's active connection, with no `effort`,
/// `effort_choice` or `effort_levels`, while the roster has a choice. Then only
/// those three fields are added, with `effort_style` and `model_controls` where
/// they're missing, to the file as it is, so every other key and value stays, including keys this version doesn't model (the keys come out
/// sorted, as `serde_json` keeps no order). A config with any of them set keeps it, as invariant 23 says: a
/// level an earlier version wrote, or one written by hand. So does any other
/// config, such as a provider set up by hand or by a script.
pub(crate) fn refresh_projection() -> anyhow::Result<()> {
    // Every projection writes engine.json under the roster lock, so read it under the
    // lock too: a save landing in between would otherwise be overwritten.
    let _lock = crate::fsutil::FileLock::acquire(&roster_path())?;
    let path = config::config_path();
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(config) = serde_json::from_str::<UncagedConfig>(&contents) else {
        return Ok(());
    };
    let roster = read()?;
    let Some(conn) = roster.active().filter(|conn| conn.usable()) else {
        return Ok(());
    };
    if !matching_headers(&config.provider, conn) {
        if config.enabled
            && let ProviderConfig::OpenAiCompatible { base_url, .. } = &config.provider
            && base_url == &conn.base_url
        {
            tracing::warn!(
                "Uncaged: connection headers differ or are invalid. Keeping engine.json unchanged. Save or activate the connection to apply its headers."
            );
        }
        return Ok(());
    }
    let Ok(mut file) = serde_json::from_str::<Value>(&contents) else {
        return Ok(());
    };
    if file.get("enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let projected = serde_json::to_value(conn.to_provider())?;
    let Some(provider) = file.get_mut("provider").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let Some(projected) = projected.as_object() else {
        return Ok(());
    };
    let earlier = !has_effort(provider);
    let same = same_backend(provider, projected);
    if !(is_http(provider) && earlier && same && projected.contains_key("effort_choice")) {
        return Ok(());
    }
    set_effort_fields(provider, projected);
    write_config_file(&path, &file)
}

/// Best-effort reconstruction of a roster [`Connection`] from an existing
/// engine config, matching a catalog preset by base URL when possible.
fn connection_from_config(cfg: &UncagedConfig, roster: &Roster) -> Connection {
    match &cfg.provider {
        ProviderConfig::Anthropic {
            api_key,
            model,
            base_url,
            max_tokens,
            effort_choice,
            effort,
            effort_style,
            ..
        } => Connection {
            id: roster.unique_id("anthropic"),
            preset: "anthropic".to_string(),
            label: "Anthropic (Claude)".to_string(),
            wire: "anthropic".to_string(),
            base_url: base_url.clone(),
            headers: Default::default(),
            api_key: Some(api_key.clone()).filter(|k| !k.trim().is_empty()),
            model: model.clone(),
            cli_command: Vec::new(),
            max_tokens: *max_tokens,
            // The saved choice, as an earlier version wrote it when there's none.
            effort: effort_choice.clone().or_else(|| effort.clone()),
            effort_levels: Vec::new(),
            effort_style: own_style(*effort_style, "anthropic", "anthropic"),
            model_controls: BTreeMap::new(),
            model_limits: BTreeMap::new(),
            needs_key: true,
            local: false,
        },
        ProviderConfig::OpenAiCompatible {
            headers,
            base_url,
            api_key,
            model,
            max_tokens,
            effort_choice,
            effort,
            effort_style,
            label,
            ..
        } => {
            let preset = match_openai_preset(base_url);
            Connection {
                id: roster.unique_id(preset.id),
                headers: headers.clone(),
                preset: preset.id.to_string(),
                label: label.clone().unwrap_or_else(|| preset.label.to_string()),
                wire: "openai_compatible".to_string(),
                base_url: base_url.clone(),
                api_key: api_key.clone().filter(|k| !k.trim().is_empty()),
                model: model.clone(),
                cli_command: Vec::new(),
                max_tokens: *max_tokens,
                effort: effort_choice.clone().or_else(|| effort.clone()),
                effort_levels: Vec::new(),
                effort_style: own_style(*effort_style, preset.id, "openai_compatible"),
                model_controls: BTreeMap::new(),
                model_limits: BTreeMap::new(),
                needs_key: preset.needs_key,
                local: preset.local,
            }
        }
        ProviderConfig::Acp {
            command,
            model,
            effort,
            effort_levels,
            ..
        } => Connection {
            id: roster.unique_id("cli-agent"),
            preset: match_cli_preset(command).to_string(),
            label: command
                .first()
                .cloned()
                .unwrap_or_else(|| "CLI agent".to_string()),
            wire: "cli".to_string(),
            base_url: String::new(),
            api_key: None,
            headers: Default::default(),
            model: model.clone().unwrap_or_default(),
            cli_command: command.clone(),
            max_tokens: DEFAULT_MAX_TOKENS,
            effort: effort.clone(),
            effort_levels: effort_levels.clone(),
            effort_style: None,
            model_controls: BTreeMap::new(),
            model_limits: BTreeMap::new(),
            needs_key: false,
            local: true,
        },
    }
}

/// The style a connection keeps as its own, from the editor or a seeding
/// `engine.json`: the given one, when the wire can send it and it isn't the
/// preset's anyway.
fn own_style(configured: Option<EffortStyle>, preset: &str, wire: &str) -> Option<EffortStyle> {
    configured.filter(|style| {
        style.fits(wire) && Some(*style) != EffortStyle::preset_default(preset, wire)
    })
}

/// Whether `base_url` is an OpenRouter host, whatever the wire or preset: model
/// discovery reads OpenRouter's fields there, and what is rejected behind it
/// lasts for this run of the app only (GH100 product invariant 12a).
pub(crate) fn is_openrouter_host(base_url: &str) -> bool {
    let host = reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    host.is_some_and(|host| host == "openrouter.ai" || host.ends_with(".openrouter.ai"))
}

/// Whether `base_url` is OpenAI's own API, a regional host (`eu.api.openai.com`)
/// included, whatever the preset. It names the output limit
/// `max_completion_tokens`; servers that copy it may know only the older
/// `max_tokens`.
pub(crate) fn is_openai_host(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "api.openai.com" || host.ends_with(".api.openai.com"))
}

/// Guess which OpenAI-compatible preset a base URL corresponds to (for icon /
/// local flag), falling back to `custom`. `127.0.0.1` and `localhost` are
/// treated as the same host so a hand-written local config still matches.
pub(crate) fn match_openai_preset(base_url: &str) -> &'static Preset {
    let normalize = |u: &str| u.replace("127.0.0.1", "localhost");
    if crate::headers::profile(base_url).is_some() {
        return catalog::preset_by_id("opencode-go");
    }
    let target = normalize(base_url);
    catalog::PRESETS
        .iter()
        .filter(|p| {
            p.id != "opencode-go"
                && matches!(p.wire, Wire::OpenAiCompatible)
                && !p.base_url.is_empty()
        })
        .find(|p| {
            let preset_url = normalize(p.base_url);
            target.starts_with(preset_url.as_str()) || preset_url.starts_with(target.as_str())
        })
        .unwrap_or_else(|| catalog::preset_by_id("custom"))
}

/// Guess which CLI preset a command corresponds to, falling back to `custom`.
fn match_cli_preset(command: &[String]) -> &'static str {
    let first = command.first().map(String::as_str).unwrap_or("");
    catalog::PRESETS
        .iter()
        .filter(|p| matches!(p.wire, Wire::Cli))
        .find(|p| p.cli_command.first().copied().unwrap_or("") == first)
        .map(|p| p.id)
        .unwrap_or("custom")
}
