//! What discovery learned about each connection's models, and which models
//! rejected the effort parameter. Spec: specs/GH46 (part 3, #76).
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

use crate::claude_thinking::ThinkingCaps;
use crate::connections::Connection;
use crate::effort::EffortState;
use crate::rejections::Rejection;
use crate::{config, connections, fsutil};

/// The whole cache: one entry per connection id, and what servers rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCache {
    #[serde(default)]
    pub connections: BTreeMap<String, CachedDiscovery>,
    /// What each endpoint rejected, shared by every connection to it
    /// ([`crate::rejections`]). Routed rejections are never written here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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
    /// Models that answered the effort parameter with a 400 since the last
    /// successful discovery (product invariant 10). Requests to them leave effort
    /// out; the next successful refresh clears the list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_unsupported: Vec<String>,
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
}

/// A model's effort, as its provider reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffortSpec {
    /// The levels it takes, in the provider's names and the fixed order. Empty
    /// when the provider says it takes none.
    #[serde(default)]
    pub levels: Vec<String>,
    /// The level the provider uses when none is sent (OpenRouter's
    /// `default_effort`, Ollama's `thinking.default`, LM Studio's
    /// `capabilities.reasoning.default`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Reasoning can't be turned off (OpenRouter's `mandatory`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mandatory: bool,
    /// How the model thinks, from Anthropic's `capabilities` (#77). `None`
    /// when the provider didn't say; a Claude model is then assumed adaptive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingCaps>,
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

    /// Whether `model` on `server` rejected the effort parameter since the last
    /// successful refresh.
    pub fn rejected(&self, server: &str, model: &str) -> bool {
        self.connections.values().any(|entry| {
            entry.server == server && entry.effort_unsupported.iter().any(|m| m == model)
        })
    }

    /// What discovery says about `model`'s effort for connection `id` (or a draft
    /// with no id yet) over `wire` to `base_url`.
    pub fn effort_for(
        &self,
        id: &str,
        wire: &str,
        base_url: &str,
        model: &str,
    ) -> DiscoveredEffort {
        let server = server_key(wire, base_url);
        let model = model.trim();
        let spec = self
            .entry(id, &server)
            .and_then(|entry| entry.models.iter().find(|info| info.id == model))
            .and_then(|info| info.effort.as_ref());
        DiscoveredEffort {
            levels: spec.map(|spec| spec.levels.clone()),
            thinking: spec.and_then(|spec| spec.thinking.clone()),
            rejected: self.rejected(&server, model),
        }
    }

    /// How `model` on `server` thinks, as the last discovery that reported it
    /// said (#77). `None` when no discovery for that server did.
    pub fn thinking_on(&self, server: &str, model: &str) -> Option<ThinkingCaps> {
        let model = model.trim();
        self.connections
            .values()
            .filter(|entry| entry.server == server)
            .flat_map(|entry| &entry.models)
            .filter(|info| info.id == model)
            .find_map(|info| info.effort.as_ref()?.thinking.clone())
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

    /// The models of `conn` that rejected effort since its last refresh.
    pub fn effort_unsupported_for(&self, conn: &Connection) -> Vec<String> {
        let server = server_key(&conn.wire, &conn.base_url);
        let mut models: Vec<String> = Vec::new();
        for entry in self.connections.values().filter(|e| e.server == server) {
            for model in &entry.effort_unsupported {
                if !models.contains(model) {
                    models.push(model.clone());
                }
            }
        }
        models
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
    /// learned.
    pub fn effort_state(&self, conn: &Connection) -> EffortState {
        conn.effort_state(&self.effort_for(&conn.id, &conn.wire, &conn.base_url, &conn.model))
    }

    /// Record a successful discovery for connection `id` on `server`: its models
    /// replace the old ones, and the error and the effort rejections are cleared.
    /// A rejection is recorded on every entry for its server (see
    /// [`Self::record_rejection`]), so it's cleared from all of them, the entry
    /// kept under the server itself included; otherwise [`Self::rejected`] would
    /// still find it.
    pub(crate) fn record_success(
        &mut self,
        id: &str,
        server: &str,
        models: Vec<ModelInfo>,
        at: u64,
    ) {
        for entry in self
            .connections
            .values_mut()
            .filter(|entry| entry.server == server)
        {
            entry.effort_unsupported.clear();
        }
        self.connections.insert(
            id.to_string(),
            CachedDiscovery {
                server: server.to_string(),
                fetched_at: Some(at),
                error: None,
                models,
                effort_unsupported: Vec::new(),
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

    /// Record that `model` on `server` rejected effort, on every connection in
    /// `ids` (the connections to that server), or on the server itself when no
    /// connection is known.
    pub(crate) fn record_rejection(&mut self, ids: &[String], server: &str, model: &str) {
        let mut keys: Vec<String> = self
            .connections
            .iter()
            .filter(|(_, entry)| entry.server == server)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if !keys.contains(id) {
                keys.push(id.clone());
            }
        }
        if keys.is_empty() {
            keys.push(server.to_string());
        }
        for key in keys {
            let entry = self.connections.entry(key).or_default();
            if entry.server != server {
                *entry = CachedDiscovery {
                    server: server.to_string(),
                    ..Default::default()
                };
            }
            if !entry.effort_unsupported.iter().any(|m| m == model) {
                entry.effort_unsupported.push(model.to_string());
            }
        }
    }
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

/// Whether `model` on the server at `base_url` rejected effort since the last
/// refresh. Read on every HTTP request, so a rejection recorded by an earlier
/// run of the app still applies.
pub(crate) fn effort_rejected(base_url: &str, model: &str) -> bool {
    load().rejected(&server_key("", base_url), model)
}

/// How `model` on the Anthropic server at `base_url` thinks, from its last
/// known capabilities. Read on every Anthropic request.
pub(crate) fn claude_thinking(base_url: &str, model: &str) -> Option<ThinkingCaps> {
    load().thinking_on(&server_key("anthropic", base_url), model)
}

/// Record that `model` on the server at `base_url` rejected effort, on every
/// saved connection to that server.
pub(crate) fn record_effort_rejection(base_url: &str, model: &str) {
    let server = server_key("", base_url);
    let ids: Vec<String> = connections::load()
        .connections
        .iter()
        .filter(|conn| server_key(&conn.wire, &conn.base_url) == server)
        .map(|conn| conn.id.clone())
        .collect();
    if let Err(err) = modify_at(&cache_path(), |cache| {
        cache.record_rejection(&ids, &server, model)
    }) {
        tracing::warn!("uncaged: couldn't record that {model} doesn't take effort: {err}");
    }
}

#[cfg(test)]
#[path = "model_cache_tests.rs"]
mod tests;
