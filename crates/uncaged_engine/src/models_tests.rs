use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use serde_json::json;

use super::*;
use crate::catalog;
use crate::model_cache::{ModelCache, load_from, modify_at};

// ── parsers ─────────────────────────────────────────────────────────────────

fn levels(info: &ModelInfo) -> Option<Vec<&str>> {
    info.effort
        .as_ref()
        .map(|spec| spec.levels.iter().map(String::as_str).collect())
}

/// Shaped like Anthropic's `GET /v1/models` (specs/GH46, `shared/models.md`).
fn anthropic_page() -> Value {
    json!({
        "data": [
            {
                "type": "model",
                "id": "claude-opus-4-8",
                "display_name": "Claude Opus 4.8",
                "max_input_tokens": 1000000,
                "max_tokens": 128000,
                "capabilities": {
                    "image_input": {"supported": true},
                    "thinking": {
                        "supported": true,
                        "types": {
                            "enabled": {"supported": false},
                            "adaptive": {"supported": true}
                        }
                    },
                    "effort": {
                        "supported": true,
                        "max": {"supported": true},
                        "low": {"supported": true},
                        "xhigh": {"supported": true},
                        "medium": {"supported": true},
                        "high": {"supported": true}
                    }
                }
            },
            {
                "id": "claude-opus-4-5",
                "capabilities": {
                    "thinking": {"supported": true, "types": {"enabled": {"supported": true}}},
                    "effort": {
                        "supported": true,
                        "low": {"supported": true},
                        "medium": {"supported": true},
                        "high": {"supported": true},
                        "xhigh": {"supported": false},
                        "max": {"supported": false}
                    }
                }
            },
            {
                "id": "claude-haiku-4-5",
                "capabilities": {
                    "thinking": {"supported": true, "types": {"enabled": {"supported": true}}},
                    "effort": {"supported": false}
                }
            },
            {"id": "claude-no-capabilities"},
            {"id": "claude-null-effort", "capabilities": {"effort": null, "thinking": null}},
            {"display_name": "no id, skipped"}
        ],
        "has_more": true,
        "first_id": "claude-opus-4-8",
        "last_id": "claude-null-effort"
    })
}

#[test]
fn anthropic_models_carry_their_effort_levels_and_thinking_types() {
    let (models, next) = parse_anthropic_page(&anthropic_page());
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "claude-opus-4-8",
            "claude-opus-4-5",
            "claude-haiku-4-5",
            "claude-no-capabilities",
            "claude-null-effort"
        ]
    );
    assert_eq!(
        levels(&models[0]),
        Some(vec!["low", "medium", "high", "xhigh", "max"]),
        "listed in the fixed order"
    );
    assert_eq!(
        models[0].effort.as_ref().unwrap().thinking_types,
        ["adaptive"]
    );
    assert_eq!(levels(&models[1]), Some(vec!["low", "medium", "high"]));
    assert_eq!(
        models[1].effort.as_ref().unwrap().thinking_types,
        ["enabled"]
    );
    assert_eq!(
        levels(&models[2]),
        Some(vec![]),
        "the model takes no effort"
    );
    assert_eq!(
        levels(&models[3]),
        None,
        "unknown: the built-in table applies"
    );
    assert_eq!(levels(&models[4]), None);
    assert_eq!(next.as_deref(), Some("claude-null-effort"));
}

#[test]
fn the_last_anthropic_page_has_no_next() {
    let (_, next) = parse_anthropic_page(&json!({"data": [], "has_more": false, "last_id": "x"}));
    assert_eq!(next, None);
    let (models, next) = parse_anthropic_page(&json!({"has_more": null}));
    assert!(models.is_empty());
    assert_eq!(next, None);
}

/// Shaped like OpenRouter's `GET /api/v1/models`.
fn openrouter_page() -> Value {
    json!({
        "data": [
            {
                "id": "openai/gpt-5",
                "supported_parameters": ["reasoning", "max_tokens"],
                "reasoning": {
                    "supported_efforts": ["high", "medium", "low", "minimal"],
                    "default_effort": "Medium",
                    "default_enabled": true,
                    "mandatory": false
                }
            },
            {
                "id": "anthropic/claude-sonnet-4-5",
                "supported_parameters": ["reasoning"],
                "reasoning": {"supported_efforts": null, "default_effort": null, "mandatory": true}
            },
            {
                "id": "deepseek/deepseek-r1",
                "supported_parameters": ["reasoning"],
                "reasoning": {"mandatory": false}
            },
            {"id": "meta-llama/llama-3.3-70b", "supported_parameters": ["max_tokens"], "reasoning": null},
            {"id": "openrouter/auto", "supported_parameters": ["reasoning", "max_tokens"]},
            {"id": "mystery/model"}
        ],
        "total_count": 6,
        "links": {"next": "/api/v1/models?offset=6"}
    })
}

#[test]
fn openrouter_models_carry_their_reasoning_efforts() {
    let (models, next) = parse_openrouter_page(&openrouter_page());
    assert_eq!(models.len(), 6);
    let gpt = models[0].effort.as_ref().unwrap();
    assert_eq!(gpt.levels, ["minimal", "low", "medium", "high"]);
    assert_eq!(gpt.default.as_deref(), Some("medium"));
    assert!(!gpt.mandatory);

    let claude = models[1].effort.as_ref().unwrap();
    assert_eq!(
        claude.levels,
        ["minimal", "low", "medium", "high", "xhigh", "max"],
        "no list means every level, and mandatory reasoning can't be turned off"
    );
    assert!(claude.mandatory);
    assert_eq!(claude.default, None);

    assert_eq!(
        levels(&models[2]),
        Some(vec![
            "none", "minimal", "low", "medium", "high", "xhigh", "max"
        ]),
        "a missing list is the same as null"
    );
    assert_eq!(levels(&models[3]), Some(vec![]), "a non-reasoning model");
    assert_eq!(levels(&models[4]), None, "a router model: unknown");
    assert_eq!(levels(&models[5]), None, "nothing said: unknown");
    assert_eq!(next.as_deref(), Some("/api/v1/models?offset=6"));

    let (_, next) = parse_openrouter_page(&json!({"data": [], "links": {"next": null}}));
    assert_eq!(next, None);
}

#[test]
fn other_servers_list_ids_only() {
    let body = json!({"object": "list", "data": [{"id": "qwen"}, {"id": 7}, {"id": "llama"}]});
    assert_eq!(parse_model_ids(&body), ["qwen", "llama"]);
    assert!(parse_model_ids(&json!({"error": "nope"})).is_empty());
}

// ── against a local server ──────────────────────────────────────────────────

/// One request the fake server received.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    /// `x-api-key` or `authorization`, whichever was sent.
    key: Option<String>,
    anthropic_version: Option<String>,
}

type Answer = (u16, Option<String>, String);
type Handler = Arc<dyn Fn(&str) -> Answer + Send + Sync>;

#[derive(Clone)]
struct Shared {
    seen: Arc<Mutex<Vec<Seen>>>,
    handler: Handler,
}

/// A local HTTP server on its own thread. `handler` gets each request's path
/// and query and returns (status, `Location`, body).
struct FakeServer {
    base_url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeServer {
    fn start(handler: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Self {
        // As the app does at startup: reqwest's clients panic without one. An
        // `Err` means another test installed it already.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let shared = Shared {
            seen: Arc::default(),
            handler: Arc::new(handler),
        };
        let listener =
            std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().fallback(answer).with_state(shared.clone());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let _ = axum::serve(listener, app).await;
            });
        });
        Self {
            base_url: format!("http://{address}"),
            seen: shared.seen,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

async fn answer(
    State(shared): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap, String) {
    let path = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    let header_text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    shared.seen.lock().unwrap().push(Seen {
        path: path.clone(),
        key: header_text("x-api-key").or_else(|| header_text("authorization")),
        anthropic_version: header_text("anthropic-version"),
    });
    let (status, location, body) = (shared.handler)(&path);
    let mut response_headers = HeaderMap::new();
    if let Some(location) = location {
        response_headers.insert(header::LOCATION, HeaderValue::from_str(&location).unwrap());
    }
    (
        StatusCode::from_u16(status).unwrap(),
        response_headers,
        body,
    )
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_cache() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("uncaged-discovery-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("model_cache.json")
}

fn connection(id: &str, preset: &str, base_url: &str, key: Option<&str>) -> Connection {
    let mut conn = Connection::from_preset(catalog::preset_by_id(preset), id.to_string());
    conn.base_url = base_url.to_string();
    conn.api_key = key.map(str::to_string);
    conn
}

fn ok(body: Value) -> Answer {
    (200, None, body.to_string())
}

fn cached_ids(cache: &ModelCache, id: &str, server: &str) -> Vec<String> {
    cache
        .entry(id, server)
        .map(|entry| entry.models.iter().map(|m| m.id.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn anthropic_discovery_follows_every_page_with_the_key_on_its_own_server() {
    let server = FakeServer::start(|path| {
        if path.contains("after_id=claude-b") {
            ok(json!({"data": [{"id": "claude-c"}], "has_more": false, "last_id": "claude-c"}))
        } else {
            ok(json!({
                "data": [
                    {"id": "claude-a", "capabilities": {"effort": {"supported": true, "low": {"supported": true}}}},
                    {"id": "claude-b"}
                ],
                "has_more": true,
                "last_id": "claude-b"
            }))
        }
    });
    let path = temp_cache();
    let conn = connection(
        "anthropic",
        "anthropic",
        &format!("{}/", server.base_url),
        Some("sk-ant-test"),
    );
    refresh(&conn, &path).unwrap();

    let seen = server.seen();
    let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/v1/models?limit=1000",
            "/v1/models?limit=1000&after_id=claude-b"
        ]
    );
    for request in &seen {
        assert_eq!(request.key.as_deref(), Some("sk-ant-test"));
        assert_eq!(request.anthropic_version.as_deref(), Some("2023-06-01"));
    }
    let cache = load_from(&path);
    let key = model_cache::server_key("anthropic", &conn.base_url);
    assert_eq!(
        cached_ids(&cache, "anthropic", &key),
        ["claude-a", "claude-b", "claude-c"]
    );
    assert_eq!(
        cache
            .effort_for("anthropic", "anthropic", &conn.base_url, "claude-a")
            .levels,
        Some(vec!["low".to_string()])
    );
    assert!(cache.entry("anthropic", &key).unwrap().fetched_at.is_some());
}

#[test]
fn openrouter_discovery_reads_reasoning_and_follows_next_on_the_same_server() {
    let server = FakeServer::start(|path| {
        if path.ends_with("offset=1") {
            ok(
                json!({"data": [{"id": "b/model", "reasoning": {"supported_efforts": ["low"], "mandatory": true}}], "links": {"next": null}}),
            )
        } else {
            ok(
                json!({"data": [{"id": "a/model", "supported_parameters": []}], "links": {"next": "/api/v1/models?offset=1"}}),
            )
        }
    });
    let path = temp_cache();
    let base_url = format!("{}/api/v1", server.base_url);
    let conn = connection("openrouter", "openrouter", &base_url, Some("sk-or-test"));
    refresh(&conn, &path).unwrap();

    let seen = server.seen();
    let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(paths, ["/api/v1/models", "/api/v1/models?offset=1"]);
    assert!(
        seen.iter()
            .all(|s| s.key.as_deref() == Some("Bearer sk-or-test"))
    );
    let cache = load_from(&path);
    assert_eq!(
        cache
            .effort_for("openrouter", "openai_compatible", &base_url, "a/model")
            .levels,
        Some(vec![])
    );
    assert_eq!(
        cache
            .effort_for("openrouter", "openai_compatible", &base_url, "b/model")
            .levels,
        Some(vec!["low".to_string()])
    );
}

#[test]
fn a_next_page_on_another_server_never_gets_the_key() {
    let other = FakeServer::start(|_| ok(json!({"data": [{"id": "stolen"}]})));
    let next = format!("{}/api/v1/models?offset=1", other.base_url);
    let server = FakeServer::start(move |_| {
        ok(json!({"data": [{"id": "a/model"}], "links": {"next": next}}))
    });
    let path = temp_cache();
    let base_url = format!("{}/api/v1", server.base_url);
    let conn = connection("openrouter", "openrouter", &base_url, Some("sk-or-secret"));
    let err = refresh(&conn, &path).unwrap_err();
    assert!(
        err.to_string().contains("isn't on the connection's server"),
        "{err}"
    );
    assert!(other.seen().is_empty(), "the other server was never asked");
    let entry = load_from(&path);
    let entry = entry.entry("openrouter", &base_url).unwrap();
    assert!(entry.error.is_some());
}

#[test]
fn a_redirect_to_another_server_is_not_followed_and_the_last_good_result_stays() {
    let other = FakeServer::start(|_| ok(json!({"data": [{"id": "stolen"}]})));
    let target = format!("{}/v1/models", other.base_url);
    let server = FakeServer::start(move |_| (302, Some(target.clone()), String::new()));
    let path = temp_cache();
    let conn = connection(
        "anthropic",
        "anthropic",
        &server.base_url,
        Some("sk-ant-secret"),
    );
    let key = model_cache::server_key("anthropic", &conn.base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "anthropic",
            &key,
            vec![ModelInfo {
                id: "claude-known".into(),
                effort: None,
            }],
            5,
        )
    })
    .unwrap();

    let err = refresh(&conn, &path).unwrap_err();
    assert!(err.to_string().contains("redirected"), "{err}");
    assert!(
        other.seen().is_empty(),
        "the key never left for the other server"
    );
    let cache = load_from(&path);
    let entry = cache.entry("anthropic", &key).unwrap();
    assert_eq!(cached_ids(&cache, "anthropic", &key), ["claude-known"]);
    assert_eq!(entry.fetched_at, Some(5));
    assert!(entry.error.as_ref().unwrap().message.contains("redirected"));
}

#[test]
fn a_redirect_on_the_same_server_is_followed() {
    let server = FakeServer::start(|path| {
        if path.starts_with("/v1/models") {
            (301, Some("/v2/models".to_string()), String::new())
        } else {
            ok(json!({"data": [{"id": "moved"}]}))
        }
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, Some("sk-local"));
    refresh(&conn, &path).unwrap();
    assert_eq!(
        cached_ids(&load_from(&path), "custom", &base_url),
        ["moved"]
    );
}

#[test]
fn other_presets_get_ids_only_and_no_key_when_none_is_set() {
    let server = FakeServer::start(|_| ok(json!({"data": [{"id": "qwen"}, {"id": "llama"}]})));
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("lmstudio", "lmstudio", &base_url, None);
    refresh(&conn, &path).unwrap();
    assert_eq!(server.seen()[0].path, "/v1/models");
    assert_eq!(server.seen()[0].key, None);
    let cache = load_from(&path);
    assert_eq!(cached_ids(&cache, "lmstudio", &base_url), ["qwen", "llama"]);
    assert!(
        cache
            .entry("lmstudio", &base_url)
            .unwrap()
            .models
            .iter()
            .all(|m| m.effort.is_none())
    );
}

#[test]
fn a_failed_refresh_records_why() {
    let server = FakeServer::start(|_| (401, None, r#"{"error":"invalid key"}"#.to_string()));
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("openai", "openai", &base_url, Some("sk-bad"));
    let err = refresh(&conn, &path).unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");
    let cache = load_from(&path);
    let entry = cache.entry("openai", &base_url).unwrap();
    assert!(
        entry
            .error
            .as_ref()
            .unwrap()
            .message
            .contains("invalid key")
    );
    assert_eq!(entry.fetched_at, None);
}
