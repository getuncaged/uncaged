//! What discovery learned about each connection's models, and what servers
//! rejected ([`crate::rejections`], GH100). Spec: specs/GH46 (part 3, #76).
//!
//! It lives in its own file (`~/.uncaged/model_cache.json`, next to the roster),
//! so background discovery never rewrites `connections.json`. The file is
//! disposable: deleting it, or a copy that can't be read, only loses what was
//! discovered, and the next refresh fills it again.
//!
//! Each entry is keyed by connection id and remembers the server it came from.
//! When a connection is pointed at another server, its old results are ignored
//! until discovery runs against the new one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::claude_thinking::{
    self, ANTHROPIC_THINKING_SHAPES, EffortShape, ThinkingCaps, ThinkingMode,
};
use crate::connections::Connection;
use crate::effort::{
    self, EffortInputs, EffortState, ModelControls, RequestEffort, Withheld, WithheldInputs,
};
use crate::effort_style::EffortStyle;
use crate::limits::ModelLimits;
use crate::rejections::{self, Omission, RejectedItem, Rejection, Target};
use crate::{config, connections, fsutil};

/// The whole cache: one entry per connection id, and what servers rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCache {
    #[serde(default)]
    pub connections: BTreeMap<String, CachedDiscovery>,
    /// What each endpoint rejected, shared by every connection to it
    /// ([`crate::rejections`]). Routed rejections are never written here.
    /// Read leniently: a record this version can't read (one written by a later
    /// version, or hand-edited) is dropped alone, keeping the discovery data.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "rejections::deserialize_records"
    )]
    pub rejections: Vec<Rejection>,
}

/// What discovery knows about one connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedDiscovery {
    /// The server these results came from ([`server_key`]). Results for another
    /// server than the connection's current one are ignored.
    pub server: String,
    /// When discovery last succeeded, in seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<u64>,
    /// Why the latest attempt failed, if it did. Cleared by a success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DiscoveryError>,
    /// The models the last successful discovery reported, in the provider's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelInfo>,
    /// The server is a router: the last successful discovery found LiteLLM's
    /// `/model_group/info`. Its rejections are kept for this run of the app only
    /// (GH100 product invariant 12a).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub router: bool,
}

/// A failed discovery attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryError {
    /// When it failed, in seconds since the Unix epoch.
    pub at: u64,
    pub message: String,
}

/// One model a provider reported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    /// Its effort levels, when the provider says. `None` when the provider only
    /// lists ids; the built-in table then applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortSpec>,
    /// The context window the server runs it with (#139). `None` when the
    /// server doesn't say, or gives only the most the model could take: a
    /// window that's too large is worse than none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// The most the provider lets it answer with, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u32>,
}

/// A model's effort, as its provider reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffortSpec {
    /// The levels it takes, in the provider's names and the fixed order. Empty
    /// when the provider says it takes none; `None` when it doesn't say, as in
    /// a capability report with thinking types but no effort (GH100 invariant
    /// 3), so the built-in table applies. Left off the file when `None`: an
    /// older build reads a missing key as no levels, but `null` as a broken
    /// cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub levels: Option<Vec<String>>,
    /// The level the provider uses when none is sent (OpenRouter's
    /// `default_effort`, Ollama's `thinking.default`, LM Studio's
    /// `capabilities.reasoning.default`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Reasoning can't be turned off (OpenRouter's `mandatory`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mandatory: bool,
    /// How the model thinks, from Anthropic's `capabilities` (#77). `None`
    /// when the provider didn't say: every shape is then tried in order
    /// ([`ThinkingMode::Unknown`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingCaps>,
}

impl EffortSpec {
    /// A model the provider says takes no effort levels.
    pub fn no_levels() -> Self {
        EffortSpec {
            levels: Some(Vec::new()),
            ..Default::default()
        }
    }
}

/// Discovery's state for one connection, for the editor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryStatus {
    /// When discovery last succeeded (seconds since the Unix epoch).
    pub last_success: Option<u64>,
    /// The latest attempt's failure, when it failed: (when, why).
    pub failure: Option<(u64, String)>,
}

/// A connection's model facts for effort: the levels discovery reported for a
/// model, and whether the model rejected effort.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveredEffort {
    /// `None` when discovery reported nothing for the model's levels.
    pub levels: Option<Vec<String>>,
    /// How the model thinks, when discovery learned it (Anthropic, #77).
    pub thinking: Option<ThinkingCaps>,
    /// No level can be sent to the model in its connection's send style
    /// (GH100 product invariant 18a).
    pub rejected: bool,
}

/// The cache file: `$UNCAGED_MODEL_CACHE`, else `model_cache.json` next to the
/// roster ([`connections::roster_path`], which follows `$UNCAGED_CONNECTIONS`),
/// so `~/.uncaged/model_cache.json` by default.
pub fn cache_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("UNCAGED_MODEL_CACHE") {
        return PathBuf::from(explicit);
    }
    // The provider tests record effort rejections without pointing the roster
    // anywhere; they must not write next to the user's real roster.
    #[cfg(test)]
    if std::env::var_os("UNCAGED_CONNECTIONS").is_none() {
        return std::env::temp_dir().join("uncaged-unit-tests-model_cache.json");
    }
    connections::roster_path().with_file_name("model_cache.json")
}

/// The server a connection's requests go to, as the cache keys it: the base URL
/// (Anthropic's public API when blank), trimmed and without a trailing slash.
pub(crate) fn server_key(wire: &str, base_url: &str) -> String {
    let base_url = match base_url.trim() {
        "" if wire == "anthropic" => config::ANTHROPIC_DEFAULT_BASE_URL,
        base_url => base_url,
    };
    base_url.trim_end_matches('/').to_string()
}

/// How many separate turns a trial must rescue before its **Don't send**
/// suggestion shows (GH100 product invariant 14b).
const SUGGEST_AFTER: usize = 2;

/// A model of a connection, for [`ModelCache::inspect_query`]: the fields as
/// they stand in the editor.
#[derive(Debug, Clone, Default)]
pub struct ModelQuery<'a> {
    /// The saved connection's id; empty for one not saved yet.
    pub id: &'a str,
    pub preset: &'a str,
    pub wire: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
    /// The saved effort choice.
    pub saved: Option<&'a str>,
    /// The manual **Effort levels**.
    pub manual: &'a [String],
    /// The connection's own send style; `None` follows the preset.
    pub style: Option<EffortStyle>,
    pub controls: ModelControls,
}

impl<'a> ModelQuery<'a> {
    /// `model` on the saved `conn`.
    pub fn of(conn: &'a Connection, model: &'a str) -> Self {
        ModelQuery {
            id: &conn.id,
            preset: &conn.preset,
            wire: &conn.wire,
            base_url: &conn.base_url,
            model,
            saved: conn.effort.as_deref(),
            manual: &conn.effort_levels,
            style: conn.effort_style,
            controls: conn.controls_for(model),
        }
    }
}

/// One model of a connection, as the editor inspects it and the picker
/// shows it (GH100 part 5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelEffort {
    pub model: String,
    /// Its levels, in order.
    pub levels: Vec<String>,
    /// The connection's saved choice.
    pub saved: Option<String>,
    /// The level the saved choice resolves to once rejected values are taken
    /// off, before **Don't send**.
    pub effective: Option<String>,
    pub controls: ModelControls,
    /// What keeps effort or the reasoning out, in order of precedence.
    pub withheld: Vec<Withheld>,
    /// Omissions whose trial rescued enough turns to suggest **Don't send**.
    pub suggestions: Vec<Omission>,
    /// No level can be sent in the connection's send style (invariant 18a).
    pub unsendable: bool,
    /// `effective` isn't sent: the model takes it only in a thinking shape the
    /// switch holds back ([`claude_thinking::held_by_switch`]).
    pub held_by_switch: bool,
    /// `effective` isn't sent: the server refused every way of sending it,
    /// though other levels may still go out ([`claude_thinking::rejected_out`]).
    /// Unlike `unsendable`, this never earns the badge.
    pub level_rejected: bool,
    /// `effective` isn't sent: the model has no way to take it, such as a
    /// hand-added Off for a model that can't disable thinking
    /// ([`claude_thinking::not_taken`]).
    pub level_not_taken: bool,
    /// The least output limit its requests carry, for its thinking to leave
    /// room for the reply ([`ClaudeEffort::output_floor`]); 0 for none.
    pub output_floor: u32,
}

/// What a model's saved effort rejections rule out.
struct RuledOut {
    values: Vec<String>,
    fields: Vec<String>,
    shapes: Vec<EffortShape>,
}

impl From<&[Rejection]> for RuledOut {
    fn from(records: &[Rejection]) -> Self {
        let mut ruled_out = RuledOut {
            values: Vec::new(),
            fields: Vec::new(),
            shapes: Vec::new(),
        };
        for record in records {
            match &record.item {
                RejectedItem::EffortValue { value, .. } => ruled_out.values.push(value.clone()),
                RejectedItem::EffortField { path } => ruled_out.fields.push(path.clone()),
                RejectedItem::EffortShape { shape } => ruled_out.shapes.push(*shape),
                RejectedItem::ReplayField { .. } => {}
            }
        }
        ruled_out
    }
}

/// Whether no level of a model can be sent in `style`: every level is a
/// rejected value, or every way of sending it is ruled out by a rejected field
/// or shape (GH100 product invariant 18a). Only rejections earn it: with none
/// saved, a level the model has no way to take is
/// [`ModelEffort::level_not_taken`] instead.
fn unsendable(
    wire: &str,
    style: Option<EffortStyle>,
    levels: &[String],
    records: &[Rejection],
    mode: ThinkingMode,
) -> bool {
    let Some(style) = style.filter(|style| style.shape().is_some()) else {
        return false;
    };
    if records.is_empty() {
        return false;
    }
    let RuledOut {
        values,
        fields,
        shapes,
    } = RuledOut::from(records);
    let sendable = |level: &String| {
        !values.contains(level)
            && match wire {
                // Every shape counts, the switched-off thinking shapes included:
                // only rejections earn the badge.
                "anthropic" => {
                    claude_thinking::choose_excluding(level, mode, &shapes, &fields).is_some()
                }
                _ => !style.paths().1.iter().any(|path| {
                    fields
                        .iter()
                        .any(|field| claude_thinking::covers(field, path))
                }),
            }
    };
    !levels.is_empty() && !levels.iter().any(sendable)
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Read the cache. A missing file is an empty cache, and so is one that can't
/// be read (it's logged, and replaced on the next write).
pub fn load() -> ModelCache {
    load_from(&cache_path())
}

pub(crate) fn load_from(path: &Path) -> ModelCache {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return ModelCache::default(),
        Err(err) => {
            tracing::warn!("uncaged: ignoring {}: {err}", path.display());
            return ModelCache::default();
        }
    };
    serde_json::from_str(&contents).unwrap_or_else(|err| {
        tracing::warn!(
            "uncaged: ignoring {} ({err}); models will be discovered again",
            path.display()
        );
        ModelCache::default()
    })
}

/// Change the cache under its lock: read it, apply `change`, and write it back
/// atomically (a private temp file renamed over the old one).
pub(crate) fn modify_at<T>(
    path: &Path,
    change: impl FnOnce(&mut ModelCache) -> T,
) -> anyhow::Result<T> {
    let _lock = fsutil::FileLock::acquire(path)?;
    let mut cache = load_from(path);
    let value = change(&mut cache);
    let json = serde_json::to_string_pretty(&cache)?;
    fsutil::write_private_atomic(path, json.as_bytes())?;
    Ok(value)
}

impl ModelCache {
    /// Connection `id`'s entry, if it came from `server`.
    pub fn entry(&self, id: &str, server: &str) -> Option<&CachedDiscovery> {
        self.connections
            .get(id)
            .filter(|entry| entry.server == server)
    }

    fn entry_for(&self, conn: &Connection) -> Option<&CachedDiscovery> {
        self.entry(&conn.id, &server_key(&conn.wire, &conn.base_url))
    }

    /// What discovery says about `model`'s effort for connection `id` (or a draft
    /// with no id yet) over `wire` to `base_url`.
    /// `rejected` is left unset, since it depends on the model's levels
    /// ([`Self::inspect`]).
    pub fn effort_for(
        &self,
        id: &str,
        wire: &str,
        base_url: &str,
        model: &str,
    ) -> DiscoveredEffort {
        let server = server_key(wire, base_url);
        let model = model.trim();
        // The first row for the model that reports each, as in
        // [`Self::thinking_on`]: a listing can repeat an ID.
        let specs = || {
            self.entry(id, &server)
                .into_iter()
                .flat_map(|entry| entry.models.iter())
                .filter(|info| info.id == model)
                .filter_map(|info| info.effort.as_ref())
        };
        DiscoveredEffort {
            levels: specs().find_map(|spec| spec.levels.clone()),
            thinking: specs().find_map(|spec| spec.thinking.clone()),
            // Set where the levels are known ([`Self::inspect`]).
            rejected: false,
        }
    }

    /// The token limits the server reported for `model` on connection `id` (or a
    /// draft with no id yet) over `wire` to `base_url`. Where a listing repeats
    /// the ID with different limits, the smaller one. A name without a tag is
    /// Ollama's `:latest`, unless the server lists it as it is.
    pub fn limits_reported(
        &self,
        id: &str,
        wire: &str,
        base_url: &str,
        model: &str,
    ) -> ModelLimits {
        let server = server_key(wire, base_url);
        let model = model.trim();
        let latest = format!("{model}:latest");
        let named = |name: &str| {
            self.entry(id, &server)
                .into_iter()
                .flat_map(|entry| entry.models.iter())
                .filter(|info| info.id == name)
                .collect::<Vec<_>>()
        };
        let mut rows = named(model);
        if rows.is_empty() {
            rows = named(&latest);
        }
        ModelLimits {
            context_window: rows.iter().filter_map(|info| info.context_window).min(),
            max_output: rows.iter().filter_map(|info| info.max_output).min(),
        }
    }

    /// Record the windows connection `id`'s server on `server` runs its loaded
    /// models with, the smallest where `windows` repeats a model. Returns whether
    /// any changed.
    pub(crate) fn record_windows(
        &mut self,
        id: &str,
        server: &str,
        windows: &[(String, u32)],
    ) -> bool {
        let Some(entry) = self.connections.get_mut(id).filter(|e| e.server == server) else {
            return false;
        };
        let mut changed = false;
        for info in &mut entry.models {
            let window = smallest_window(windows, &info.id);
            if window.is_some() && info.context_window != window {
                info.context_window = window;
                changed = true;
            }
        }
        changed
    }

    /// How `model` on `server` thinks, as the last discovery that reported it
    /// said (#77). `None` when no discovery for that server did. Connections
    /// on one server can hold reports of different ages, a partial one among
    /// them (GH100 invariant 3): the newest wins.
    pub fn thinking_on(&self, server: &str, model: &str) -> Option<ThinkingCaps> {
        let model = model.trim();
        self.connections
            .values()
            .filter(|entry| entry.server == server)
            .filter_map(|entry| {
                // Any row for the model that carries a report, not just the
                // first: a listing can repeat an ID.
                let thinking = entry
                    .models
                    .iter()
                    .filter(|info| info.id == model)
                    .find_map(|info| info.effort.as_ref()?.thinking.clone())?;
                Some((entry.fetched_at, thinking))
            })
            .max_by_key(|(fetched_at, _)| *fetched_at)
            .map(|(_, thinking)| thinking)
    }

    /// The models the picker offers for `conn`: the preset's list, then the
    /// discovered ones, without duplicates, always including the current model
    /// (product invariant 13).
    pub fn models_for(&self, conn: &Connection) -> Vec<String> {
        let preset = crate::catalog::preset_by_id(&conn.preset);
        let discovered: Vec<&str> = self
            .entry_for(conn)
            .map(|entry| entry.models.iter().map(|info| info.id.as_str()).collect())
            .unwrap_or_default();
        merged_models(preset.models, &discovered, &conn.model)
    }

    /// The models of `conn` that no level can be sent to in its send style
    /// (GH100 product invariant 18a), for the picker's badge. A rejected value,
    /// shape or reasoning field alone never lists a model.
    pub fn effort_unsendable_for(&self, conn: &Connection) -> Vec<String> {
        // A CLI agent has no records.
        if conn.wire == "cli" {
            return Vec::new();
        }
        // Only a model with an effort record can be unsendable, so the rest of a
        // long list (a router serves hundreds) isn't inspected on every render.
        let endpoint = rejections::endpoint_key(&conn.wire, &conn.base_url);
        let with_records = rejections::models_with_effort_records(self, &endpoint, &conn.wire);
        if with_records.is_empty() {
            return Vec::new();
        }
        self.models_for(conn)
            .into_iter()
            .filter(|model| with_records.contains(model.trim()))
            .filter(|model| self.inspect(conn, model).unsendable)
            .collect()
    }

    /// `model` on `conn`, as the editor's model inspector shows it.
    pub fn inspect(&self, conn: &Connection, model: &str) -> ModelEffort {
        self.inspect_query(&ModelQuery::of(conn, model))
    }

    /// A model of a connection as it stands in the editor, saved or not.
    pub fn inspect_query(&self, query: &ModelQuery) -> ModelEffort {
        self.inspect_query_with_shapes(query, ANTHROPIC_THINKING_SHAPES)
    }

    /// As [`Self::inspect_query`], with the Anthropic thinking shapes switched
    /// on or off ([`ANTHROPIC_THINKING_SHAPES`] outside tests).
    fn inspect_query_with_shapes(&self, query: &ModelQuery, thinking_shapes: bool) -> ModelEffort {
        let model = query.model.trim();
        let style = EffortStyle::resolve(query.style, query.preset, query.wire);
        let discovered = self.effort_for(query.id, query.wire, query.base_url, model);
        let (levels, _) = effort::levels(&EffortInputs {
            wire: query.wire,
            preset: query.preset,
            saved: query.saved,
            manual: query.manual,
            discovered: discovered.levels.as_deref(),
            style: query.style,
            rejected: false,
        });
        // A CLI agent sends its own requests: nothing is recorded for it.
        let endpoint = rejections::endpoint_key(query.wire, query.base_url);
        let target = Target {
            endpoint: &endpoint,
            wire: query.wire,
            style: style.map(EffortStyle::key),
            model,
        };
        let records = match query.wire {
            "cli" => Vec::new(),
            _ => rejections::lookup_in(self, target),
        };
        let withheld = effort::withheld(&WithheldInputs {
            style,
            controls: query.controls,
            rejections: &records,
            conversation_dropped: false,
        });
        let ruled_out = RuledOut::from(records.as_slice());
        let saved = query.saved.and_then(effort::normalize);
        let effective = RequestEffort {
            choice: saved.clone(),
            levels: levels.clone(),
        }
        .level_without(&ruled_out.values);
        // The request reads how the model thinks from any discovery on its server
        // ([`claude_thinking`]), not just this connection's: read it the same way.
        let thinking = self.thinking_on(&server_key(query.wire, query.base_url), model);
        let mode = ThinkingMode::of(thinking.as_ref());
        let unsendable = unsendable(query.wire, style, &levels, &records, mode);
        // Only the Anthropic wire has more than one shape per level, and only a
        // style that sends anything can keep a level out.
        let shaped =
            query.wire == "anthropic" && style.is_some_and(|style| style.shape().is_some());
        let held_by_switch = shaped
            && effective.as_deref().is_some_and(|level| {
                claude_thinking::held_by_switch(
                    level,
                    mode,
                    thinking_shapes,
                    &ruled_out.shapes,
                    &ruled_out.fields,
                )
            });
        let level_rejected = shaped
            && effective.as_deref().is_some_and(|level| {
                claude_thinking::rejected_out(level, mode, &ruled_out.shapes, &ruled_out.fields)
            });
        let level_not_taken = shaped
            && effective
                .as_deref()
                .is_some_and(|level| claude_thinking::not_taken(level, mode));
        // What the request builder sends for the level, as `providers::claude_effort`.
        let output_floor = effective
            .as_deref()
            .filter(|_| shaped && query.controls.effort.is_auto())
            .and_then(|level| {
                claude_thinking::to_send(
                    level,
                    mode,
                    thinking_shapes,
                    &ruled_out.shapes,
                    &ruled_out.fields,
                )
            })
            .map_or(0, |sent| sent.output_floor(mode));
        let mut suggestions = Vec::new();
        if query.wire != "cli" {
            let effort =
                style
                    .filter(|style| style.shape().is_some())
                    .map(|style| Omission::Effort {
                        style: style.key().to_string(),
                    });
            for omission in effort.into_iter().chain([Omission::Replay]) {
                if rejections::rescued_turns(target, omission.clone()) >= SUGGEST_AFTER {
                    suggestions.push(omission);
                }
            }
        }
        ModelEffort {
            model: model.to_string(),
            levels,
            saved,
            effective,
            controls: query.controls,
            withheld,
            suggestions,
            unsendable,
            held_by_switch,
            level_rejected,
            level_not_taken,
            output_floor,
        }
    }

    /// Discovery's state for `conn`, for the editor.
    pub fn status_for(&self, conn: &Connection) -> DiscoveryStatus {
        let Some(entry) = self.entry_for(conn) else {
            return DiscoveryStatus::default();
        };
        DiscoveryStatus {
            last_success: entry.fetched_at,
            failure: entry
                .error
                .as_ref()
                .map(|error| (error.at, error.message.clone())),
        }
    }

    /// `conn`'s effort resolved for its current model, with what discovery
    /// learned and what the model rejected: the level is the one the provider
    /// sends, so after XHigh is rejected it's High, marked as adjusted.
    pub fn effort_state(&self, conn: &Connection) -> EffortState {
        let mut discovered = self.effort_for(&conn.id, &conn.wire, &conn.base_url, &conn.model);
        let inspected = self.inspect(conn, &conn.model);
        discovered.rejected = inspected.unsendable;
        let mut state = conn.effort_state(&discovered);
        // A CLI agent takes its advertised levels and sends its own requests:
        // nothing is recorded for it.
        if conn.wire != "cli" && state.effective.is_some() && state.effective != inspected.effective
        {
            state.effective = inspected.effective;
            state.adjusted = true;
        }
        state
    }

    /// Record a successful discovery for connection `id` on `server`: its models
    /// replace the old ones, and the error is cleared. Rejections are kept
    /// (GH100 product invariant 13): only **Refresh models** clears them
    /// ([`crate::rejections::clear_endpoint`]).
    pub(crate) fn record_success(
        &mut self,
        id: &str,
        server: &str,
        models: Vec<ModelInfo>,
        at: u64,
    ) {
        self.connections.insert(
            id.to_string(),
            CachedDiscovery {
                server: server.to_string(),
                fetched_at: Some(at),
                error: None,
                models,
                router: false,
            },
        );
    }

    /// Whether the last successful discovery for connection `id` on `server`
    /// found a router.
    pub(crate) fn set_router(&mut self, id: &str, server: &str, router: bool) {
        if let Some(entry) = self.connections.get_mut(id).filter(|e| e.server == server) {
            entry.router = router;
        }
    }

    /// Whether a discovery for `server` found a router.
    pub fn is_router(&self, server: &str) -> bool {
        self.connections
            .values()
            .any(|entry| entry.server == server && entry.router)
    }

    /// Record a failed discovery: the last good result stays in use (product
    /// invariant 15). A result from another server is dropped, since it no
    /// longer describes this connection.
    pub(crate) fn record_failure(&mut self, id: &str, server: &str, message: String, at: u64) {
        let entry = self.connections.entry(id.to_string()).or_default();
        if entry.server != server {
            *entry = CachedDiscovery {
                server: server.to_string(),
                ..Default::default()
            };
        }
        entry.error = Some(DiscoveryError { at, message });
    }
}

/// The smallest window `windows` gives `model`, as a server can run it more than once.
pub(crate) fn smallest_window(windows: &[(String, u32)], model: &str) -> Option<u32> {
    windows
        .iter()
        .filter(|(id, _)| id == model)
        .map(|(_, window)| *window)
        .min()
}

/// The picker's model list: `preset` models, then `discovered` ones not already
/// listed, and `current` first if neither has it.
pub fn merged_models(preset: &[&str], discovered: &[&str], current: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for model in preset.iter().chain(discovered) {
        let model = model.trim();
        if !model.is_empty() && !models.iter().any(|m| m == model) {
            models.push(model.to_string());
        }
    }
    let current = current.trim();
    if !current.is_empty() && !models.iter().any(|m| m == current) {
        models.insert(0, current.to_string());
    }
    models
}

/// How `model` on the Anthropic server at `base_url` thinks, from its last
/// known capabilities. Read on every Anthropic request.
pub(crate) fn claude_thinking(base_url: &str, model: &str) -> Option<ThinkingCaps> {
    load().thinking_on(&server_key("anthropic", base_url), model)
}

#[cfg(test)]
#[path = "model_cache_tests.rs"]
mod tests;
