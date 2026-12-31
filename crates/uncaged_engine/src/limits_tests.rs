use serde_json::json;

use super::*;
use crate::catalog;
use crate::claude_thinking::{ADAPTIVE_MAX_TOKENS, BUDGET_HEADROOM, ThinkingCaps};
use crate::config::ProviderConfig;
use crate::connections::Connection;
use crate::effort::{Control, ModelControls};
use crate::model_cache::{self, EffortSpec, ModelCache, ModelInfo};

fn connection(preset: &str, model: &str) -> Connection {
    Connection {
        model: model.into(),
        ..Connection::from_preset(catalog::preset_by_id(preset), preset.into())
    }
}

fn limits(context_window: Option<u32>, max_output: Option<u32>) -> ModelLimits {
    ModelLimits {
        context_window,
        max_output,
    }
}

/// A cache whose report for `model` on Anthropic lists these thinking types.
fn reported(model: &str, types: &[&str]) -> ModelCache {
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        &model_cache::server_key("anthropic", ""),
        vec![ModelInfo {
            id: model.into(),
            effort: Some(EffortSpec {
                levels: Some(vec!["low".into(), "medium".into(), "high".into()]),
                thinking: Some(ThinkingCaps {
                    types: types.iter().map(|kind| kind.to_string()).collect(),
                    takes_effort: true,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        1,
    );
    cache
}

fn sent_max_tokens(conn: &Connection) -> u32 {
    match conn.to_provider() {
        ProviderConfig::Anthropic { max_tokens, .. }
        | ProviderConfig::OpenAiCompatible { max_tokens, .. } => max_tokens,
        ProviderConfig::Acp { .. } => panic!("a CLI agent has no output limit"),
    }
}

#[test]
fn a_limit_is_the_models_own_then_the_connections_and_an_unset_window_is_unknown() {
    let mut conn = connection("custom", "qwen");
    conn.max_tokens = 12_345;
    conn.model_limits
        .insert("qwen".into(), limits(Some(32_768), Some(4096)));
    conn.model_limits
        .insert("llama".into(), limits(Some(8192), None));
    let cache = ModelCache::default();

    let own = conn.limits_in(&cache, " qwen ");
    let set = |tokens| Limit {
        tokens,
        source: LimitSource::Override,
    };
    let default = Limit {
        tokens: 12_345,
        source: LimitSource::ConnectionDefault,
    };
    assert_eq!(own.context_window, Some(set(32_768)));
    assert_eq!(own.max_output, set(4096));
    // One limit set leaves the other at its default.
    let window_only = conn.limits_in(&cache, "llama");
    assert_eq!(window_only.context_window, Some(set(8192)));
    assert_eq!(window_only.max_output, default);
    let neither = conn.limits_in(&cache, "mistral");
    assert_eq!(neither.context_window, None);
    assert_eq!(neither.max_output, default);
}

#[test]
fn switching_model_or_connection_switches_the_limit_sent() {
    let mut conn = connection("custom", "qwen");
    conn.model_limits
        .insert("qwen".into(), limits(None, Some(4096)));
    assert_eq!(sent_max_tokens(&conn), 4096);
    conn.model = "llama".into();
    assert_eq!(sent_max_tokens(&conn), 8192, "the connection's default");
    // The same model on another connection has its own.
    assert_eq!(sent_max_tokens(&connection("custom", "qwen")), 8192);
}

#[test]
fn the_limit_shown_includes_the_room_thinking_is_given() {
    let mut conn = connection("anthropic", "claude-x");
    conn.effort = Some("high".into());
    let adaptive = reported("claude-x", &["adaptive"]);
    let output = |conn: &Connection, cache: &ModelCache| {
        let limit = conn.limits_in(cache, "claude-x").max_output;
        (limit.tokens, limit.source)
    };
    assert_eq!(
        output(&conn, &adaptive),
        (ADAPTIVE_MAX_TOKENS, LimitSource::ConnectionDefault)
    );
    // Over the user's own limit too, unless theirs is higher.
    conn.model_limits
        .insert("claude-x".into(), limits(None, Some(10_000)));
    assert_eq!(
        output(&conn, &adaptive),
        (ADAPTIVE_MAX_TOKENS, LimitSource::Override)
    );
    let budget = reported("claude-x", &["enabled"]);
    assert_eq!(output(&conn, &budget).0, 10_000, "above 4096 + 4096");
    conn.model_limits
        .insert("claude-x".into(), limits(None, Some(5000)));
    assert_eq!(output(&conn, &budget).0, 4096 + BUDGET_HEADROOM);
    conn.model_limits
        .insert("claude-x".into(), limits(None, Some(64_000)));
    assert_eq!(output(&conn, &adaptive).0, 64_000);

    // Nothing raises it when no thinking goes out: no level, **Don't send**, or
    // no report of how the model thinks.
    conn.model_limits
        .insert("claude-x".into(), limits(None, Some(10_000)));
    assert_eq!(output(&conn, &ModelCache::default()).0, 10_000);
    conn.model_controls.insert(
        "claude-x".into(),
        ModelControls {
            effort: Control::DontSend,
            ..Default::default()
        },
    );
    assert_eq!(output(&conn, &adaptive).0, 10_000);
    conn.model_controls.clear();
    conn.effort = None;
    assert_eq!(output(&conn, &adaptive).0, 10_000);
}

#[test]
fn a_connection_from_before_limits_reads_and_writes_unchanged() {
    let old = json!({
        "id": "custom", "preset": "custom", "label": "GPU", "wire": "openai_compatible",
        "base_url": "http://gpu:8000/v1", "api_key": null, "model": "qwen", "cli_command": [],
        "max_tokens": 12345, "needs_key": false, "local": false,
    });
    let conn: Connection = serde_json::from_value(old.clone()).unwrap();
    assert!(conn.model_limits.is_empty());
    assert_eq!(sent_max_tokens(&conn), 12_345);
    assert_eq!(serde_json::to_value(&conn).unwrap(), old);
}

#[test]
fn unusable_saved_limits_are_dropped_and_the_rest_kept() {
    let mut saved = serde_json::to_value(connection("custom", "qwen")).unwrap();
    saved["model_limits"] = json!({
        " qwen ": {"context_window": 32768, "max_output": 0},
        "negative": {"max_output": -1},
        "text": {"context_window": "32768"},
        "fraction": {"context_window": 1.5, "max_output": 100},
        "huge": {"context_window": 4_294_967_296_u64},
        "list": [1, 2],
        "empty": {},
    });
    let conn: Connection = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(
        conn.model_limits.into_iter().collect::<Vec<_>>(),
        [
            ("fraction".to_string(), limits(None, Some(100))),
            ("qwen".to_string(), limits(Some(32_768), None)),
        ]
    );
    // A whole field of the wrong type is as if there were none.
    saved["model_limits"] = json!("lots");
    let conn: Connection = serde_json::from_value(saved).unwrap();
    assert!(conn.model_limits.is_empty());
}

fn with_window(conn: &Connection, model: &str, window: u32) -> ModelCache {
    let mut cache = ModelCache::default();
    cache.record_success(
        &conn.id,
        &model_cache::server_key(&conn.wire, &conn.base_url),
        vec![ModelInfo {
            id: model.into(),
            context_window: Some(window),
            ..Default::default()
        }],
        1,
    );
    cache
}

#[test]
fn a_window_is_the_users_then_the_servers_and_a_reset_goes_back_to_the_servers() {
    let mut conn = connection("custom", "qwen");
    conn.base_url = "http://localhost:1/v1".into();
    let cache = with_window(&conn, "qwen", 40_960);
    let discovered = Some(Limit {
        tokens: 40_960,
        source: LimitSource::Discovered,
    });
    assert_eq!(conn.limits_in(&cache, " qwen ").context_window, discovered);
    // Setting only the output leaves the window.
    conn.model_limits
        .insert("qwen".into(), limits(None, Some(4096)));
    assert_eq!(conn.limits_in(&cache, "qwen").context_window, discovered);
    conn.model_limits
        .insert("qwen".into(), limits(Some(8192), None));
    assert_eq!(
        conn.limits_in(&cache, "qwen").context_window,
        Some(Limit {
            tokens: 8192,
            source: LimitSource::Override,
        })
    );
    conn.model_limits.clear();
    assert_eq!(conn.limits_in(&cache, "qwen").context_window, discovered);

    // Another model, or the same one on another server, isn't known.
    assert_eq!(conn.limits_in(&cache, "llama").context_window, None);
    conn.base_url = "http://localhost:2/v1".into();
    assert_eq!(conn.limits_in(&cache, "qwen").context_window, None);
}

#[test]
fn a_model_without_a_tag_is_ollamas_latest_unless_listed_itself() {
    let conn = connection("ollama", "qwen2.5-coder");
    let window = |cache: &ModelCache, model: &str| {
        let limit = conn.limits_in(cache, model).context_window;
        limit.map(|limit| limit.tokens)
    };
    let latest = with_window(&conn, "qwen2.5-coder:latest", 4096);
    assert_eq!(window(&latest, "qwen2.5-coder"), Some(4096));
    assert_eq!(window(&latest, "qwen2.5-coder:latest"), Some(4096));
    assert_eq!(window(&latest, "qwen2.5-coder:7b"), None);
    assert_eq!(window(&latest, "qwen2.5"), None);
    let tagged = with_window(&conn, "qwen2.5-coder:7b", 4096);
    assert_eq!(window(&tagged, "qwen2.5-coder"), None);
}

#[test]
fn usable_input_is_what_the_reply_and_the_margin_leave() {
    let usable = |window: Option<u32>, output: u32| {
        TokenLimits {
            context_window: window.map(|tokens| Limit {
                tokens,
                source: LimitSource::Override,
            }),
            max_output: Limit {
                tokens: output,
                source: LimitSource::ConnectionDefault,
            },
        }
        .usable_input()
    };
    assert_eq!(usable(Some(128_000), 32_000), Some(93_440), "2%");
    assert_eq!(usable(Some(32_768), 8192), Some(23_552), "at least 1,024");
    assert_eq!(usable(Some(9217), 8192), Some(1));
    assert_eq!(usable(Some(9216), 8192), Some(0));
    assert_eq!(usable(Some(4096), 8192), Some(0), "never below 0");
    assert_eq!(usable(Some(u32::MAX), u32::MAX), Some(0));
    assert_eq!(usable(None, 8192), None);
}
