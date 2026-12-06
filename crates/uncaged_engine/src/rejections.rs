//! What a server rejected, precisely: which effort field, which value of one,
//! which Anthropic shape, or which reasoning field, for which model behind
//! which endpoint. Spec: specs/GH100 (tech §5, product invariants 12, 12a, 13).
//!
//! Records live at the model cache's top level ([`crate::model_cache`]), not
//! under a connection, so connections that share an endpoint share them. A
//! rejection that came from behind a router is kept for this run of the app
//! only, in a process-wide list, and never written to disk (12a): a router
//! picks an upstream per request, so what one upstream refused says little
//! about the next.
//!
//! One identity, [`Rejection::matches`], is used for recording, lookup and
//! clearing. Records are cleared only by a successful **Refresh models** on
//! their endpoint ([`clear_endpoint`]) or one at a time ([`forget`]); a
//! successful request or a background discovery never clears them (13).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use reqwest::Url;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::claude_thinking::EffortShape;
use crate::config;
use crate::model_cache::{self, ModelCache};

/// One thing a server rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    /// The endpoint, normalized ([`endpoint_key`]).
    pub endpoint: String,
    /// "anthropic" | "openai_compatible".
    pub wire: String,
    /// The send style the request used ([`crate::effort_style::EffortStyle::key`]),
    /// for effort items. A reasoning-field record applies whatever the style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// The model ID, exactly as sent.
    pub model: String,
    pub item: RejectedItem,
    /// When it was recorded, in seconds since the Unix epoch.
    pub at: u64,
    /// It came from behind a router and lasts for this run of the app only.
    #[serde(skip)]
    pub session: bool,
}

/// What was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RejectedItem {
    /// An effort field, by its path in the request body (e.g.
    /// `reasoning_effort`, `output_config.effort`, `thinking.display`).
    EffortField { path: String },
    /// One value of an effort field (e.g. `reasoning_effort: "xhigh"`).
    EffortValue { path: String, value: String },
    /// One of Anthropic's thinking shapes.
    EffortShape { shape: EffortShape },
    /// A reasoning field sent back in the history, by its path in a message
    /// (e.g. `reasoning_content`, `reasoning_details`).
    ReplayField { path: String },
}

impl RejectedItem {
    /// Whether this item is about effort, and so depends on the send style.
    pub fn is_effort(&self) -> bool {
        match self {
            RejectedItem::EffortField { .. }
            | RejectedItem::EffortValue { .. }
            | RejectedItem::EffortShape { .. } => true,
            RejectedItem::ReplayField { .. } => false,
        }
    }
}

/// Which rejections a request is looking for: one endpoint, wire and model,
/// sent in one style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target<'a> {
    /// Normalized ([`endpoint_key`]).
    pub endpoint: &'a str,
    pub wire: &'a str,
    /// The send style's key; `None` when effort isn't sent.
    pub style: Option<&'a str>,
    pub model: &'a str,
}

impl Rejection {
    /// A record of `item`, rejected by `model` at `target`, now.
    pub fn new(target: Target, item: RejectedItem) -> Self {
        let style = if item.is_effort() {
            target.style.map(str::to_string)
        } else {
            None
        };
        Rejection {
            endpoint: target.endpoint.to_string(),
            wire: target.wire.to_string(),
            style,
            model: target.model.to_string(),
            item,
            at: model_cache::now(),
            session: false,
        }
    }

    /// Whether this record applies to a request to `target`: the same
    /// endpoint, wire and model and, for an effort item, the same send style.
    /// With `item`, only a record of exactly that item matches.
    pub fn matches(&self, target: Target, item: Option<&RejectedItem>) -> bool {
        self.endpoint == target.endpoint
            && self.wire == target.wire
            && self.model == target.model
            && (!self.item.is_effort() || self.style.as_deref() == target.style)
            && item.is_none_or(|item| *item == self.item)
    }

    /// The request this record was made for.
    pub fn target(&self) -> Target<'_> {
        Target {
            endpoint: &self.endpoint,
            wire: &self.wire,
            style: self.style.as_deref(),
            model: &self.model,
        }
    }
}

/// An endpoint as records key it: scheme, host, port and path, with the host
/// lowercased, the scheme's default port left out and no trailing slash. A
/// blank Anthropic URL is Anthropic's public API. Something that isn't a URL is
/// kept trimmed and without a trailing slash, so it still only matches itself.
pub fn endpoint_key(wire: &str, base_url: &str) -> String {
    let base_url = match base_url.trim() {
        "" if wire == "anthropic" => config::ANTHROPIC_DEFAULT_BASE_URL,
        base_url => base_url,
    };
    let Ok(url) = Url::parse(base_url) else {
        return base_url.trim_end_matches('/').to_string();
    };
    let host = url.host_str().unwrap_or_default();
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    format!("{}://{host}{port}{path}", url.scheme())
}

/// Whether a rejection came from behind a router, so it's kept for this run of
/// the app only (product invariant 12a): the connection is a router
/// (`ProviderConfig.router`: the `openrouter` preset or an OpenRouter host),
/// its server's last discovery found a router (LiteLLM), or the error names the
/// upstream that produced it (OpenRouter's `error.metadata.provider_name`).
pub fn routed(config_router: bool, discovered_router: bool, error_names_upstream: bool) -> bool {
    config_router || discovered_router || error_names_upstream
}

/// The cache's records, keeping each one that reads and dropping, with a
/// warning, any this version can't: a kind or shape from a later version, or a
/// hand-edited entry (GH100 product invariant 21: a downgrade drops the newer
/// records, never the discovered models).
pub(crate) fn deserialize_records<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Rejection>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    let Value::Array(entries) = value else {
        if !value.is_null() {
            tracing::warn!("uncaged: ignoring saved rejections that aren't a list");
        }
        return Ok(Vec::new());
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| match serde_json::from_value(entry) {
            Ok(record) => Some(record),
            Err(err) => {
                tracing::warn!(
                    "uncaged: ignoring a saved rejection this version can't read: {err}"
                );
                None
            }
        })
        .collect())
}

impl ModelCache {
    /// Keep `rejection`, replacing an earlier record of the same item.
    pub(crate) fn record(&mut self, rejection: Rejection) {
        upsert(&mut self.rejections, rejection);
    }

    /// The saved records that apply to a request to `target`.
    pub fn rejections_for<'a>(&'a self, target: Target<'a>) -> impl Iterator<Item = &'a Rejection> {
        self.rejections
            .iter()
            .filter(move |rejection| rejection.matches(target, None))
    }

    /// Remove the saved record of `item` at `target`. Whether there was one.
    pub(crate) fn forget(&mut self, target: Target, item: &RejectedItem) -> bool {
        remove(&mut self.rejections, target, item)
    }

    /// Remove every saved record for `endpoint`.
    pub(crate) fn clear_endpoint(&mut self, endpoint: &str) {
        self.rejections
            .retain(|rejection| rejection.endpoint != endpoint);
    }
}

/// Rejections from behind a router, for this run of the app only.
static SESSION: Mutex<Vec<Rejection>> = Mutex::new(Vec::new());

fn session() -> std::sync::MutexGuard<'static, Vec<Rejection>> {
    SESSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn upsert(list: &mut Vec<Rejection>, rejection: Rejection) {
    let item = rejection.item.clone();
    remove(list, rejection.target(), &item);
    list.push(rejection);
}

fn remove(list: &mut Vec<Rejection>, target: Target, item: &RejectedItem) -> bool {
    let before = list.len();
    list.retain(|rejection| !rejection.matches(target, Some(item)));
    list.len() != before
}

/// Record `rejection`: in this run's list when it was `routed`, else in the
/// model cache on disk.
pub(crate) fn record(mut rejection: Rejection, routed: bool) {
    if routed {
        rejection.session = true;
        upsert(&mut session(), rejection);
        return;
    }
    let model = rejection.model.clone();
    if let Err(err) =
        model_cache::modify_at(&model_cache::cache_path(), |cache| cache.record(rejection))
    {
        tracing::warn!("uncaged: couldn't record what {model} rejected: {err}");
    }
}

/// Every record, saved or from this run, that applies to a request to `target`.
pub fn lookup(target: Target) -> Vec<Rejection> {
    lookup_in(&model_cache::load(), target)
}

/// [`lookup`], with the saved records read from `cache`.
pub fn lookup_in(cache: &ModelCache, target: Target) -> Vec<Rejection> {
    let mut found: Vec<Rejection> = cache.rejections_for(target).cloned().collect();
    found.extend(
        session()
            .iter()
            .filter(|rejection| rejection.matches(target, None))
            .cloned(),
    );
    found
}

/// The models with an effort record, saved or from this run, at `endpoint` over
/// `wire`, in any send style.
pub(crate) fn models_with_effort_records(
    cache: &ModelCache,
    endpoint: &str,
    wire: &str,
) -> HashSet<String> {
    let at = |rejection: &&Rejection| {
        rejection.endpoint == endpoint && rejection.wire == wire && rejection.item.is_effort()
    };
    let mut models: HashSet<String> = cache
        .rejections
        .iter()
        .filter(at)
        .map(|rejection| rejection.model.clone())
        .collect();
    models.extend(
        session()
            .iter()
            .filter(at)
            .map(|rejection| rejection.model.clone()),
    );
    models
}

/// **Try again** on `rejection`: remove its record, saved or from this run,
/// so the next request sends that item again. Whether there was one.
pub fn forget_rejection(rejection: &Rejection) -> anyhow::Result<bool> {
    forget(rejection.target(), &rejection.item)
}

/// Remove the record of `item` at `target`, saved or from this run (**Try
/// again**). Whether there was one.
pub fn forget(target: Target, item: &RejectedItem) -> anyhow::Result<bool> {
    let from_session = remove(&mut session(), target, item);
    let saved = model_cache::modify_at(&model_cache::cache_path(), |cache| {
        cache.forget(target, item)
    })?;
    Ok(from_session || saved)
}

/// Remove every record for `endpoint`, saved or from this run: a successful
/// **Refresh models** of a connection to it.
pub(crate) fn clear_endpoint(cache_path: &std::path::Path, endpoint: &str) -> anyhow::Result<()> {
    session().retain(|rejection| rejection.endpoint != endpoint);
    model_cache::modify_at(cache_path, |cache| cache.clear_endpoint(endpoint))
}

/// What a trial retry left out to rescue a turn, for the **Don't send**
/// suggestion (GH100 product invariant 14b). Not a rejection: nothing is
/// recorded, and it lasts for this run of the app only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Omission {
    /// Effort, in one send style.
    Effort { style: String },
    /// The reasoning sent back.
    Replay,
}

/// Which suggestion a rescued turn counts toward.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SuggestionKey {
    endpoint: String,
    wire: String,
    model: String,
    omission: Omission,
}

impl SuggestionKey {
    fn new(target: Target, omission: Omission) -> Self {
        SuggestionKey {
            endpoint: target.endpoint.to_string(),
            wire: target.wire.to_string(),
            model: target.model.to_string(),
            omission,
        }
    }
}

/// The turns each suggestion's trial rescued, for this run of the app.
static SUGGESTIONS: LazyLock<Mutex<HashMap<SuggestionKey, HashSet<u64>>>> =
    LazyLock::new(Default::default);

fn suggestions() -> std::sync::MutexGuard<'static, HashMap<SuggestionKey, HashSet<u64>>> {
    SUGGESTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A trial that left out exactly `omission` rescued `turn` at `target`.
pub(crate) fn credit(target: Target, omission: Omission, turn: u64) {
    suggestions()
        .entry(SuggestionKey::new(target, omission))
        .or_default()
        .insert(turn);
}

/// How many turns at `target` leaving out `omission` rescued. A suggestion
/// shows from two.
pub fn rescued_turns(target: Target, omission: Omission) -> usize {
    suggestions()
        .get(&SuggestionKey::new(target, omission))
        .map_or(0, HashSet::len)
}

/// Forget this run's records for `endpoint`, as a restart does (only that
/// endpoint's, so tests sharing the process don't see each other's restarts).
#[cfg(test)]
pub(crate) fn forget_session_for(endpoint: &str) {
    session().retain(|rejection| rejection.endpoint != endpoint);
}

#[cfg(test)]
#[path = "rejections_tests.rs"]
mod tests;
