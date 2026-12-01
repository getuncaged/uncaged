//! Model discovery: ask a connection's provider which models it serves and,
//! where it says, which effort levels each one takes. Spec: specs/GH46 (part 3,
//! #76).
//!
//! The catalog's preset model lists are seeds, and local servers (LM Studio, Ollama) have none
//! at all -- what they serve is whatever the user has downloaded. So discovery asks:
//! - **Anthropic:** `GET /v1/models`, page by page, reading each model's
//!   `capabilities.effort.*` and `capabilities.thinking.types.*`.
//! - **OpenRouter:** `GET …/models`, reading each model's `reasoning`
//!   (`supported_efforts`, `default_effort`, `mandatory`).
//! - **Every other OpenAI-compatible server:** `GET …/models` for the ids only;
//!   their levels come from the built-in table.
//!
//! Results go to the [model cache](crate::model_cache), never to the roster.
//!
//! Discovery talks only to the connection's own server (product invariant 14):
//! every request, pagination included, must have the same scheme, host and port
//! as the connection's base URL before its API key is attached, and redirects to
//! another server are not followed.

use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::Value;

use crate::connections::{self, Connection};
use crate::effort;
use crate::model_cache::{self, EffortSpec, ModelInfo};
use crate::replay_gate::GateWire;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The most pages followed in one discovery, so a server that always says
/// "more" can't keep it going.
const MAX_PAGES: usize = 50;

/// The Anthropic API version the engine sends, here as on every request.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Every level OpenRouter accepts when a model has no `supported_efforts` list.
const OPENROUTER_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Discover the models of connection `id`, record them in the model cache and,
/// if it's the active connection, re-project it so the level sent follows the
/// discovered levels. On failure the last good result stays in the cache, and
/// the failure is recorded next to it. A CLI agent picks its own model, so
/// there's nothing to discover.
///
/// Blocking: call it off the UI thread, and outside a tokio runtime.
pub fn discover(id: &str) -> anyhow::Result<()> {
    let roster = connections::load_or_seed();
    let Some(conn) = roster.get(id) else {
        anyhow::bail!("no connection {id}");
    };
    if conn.wire == "cli" {
        return Ok(());
    }
    refresh(conn, &model_cache::cache_path())?;
    if let Err(err) = connections::reproject_if_active(id) {
        tracing::warn!("uncaged: couldn't apply the discovered models: {err}");
    }
    Ok(())
}

/// Discover `conn`'s models and record the outcome in the cache at `cache_path`.
pub(crate) fn refresh(conn: &Connection, cache_path: &std::path::Path) -> anyhow::Result<()> {
    let server = model_cache::server_key(&conn.wire, &conn.base_url);
    let now = model_cache::now();
    match discover_for(conn) {
        Ok(models) => {
            model_cache::modify_at(cache_path, |cache| {
                cache.record_success(&conn.id, &server, models, now)
            })?;
            Ok(())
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

/// How discovery authenticates to the connection's server.
#[derive(Debug, Clone, Copy)]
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
}

impl Fetcher<'_> {
    /// GET `url` as JSON. Refuses a URL on another server than the connection's
    /// own, before anything (the key included) is sent.
    fn get_json(&self, url: &Url) -> anyhow::Result<Value> {
        if !connections::same_server(self.server, url.as_str()) {
            anyhow::bail!(
                "{url} isn't on the connection's server, so it wasn't asked: discovery only \
                 talks to {}",
                self.server
            );
        }
        let request = self.client.get(url.clone());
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
                "the server redirected the model list to another server, which discovery doesn't \
                 follow (HTTP {status})"
            );
        }
        let body = response.text()?;
        if !status.is_success() {
            anyhow::bail!("HTTP {status}: {}", snippet(&body));
        }
        serde_json::from_str(&body)
            .map_err(|err| anyhow::anyhow!("the model list isn't valid JSON ({err})"))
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

/// Whether discovery reads OpenRouter's model fields for this connection: the
/// OpenRouter preset, or any connection to its host.
fn is_openrouter(conn: &Connection) -> bool {
    conn.preset == "openrouter"
        || GateWire::openai_compatible(&conn.base_url) == GateWire::OpenRouter
}

fn discover_for(conn: &Connection) -> anyhow::Result<Vec<ModelInfo>> {
    let server = model_cache::server_key(&conn.wire, &conn.base_url);
    if server.is_empty() {
        anyhow::bail!("the connection has no API endpoint");
    }
    let key = conn.api_key.as_deref().filter(|key| !key.trim().is_empty());
    let anthropic = conn.wire == "anthropic";
    let fetcher = Fetcher {
        client: client()?,
        server: &server,
        auth: if anthropic {
            Auth::Anthropic(key)
        } else {
            Auth::Bearer(key)
        },
    };
    let base = |path: &str| {
        Url::parse(&format!("{server}{path}"))
            .map_err(|err| anyhow::anyhow!("{server} isn't a valid URL ({err})"))
    };
    if anthropic {
        anthropic_models(&fetcher, base("/v1/models")?)
    } else if is_openrouter(conn) {
        openrouter_models(&fetcher, base("/models")?)
    } else {
        let body = fetcher.get_json(&base("/models")?)?;
        Ok(parse_model_ids(&body)
            .into_iter()
            .map(|id| ModelInfo { id, effort: None })
            .collect())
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

/// The `id` of every entry in a `{"data": [...]}` model list.
pub(crate) fn parse_model_ids(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str())
        .map(str::to_string)
        .collect()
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

/// A Claude model's effort from its `capabilities`. `None` when the response
/// doesn't say (no `effort` capability, as on an older API version, or one that
/// lists no levels), so the built-in table applies.
fn anthropic_effort(capabilities: &Value) -> Option<EffortSpec> {
    let capability = &capabilities["effort"];
    if !capability.is_object() {
        return None;
    }
    let thinking_types = supported_keys(&capabilities["thinking"]["types"]);
    if capability["supported"].as_bool() == Some(false) {
        return Some(EffortSpec {
            thinking_types,
            ..Default::default()
        });
    }
    let levels = effort::ordered(&supported_keys(capability));
    if levels.is_empty() {
        return None;
    }
    Some(EffortSpec {
        levels,
        thinking_types,
        ..Default::default()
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
            Some(ModelInfo {
                id: model["id"].as_str()?.to_string(),
                effort: openrouter_effort(model),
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
        return (!reasons).then(EffortSpec::default);
    }
    let mandatory = reasoning["mandatory"].as_bool() == Some(true);
    let listed: Vec<&str> = match reasoning["supported_efforts"].as_array() {
        Some(levels) => levels.iter().filter_map(Value::as_str).collect(),
        None => OPENROUTER_EFFORTS.to_vec(),
    };
    let levels = effort::ordered(&listed)
        .into_iter()
        .filter(|level| !(mandatory && matches!(level.as_str(), "none" | "off")))
        .collect();
    Some(EffortSpec {
        levels,
        default: reasoning["default_effort"]
            .as_str()
            .and_then(effort::normalize),
        mandatory,
        thinking_types: Vec::new(),
    })
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
