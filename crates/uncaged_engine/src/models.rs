//! Model discovery: ask a connection's provider which models it serves and,
//! where it says, which effort levels each one takes. Spec: specs/GH46 (parts 3
//! and 5, #76 and #78).
//!
//! The catalog's preset model lists are seeds, and local servers (LM Studio, Ollama) have none
//! at all -- what they serve is whatever the user has downloaded. So discovery asks:
//! - **Anthropic:** `GET /v1/models`, page by page, reading each model's
//!   `capabilities.effort.*` and `capabilities.thinking.types.*`, and its
//!   `max_input_tokens` and `max_tokens`.
//! - **OpenRouter:** `GET …/models`, reading each model's `reasoning`
//!   (`supported_efforts`, `default_effort`, `mandatory`) and the limits of its
//!   `top_provider`.
//! - **Ollama:** `GET /api/tags`, then `POST /api/show` per model, reading its
//!   `thinking.values` and `thinking.default`, and `GET /api/ps` for the
//!   windows of the loaded ones.
//! - **LM Studio:** `GET /api/v1/models`, reading each model's
//!   `capabilities.reasoning.allowed_options` and `default`, and the window of
//!   its `loaded_instances`.
//! - **Custom connections:** `GET …/models` for the ids, then, as a best effort,
//!   llama.cpp's `GET /props` (`chat_template_caps.reasoning_effort_levels`, and
//!   the window it runs with, `default_generation_settings.n_ctx`) and
//!   LiteLLM's `GET …/model_group/info` (`supports_reasoning`, with
//!   `supported_reasoning_efforts` where the proxy has them).
//! - **OpenCode Go:** the workspace chat catalog, including limits and reasoning levels.
//! - **Every other OpenAI-compatible server:** `GET …/models` for the ids only;
//!   their levels come from the built-in table.
//!
//! Context windows (#139) are read only where they're the size the server runs a
//! model with. The most a model could take (LM Studio's `max_context_length`,
//! llama.cpp's `n_ctx_train`, Ollama's `model_info`) isn't one, nor is LiteLLM's
//! `max_input_tokens`, the largest of a group's deployments. vLLM adds the window
//! it serves to its model list (`max_model_len`). Ollama and LM Studio know a
//! window only while the model is loaded, so [`refresh_windows`] asks again after
//! a reply.
//!
//! Ollama, LM Studio and llama.cpp serve their own API next to the
//! OpenAI-compatible one, so those probes use the base URL without its `/v1`.
//! The local probes are bounded: each has a short timeout, and Ollama's
//! per-model calls stop at a count and a time budget. A probe that fails, or a
//! model past the bound, keeps the levels an earlier refresh found for it, so a
//! slow or half-broken server never erases good data.
//!
//! Results go to the [model cache](crate::model_cache), never to the roster.
//!
//! Discovery talks only to the connection's own server (product invariant 14):
//! every request, pagination included, must have the same scheme, host and port
//! as the connection's base URL before its API key is attached, and redirects to
//! another server are not followed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::claude_thinking::ThinkingCaps;
use crate::connections::{self, Connection};
use crate::fsutil::FileLock;
use crate::model_cache::{self, CachedDiscovery, EffortSpec, ModelInfo};
use crate::{effort, headers, rejections};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The most pages followed in one discovery, so a server that always says
/// "more" can't keep it going.
const MAX_PAGES: usize = 50;

/// The Anthropic API version the engine sends, here as on every request.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Every level OpenRouter accepts when a model has no `supported_efforts` list.
const OPENROUTER_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The level an Ollama model that only turns thinking on or off shows for `true`.
/// Ollama itself reads `true` as `medium` (`ThinkValue.String`), and its
/// OpenAI-compatible endpoint turns any of `low`…`max` into `true` for such a
/// model, so sending it switches thinking on. `false` shows as `none` (Off),
/// which that endpoint turns into `false`.
const OLLAMA_THINKING_ON: &str = "medium";

/// Bounds on the probes that ask a local server or a proxy for levels, so a slow
/// server can't stall discovery.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// How long one probe may take.
    pub probe_timeout: Duration,
    /// The most per-model probes (Ollama's `POST /api/show`) in one discovery.
    pub max_model_probes: usize,
    /// How long the per-model probes may take together. None starts after it.
    pub model_probe_budget: Duration,
}

impl Limits {
    pub(crate) const DEFAULT: Limits = Limits {
        probe_timeout: Duration::from_secs(5),
        max_model_probes: 32,
        model_probe_budget: Duration::from_secs(20),
    };
}

/// What one discovery found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub models: Vec<ModelInfo>,
    /// Models whose levels a probe couldn't fetch this time (it failed, or the
    /// model was past the [`Limits`]). They keep what an earlier refresh found.
    pub unresolved: Vec<String>,
    /// Models whose window this server knows only sometimes, or a probe couldn't
    /// fetch: they keep the one an earlier refresh found.
    pub unresolved_windows: Vec<String>,
    /// Whether the server is a router: `Some(true)` when LiteLLM answered
    /// `/model_group/info`, `Some(false)` when the server answered that it
    /// isn't, and `None` when nothing conclusive came back (a timeout, a
    /// refused connection, a 429 or a 5xx). `None` keeps what an earlier
    /// discovery found, so a slow probe can't turn a router into a plain
    /// server and have its upstreams' rejections saved (GH100 12a).
    pub router: Option<bool>,
}

impl Found {
    fn complete(models: Vec<ModelInfo>) -> Self {
        Self {
            models,
            unresolved: Vec::new(),
            unresolved_windows: Vec::new(),
            router: Some(false),
        }
    }

    /// The models without a window keep an earlier one.
    fn keeping_windows(mut self) -> Self {
        self.unresolved_windows = without_window(&self.models);
        self
    }
}

/// The models with no window.
fn without_window(models: &[ModelInfo]) -> Vec<String> {
    models
        .iter()
        .filter(|model| model.context_window.is_none())
        .map(|model| model.id.clone())
        .collect()
}

/// Discover the models of connection `id`, record them in the model cache and,
/// if it's the active connection, re-project it so the level sent follows the
/// discovered levels. On failure the last good result stays in the cache, and
/// the failure is recorded next to it. A CLI agent picks its own model, so
/// there's nothing to discover.
///
/// Blocking: call it off the UI thread, and outside a tokio runtime.
pub fn discover(id: &str) -> anyhow::Result<()> {
    discover_with(id, refresh)
}

/// [`discover`], for the editor's **Refresh models** only: when discovery
/// succeeds, it also clears what the connection's endpoint rejected, so the
/// next request tries those items again (GH100 product invariant 13).
/// Background discovery and the picker's first open use [`discover`], which
/// keeps them.
///
/// Blocking: call it off the UI thread, and outside a tokio runtime.
pub fn refresh_models(id: &str) -> anyhow::Result<()> {
    discover_with(id, refresh_and_clear)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RefreshOutcome {
    Refreshed,
    Superseded,
}

fn discover_with(
    id: &str,
    run: impl FnOnce(&Connection, &Path) -> anyhow::Result<RefreshOutcome>,
) -> anyhow::Result<()> {
    let roster = connections::load_or_seed();
    let Some(conn) = roster.get(id) else {
        anyhow::bail!("no connection {id}");
    };
    if conn.wire == "cli" {
        return Ok(());
    }
    if run(conn, &model_cache::cache_path())? == RefreshOutcome::Superseded {
        return Ok(());
    }
    if let Err(err) = connections::reproject_if_active(id) {
        tracing::warn!("uncaged: couldn't apply the discovered models: {err}");
    }
    Ok(())
}

/// [`refresh`], then, if it succeeded, clear `conn`'s endpoint's rejections.
pub(crate) fn refresh_and_clear(
    conn: &Connection,
    cache_path: &Path,
) -> anyhow::Result<RefreshOutcome> {
    if refresh(conn, cache_path)? == RefreshOutcome::Superseded {
        return Ok(RefreshOutcome::Superseded);
    }
    rejections::clear_endpoint(
        cache_path,
        &rejections::endpoint_key(&conn.wire, &conn.base_url),
    )?;
    Ok(RefreshOutcome::Refreshed)
}

/// Held while connection `id`'s server is asked and its answer recorded in the cache
/// at `cache_path`: a discovery and a window check that overlapped could record the
/// older answer last.
fn connection_lock(id: &str, cache_path: &Path) -> Arc<Mutex<()>> {
    type Locks = HashMap<(PathBuf, String), Arc<Mutex<()>>>;
    static LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(Default::default);
    let mut locks = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    let key = (cache_path.to_path_buf(), id.to_string());
    locks.entry(key).or_default().clone()
}

/// Discover `conn`'s models and record the outcome in the cache at `cache_path`.
pub(crate) fn refresh(conn: &Connection, cache_path: &Path) -> anyhow::Result<RefreshOutcome> {
    refresh_with(conn, cache_path, Limits::DEFAULT)
}

/// [`refresh`], with the probes bounded by `limits`.
pub(crate) fn refresh_with(
    conn: &Connection,
    cache_path: &Path,
    limits: Limits,
) -> anyhow::Result<RefreshOutcome> {
    refresh_using(conn, cache_path, || discover_for(conn, limits))
}

pub(crate) fn refresh_using(
    conn: &Connection,
    cache_path: &Path,
    discover: impl FnOnce() -> anyhow::Result<Found>,
) -> anyhow::Result<RefreshOutcome> {
    let lock = connection_lock(&conn.id, cache_path);
    let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let server = model_cache::server_key(&conn.wire, &conn.base_url);
    let now = model_cache::now();
    // A save can replace a workspace key while discovery waits for the lock
    // or the network. Never publish the superseded response (even an error).
    let is_go = conn.wire == "openai_compatible" && headers::profile(&conn.base_url).is_some();
    let superseded = || -> anyhow::Result<bool> {
        if !is_go {
            return Ok(false);
        }
        let roster = connections::read()?;
        Ok(roster.get(&conn.id).is_none_or(|saved| {
            saved.base_url != conn.base_url
                || saved.api_key != conn.api_key
                || saved.wire != conn.wire
        }))
    };
    if superseded()? {
        return Ok(RefreshOutcome::Superseded);
    }
    let result = discover();
    // A save must not land between the final credential check and the cache write.
    // Take the roster lock only after the network call, before the cache lock.
    let _roster = is_go
        .then(|| FileLock::acquire(&connections::roster_path()))
        .transpose()?;
    if superseded()? {
        return Ok(RefreshOutcome::Superseded);
    }
    match result {
        Ok(found) => {
            model_cache::modify_at(cache_path, |cache| {
                let router = found.router.unwrap_or_else(|| cache.is_router(&server));
                let models = keep_earlier(found, cache.entry(&conn.id, &server));
                cache.record_success(&conn.id, &server, models, now);
                cache.set_router(&conn.id, &server, router);
            })?;
            Ok(RefreshOutcome::Refreshed)
        }
        Err(err) => {
            let message = err.to_string();
            if let Err(write_err) = model_cache::modify_at(cache_path, |cache| {
                cache.record_failure(&conn.id, &server, message, now)
            }) {
                tracing::warn!("uncaged: couldn't record a failed model refresh: {write_err}");
            }
            Err(err)
        }
    }
}

/// Ask connection `id`'s server which windows its loaded models run with, and
/// record them (#139). Only Ollama and LM Studio, which know a model's window
/// only once it's loaded, so after its first reply. Returns whether anything
/// changed.
///
/// Blocking: call it off the UI thread, and outside a tokio runtime.
pub fn refresh_windows(id: &str) -> anyhow::Result<bool> {
    let roster = connections::load_or_seed();
    let Some(conn) = roster.get(id) else {
        anyhow::bail!("no connection {id}");
    };
    refresh_windows_at(conn, &model_cache::cache_path())
}

/// Whether [`refresh_windows`] has something to ask a connection from `preset`.
pub fn windows_need_loading(preset: &str) -> bool {
    matches!(preset, "ollama" | "lmstudio")
}

pub(crate) fn refresh_windows_at(conn: &Connection, cache_path: &Path) -> anyhow::Result<bool> {
    if !windows_need_loading(&conn.preset) || headers::profile(&conn.base_url).is_some() {
        return Ok(false);
    }
    conn.headers
        .validate(&conn.base_url)
        .map_err(anyhow::Error::msg)?;
    let lock = connection_lock(&conn.id, cache_path);
    let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let server = model_cache::server_key(&conn.wire, &conn.base_url);
    let fetcher = fetcher(conn, &server, Limits::DEFAULT)?;
    let windows = match conn.preset.as_str() {
        "ollama" => ollama_windows(&fetcher)?,
        "lmstudio" => lmstudio_list(&fetcher)?
            .into_iter()
            .filter_map(|model| Some((model.id, model.context_window?)))
            .collect(),
        _ => return Ok(false),
    };
    // Written only when something changed: this runs after every reply.
    let mut known = model_cache::load_from(cache_path);
    if !known.record_windows(&conn.id, &server, &windows) {
        return Ok(false);
    }
    model_cache::modify_at(cache_path, |cache| {
        cache.record_windows(&conn.id, &server, &windows)
    })
}

/// `found`'s models, where each unresolved one without levels takes the levels
/// `earlier` (the last result from the same server) had for it, and likewise for
/// its window.
pub(crate) fn keep_earlier(found: Found, earlier: Option<&CachedDiscovery>) -> Vec<ModelInfo> {
    let Found {
        mut models,
        unresolved,
        unresolved_windows,
        router: _,
    } = found;
    let Some(earlier) = earlier else {
        return models;
    };
    for model in &mut models {
        let known = || earlier.models.iter().filter(|known| known.id == model.id);
        let Some(first) = known().next() else {
            continue;
        };
        if model.effort.is_none() && unresolved.contains(&model.id) {
            model.effort = first.effort.clone();
        }
        if model.context_window.is_none() && unresolved_windows.contains(&model.id) {
            model.context_window = known().filter_map(|known| known.context_window).min();
        }
    }
    models
}

/// How discovery authenticates to the connection's server.
#[derive(Clone, Copy)]
enum Auth<'a> {
    /// Anthropic's `x-api-key`, with its `anthropic-version`.
    Anthropic(Option<&'a str>),
    /// `Authorization: Bearer`, as OpenAI-compatible servers take it.
    Bearer(Option<&'a str>),
}

/// Sends discovery's requests, only ever to one server.
struct Fetcher<'a> {
    client: Client,
    /// The connection's own server; nothing else is asked.
    server: &'a str,
    auth: Auth<'a>,
    /// Never sent by discovery, but kept out of what a server's error says.
    headers: &'a headers::StoredHeaders,
    user_agent: Option<&'a str>,
    limits: Limits,
}

impl Fetcher<'_> {
    /// GET `url` as JSON, within the client's timeout.
    fn get_json(&self, url: &Url) -> anyhow::Result<Value> {
        self.send(url, None, None)
    }

    /// A probe: GET `url`, or POST `body` to it, as JSON, within the probe
    /// timeout.
    fn probe(&self, url: &Url, body: Option<&Value>) -> anyhow::Result<Value> {
        self.send(url, body, Some(self.limits.probe_timeout))
    }

    /// Send a request and read the answer as JSON. Refuses a URL on another
    /// server than the connection's own, before anything (the key included) is
    /// sent.
    fn send(
        &self,
        url: &Url,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> anyhow::Result<Value> {
        if !connections::same_server(self.server, url.as_str()) {
            anyhow::bail!(
                "{url} isn't on the connection's server, so it wasn't asked: discovery only \
                 talks to {}",
                self.server
            );
        }
        let request = match body {
            Some(body) => self.client.post(url.clone()).json(body),
            None => self.client.get(url.clone()),
        };
        let request = match timeout {
            Some(timeout) => request.timeout(timeout),
            None => request,
        };
        let request = if let Some(name) = self.user_agent {
            request.header(reqwest::header::USER_AGENT, name)
        } else {
            request
        };
        let request = match self.auth {
            Auth::Anthropic(key) => {
                let request = request.header("anthropic-version", ANTHROPIC_VERSION);
                match key {
                    Some(key) => request.header("x-api-key", key),
                    None => request,
                }
            }
            Auth::Bearer(Some(key)) => request.bearer_auth(key),
            Auth::Bearer(None) => request,
        };
        let response = request.send()?;
        let status = response.status();
        if status.is_redirection() {
            anyhow::bail!(
                "the server redirected {} to another server, which discovery doesn't follow \
                 (HTTP {status})",
                url.path()
            );
        }
        let body = response.text()?;
        if !status.is_success() {
            return Err(HttpError {
                status,
                snippet: snippet(&headers::scrub(
                    &body,
                    match self.auth {
                        Auth::Anthropic(key) => key,
                        Auth::Bearer(key) => headers::credential(self.server, key),
                    }
                    .into_iter()
                    .chain(self.headers.secrets()),
                )),
            }
            .into());
        }
        serde_json::from_str(&body)
            .map_err(|err| anyhow::anyhow!("{} didn't answer valid JSON ({err})", url.path()))
    }
}

/// The start of an error body, for the editor's failure note.
fn snippet(body: &str) -> String {
    const MAX: usize = 200;
    let body = body.trim();
    match body.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &body[..cut]),
        None => body.to_string(),
    }
}

/// A blocking client that follows a redirect only to the server it started on.
fn client() -> anyhow::Result<Client> {
    let policy = Policy::custom(|attempt| {
        let same = attempt
            .previous()
            .first()
            .is_some_and(|first| connections::same_server(first.as_str(), attempt.url().as_str()));
        if same && attempt.previous().len() < 5 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    Ok(Client::builder()
        .timeout(DISCOVERY_TIMEOUT)
        .redirect(policy)
        .build()?)
}

/// What asks `conn`'s server, whose address is `server`.
fn fetcher<'a>(
    conn: &'a Connection,
    server: &'a str,
    limits: Limits,
) -> anyhow::Result<Fetcher<'a>> {
    if server.is_empty() {
        anyhow::bail!("the connection has no API endpoint");
    }
    let key = conn.api_key.as_deref().filter(|key| !key.trim().is_empty());
    Ok(Fetcher {
        client: client()?,
        user_agent: None,
        server,
        headers: &conn.headers,
        auth: if conn.wire == "anthropic" {
            Auth::Anthropic(key)
        } else {
            Auth::Bearer(key)
        },
        limits,
    })
}

fn discover_for(conn: &Connection, limits: Limits) -> anyhow::Result<Found> {
    let server = model_cache::server_key(&conn.wire, &conn.base_url);
    if conn.wire == "openai_compatible" {
        conn.headers
            .validate(&conn.base_url)
            .map_err(anyhow::Error::msg)?;
        if let Some(profile) = headers::profile(&conn.base_url) {
            return go_models(fetcher(conn, &server, limits)?, profile).map(Found::complete);
        }
    }
    let fetcher = fetcher(conn, &server, limits)?;
    if conn.wire == "anthropic" {
        anthropic_models(&fetcher, endpoint(&server, "/v1/models")?).map(Found::complete)
    } else if conn.is_router() {
        openrouter_models(&fetcher, endpoint(&server, "/models")?).map(Found::complete)
    } else {
        match conn.preset.as_str() {
            "ollama" => ollama_models(&fetcher),
            "lmstudio" => lmstudio_models(&fetcher),
            "custom" => custom_models(&fetcher),
            _ => model_ids(&fetcher).map(Found::complete),
        }
    }
}

fn go_models<'a>(
    mut fetcher: Fetcher<'a>,
    profile: headers::Profile<'a>,
) -> anyhow::Result<Vec<ModelInfo>> {
    fetcher.user_agent = Some(profile.user_agent);
    let body = fetcher.get_json(&Url::parse(profile.models)?)?;
    let models: Vec<_> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["type"] == "chat")
        .filter_map(|row| {
            let id = row["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let limit = &row["limit"];
            // Keep fit estimates conservative if the provider also caps input.
            let context_window = tokens(&limit["context"])
                .into_iter()
                .chain(tokens(&limit["input"]))
                .min();
            Some(ModelInfo {
                id: id.to_owned(),
                context_window,
                max_output: tokens(&limit["output"]),
                effort: go_effort(&row["capabilities"]["reasoning"]),
            })
        })
        .collect();
    anyhow::ensure!(!models.is_empty(), "OpenCode Go returned no chat models");
    // An ID-only response would wipe every cached limit and effort choice.
    anyhow::ensure!(
        models.iter().any(|model| model.context_window.is_some()
            || model.max_output.is_some()
            || model.effort.is_some()),
        "OpenCode Go returned chat models without metadata"
    );
    Ok(models)
}

fn go_effort(reasoning: &Value) -> Option<EffortSpec> {
    if reasoning["supported"] == false {
        return Some(EffortSpec::no_levels());
    }
    let Some(list) = reasoning["effort"].as_array() else {
        return (reasoning["toggle"] == true || reasoning["budget"].is_object())
            .then(EffortSpec::no_levels);
    };
    let levels = effort::ordered(&list.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let default = &reasoning["default"];
    let default = default["value"]
        .as_str()
        .and_then(effort::normalize)
        .filter(|level| default["type"] == "effort" && levels.contains(level));
    Some(EffortSpec {
        levels: Some(levels),
        default,
        ..Default::default()
    })
}

/// `path` on `root` (a base URL without a trailing slash).
fn endpoint(root: &str, path: &str) -> anyhow::Result<Url> {
    Url::parse(&format!("{root}{path}"))
        .map_err(|err| anyhow::anyhow!("{root} isn't a valid URL ({err})"))
}

/// Where a local server's own API lives: the base URL without a trailing `/v1`,
/// e.g. `http://localhost:11434` for `http://localhost:11434/v1`.
pub(crate) fn without_v1(server: &str) -> &str {
    let server = server.trim_end_matches('/');
    server.strip_suffix("/v1").unwrap_or(server)
}

/// The ids in the OpenAI-compatible `GET …/models`, without levels, and the
/// windows where it has them.
fn model_ids(fetcher: &Fetcher) -> anyhow::Result<Vec<ModelInfo>> {
    let body = fetcher.get_json(&endpoint(fetcher.server, "/models")?)?;
    Ok(parse_model_ids(&body))
}

/// When a local server's own model list can't be read (an older version, or a
/// proxy in front of it), its OpenAI-compatible list still gives the ids. Their
/// levels are unresolved, so they keep what an earlier refresh found. If that
/// list fails too, the native list's error is reported.
fn ids_after_failed_native_list(fetcher: &Fetcher, native: anyhow::Error) -> anyhow::Result<Found> {
    tracing::debug!("uncaged: the server's own model list failed ({native}); reading /models");
    let models = model_ids(fetcher).map_err(|_| native)?;
    let unresolved = models.iter().map(|model| model.id.clone()).collect();
    Ok(Found {
        models,
        unresolved,
        // Nothing asked whether it's a router.
        router: None,
        ..Default::default()
    }
    .keeping_windows())
}

/// Ollama: `GET /api/tags` for the models, then `POST /api/show` for each one
/// that may think, within the [`Limits`].
fn ollama_models(fetcher: &Fetcher) -> anyhow::Result<Found> {
    let root = without_v1(fetcher.server);
    let tags = fetcher
        .probe(&endpoint(root, "/api/tags")?, None)
        .and_then(|body| {
            parse_ollama_tags(&body)
                .ok_or_else(|| anyhow::anyhow!("/api/tags didn't answer a model list"))
        });
    let tags = match tags {
        Ok(tags) => tags,
        Err(err) => return ids_after_failed_native_list(fetcher, err),
    };
    let show = endpoint(root, "/api/show")?;
    let started = Instant::now();
    let mut asked = 0;
    let mut found = Found::default();
    for tag in tags {
        let effort = if tag.thinks == Some(false) {
            // Its capabilities say it doesn't think: no levels, no need to ask.
            Some(EffortSpec::no_levels())
        } else if asked >= fetcher.limits.max_model_probes
            || started.elapsed() >= fetcher.limits.model_probe_budget
        {
            found.unresolved.push(tag.id.clone());
            None
        } else {
            asked += 1;
            match fetcher.probe(&show, Some(&json!({"model": tag.id}))) {
                Ok(body) => ollama_effort(&body),
                Err(err) => {
                    tracing::debug!("uncaged: /api/show for {} failed: {err}", tag.id);
                    found.unresolved.push(tag.id.clone());
                    None
                }
            }
        };
        found.models.push(ModelInfo {
            id: tag.id,
            effort,
            ..Default::default()
        });
    }
    let windows = ollama_windows(fetcher).unwrap_or_else(|err| {
        tracing::debug!("uncaged: /api/ps failed: {err}");
        Vec::new()
    });
    for model in &mut found.models {
        model.context_window = model_cache::smallest_window(&windows, &model.id);
    }
    Ok(found.keeping_windows())
}

/// Ollama's `GET /api/ps`: the loaded models, and the window each runs with.
fn ollama_windows(fetcher: &Fetcher) -> anyhow::Result<Vec<(String, u32)>> {
    let body = fetcher.probe(&endpoint(without_v1(fetcher.server), "/api/ps")?, None)?;
    Ok(parse_ollama_windows(&body))
}

/// LM Studio: `GET /api/v1/models`, which carries each model's reasoning options.
fn lmstudio_models(fetcher: &Fetcher) -> anyhow::Result<Found> {
    match lmstudio_list(fetcher) {
        Ok(models) => Ok(Found::complete(models).keeping_windows()),
        Err(err) => ids_after_failed_native_list(fetcher, err),
    }
}

fn lmstudio_list(fetcher: &Fetcher) -> anyhow::Result<Vec<ModelInfo>> {
    let url = endpoint(without_v1(fetcher.server), "/api/v1/models")?;
    fetcher.probe(&url, None).and_then(|body| {
        parse_lmstudio_models(&body)
            .ok_or_else(|| anyhow::anyhow!("/api/v1/models didn't answer a model list"))
    })
}

/// A custom connection: the OpenAI-compatible ids, then levels from whichever
/// best-effort probe answers. A probe that fails is only logged, and leaves the
/// levels an earlier refresh found.
fn custom_models(fetcher: &Fetcher) -> anyhow::Result<Found> {
    let mut models = model_ids(fetcher)?;
    let mut probe_failed = false;
    let mut unresolved_windows = Vec::new();

    // llama.cpp describes the model it serves.
    match fetcher.probe(&endpoint(without_v1(fetcher.server), "/props")?, None) {
        Ok(body) => apply_llamacpp_props(&mut models, &body),
        Err(err) => {
            tracing::debug!("uncaged: no llama.cpp /props ({err})");
            probe_failed = true;
            // Only a server that couldn't answer may still have the window it had.
            if inconclusive(&err) {
                unresolved_windows = without_window(&models);
            }
        }
    }

    // LiteLLM describes each model group. It fills only what llama.cpp left.
    // Answering at all makes the server a router (GH100 product invariant 12a).
    let router;
    match litellm_model_groups(fetcher) {
        Ok(groups) => {
            router = Some(true);
            for model in models.iter_mut().filter(|model| model.effort.is_none()) {
                if let Some((_, levels)) = groups.iter().find(|(group, _)| *group == model.id) {
                    model.effort = Some(EffortSpec {
                        levels: Some(levels.clone()),
                        ..Default::default()
                    });
                }
            }
        }
        Err(err) => {
            tracing::debug!("uncaged: no LiteLLM /model_group/info ({err})");
            router = (!inconclusive(&err)).then_some(false);
            probe_failed = true;
        }
    }

    let unresolved = if probe_failed {
        models
            .iter()
            .filter(|model| model.effort.is_none())
            .map(|model| model.id.clone())
            .collect()
    } else {
        Vec::new()
    };
    Ok(Found {
        models,
        unresolved,
        unresolved_windows,
        router,
    })
}

/// LiteLLM's `GET {base}/model_group/info`, at the base URL as it is. LiteLLM
/// serves the route only at its root, so for a base URL ending in `/v1` the
/// root is asked when that fails.
fn litellm_model_groups(fetcher: &Fetcher) -> anyhow::Result<Vec<(String, Vec<String>)>> {
    let ask = |root: &str| -> anyhow::Result<Vec<(String, Vec<String>)>> {
        let body = fetcher.probe(&endpoint(root, "/model_group/info")?, None)?;
        parse_litellm_model_groups(&body)
            .ok_or_else(|| anyhow::anyhow!("/model_group/info didn't answer a list"))
    };
    let root = without_v1(fetcher.server);
    match ask(fetcher.server) {
        Ok(groups) => Ok(groups),
        Err(err) if root == fetcher.server => Err(err),
        // A router may serve the route at either; if one couldn't say, the
        // answer is inconclusive.
        Err(first) => ask(root).map_err(|second| if inconclusive(&first) { first } else { second }),
    }
}

/// A server's answer with an unsuccessful status.
#[derive(Debug)]
struct HttpError {
    status: reqwest::StatusCode,
    snippet: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.snippet)
    }
}

impl std::error::Error for HttpError {}

/// Whether a failed probe said nothing about the server: no answer came back
/// (a timeout or a refused connection), or the server was too busy or broken
/// to answer (429 or 5xx). A 404, another 4xx, or an answer that isn't the
/// expected list is the server saying no.
fn inconclusive(err: &anyhow::Error) -> bool {
    match err.downcast_ref::<HttpError>() {
        Some(HttpError { status, .. }) => {
            *status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
        }
        None => err.downcast_ref::<reqwest::Error>().is_some(),
    }
}

/// Give the model llama.cpp's `/props` describes its levels and window: the model
/// named by `model_alias` (the id its `/v1/models` reports), or the only model
/// listed.
fn apply_llamacpp_props(models: &mut [ModelInfo], body: &Value) {
    let props = parse_llamacpp_props(body);
    let index = props
        .alias
        .and_then(|alias| models.iter().position(|model| model.id == alias))
        .or_else(|| (models.len() == 1).then_some(0));
    if let Some(model) = index.and_then(|index| models.get_mut(index)) {
        if let Some(levels) = props.levels {
            model.effort = Some(EffortSpec {
                levels: Some(levels),
                ..Default::default()
            });
        }
        if props.context_window.is_some() {
            model.context_window = props.context_window;
        }
    }
}

/// Every page of Anthropic's `GET /v1/models`.
fn anthropic_models(fetcher: &Fetcher, url: Url) -> anyhow::Result<Vec<ModelInfo>> {
    let mut models = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut page_url = url.clone();
        page_url.query_pairs_mut().append_pair("limit", "1000");
        if let Some(after) = &after {
            page_url.query_pairs_mut().append_pair("after_id", after);
        }
        let (page, next) = parse_anthropic_page(&fetcher.get_json(&page_url)?);
        models.extend(page);
        match next {
            Some(next) if after.as_deref() != Some(next.as_str()) => after = Some(next),
            Some(_) | None => return Ok(models),
        }
    }
    Ok(models)
}

/// OpenRouter's `GET …/models`, following `links.next` while it stays on the
/// same server.
fn openrouter_models(fetcher: &Fetcher, url: Url) -> anyhow::Result<Vec<ModelInfo>> {
    let mut models = Vec::new();
    let mut page_url = url;
    let mut seen = vec![page_url.clone()];
    for _ in 0..MAX_PAGES {
        let (page, next) = parse_openrouter_page(&fetcher.get_json(&page_url)?);
        models.extend(page);
        let Some(next) = next.and_then(|next| page_url.join(&next).ok()) else {
            return Ok(models);
        };
        if seen.contains(&next) {
            return Ok(models);
        }
        seen.push(next.clone());
        page_url = next;
    }
    Ok(models)
}

/// The `id` of every entry in a `{"data": [...]}` model list, with the window
/// vLLM adds to it (`max_model_len`).
pub(crate) fn parse_model_ids(body: &Value) -> Vec<ModelInfo> {
    body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            Some(ModelInfo {
                id: model["id"].as_str()?.to_string(),
                context_window: tokens(&model["max_model_len"]),
                ..Default::default()
            })
        })
        .collect()
}

/// A reported number of tokens. Providers use `null` and 0 for one they don't
/// know.
fn tokens(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|tokens| u32::try_from(tokens).ok())
        .filter(|tokens| *tokens > 0)
}

/// One page of Anthropic's model list, and the `after_id` of the next page when
/// `has_more` says there is one.
pub(crate) fn parse_anthropic_page(body: &Value) -> (Vec<ModelInfo>, Option<String>) {
    let models = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            Some(ModelInfo {
                id: model["id"].as_str()?.to_string(),
                effort: anthropic_effort(&model["capabilities"]),
                context_window: tokens(&model["max_input_tokens"]),
                max_output: tokens(&model["max_tokens"]),
            })
        })
        .collect();
    let next = if body["has_more"].as_bool() == Some(true) {
        body["last_id"].as_str().map(str::to_string)
    } else {
        None
    };
    (models, next)
}

/// The names under a capability whose `supported` is true, e.g. the levels in
/// `{"supported": true, "low": {"supported": true}, "max": {"supported": false}}`.
fn supported_keys(capability: &Value) -> Vec<String> {
    capability
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, value)| {
            name.as_str() != "supported" && value["supported"].as_bool() == Some(true)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// A Claude model's effort from its `capabilities`: the levels it offers, and
/// how it thinks (#77). A budget-only model offers Low/Medium/High, which map
/// to thinking budgets; a model that can turn thinking off offers Off too
/// ([`ThinkingCaps::offered_levels`]). A report of thinking types is kept
/// without effort levels: a budget-only model still offers its budgets, and
/// any other keeps `levels: None`, so the built-in table supplies them. `None`
/// when the response reports neither (no `thinking` or `effort` capability,
/// as on an older API version).
fn anthropic_effort(capabilities: &Value) -> Option<EffortSpec> {
    let reported = anthropic_effort_levels(&capabilities["effort"]);
    let takes_effort = reported.as_ref().is_some_and(|levels| !levels.is_empty());
    let thinking = anthropic_thinking(&capabilities["thinking"], takes_effort);
    // A partial report is kept (GH100 invariant 3): thinking types without
    // effort levels still decide the shapes, and the levels come from the
    // built-in table.
    let levels = match &thinking {
        Some(caps) => caps.offered_levels(reported),
        None => Some(reported?),
    };
    Some(EffortSpec {
        levels,
        thinking,
        ..Default::default()
    })
}

/// The levels under Anthropic's `capabilities.effort`: empty when it says the
/// model takes none, `None` when it doesn't say.
fn anthropic_effort_levels(capability: &Value) -> Option<Vec<String>> {
    if !capability.is_object() {
        return None;
    }
    if capability["supported"].as_bool() == Some(false) {
        return Some(Vec::new());
    }
    let levels = effort::ordered(&supported_keys(capability));
    (!levels.is_empty()).then_some(levels)
}

/// How a Claude model thinks, from `capabilities.thinking`: the supported
/// `types`, or none when thinking isn't supported. `None` when it doesn't say
/// (missing or `null`), so every shape is tried
/// ([`ThinkingMode::Unknown`](crate::claude_thinking::ThinkingMode::Unknown)).
fn anthropic_thinking(capability: &Value, takes_effort: bool) -> Option<ThinkingCaps> {
    let types = if capability["types"].is_object() {
        let mut types = supported_keys(&capability["types"]);
        types.sort();
        types
    } else if capability["supported"].as_bool() == Some(false) {
        Vec::new()
    } else {
        return None;
    };
    Some(ThinkingCaps {
        types,
        takes_effort,
    })
}

/// One page of OpenRouter's model list, and its `links.next` when there's
/// another page.
pub(crate) fn parse_openrouter_page(body: &Value) -> (Vec<ModelInfo>, Option<String>) {
    let models = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            // The provider requests go to first. Its window can be smaller than the
            // model's, so without it the window is unknown.
            let provider = &model["top_provider"];
            Some(ModelInfo {
                id: model["id"].as_str()?.to_string(),
                effort: openrouter_effort(model),
                context_window: tokens(&provider["context_length"]),
                max_output: tokens(&provider["max_completion_tokens"]),
            })
        })
        .collect();
    let next = body["links"]["next"]
        .as_str()
        .filter(|next| !next.trim().is_empty())
        .map(str::to_string);
    (models, next)
}

/// An OpenRouter model's effort from its `reasoning` object.
/// - `supported_efforts` lists the levels; `null` means every level OpenRouter has.
/// - A `mandatory` model can't turn reasoning off, so it has no `none`.
/// - Without `reasoning`, a model whose `supported_parameters` don't mention
///   reasoning takes no effort; a router model that does, or a response with
///   neither field, is unknown (`None`).
fn openrouter_effort(model: &Value) -> Option<EffortSpec> {
    let reasoning = &model["reasoning"];
    if !reasoning.is_object() {
        let parameters = model["supported_parameters"].as_array()?;
        let reasons = parameters
            .iter()
            .filter_map(Value::as_str)
            .any(|parameter| {
                matches!(
                    parameter,
                    "reasoning" | "reasoning_effort" | "include_reasoning"
                )
            });
        return (!reasons).then(EffortSpec::no_levels);
    }
    let mandatory = reasoning["mandatory"].as_bool() == Some(true);
    let listed: Vec<&str> = match reasoning["supported_efforts"].as_array() {
        Some(levels) => levels.iter().filter_map(Value::as_str).collect(),
        None => OPENROUTER_EFFORTS.to_vec(),
    };
    let levels = Some(
        effort::ordered(&listed)
            .into_iter()
            .filter(|level| !(mandatory && matches!(level.as_str(), "none" | "off")))
            .collect(),
    );
    Some(EffortSpec {
        levels,
        default: reasoning["default_effort"]
            .as_str()
            .and_then(effort::normalize),
        mandatory,
        thinking: None,
    })
}

/// One model in Ollama's `GET /api/tags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OllamaTag {
    pub id: String,
    /// Whether its `capabilities` include `thinking`; `None` when the response
    /// has no capabilities (older Ollama).
    pub thinks: Option<bool>,
}

/// The models in Ollama's `GET /api/tags` (`{"models": [{"model", "name",
/// "capabilities"?}]}`). `None` when the body has no model list.
pub(crate) fn parse_ollama_tags(body: &Value) -> Option<Vec<OllamaTag>> {
    let models = body["models"].as_array()?;
    Some(
        models
            .iter()
            .filter_map(|model| {
                let id = model["model"]
                    .as_str()
                    .or_else(|| model["name"].as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())?;
                Some(OllamaTag {
                    id: id.to_string(),
                    thinks: model["capabilities"]
                        .as_array()
                        .map(|capabilities| has_thinking(capabilities)),
                })
            })
            .collect(),
    )
}

/// The loaded models in Ollama's `GET /api/ps` (`{"models": [{"model", "name",
/// "context_length"?}]}`), with the window each runs with.
pub(crate) fn parse_ollama_windows(body: &Value) -> Vec<(String, u32)> {
    body["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model["model"].as_str().or_else(|| model["name"].as_str())?;
            Some((id.trim().to_string(), tokens(&model["context_length"])?))
        })
        .collect()
}

fn has_thinking(capabilities: &[Value]) -> bool {
    capabilities
        .iter()
        .any(|capability| capability.as_str() == Some("thinking"))
}

/// An Ollama level for one of `thinking.values`: `false` is `none` (Off), a
/// name is itself, and `true` is [`OLLAMA_THINKING_ON`] for a model without
/// named levels (with them, `true` only means "think at the default").
fn ollama_level(value: &Value, named: bool) -> Option<String> {
    match value {
        Value::Bool(false) => Some("none".to_string()),
        Value::Bool(true) if !named => Some(OLLAMA_THINKING_ON.to_string()),
        Value::String(name) => effort::normalize(name),
        Value::Bool(true) | Value::Null | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            None
        }
    }
}

/// An Ollama model's effort from its `POST /api/show`:
/// - `thinking.values` lists the levels (booleans and names), and
///   `thinking.default` the one used when none is sent;
/// - without them, `capabilities` that don't include `thinking` mean the model
///   takes none, and ones that do (an Ollama without `thinking`) mean unknown.
pub(crate) fn ollama_effort(show: &Value) -> Option<EffortSpec> {
    let thinking = &show["thinking"];
    if let Some(values) = thinking["values"].as_array() {
        let named = values.iter().any(Value::is_string);
        let listed: Vec<String> = values
            .iter()
            .filter_map(|value| ollama_level(value, named))
            .collect();
        let levels = effort::ordered(&listed);
        if !levels.is_empty() {
            let default = ollama_level(&thinking["default"], named)
                .filter(|default| levels.contains(default));
            return Some(EffortSpec {
                levels: Some(levels),
                default,
                ..Default::default()
            });
        }
    }
    match show["capabilities"].as_array() {
        Some(capabilities) if !has_thinking(capabilities) => Some(EffortSpec::no_levels()),
        Some(_) | None => None,
    }
}

/// The language models in LM Studio's `GET /api/v1/models` (`{"models": [{"type",
/// "key", "capabilities"?: {"reasoning"?: {"allowed_options", "default"}}}]}`).
/// Embedding and other non-chat models are left out. A model without
/// `capabilities.reasoning` is unknown: LM Studio added the field in 0.4.8, so
/// its absence doesn't say the model can't reason. The window is the smallest its
/// `loaded_instances` run with: any of them may answer. `None` when the body has
/// no model list.
pub(crate) fn parse_lmstudio_models(body: &Value) -> Option<Vec<ModelInfo>> {
    let models = body["models"].as_array()?;
    Some(
        models
            .iter()
            .filter(|model| matches!(model["type"].as_str(), Some("llm") | None))
            .filter_map(|model| {
                let id = model["key"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())?;
                Some(ModelInfo {
                    id: id.to_string(),
                    effort: lmstudio_effort(&model["capabilities"]["reasoning"]),
                    context_window: model["loaded_instances"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|instance| tokens(&instance["config"]["context_length"]))
                        .min(),
                    ..Default::default()
                })
            })
            .collect(),
    )
}

/// An LM Studio model's effort from its `capabilities.reasoning`: the levels in
/// `allowed_options` (`off`, `on`, `low`, `medium`, `high`), kept in LM Studio's
/// own names, and its `default`.
fn lmstudio_effort(reasoning: &Value) -> Option<EffortSpec> {
    let options = reasoning["allowed_options"].as_array()?;
    let listed: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
    let levels = effort::ordered(&listed);
    let default = reasoning["default"]
        .as_str()
        .and_then(effort::normalize)
        .filter(|default| levels.contains(default));
    Some(EffortSpec {
        levels: Some(levels),
        default,
        ..Default::default()
    })
}

/// What llama.cpp's `GET /props` says about the model it serves. Empty when the
/// body isn't llama.cpp's.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LlamaCppProps {
    /// `model_alias`, the id in its `/v1/models`.
    pub alias: Option<String>,
    /// The `reasoning_effort` values its chat template renders distinctly
    /// (`chat_template_caps.reasoning_effort_levels`). `None` when it renders
    /// none.
    pub levels: Option<Vec<String>>,
    /// The window one conversation gets (`default_generation_settings.n_ctx`).
    pub context_window: Option<u32>,
}

pub(crate) fn parse_llamacpp_props(body: &Value) -> LlamaCppProps {
    let listed: Vec<&str> = body["chat_template_caps"]["reasoning_effort_levels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let levels = Some(effort::ordered(&listed)).filter(|levels| !levels.is_empty());
    let alias = body["model_alias"]
        .as_str()
        .map(str::trim)
        .filter(|alias| !alias.is_empty())
        .map(str::to_string);
    LlamaCppProps {
        alias,
        levels,
        context_window: tokens(&body["default_generation_settings"]["n_ctx"]),
    }
}

/// LiteLLM's `GET /model_group/info` (`{"data": [{"model_group",
/// "supports_reasoning", "supported_reasoning_efforts"?}]}`): the groups whose
/// levels are known. `supports_reasoning` alone says a model reasons but not at
/// which levels, and LiteLLM reports `false` for models it has no data on, so
/// only a reasoning group with `supported_reasoning_efforts` gives levels.
/// `None` when the body has no list.
pub(crate) fn parse_litellm_model_groups(body: &Value) -> Option<Vec<(String, Vec<String>)>> {
    let groups = body["data"].as_array()?;
    Some(
        groups
            .iter()
            .filter(|group| group["supports_reasoning"].as_bool() == Some(true))
            .filter_map(|group| {
                let id = group["model_group"].as_str()?.trim();
                let listed: Vec<&str> = group["supported_reasoning_efforts"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                let levels = effort::ordered(&listed);
                (!id.is_empty() && !levels.is_empty()).then(|| (id.to_string(), levels))
            })
            .collect(),
    )
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
