use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::catalog;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh cache path in its own temp directory.
fn temp_cache() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "uncaged-model-cache-test-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("model_cache.json")
}

fn connection(id: &str, preset: &str, base_url: &str, model: &str) -> Connection {
    let mut conn = Connection::from_preset(catalog::preset_by_id(preset), id.to_string());
    conn.base_url = base_url.to_string();
    conn.model = model.to_string();
    conn
}

fn model(id: &str, levels: Option<&[&str]>) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        effort: levels.map(|levels| EffortSpec {
            levels: levels.iter().map(|level| level.to_string()).collect(),
            ..Default::default()
        }),
    }
}

const ANTHROPIC: &str = "https://api.anthropic.com";

#[test]
fn a_write_is_atomic_and_leaves_no_temp_files() {
    let path = temp_cache();
    modify_at(&path, |cache| {
        cache.record_success("anthropic", ANTHROPIC, vec![model("claude-x", None)], 10)
    })
    .unwrap();
    modify_at(&path, |cache| {
        cache.record_failure("anthropic", ANTHROPIC, "offline".into(), 20)
    })
    .unwrap();
    let mut names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    // The cache and its lock file; no staging file is left behind.
    assert_eq!(names, ["model_cache.json", "model_cache.json.lock"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the cache is private to the user");
    }
    let cache = load_from(&path);
    let entry = cache.entry("anthropic", ANTHROPIC).unwrap();
    assert_eq!(entry.fetched_at, Some(10));
    assert_eq!(entry.models, vec![model("claude-x", None)]);
}

#[test]
fn a_corrupt_cache_reads_as_empty_and_is_replaced_on_the_next_write() {
    let path = temp_cache();
    std::fs::write(&path, "{ not json").unwrap();
    assert_eq!(load_from(&path), ModelCache::default());
    modify_at(&path, |cache| {
        cache.record_success("anthropic", ANTHROPIC, vec![model("claude-x", None)], 1)
    })
    .unwrap();
    assert!(load_from(&path).entry("anthropic", ANTHROPIC).is_some());

    // A valid file with the wrong shape is just as disposable.
    std::fs::write(&path, r#"{"connections": [1, 2]}"#).unwrap();
    assert_eq!(load_from(&path), ModelCache::default());
    // So is a missing one.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(load_from(&path), ModelCache::default());
}

#[test]
fn a_failed_refresh_keeps_the_last_good_result() {
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![model("claude-x", Some(&["low", "high"]))],
        100,
    );
    cache.record_failure("anthropic", ANTHROPIC, "HTTP 401".into(), 200);
    let entry = cache.entry("anthropic", ANTHROPIC).unwrap();
    assert_eq!(
        entry.models,
        vec![model("claude-x", Some(&["low", "high"]))]
    );
    let conn = connection("anthropic", "anthropic", "", "claude-x");
    assert_eq!(
        cache.status_for(&conn),
        DiscoveryStatus {
            last_success: Some(100),
            failure: Some((200, "HTTP 401".into())),
        }
    );
    assert_eq!(
        cache
            .effort_for("anthropic", "anthropic", "", "claude-x")
            .levels,
        Some(vec!["low".to_string(), "high".to_string()])
    );

    // The next success clears the failure.
    cache.record_success("anthropic", ANTHROPIC, vec![], 300);
    assert_eq!(
        cache.status_for(&conn),
        DiscoveryStatus {
            last_success: Some(300),
            failure: None,
        }
    );
}

#[test]
fn results_from_another_server_are_ignored_and_dropped_on_failure() {
    let mut cache = ModelCache::default();
    cache.record_success(
        "custom",
        "http://localhost:1234/v1",
        vec![model("old-model", Some(&["low"]))],
        1,
    );
    let moved = connection("custom", "custom", "http://localhost:8080/v1/", "m");
    assert_eq!(cache.models_for(&moved), ["m"]);
    assert_eq!(cache.status_for(&moved), DiscoveryStatus::default());
    assert_eq!(
        cache
            .effort_for(
                "custom",
                "openai_compatible",
                "http://localhost:8080/v1",
                "old-model"
            )
            .levels,
        None
    );

    cache.record_failure("custom", "http://localhost:8080/v1", "offline".into(), 2);
    let entry = cache.entry("custom", "http://localhost:8080/v1").unwrap();
    assert!(entry.models.is_empty(), "the old server's models are gone");
    assert_eq!(entry.fetched_at, None);
}

#[test]
fn a_rejection_is_recorded_and_cleared_by_the_next_successful_refresh() {
    let path = temp_cache();
    let server = "http://localhost:1234/v1";
    modify_at(&path, |cache| {
        cache.record_success("lmstudio", server, vec![model("qwen", None)], 1)
    })
    .unwrap();
    // Recorded on the connection's entry, and on another connection to the same
    // server that has no entry yet; a slash at the end is the same server.
    modify_at(&path, |cache| {
        cache.record_rejection(
            &["custom-2".to_string()],
            &server_key("", "http://localhost:1234/v1/"),
            "qwen",
        )
    })
    .unwrap();
    let cache = load_from(&path);
    assert!(cache.rejected(server, "qwen"));
    assert!(!cache.rejected(server, "llama"));
    assert!(!cache.rejected("http://other:1234/v1", "qwen"));
    assert_eq!(
        cache.entry("lmstudio", server).unwrap().effort_unsupported,
        ["qwen"]
    );
    assert_eq!(
        cache.entry("custom-2", server).unwrap().effort_unsupported,
        ["qwen"]
    );
    let conn = connection("lmstudio", "lmstudio", server, "qwen");
    assert_eq!(cache.effort_unsupported_for(&conn), ["qwen"]);
    let state = cache.effort_state(&conn);
    assert!(state.rejected);
    assert!(
        cache
            .effort_for("lmstudio", "openai_compatible", server, "qwen")
            .rejected
    );

    // Recording it twice keeps one entry.
    modify_at(&path, |cache| cache.record_rejection(&[], server, "qwen")).unwrap();
    assert_eq!(
        load_from(&path)
            .entry("lmstudio", server)
            .unwrap()
            .effort_unsupported,
        ["qwen"]
    );

    // A failed refresh keeps the record; a successful one clears it.
    modify_at(&path, |cache| {
        cache.record_failure("lmstudio", server, "offline".into(), 2)
    })
    .unwrap();
    assert_eq!(
        load_from(&path)
            .entry("lmstudio", server)
            .unwrap()
            .effort_unsupported,
        ["qwen"]
    );
    // A rejection kept under the server itself, with no connection known then.
    modify_at(&path, |cache| {
        cache.connections.insert(
            server.to_string(),
            CachedDiscovery {
                server: server.to_string(),
                effort_unsupported: vec!["qwen".to_string()],
                ..Default::default()
            },
        );
    })
    .unwrap();
    modify_at(&path, |cache| {
        cache.record_success("lmstudio", server, vec![model("qwen", None)], 3)
    })
    .unwrap();
    let cache = load_from(&path);
    assert!(
        cache
            .entry("lmstudio", server)
            .unwrap()
            .effort_unsupported
            .is_empty()
    );
    // Every entry for the server forgets it, so the model takes effort again.
    assert!(
        cache
            .entry("custom-2", server)
            .unwrap()
            .effort_unsupported
            .is_empty()
    );
    assert!(!cache.rejected(server, "qwen"));
    assert!(!cache.effort_state(&conn).rejected);
}

#[test]
fn a_rejection_with_no_known_connection_is_kept_under_the_server() {
    let mut cache = ModelCache::default();
    cache.record_rejection(&[], "http://gpu-box:8000/v1", "m");
    assert!(cache.rejected("http://gpu-box:8000/v1", "m"));
}

#[test]
fn the_model_list_merges_preset_discovered_and_current_models() {
    assert_eq!(
        merged_models(&["a", "b"], &["b", "c", " ", "a"], "b"),
        ["a", "b", "c"]
    );
    assert_eq!(
        merged_models(&["a"], &["c"], "custom"),
        ["custom", "a", "c"]
    );
    assert_eq!(merged_models(&[], &[], " "), Vec::<String>::new());

    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![
            model("claude-sonnet-4-5", None),
            model("claude-new-1", Some(&["low", "max"])),
        ],
        1,
    );
    let conn = connection("anthropic", "anthropic", "", "my-claude");
    let preset = catalog::preset_by_id("anthropic").models;
    let mut expected: Vec<String> = vec!["my-claude".into()];
    expected.extend(preset.iter().map(|m| m.to_string()));
    expected.push("claude-new-1".into());
    assert_eq!(cache.models_for(&conn), expected);
}

#[test]
fn discovered_levels_take_the_place_of_the_built_in_table() {
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![
            model("claude-a", Some(&["low", "medium", "high"])),
            model("claude-b", Some(&[])),
            model("claude-c", None),
        ],
        1,
    );
    let mut conn = connection("anthropic", "anthropic", "", "claude-a");
    conn.effort = Some("max".into());
    let state = cache.effort_state(&conn);
    assert_eq!(state.levels, ["low", "medium", "high"]);
    assert_eq!(state.source, Some(crate::effort::LevelSource::Discovered));
    assert_eq!(state.effective.as_deref(), Some("high"));
    assert!(state.adjusted);

    conn.model = "claude-b".into();
    let state = cache.effort_state(&conn);
    assert!(state.levels.is_empty(), "the provider said it has none");
    assert_eq!(state.effective, None);

    conn.model = "claude-c".into();
    let state = cache.effort_state(&conn);
    assert_eq!(state.source, Some(crate::effort::LevelSource::BuiltIn));
    assert_eq!(state.effective.as_deref(), Some("max"));
}

#[test]
fn the_cache_lives_next_to_the_roster() {
    // `roster_path` follows `UNCAGED_CONNECTIONS`, so tests that point it into a
    // temp dir also keep the cache there. Checked without changing the env.
    let roster = connections::roster_path();
    if std::env::var_os("UNCAGED_MODEL_CACHE").is_some() {
        return;
    }
    if std::env::var_os("UNCAGED_CONNECTIONS").is_some() {
        assert_eq!(cache_path(), roster.with_file_name("model_cache.json"));
    } else {
        // Unit tests that leave the roster at home keep the cache out of it.
        assert!(cache_path().starts_with(std::env::temp_dir()));
    }
}

#[test]
fn the_server_key_ignores_trailing_slashes_and_fills_anthropics_default() {
    assert_eq!(server_key("anthropic", " "), ANTHROPIC);
    assert_eq!(
        server_key("anthropic", "https://proxy.test/"),
        "https://proxy.test"
    );
    assert_eq!(
        server_key("openai_compatible", "http://localhost:1234/v1/ "),
        "http://localhost:1234/v1"
    );
}

#[test]
fn a_cli_agent_takes_its_advertised_levels_and_an_http_connection_its_discovered_ones() {
    // Part 3's cache and part 6's advertised levels both feed part 1's order:
    // manual, then discovered, then the built-in table.
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic-gh46",
        ANTHROPIC,
        vec![model("claude-a", Some(&["low", "medium", "high"]))],
        1,
    );
    let mut http = connection("anthropic-gh46", "anthropic", "", "claude-a");
    http.effort = Some("high".into());
    let state = cache.effort_state(&http);
    assert_eq!(state.levels, ["low", "medium", "high"]);
    assert_eq!(state.source, Some(crate::effort::LevelSource::Discovered));

    let mut codex = connection("codex-gh46", "codex", "", "gpt-5-codex");
    codex.effort = Some("high".into());
    // Before its first session the agent has advertised nothing.
    assert!(cache.effort_state(&codex).levels.is_empty());
    crate::acp_config::remember(
        "codex-gh46",
        &crate::acp_config::AgentConfig {
            thought_level: Some(crate::acp_config::SelectOption {
                id: "reasoning_effort".into(),
                current_value: Some("medium".into()),
                values: vec!["low".into(), "medium".into(), "high".into()],
            }),
            model: None,
        },
    );
    let state = cache.effort_state(&codex);
    assert_eq!(state.levels, ["low", "medium", "high"]);
    assert_eq!(state.source, Some(crate::effort::LevelSource::Discovered));
    assert_eq!(state.effective.as_deref(), Some("high"));

    // The manual field still comes first for both.
    http.effort_levels = vec!["low".into()];
    codex.effort_levels = vec!["low".into()];
    assert_eq!(
        cache.effort_state(&http).source,
        Some(crate::effort::LevelSource::Manual)
    );
    assert_eq!(
        cache.effort_state(&codex).source,
        Some(crate::effort::LevelSource::Manual)
    );
}
