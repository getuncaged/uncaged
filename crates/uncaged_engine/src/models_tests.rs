use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use serde_json::json;

use super::*;
use crate::catalog;
use crate::model_cache::{ModelCache, load_from, modify_at};

// ── parsers ─────────────────────────────────────────────────────────────────

fn levels(info: &ModelInfo) -> Option<Vec<&str>> {
    info.effort
        .as_ref()
        .and_then(|spec| spec.levels.as_ref())
        .map(|levels| levels.iter().map(String::as_str).collect())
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
                            "adaptive": {"supported": true},
                            "disabled": {"supported": true}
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
            {
                "id": "claude-opus-5-5",
                "capabilities": {
                    "thinking": {
                        "supported": true,
                        "types": {
                            "adaptive": {"supported": true},
                            "disabled": {"supported": false}
                        }
                    },
                    "effort": {
                        "supported": true,
                        "low": {"supported": true},
                        "medium": {"supported": true},
                        "high": {"supported": true},
                        "xhigh": {"supported": true},
                        "max": {"supported": true}
                    }
                }
            },
            {
                "id": "claude-sonnet-4-5",
                "capabilities": {
                    "thinking": {
                        "supported": true,
                        "types": {
                            "enabled": {"supported": true},
                            "disabled": {"supported": true}
                        }
                    },
                    "effort": {"supported": false}
                }
            },
            {
                "id": "claude-no-thinking",
                "capabilities": {
                    "thinking": {"supported": false},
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
            "claude-opus-5-5",
            "claude-sonnet-4-5",
            "claude-no-thinking",
            "claude-no-capabilities",
            "claude-null-effort"
        ]
    );
    let thinking = |info: &ModelInfo| info.effort.as_ref().unwrap().thinking.clone().unwrap();
    let caps = |types: &[&str], takes_effort| ThinkingCaps {
        types: types.iter().map(|t| t.to_string()).collect(),
        takes_effort,
    };

    // Adaptive, and can turn thinking off: its levels, in the fixed order, and Off.
    assert_eq!(
        levels(&models[0]),
        Some(vec!["off", "low", "medium", "high", "xhigh", "max"]),
        "listed in the fixed order"
    );
    assert_eq!(thinking(&models[0]), caps(&["adaptive", "disabled"], true));
    // Budget-only, taking effort too: Low/Medium/High.
    assert_eq!(levels(&models[1]), Some(vec!["low", "medium", "high"]));
    assert_eq!(thinking(&models[1]), caps(&["enabled"], true));
    // Budget-only without effort: Low/Medium/High still, mapped to budgets.
    assert_eq!(levels(&models[2]), Some(vec!["low", "medium", "high"]));
    assert_eq!(thinking(&models[2]), caps(&["enabled"], false));
    // Adaptive, and disabling is a 400: no Off.
    assert_eq!(
        levels(&models[3]),
        Some(vec!["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(thinking(&models[3]), caps(&["adaptive"], true));
    // Budget-only and can turn thinking off: Off too.
    assert_eq!(
        levels(&models[4]),
        Some(vec!["off", "low", "medium", "high"])
    );
    assert_eq!(thinking(&models[4]), caps(&["disabled", "enabled"], false));
    // Doesn't think and takes no effort.
    assert_eq!(
        levels(&models[5]),
        Some(vec![]),
        "the model takes no effort"
    );
    assert_eq!(thinking(&models[5]), caps(&[], false));
    assert_eq!(
        levels(&models[6]),
        None,
        "unknown: the built-in table applies"
    );
    assert_eq!(levels(&models[7]), None);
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
    assert_eq!(
        gpt.levels.clone().unwrap(),
        ["minimal", "low", "medium", "high"]
    );
    assert_eq!(gpt.default.as_deref(), Some("medium"));
    assert!(!gpt.mandatory);

    let claude = models[1].effort.as_ref().unwrap();
    assert_eq!(
        claude.levels.clone().unwrap(),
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
    let ids: Vec<String> = parse_model_ids(&body).into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["qwen", "llama"]);
    assert!(parse_model_ids(&json!({"error": "nope"})).is_empty());
}

// ── against a local server ──────────────────────────────────────────────────

/// One request the fake server received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    /// `x-api-key` or `authorization`, whichever was sent.
    key: Option<String>,
    anthropic_version: Option<String>,
    headers: HeaderMap,
    body: String,
}

type Answer = (u16, Option<String>, String);
type Handler = Arc<dyn Fn(&Seen) -> Answer + Send + Sync>;

#[derive(Clone)]
struct Shared {
    seen: Arc<Mutex<Vec<Seen>>>,
    handler: Handler,
}

/// A local HTTP server on its own thread. `handler` gets each request's path
/// and query and returns (status, `Location`, body). Handlers run on a blocking
/// thread each, so one that sleeps doesn't hold up the next request.
struct FakeServer {
    base_url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeServer {
    fn start(handler: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Self {
        Self::start_with(move |request| handler(&request.path))
    }

    /// [`FakeServer::start`], with the handler seeing the whole request.
    fn start_with(handler: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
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
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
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
    let request = Seen {
        method: method.to_string(),
        path,
        key: header_text("x-api-key").or_else(|| header_text("authorization")),
        anthropic_version: header_text("anthropic-version"),
        headers,
        body,
    };
    shared.seen.lock().unwrap().push(request.clone());
    let handler = shared.handler.clone();
    let (status, location, body) = tokio::task::spawn_blocking(move || handler(&request))
        .await
        .unwrap();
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
                ..Default::default()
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
fn a_relative_redirect_stops_discovery_and_shows_only_the_origin() {
    let server = FakeServer::start(|path| {
        if path.starts_with("/v1/models") {
            (
                301,
                Some("/v2/private?token=hidden#fragment".to_string()),
                String::new(),
            )
        } else {
            ok(json!({"data": [{"id": "moved"}]}))
        }
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, Some("sk-local"));
    let message = refresh(&conn, &path).unwrap_err().to_string();
    assert!(message.contains(&server.base_url));
    assert!(message.contains("301"));
    assert!(!message.contains("private") && !message.contains("hidden"));
    assert_eq!(server.seen().len(), 1);
    let entry = load_from(&path);
    let entry = entry.entry("custom", &base_url).unwrap();
    assert_eq!(entry.error.as_ref().unwrap().message, message);
}

#[test]
fn other_presets_get_ids_only_and_no_key_when_none_is_set() {
    let server = FakeServer::start(|_| ok(json!({"data": [{"id": "qwen"}, {"id": "llama"}]})));
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("together", "together", &base_url, None);
    refresh(&conn, &path).unwrap();
    assert_eq!(server.seen()[0].path, "/v1/models");
    assert_eq!(server.seen()[0].key, None);
    let cache = load_from(&path);
    assert_eq!(cached_ids(&cache, "together", &base_url), ["qwen", "llama"]);
    assert!(
        cache
            .entry("together", &base_url)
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

// ── local servers and proxies (#78): parsers ────────────────────────────────

fn spec(levels: &[&str], default: Option<&str>) -> Option<EffortSpec> {
    Some(EffortSpec {
        levels: Some(levels.iter().map(|level| level.to_string()).collect()),
        default: default.map(str::to_string),
        ..Default::default()
    })
}

#[test]
fn local_servers_own_api_is_the_base_url_without_v1() {
    assert_eq!(
        without_v1("http://localhost:11434/v1"),
        "http://localhost:11434"
    );
    assert_eq!(
        without_v1("http://localhost:11434/v1/"),
        "http://localhost:11434"
    );
    assert_eq!(
        without_v1("http://localhost:11434"),
        "http://localhost:11434"
    );
    assert_eq!(without_v1("http://box:8080/llm/v1"), "http://box:8080/llm");
    assert_eq!(without_v1("http://box:8080/apiv1"), "http://box:8080/apiv1");
    assert_eq!(without_v1("http://box:8080/v1/x"), "http://box:8080/v1/x");
}

/// Shaped like Ollama's `GET /api/tags` (docs/api.md, `api.ListResponse`).
fn ollama_tags() -> Value {
    json!({
        "models": [
            {
                "name": "qwen3:8b",
                "model": "qwen3:8b",
                "modified_at": "2026-11-20T10:00:00Z",
                "size": 5_200_000_000_u64,
                "digest": "abc",
                "details": {"family": "qwen3", "parameter_size": "8.2B"},
                "capabilities": ["completion", "tools", "thinking"]
            },
            {
                "name": "llama3.2:latest",
                "model": "llama3.2:latest",
                "capabilities": ["completion", "tools"]
            },
            {"name": "older:latest"},
            {"name": "", "model": ""},
            {"digest": "no name"}
        ]
    })
}

#[test]
fn ollama_tags_list_each_model_and_whether_it_thinks() {
    let tags = parse_ollama_tags(&ollama_tags()).unwrap();
    assert_eq!(
        tags,
        [
            OllamaTag {
                id: "qwen3:8b".into(),
                thinks: Some(true)
            },
            OllamaTag {
                id: "llama3.2:latest".into(),
                thinks: Some(false)
            },
            OllamaTag {
                id: "older:latest".into(),
                thinks: None
            },
        ]
    );
    assert_eq!(parse_ollama_tags(&json!({"error": "nope"})), None);
    assert_eq!(parse_ollama_tags(&json!({"models": []})), Some(vec![]));
}

#[test]
fn ollama_show_gives_named_levels_and_the_default() {
    // `model.Thinking`: values are booleans or names, default one of them.
    let show = json!({
        "capabilities": ["completion", "thinking"],
        "thinking": {"values": [false, "low", "medium", "high"], "default": "medium"},
        "model_info": {}
    });
    assert_eq!(
        ollama_effort(&show),
        spec(&["none", "low", "medium", "high"], Some("medium"))
    );
}

#[test]
fn an_ollama_model_that_only_toggles_thinking_shows_off_and_medium() {
    let show = json!({"thinking": {"values": [true, false], "default": true}});
    assert_eq!(
        ollama_effort(&show),
        spec(&["none", "medium"], Some("medium"))
    );
    let always = json!({"thinking": {"values": [true], "default": true}});
    assert_eq!(ollama_effort(&always), spec(&["medium"], Some("medium")));
}

#[test]
fn with_named_ollama_levels_true_is_only_the_default() {
    let show = json!({"thinking": {"values": ["low", "high", true], "default": true}});
    assert_eq!(ollama_effort(&show), spec(&["low", "high"], None));
    let unknown_default = json!({"thinking": {"values": ["low"], "default": "ultra"}});
    assert_eq!(ollama_effort(&unknown_default), spec(&["low"], None));
}

#[test]
fn an_ollama_model_without_thinking_takes_no_effort_and_an_older_ollama_is_unknown() {
    let no_thinking = json!({"capabilities": ["completion", "tools"]});
    assert_eq!(ollama_effort(&no_thinking), spec(&[], None));
    let null_thinking = json!({"capabilities": ["completion"], "thinking": null});
    assert_eq!(ollama_effort(&null_thinking), spec(&[], None));
    // Thinks, but this Ollama doesn't describe its levels.
    let older = json!({"capabilities": ["completion", "thinking"]});
    assert_eq!(ollama_effort(&older), None);
    let empty = json!({"capabilities": ["thinking"], "thinking": {"values": [], "default": null}});
    assert_eq!(ollama_effort(&empty), None);
    assert_eq!(ollama_effort(&json!({})), None);
}

/// Shaped like LM Studio's `GET /api/v1/models` (REST API v1 docs).
fn lmstudio_list() -> Value {
    json!({
        "models": [
            {
                "type": "llm",
                "publisher": "openai",
                "key": "openai/gpt-oss-20b",
                "display_name": "gpt-oss 20B",
                "loaded_instances": [],
                "max_context_length": 131072,
                "format": "gguf",
                "capabilities": {
                    "vision": false,
                    "trained_for_tool_use": true,
                    "reasoning": {"allowed_options": ["low", "medium", "high"], "default": "medium"}
                }
            },
            {
                "type": "llm",
                "key": "qwen/qwen3-8b",
                "capabilities": {
                    "trained_for_tool_use": true,
                    "reasoning": {"allowed_options": ["on", "off"], "default": "on"}
                }
            },
            {
                "type": "llm",
                "key": "google/gemma-3-4b",
                "capabilities": {"vision": true, "trained_for_tool_use": false}
            },
            {"type": "embedding", "key": "nomic-embed-text-v1.5"},
            {"type": "llm", "display_name": "no key, skipped"}
        ]
    })
}

#[test]
fn lmstudio_models_carry_their_reasoning_options() {
    let models = parse_lmstudio_models(&lmstudio_list()).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["openai/gpt-oss-20b", "qwen/qwen3-8b", "google/gemma-3-4b"],
        "embedding models aren't offered for chat"
    );
    assert_eq!(
        models[0].effort,
        spec(&["low", "medium", "high"], Some("medium"))
    );
    assert_eq!(
        models[1].effort,
        spec(&["off", "on"], Some("on")),
        "LM Studio's own names, Off first"
    );
    assert_eq!(
        models[2].effort, None,
        "vision and tools but no reasoning field: unknown, not no levels"
    );
    assert_eq!(parse_lmstudio_models(&json!({"data": []})), None);

    let says_none = json!({"models": [{
        "type": "llm",
        "key": "plain",
        "capabilities": {"reasoning": {"allowed_options": []}}
    }]});
    assert_eq!(
        parse_lmstudio_models(&says_none).unwrap()[0].effort,
        spec(&[], None),
        "an empty list is a report of no levels"
    );
}

/// Shaped like llama.cpp's `GET /props` (tools/server/README.md).
fn llamacpp_props(levels: Value) -> Value {
    json!({
        "default_generation_settings": {"n_ctx": 4096, "params": {}},
        "total_slots": 1,
        "model_alias": "qwen3-8b-q4",
        "model_path": "/models/Qwen3-8B-Q4_K_M.gguf",
        "chat_template": "...",
        "chat_template_caps": {
            "supports_tools": true,
            "supports_reasoning_effort": true,
            "reasoning_effort_levels": levels,
            "reasoning_effort_rejected": []
        },
        "modalities": {"vision": false},
        "build_info": "b9000-abcdef",
        "is_sleeping": false
    })
}

#[test]
fn llamacpp_props_give_the_served_model_and_its_template_levels() {
    let props = llamacpp_props(json!(["none", "low", "medium", "high"]));
    assert_eq!(
        parse_llamacpp_props(&props),
        LlamaCppProps {
            alias: Some("qwen3-8b-q4".to_string()),
            levels: Some(vec![
                "none".into(),
                "low".into(),
                "medium".into(),
                "high".into()
            ]),
            context_window: Some(4096),
        }
    );
    assert_eq!(
        parse_llamacpp_props(&llamacpp_props(json!([]))).levels,
        None,
        "a template without levels says nothing"
    );
    assert_eq!(
        parse_llamacpp_props(&json!({"chat_template_caps": {}})),
        LlamaCppProps::default()
    );
    assert_eq!(
        parse_llamacpp_props(&json!({"error": "not found"})),
        LlamaCppProps::default()
    );
}

/// Shaped like LiteLLM's `GET /model_group/info` (`ModelGroupInfo`).
fn litellm_groups() -> Value {
    json!({
        "data": [
            {
                "model_group": "claude-thinking",
                "providers": ["anthropic"],
                "mode": "chat",
                "supports_reasoning": true,
                "supported_reasoning_efforts": ["low", "medium", "high"]
            },
            {
                "model_group": "o-series",
                "providers": ["openai"],
                "supports_reasoning": true,
                "supported_reasoning_efforts": null
            },
            {
                "model_group": "plain",
                "providers": ["openai"],
                "supports_reasoning": false,
                "supported_reasoning_efforts": ["low"]
            }
        ]
    })
}

#[test]
fn litellm_groups_give_levels_only_for_reasoning_models_that_list_them() {
    assert_eq!(
        parse_litellm_model_groups(&litellm_groups()),
        Some(vec![(
            "claude-thinking".to_string(),
            vec!["low".into(), "medium".into(), "high".into()]
        )]),
        "supports_reasoning alone has no levels, and false is LiteLLM's default"
    );
    assert_eq!(parse_litellm_model_groups(&json!({"detail": "x"})), None);
}

#[test]
fn unresolved_models_keep_the_levels_an_earlier_refresh_found() {
    let earlier = CachedDiscovery {
        server: "http://localhost:11434/v1".into(),
        models: vec![
            ModelInfo {
                id: "a".into(),
                effort: spec(&["low"], None),
                ..Default::default()
            },
            ModelInfo {
                id: "b".into(),
                effort: spec(&["high"], None),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let found = Found {
        models: vec![
            ModelInfo {
                id: "a".into(),
                effort: None,
                ..Default::default()
            },
            ModelInfo {
                id: "b".into(),
                effort: None,
                ..Default::default()
            },
            ModelInfo {
                id: "c".into(),
                effort: None,
                ..Default::default()
            },
        ],
        unresolved: vec!["a".into(), "c".into()],
        router: Some(false),
        ..Default::default()
    };
    let models = keep_earlier(found, Some(&earlier));
    assert_eq!(models[0].effort, spec(&["low"], None), "unresolved: kept");
    assert_eq!(models[1].effort, None, "answered \"unknown\": not kept");
    assert_eq!(models[2].effort, None, "nothing earlier");
}

// ── local servers and proxies (#78): against a local server ─────────────────

/// Limits small enough for tests.
const FAST: Limits = Limits {
    probe_timeout: Duration::from_millis(300),
    max_model_probes: 32,
    model_probe_budget: Duration::from_secs(5),
};

fn ollama_server() -> FakeServer {
    FakeServer::start_with(|request| match request.path.as_str() {
        "/api/tags" => ok(ollama_tags()),
        "/api/show" if request.body.contains("qwen3:8b") => ok(json!({
            "capabilities": ["completion", "thinking"],
            "thinking": {"values": [false, "low", "medium", "high"], "default": "medium"}
        })),
        "/api/show" => ok(json!({"capabilities": ["completion"]})),
        _ => (404, None, "404 page not found".into()),
    })
}

fn show_requests(server: &FakeServer) -> Vec<Seen> {
    server
        .seen()
        .into_iter()
        .filter(|seen| seen.path == "/api/show")
        .collect()
}

fn discovered(path: &Path, id: &str, base_url: &str, model: &str) -> Option<EffortSpec> {
    let cache = load_from(path);
    let server = model_cache::server_key("openai_compatible", base_url);
    cache
        .entry(id, &server)
        .and_then(|entry| entry.models.iter().find(|m| m.id == model).cloned())
        .and_then(|model| model.effort)
}

#[test]
fn ollama_discovery_reads_tags_then_shows_each_model_that_may_think() {
    for suffix in ["/v1", "", "/v1/"] {
        let server = ollama_server();
        let path = temp_cache();
        let base_url = format!("{}{suffix}", server.base_url);
        let conn = connection("ollama", "ollama", &base_url, None);
        refresh_with(&conn, &path, FAST).unwrap();

        let seen = server.seen();
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].path, "/api/tags", "base {base_url}");
        let shows = show_requests(&server);
        let asked: Vec<Value> = shows
            .iter()
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect();
        assert_eq!(
            asked,
            [
                json!({"model": "qwen3:8b"}),
                json!({"model": "older:latest"})
            ],
            "llama3.2's tags say it doesn't think, so it isn't asked"
        );
        assert!(shows.iter().all(|s| s.method == "POST" && s.key.is_none()));
        assert_eq!(
            discovered(&path, "ollama", &base_url, "qwen3:8b"),
            spec(&["none", "low", "medium", "high"], Some("medium"))
        );
        assert_eq!(
            discovered(&path, "ollama", &base_url, "llama3.2:latest"),
            spec(&[], None)
        );
        assert_eq!(
            discovered(&path, "ollama", &base_url, "older:latest"),
            spec(&[], None)
        );
    }
}

#[test]
fn ollama_show_calls_stop_at_the_cap_and_the_rest_keep_earlier_levels() {
    let server = FakeServer::start_with(|request| match request.path.as_str() {
        "/api/tags" => ok(json!({"models": [
            {"model": "m1"}, {"model": "m2"}, {"model": "m3"}, {"model": "m4"}
        ]})),
        "/api/show" => ok(json!({"thinking": {"values": ["high"], "default": "high"}})),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("ollama", "ollama", &base_url, None);
    let key = model_cache::server_key(&conn.wire, &base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "ollama",
            &key,
            vec![ModelInfo {
                id: "m4".into(),
                effort: spec(&["low"], None),
                ..Default::default()
            }],
            5,
        )
    })
    .unwrap();

    let limits = Limits {
        max_model_probes: 2,
        ..FAST
    };
    refresh_with(&conn, &path, limits).unwrap();
    assert_eq!(show_requests(&server).len(), 2, "capped");
    assert_eq!(
        discovered(&path, "ollama", &base_url, "m1"),
        spec(&["high"], Some("high"))
    );
    assert_eq!(discovered(&path, "ollama", &base_url, "m3"), None);
    assert_eq!(
        discovered(&path, "ollama", &base_url, "m4"),
        spec(&["low"], None),
        "past the cap, the earlier levels stay"
    );
    assert_eq!(
        cached_ids(&load_from(&path), "ollama", &key),
        ["m1", "m2", "m3", "m4"]
    );
}

#[test]
fn a_slow_ollama_show_times_out_and_keeps_earlier_levels() {
    let server = FakeServer::start_with(|request| match request.path.as_str() {
        "/api/tags" => ok(json!({"models": [{"model": "slow"}, {"model": "quick"}]})),
        "/api/show" if request.body.contains("slow") => {
            std::thread::sleep(Duration::from_secs(3));
            ok(json!({"thinking": {"values": ["max"], "default": "max"}}))
        }
        "/api/show" => ok(json!({"thinking": {"values": ["low"], "default": "low"}})),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("ollama", "ollama", &base_url, None);
    let key = model_cache::server_key(&conn.wire, &base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "ollama",
            &key,
            vec![ModelInfo {
                id: "slow".into(),
                effort: spec(&["medium"], None),
                ..Default::default()
            }],
            5,
        )
    })
    .unwrap();

    let started = Instant::now();
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the slow probe was cut off: {:?}",
        started.elapsed()
    );
    assert_eq!(
        discovered(&path, "ollama", &base_url, "slow"),
        spec(&["medium"], None)
    );
    assert_eq!(
        discovered(&path, "ollama", &base_url, "quick"),
        spec(&["low"], Some("low"))
    );
}

#[test]
fn ollama_show_calls_stop_when_their_time_budget_is_spent() {
    let server = FakeServer::start_with(|request| match request.path.as_str() {
        "/api/tags" => ok(json!({"models": [
            {"model": "m1"}, {"model": "m2"}, {"model": "m3"}, {"model": "m4"}, {"model": "m5"}
        ]})),
        "/api/show" => {
            std::thread::sleep(Duration::from_secs(2));
            ok(json!({}))
        }
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("ollama", "ollama", &base_url, None);
    let limits = Limits {
        probe_timeout: Duration::from_millis(200),
        max_model_probes: 32,
        model_probe_budget: Duration::from_millis(300),
    };
    let started = Instant::now();
    refresh_with(&conn, &path, limits).unwrap();
    let asked = show_requests(&server).len();
    assert!((1..=2).contains(&asked), "{asked} /api/show calls");
    assert!(started.elapsed() < Duration::from_secs(2));
    let key = model_cache::server_key(&conn.wire, &base_url);
    assert_eq!(
        cached_ids(&load_from(&path), "ollama", &key),
        ["m1", "m2", "m3", "m4", "m5"],
        "every model is still listed"
    );
}

#[test]
fn an_ollama_without_api_tags_falls_back_to_the_openai_list() {
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "qwen3:8b"}]})),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("ollama", "ollama", &base_url, None);
    let key = model_cache::server_key(&conn.wire, &base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "ollama",
            &key,
            vec![ModelInfo {
                id: "qwen3:8b".into(),
                effort: spec(&["low", "high"], None),
                ..Default::default()
            }],
            5,
        )
    })
    .unwrap();
    refresh_with(&conn, &path, FAST).unwrap();
    let paths: Vec<String> = server.seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, ["/api/tags", "/v1/models"]);
    assert_eq!(
        discovered(&path, "ollama", &base_url, "qwen3:8b"),
        spec(&["low", "high"], None),
        "the levels /api/show found earlier stay"
    );
}

#[test]
fn a_stopped_ollama_fails_the_refresh_and_keeps_the_last_good_result() {
    let server = FakeServer::start(|_| (503, None, "starting".into()));
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("ollama", "ollama", &base_url, None);
    let key = model_cache::server_key(&conn.wire, &base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "ollama",
            &key,
            vec![ModelInfo {
                id: "qwen3:8b".into(),
                effort: spec(&["low"], None),
                ..Default::default()
            }],
            5,
        )
    })
    .unwrap();
    let err = refresh_with(&conn, &path, FAST).unwrap_err();
    assert!(err.to_string().contains("503"), "{err}");
    let cache = load_from(&path);
    let entry = cache.entry("ollama", &key).unwrap();
    assert_eq!(entry.fetched_at, Some(5));
    assert_eq!(
        discovered(&path, "ollama", &base_url, "qwen3:8b"),
        spec(&["low"], None)
    );
}

#[test]
fn lmstudio_discovery_reads_its_own_model_list() {
    for suffix in ["/v1", ""] {
        let server = FakeServer::start(|path| match path {
            "/api/v1/models" => ok(lmstudio_list()),
            _ => (404, None, String::new()),
        });
        let path = temp_cache();
        let base_url = format!("{}{suffix}", server.base_url);
        let conn = connection("lmstudio", "lmstudio", &base_url, None);
        refresh_with(&conn, &path, FAST).unwrap();
        let paths: Vec<String> = server.seen().into_iter().map(|s| s.path).collect();
        assert_eq!(paths, ["/api/v1/models"], "base {base_url}");
        assert_eq!(server.seen()[0].key, None);
        assert_eq!(
            discovered(&path, "lmstudio", &base_url, "openai/gpt-oss-20b"),
            spec(&["low", "medium", "high"], Some("medium"))
        );
        assert_eq!(
            discovered(&path, "lmstudio", &base_url, "qwen/qwen3-8b"),
            spec(&["off", "on"], Some("on"))
        );
        let key = model_cache::server_key(&conn.wire, &base_url);
        assert!(
            !cached_ids(&load_from(&path), "lmstudio", &key)
                .contains(&"nomic-embed-text-v1.5".to_string())
        );
    }
}

#[test]
fn an_older_lmstudio_falls_back_to_the_openai_list() {
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "qwen/qwen3-8b"}]})),
        _ => (
            200,
            None,
            json!({"error": "Unexpected endpoint"}).to_string(),
        ),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("lmstudio", "lmstudio", &base_url, None);
    refresh_with(&conn, &path, FAST).unwrap();
    let key = model_cache::server_key(&conn.wire, &base_url);
    assert_eq!(
        cached_ids(&load_from(&path), "lmstudio", &key),
        ["qwen/qwen3-8b"]
    );
}

#[test]
fn custom_discovery_reads_llamacpp_props_then_litellm_groups() {
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [
            {"id": "qwen3-8b-q4"}, {"id": "claude-thinking"}, {"id": "plain"}
        ]})),
        "/props" => ok(llamacpp_props(json!(["none", "low", "medium", "high"]))),
        "/model_group/info" => ok(json!({"data": [
            {"model_group": "claude-thinking", "supports_reasoning": true,
             "supported_reasoning_efforts": ["low", "high"]},
            {"model_group": "qwen3-8b-q4", "supports_reasoning": true,
             "supported_reasoning_efforts": ["max"]}
        ]})),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, Some("sk-proxy"));
    refresh_with(&conn, &path, FAST).unwrap();

    let seen = server.seen();
    let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/v1/models",
            "/props",
            "/v1/model_group/info",
            "/model_group/info"
        ],
        "llama.cpp without /v1; LiteLLM as is, then at its root"
    );
    assert!(
        seen.iter()
            .all(|s| s.key.as_deref() == Some("Bearer sk-proxy"))
    );
    assert_eq!(
        discovered(&path, "custom", &base_url, "qwen3-8b-q4"),
        spec(&["none", "low", "medium", "high"], None),
        "LiteLLM doesn't overwrite what llama.cpp said"
    );
    assert_eq!(
        discovered(&path, "custom", &base_url, "claude-thinking"),
        spec(&["low", "high"], None)
    );
    assert_eq!(discovered(&path, "custom", &base_url, "plain"), None);
    assert!(
        load_from(&path).is_router(&model_cache::server_key("openai_compatible", &base_url)),
        "LiteLLM answered, so the server is a router"
    );
}

#[test]
fn litellm_at_a_root_base_url_is_asked_once() {
    let server = FakeServer::start(|path| match path {
        "/models" => ok(json!({"data": [{"id": "claude-thinking"}]})),
        "/model_group/info" => ok(litellm_groups()),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let conn = connection("custom", "custom", &server.base_url, None);
    refresh_with(&conn, &path, FAST).unwrap();
    let paths: Vec<String> = server.seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, ["/models", "/props", "/model_group/info"]);
    assert_eq!(
        discovered(&path, "custom", &server.base_url, "claude-thinking"),
        spec(&["low", "medium", "high"], None)
    );
}

#[test]
fn a_router_stays_a_router_when_a_later_probe_is_inconclusive() {
    // What /model_group/info does on each refresh.
    const ANSWERS: u32 = 0;
    const TIMES_OUT: u32 = 1;
    const BUSY: u32 = 2;
    const NOT_FOUND: u32 = 3;
    const REDIRECT: u32 = 4;
    let mode = Arc::new(AtomicU32::new(ANSWERS));
    let server_mode = mode.clone();
    let server = FakeServer::start(move |path| match path {
        "/models" => ok(json!({"data": [{"id": "claude-thinking"}]})),
        "/model_group/info" => match server_mode.load(Ordering::SeqCst) {
            ANSWERS => ok(litellm_groups()),
            TIMES_OUT => {
                std::thread::sleep(Duration::from_secs(2));
                ok(litellm_groups())
            }
            BUSY => (503, None, "busy".into()),
            REDIRECT => (302, Some("/moved".into()), String::new()),
            _ => (404, None, String::new()),
        },
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let conn = connection("custom", "custom", &server.base_url, None);
    let key = model_cache::server_key(&conn.wire, &server.base_url);

    refresh_with(&conn, &path, FAST).unwrap();
    assert!(load_from(&path).is_router(&key));

    mode.store(TIMES_OUT, Ordering::SeqCst);
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(
        load_from(&path).is_router(&key),
        "a timed-out probe says nothing, so the server stays a router"
    );

    mode.store(BUSY, Ordering::SeqCst);
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(load_from(&path).is_router(&key), "nor does a 503");

    mode.store(REDIRECT, Ordering::SeqCst);
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(
        load_from(&path).is_router(&key),
        "a redirect gives no answer"
    );

    mode.store(NOT_FOUND, Ordering::SeqCst);
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(
        !load_from(&path).is_router(&key),
        "a 404 is the server saying it isn't one"
    );
}

#[test]
fn a_redirected_props_probe_keeps_the_last_known_window() {
    let calls = AtomicU32::new(0);
    let server = FakeServer::start(move |path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "m"}]})),
        "/props" if calls.fetch_add(1, Ordering::SeqCst) == 0 => {
            ok(json!({"default_generation_settings": {"n_ctx": 8192}}))
        }
        "/props" => (307, Some("/moved".into()), String::new()),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let conn = connection("custom", "custom", &format!("{}/v1", server.base_url), None);
    for _ in 0..2 {
        refresh_with(&conn, &path, FAST).unwrap();
        assert_eq!(window_of(&path, &conn, "m"), Some(8192));
    }
    assert!(!server.seen().iter().any(|s| s.path == "/moved"));
}

#[test]
fn failing_best_effort_probes_keep_the_ids_and_the_earlier_levels() {
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "local-gguf"}, {"id": "other"}]})),
        "/props" => (500, None, "boom".into()),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, None);
    let key = model_cache::server_key(&conn.wire, &base_url);
    modify_at(&path, |cache| {
        cache.record_success(
            "custom",
            &key,
            vec![ModelInfo {
                id: "local-gguf".into(),
                effort: spec(&["low", "high"], None),
                ..Default::default()
            }],
            5,
        )
    })
    .unwrap();
    refresh_with(&conn, &path, FAST).unwrap();
    let cache = load_from(&path);
    let entry = cache.entry("custom", &key).unwrap();
    assert!(entry.error.is_none(), "best-effort probes fail quietly");
    assert_ne!(entry.fetched_at, Some(5));
    assert_eq!(cached_ids(&cache, "custom", &key), ["local-gguf", "other"]);
    assert_eq!(
        discovered(&path, "custom", &base_url, "local-gguf"),
        spec(&["low", "high"], None)
    );
}

#[test]
fn a_slow_best_effort_probe_is_cut_off() {
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "m"}]})),
        "/props" => {
            std::thread::sleep(Duration::from_secs(3));
            ok(llamacpp_props(json!(["low"])))
        }
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, None);
    let started = Instant::now();
    refresh_with(&conn, &path, FAST).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(discovered(&path, "custom", &base_url, "m"), None);
}

#[test]
fn other_presets_get_no_local_probes() {
    let server = FakeServer::start(|_| ok(json!({"data": [{"id": "llama-3.3-70b"}]})));
    let path = temp_cache();
    let base_url = format!("{}/openai/v1", server.base_url);
    let conn = connection("groq", "groq", &base_url, Some("gsk-test"));
    refresh_with(&conn, &path, FAST).unwrap();
    let paths: Vec<String> = server.seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, ["/openai/v1/models"]);
}

#[test]
fn no_local_probe_follows_a_redirect_to_another_server() {
    // (preset, the path that redirects away)
    let cases = [
        ("ollama", "/api/tags"),
        ("ollama", "/api/show"),
        ("lmstudio", "/api/v1/models"),
        ("custom", "/props"),
        ("custom", "/v1/model_group/info"),
        ("custom", "/model_group/info"),
    ];
    for (preset, away) in cases {
        let other = FakeServer::start(|_| ok(json!({"models": [], "data": []})));
        let target = format!("{}/stolen", other.base_url);
        let server = FakeServer::start(move |path| {
            if path == away {
                return (302, Some(target.clone()), String::new());
            }
            match path {
                "/v1/models" => ok(json!({"data": [{"id": "m"}]})),
                "/api/tags" => ok(json!({"models": [{"model": "m"}]})),
                _ => (404, None, String::new()),
            }
        });
        let path = temp_cache();
        let base_url = format!("{}/v1", server.base_url);
        let conn = connection(preset, preset, &base_url, Some("sk-local-secret"));
        let result = refresh_with(&conn, &path, FAST);
        assert!(
            server.seen().iter().any(|s| s.path == away),
            "{preset}: {away} was asked"
        );
        assert!(
            other.seen().is_empty(),
            "{preset}: a redirect from {away} took nothing to the other server"
        );
        if matches!(away, "/api/tags" | "/api/v1/models") {
            assert!(result.unwrap_err().to_string().contains("redirected"));
            assert_eq!(server.seen().len(), 1);
            continue;
        }
        if away == "/v1/model_group/info" {
            // The preconfigured LiteLLM root is independent of the Location.
            assert!(server.seen().iter().any(|s| s.path == "/model_group/info"));
        }
        // Optional metadata probes cannot invalidate a successful model list.
        result.unwrap();
        let key = model_cache::server_key("openai_compatible", &base_url);
        assert_eq!(
            cached_ids(&load_from(&path), preset, &key),
            ["m"],
            "{preset}: discovery still lists the model"
        );
    }
}

#[test]
fn only_a_refresh_clears_the_endpoints_rejections_and_only_when_it_succeeds() {
    use crate::rejections::{self, RejectedItem, Rejection, Target};
    let server = FakeServer::start(|path| match path {
        "/v1/models" => ok(json!({"data": [{"id": "m"}]})),
        _ => (404, None, String::new()),
    });
    let path = temp_cache();
    let base_url = format!("{}/v1", server.base_url);
    let conn = connection("custom", "custom", &base_url, None);
    let endpoint = rejections::endpoint_key("openai_compatible", &base_url);
    let at = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model: "m",
    };
    let item = RejectedItem::EffortField {
        path: "reasoning_effort".into(),
    };
    modify_at(&path, |cache| {
        cache.record(Rejection::new(at, item.clone()))
    })
    .unwrap();

    // Background discovery and the picker's first open keep it.
    refresh_with(&conn, &path, FAST).unwrap();
    assert_eq!(load_from(&path).rejections_for(at).count(), 1);
    assert!(!load_from(&path).is_router(&model_cache::server_key("openai_compatible", &base_url)));

    // A failed Refresh models keeps it.
    let down = connection("custom", "custom", "http://127.0.0.1:9/v1", None);
    let down_endpoint = rejections::endpoint_key("openai_compatible", "http://127.0.0.1:9/v1");
    let down_at = Target {
        endpoint: &down_endpoint,
        ..at
    };
    modify_at(&path, |cache| {
        cache.record(Rejection::new(down_at, item.clone()))
    })
    .unwrap();
    assert!(refresh_and_clear(&down, &path).is_err());
    assert_eq!(load_from(&path).rejections_for(down_at).count(), 1);

    // A successful one clears that endpoint's records, and only those.
    refresh_and_clear(&conn, &path).unwrap();
    let cache = load_from(&path);
    assert_eq!(cache.rejections_for(at).count(), 0);
    assert_eq!(cache.rejections_for(down_at).count(), 1);
}

#[test]
fn a_partial_anthropic_report_keeps_its_thinking_types() {
    // GH100 product invariant 3: thinking types without `capabilities.effort`
    // still decide the shapes; the levels are left to the built-in table.
    let page = json!({"data": [
        {"id": "claude-adaptive-no-effort", "capabilities": {"thinking": {"supported": true, "types": {
            "adaptive": {"supported": true}, "disabled": {"supported": true}
        }}}},
        {"id": "claude-budget-no-effort", "capabilities": {"thinking": {"supported": true, "types": {
            "enabled": {"supported": true}
        }}}},
    ]});
    let (models, _) = parse_anthropic_page(&page);
    let adaptive = models[0].effort.as_ref().unwrap();
    assert_eq!(adaptive.levels, None, "the table applies");
    assert_eq!(
        adaptive.thinking.as_ref().unwrap().types,
        ["adaptive", "disabled"]
    );
    // A budget-only report is unchanged: its budgets' levels.
    assert_eq!(levels(&models[1]), Some(vec!["low", "medium", "high"]));
}

#[test]
fn unknown_levels_stay_off_the_file_so_an_older_build_still_reads_it() {
    // GH100 #109: an older build's `EffortSpec` reads a missing `levels` as
    // none, but `null` would fail and drop the whole cache.
    #[derive(serde::Deserialize)]
    struct OlderSpec {
        #[serde(default)]
        #[allow(dead_code)]
        levels: Vec<String>,
    }
    #[derive(serde::Deserialize)]
    struct OlderInfo {
        id: String,
        #[serde(default)]
        effort: Option<OlderSpec>,
    }
    let models = vec![
        ModelInfo {
            id: "partial".into(),
            effort: Some(EffortSpec {
                thinking: Some(ThinkingCaps {
                    types: vec!["adaptive".into()],
                    takes_effort: false,
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        ModelInfo {
            id: "listed".into(),
            effort: Some(EffortSpec {
                levels: Some(vec!["low".into(), "high".into()]),
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    let written = serde_json::to_value(&models).unwrap();
    assert!(written[0]["effort"].get("levels").is_none(), "{written}");
    let older: Vec<OlderInfo> = serde_json::from_value(written.clone()).unwrap();
    let ids: Vec<&str> = older.iter().map(|info| info.id.as_str()).collect();
    assert_eq!(ids, ["partial", "listed"]);
    assert!(older.iter().all(|info| info.effort.is_some()));
    // And it reads back the same here.
    let back: Vec<ModelInfo> = serde_json::from_value(written).unwrap();
    assert_eq!(back, models);
    // An older cache's `levels: []` still means no levels.
    let older_none: ModelInfo =
        serde_json::from_value(json!({"id": "m", "effort": {"levels": []}})).unwrap();
    assert_eq!(older_none.effort.unwrap().levels, Some(Vec::new()));
}

// ── context windows (#139) ──────────────────────────────────────────────────

fn windows(models: &[ModelInfo]) -> Vec<(&str, Option<u32>, Option<u32>)> {
    models
        .iter()
        .map(|model| (model.id.as_str(), model.context_window, model.max_output))
        .collect()
}

#[test]
fn hosted_lists_give_their_limits_and_an_unknown_one_is_left_out() {
    let (models, _) = parse_anthropic_page(&json!({"data": [
        {"id": "known", "max_input_tokens": 1_000_000, "max_tokens": 128_000},
        {"id": "zero", "max_input_tokens": 0, "max_tokens": 0},
        {"id": "null", "max_input_tokens": null, "max_tokens": null},
        {"id": "missing"},
    ]}));
    assert_eq!(
        windows(&models),
        [
            ("known", Some(1_000_000), Some(128_000)),
            ("zero", None, None),
            ("null", None, None),
            ("missing", None, None),
        ]
    );
    // The provider's own window counts, not the model's larger one.
    let (models, _) = parse_openrouter_page(&json!({"data": [
        {"id": "a/both", "context_length": 200_000,
         "top_provider": {"context_length": 131_072, "max_completion_tokens": 16_384}},
        {"id": "a/model-only", "context_length": 32_768,
         "top_provider": {"context_length": null, "max_completion_tokens": null}},
        {"id": "a/neither"},
        {"id": "a/odd", "context_length": -5, "top_provider": {"context_length": "big"}},
    ]}));
    assert_eq!(
        windows(&models),
        [
            ("a/both", Some(131_072), Some(16_384)),
            ("a/model-only", None, None),
            ("a/neither", None, None),
            ("a/odd", None, None),
        ]
    );
    // vLLM adds what it serves. Other fields in a list aren't that.
    let models = parse_model_ids(&json!({"data": [
        {"id": "vllm", "max_model_len": 40_960},
        {"id": "llamacpp", "meta": {"n_ctx_train": 131_072}},
        {"id": "other", "context_window": 8192, "max_context_length": 9000},
    ]}));
    assert_eq!(
        windows(&models),
        [
            ("vllm", Some(40_960), None),
            ("llamacpp", None, None),
            ("other", None, None),
        ]
    );
}

#[test]
fn lm_studios_window_is_the_smallest_loaded_and_never_the_models_maximum() {
    let models = parse_lmstudio_models(&json!({"models": [
        {"type": "llm", "key": "two", "max_context_length": 262_144, "loaded_instances": [
            {"id": "two", "config": {"context_length": 16_384}},
            {"id": "two:2", "config": {"context_length": 4096}}
        ]},
        {"type": "llm", "key": "unloaded", "max_context_length": 131_072, "loaded_instances": []},
    ]}))
    .unwrap();
    assert_eq!(
        windows(&models),
        [("two", Some(4096), None), ("unloaded", None, None)]
    );
}

fn window_of(path: &Path, conn: &Connection, model: &str) -> Option<u32> {
    load_from(path)
        .limits_reported(&conn.id, &conn.wire, &conn.base_url, model)
        .context_window
}

/// An Ollama with `qwen` and `llama` whose `/api/ps` answers what's in the cell.
fn ollama_running(running: Arc<Mutex<Option<Value>>>) -> FakeServer {
    FakeServer::start(move |path| match path {
        "/api/tags" => ok(json!({"models": [{"model": "qwen"}, {"model": "llama"}]})),
        "/api/show" => ok(json!({"model_info": {"qwen3.context_length": 262_144}})),
        "/api/ps" => match running.lock().unwrap().clone() {
            Some(models) => ok(json!({"models": models})),
            None => (500, None, String::new()),
        },
        _ => (404, None, String::new()),
    })
}

#[test]
fn a_redirect_during_a_window_check_does_not_change_the_cache() {
    for (preset, route) in [("ollama", "/api/ps"), ("lmstudio", "/api/v1/models")] {
        let server = FakeServer::start(|_| (302, Some("/moved".into()), String::new()));
        let path = temp_cache();
        let conn = connection(preset, preset, &format!("{}/v1", server.base_url), None);
        let key = model_cache::server_key(&conn.wire, &conn.base_url);
        modify_at(&path, |cache| {
            cache.record_success(
                preset,
                &key,
                vec![ModelInfo {
                    id: "m".into(),
                    context_window: Some(8192),
                    ..Default::default()
                }],
                5,
            )
        })
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let err = refresh_windows_at(&conn, &path).unwrap_err();
        assert!(err.to_string().contains("redirected"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let paths: Vec<_> = server.seen().into_iter().map(|r| r.path).collect();
        assert_eq!(paths, [route]);
    }
}

#[test]
fn ollamas_window_is_known_once_loaded_and_kept_while_it_cant_say() {
    let running = Arc::new(Mutex::new(Some(json!([]))));
    let server = ollama_running(running.clone());
    let path = temp_cache();
    let conn = connection("o", "ollama", &format!("{}/v1", server.base_url), None);
    refresh_with(&conn, &path, FAST).unwrap();
    assert_eq!(window_of(&path, &conn, "qwen"), None, "not its maximum");
    assert!(!refresh_windows_at(&conn, &path).unwrap());

    // The first reply loads it.
    let load = |window: u32| {
        *running.lock().unwrap() = Some(json!([{"name": "qwen", "context_length": window}]));
    };
    load(32_768);
    assert!(refresh_windows_at(&conn, &path).unwrap());
    assert_eq!(window_of(&path, &conn, "qwen"), Some(32_768));
    assert_eq!(window_of(&path, &conn, "llama"), None);
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert!(!refresh_windows_at(&conn, &path).unwrap());
    let unchanged = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(unchanged, written, "nothing new isn't written");

    // Unloaded, or failing: the last size it ran with. Loaded again with another
    // one: that.
    for silent in [Some(json!([])), None] {
        *running.lock().unwrap() = silent;
        refresh_with(&conn, &path, FAST).unwrap();
        assert_eq!(window_of(&path, &conn, "qwen"), Some(32_768));
    }
    load(4096);
    refresh_with(&conn, &path, FAST).unwrap();
    assert_eq!(window_of(&path, &conn, "qwen"), Some(4096));
}

#[test]
fn an_older_answer_never_replaces_a_newer_one() {
    let checks = Arc::new(AtomicU32::new(0));
    let server = FakeServer::start({
        let checks = checks.clone();
        move |path| match path {
            "/api/tags" => ok(json!({"models": [{"model": "qwen"}]})),
            "/api/ps" => {
                // The second is slow to arrive, and reloaded with less by the third.
                let window = match checks.fetch_add(1, Ordering::SeqCst) {
                    0 => return ok(json!({"models": []})),
                    1 => {
                        std::thread::sleep(Duration::from_millis(200));
                        65_536
                    }
                    2.. => 4096,
                };
                ok(json!({"models": [{"name": "qwen", "context_length": window}]}))
            }
            _ => (404, None, String::new()),
        }
    });
    let path = temp_cache();
    let conn = connection("race", "ollama", &format!("{}/v1", server.base_url), None);
    refresh_with(&conn, &path, FAST).unwrap();
    std::thread::scope(|scope| {
        let check = scope.spawn(|| refresh_windows_at(&conn, &path).unwrap());
        while checks.load(Ordering::SeqCst) < 2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        refresh_with(&conn, &path, FAST).unwrap();
        assert!(check.join().unwrap());
    });
    assert_eq!(window_of(&path, &conn, "qwen"), Some(4096));
}

#[test]
fn a_model_loaded_twice_has_its_smallest_window_and_doesnt_keep_changing() {
    let running = Arc::new(Mutex::new(Some(json!([
        {"name": "qwen", "context_length": 4096},
        {"name": "qwen", "context_length": 32_768},
    ]))));
    let server = ollama_running(running);
    let path = temp_cache();
    let conn = connection("twice", "ollama", &format!("{}/v1", server.base_url), None);
    refresh_with(&conn, &path, FAST).unwrap();
    assert_eq!(window_of(&path, &conn, "qwen"), Some(4096));
    assert!(!refresh_windows_at(&conn, &path).unwrap());
    assert_eq!(window_of(&path, &conn, "qwen"), Some(4096));
}

#[test]
fn windows_are_asked_again_only_of_servers_that_load_models() {
    let server = FakeServer::start(|_| ok(json!({"data": [{"id": "m", "max_model_len": 9}]})));
    let path = temp_cache();
    for preset in ["custom", "openai", "openrouter"] {
        let conn = connection(preset, preset, &server.base_url, None);
        assert!(!windows_need_loading(preset));
        assert!(!refresh_windows_at(&conn, &path).unwrap());
    }
    assert!(server.seen().is_empty());
}

#[test]
fn a_custom_servers_window_is_llamacpps_or_vllms_and_never_litellms() {
    let refreshed = |props: Answer, groups: Answer, list: Value| {
        let server = FakeServer::start(move |path| match path {
            "/v1/models" => ok(list.clone()),
            "/props" => props.clone(),
            "/v1/model_group/info" | "/model_group/info" => groups.clone(),
            _ => (404, None, String::new()),
        });
        let path = temp_cache();
        let conn = connection("c", "custom", &format!("{}/v1", server.base_url), None);
        refresh_with(&conn, &path, FAST).unwrap();
        window_of(&path, &conn, "m")
    };
    let none = || (404, None, String::new());
    let props = |alias: &str, n_ctx: u32| {
        ok(json!({"model_alias": alias, "default_generation_settings": {"n_ctx": n_ctx}}))
    };
    let one = || json!({"data": [{"id": "m"}]});
    assert_eq!(refreshed(props("m", 8192), none(), one()), Some(8192));
    // Without reasoning levels to go with it, and by the only model's place.
    assert_eq!(refreshed(props("", 8192), none(), one()), Some(8192));
    assert_eq!(refreshed(props("m", 0), none(), one()), None);
    // It describes one model: not this one.
    let two = json!({"data": [{"id": "m"}, {"id": "n"}]});
    assert_eq!(refreshed(props("n", 8192), none(), two), None);
    let vllm = json!({"data": [{"id": "m", "max_model_len": 40_960}]});
    assert_eq!(refreshed(none(), none(), vllm), Some(40_960));
    // LiteLLM's is the largest of a group's deployments.
    let groups = ok(json!({"data": [{"model_group": "m", "max_input_tokens": 200_000}]}));
    assert_eq!(refreshed(none(), groups, one()), None);
}

#[test]
fn go_catalog_uses_workspace_auth_without_inference_headers() {
    let server = FakeServer::start(|_| {
        ok(json!({"data":[
            {"id":"embedding","type":"embedding"},
            {"id":"decision","type":"decision"},
            {"id":"translated","type":"chat","limit":{"context":1050000,"input":922000,"output":128000},
            "capabilities":{"reasoning":{"toggle":true,"effort":["future","max","low"],"default":{"type":"effort","value":"low"}}}},
            {"id":"native","type":"chat","limit":{"context":500000,"output":500000},"capabilities":{"reasoning":{"toggle":true}}}
        ]}))
    });
    let catalog = format!("{}/v1/models", server.base_url);
    for key in [None, Some("workspace-key")] {
        let mut conn = connection("go", "opencode-go", &server.base_url, key);
        conn.headers = serde_json::from_str(r#"{"x-other":"${SESSION_UUID}"}"#).unwrap();
        let profile = headers::Profile {
            models: &catalog,
            user_agent: "Uncaged/test",
            session_header: "x-opencode-session",
        };
        let found = go_models(fetcher(&conn, &server.base_url, FAST).unwrap(), profile).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].context_window, Some(922000));
        assert_eq!(found[0].max_output, Some(128000));
        assert_eq!(levels(&found[0]), Some(vec!["low", "max", "future"]));
        assert_eq!(
            found[0].effort.as_ref().unwrap().default.as_deref(),
            Some("low")
        );
        assert_eq!(levels(&found[1]), Some(vec![]));
        let mut cache = ModelCache::default();
        cache.record_success(&conn.id, &server.base_url, found, 1);
        let limits = conn.limits_in(&cache, "native");
        assert_eq!(limits.max_output.tokens, 8192);
        assert!(limits.usable_input().unwrap() > 0);
        assert_eq!(
            conn.limits_in(&cache, "translated").usable_input(),
            Some(895_368)
        );
        conn.model_limits.insert(
            "translated".into(),
            crate::ModelLimits {
                context_window: Some(100_000),
                max_output: Some(4_000),
            },
        );
        assert_eq!(
            conn.limits_in(&cache, "translated").usable_input(),
            Some(94_000)
        );
        let seen = server.seen().pop().unwrap();
        assert_eq!(seen.key, key.map(|k| format!("Bearer {k}")));
        assert_eq!(seen.path, "/v1/models");
        assert_eq!(seen.headers["user-agent"], "Uncaged/test");
        assert!(!seen.headers.contains_key("x-opencode-session"));
        assert!(!seen.headers.contains_key("x-other"));
    }
}

#[test]
fn go_catalog_does_not_retry_rejected_credentials_or_cache_partial_keys() {
    let server = FakeServer::start(|_| (401, None, format!("{}private-sentinel", "a".repeat(195))));
    let conn = connection(
        "go",
        "opencode-go",
        &server.base_url,
        Some("private-sentinel"),
    );
    let profile = headers::Profile {
        models: &server.base_url,
        user_agent: "Uncaged/test",
        session_header: "x-opencode-session",
    };
    let err = go_models(fetcher(&conn, &server.base_url, FAST).unwrap(), profile)
        .unwrap_err()
        .to_string();
    assert!(err.contains("401"));
    assert!(!err.contains("priva"));
    assert_eq!(server.seen().len(), 1);
}

/// #173 review: discovery never sends a secret header, but a server's error can still have
/// one in it.
#[test]
fn a_secret_header_stays_out_of_discovery_errors_and_the_cache() {
    let server = FakeServer::start(|_| (403, None, format!("{}team-sentinel", "a".repeat(195))));
    let mut conn = connection("custom", "custom", &server.base_url, Some("key-sentinel"));
    conn.headers = serde_json::from_value(json!({
        "X-Team":{"secret":"team-sentinel","destination":server.base_url}
    }))
    .unwrap();
    let path = temp_cache();
    let url = Url::parse(&format!("{}/models", server.base_url)).unwrap();
    let err = refresh_using(&conn, &path, || {
        fetcher(&conn, &server.base_url, FAST)?
            .get_json(&url)
            .map(|_| Found::complete(Vec::new()))
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("403"), "{err}");
    assert!(!err.contains("team"), "{err}");
    let cached = std::fs::read_to_string(&path).unwrap();
    assert!(cached.contains("403") && !cached.contains("team"));
    let seen = server.seen();
    assert!(!seen.is_empty() && seen.iter().all(|r| !r.headers.contains_key("x-team")));
}

#[test]
fn unusable_go_catalog_preserves_last_good_metadata_on_disk() {
    let server = FakeServer::start(|path| match path {
        "/valid" => ok(json!({"data":[
            {"id":"m","type":"chat","limit":{"input":922000,"output":128000},
             "capabilities":{"reasoning":{"effort":["low","high"]}}},
            {"id":"sparse","type":"chat"}
        ]})),
        "/missing" => ok(json!({"data":[{"id":"m","type":"chat"}]})),
        "/empty" => ok(json!({"data":[]})),
        "/forbidden" => (403, None, "access denied".into()),
        _ => ok(json!({"data":[{"id":" ","type":"chat"},{"id":"m","type":"embedding"}]})),
    });
    let conn = connection("go", "opencode-go", &server.base_url, Some("workspace-key"));
    let path = temp_cache();
    let run = |route: &str| {
        let catalog = format!("{}{route}", server.base_url);
        let profile = headers::Profile {
            models: &catalog,
            user_agent: "Uncaged/test",
            session_header: "x-opencode-session",
        };
        refresh_using(&conn, &path, || {
            go_models(fetcher(&conn, &server.base_url, FAST)?, profile).map(Found::complete)
        })
    };
    assert_eq!(run("/valid").unwrap(), RefreshOutcome::Refreshed);
    let original = load_from(&path);
    let good = original.entry("go", &server.base_url).unwrap();
    assert_eq!(good.models.len(), 2);
    assert_eq!(good.models[0].context_window, Some(922000));
    assert_eq!(good.models[0].max_output, Some(128000));
    assert_eq!(levels(&good.models[0]), Some(vec!["low", "high"]));
    for (route, reason) in [
        ("/missing", "without metadata"),
        ("/empty", "no chat models"),
        ("/unusable", "no chat models"),
        ("/forbidden", "403"),
    ] {
        let error = run(route).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        let persisted = load_from(&path);
        let cached = persisted.entry("go", &server.base_url).unwrap();
        assert_eq!(cached.models, good.models);
        assert_eq!(cached.fetched_at, good.fetched_at);
        assert_eq!(cached.error.as_ref().unwrap().message, error);
    }
    assert_eq!(server.seen().len(), 5);
}
