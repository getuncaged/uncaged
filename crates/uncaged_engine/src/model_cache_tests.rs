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
            levels: Some(levels.iter().map(|level| level.to_string()).collect()),
            ..Default::default()
        }),
        ..Default::default()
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
fn an_old_cache_keeps_its_models_and_drops_the_old_rejection_list() {
    // GH100 product invariant 21: old entries are dropped, not converted.
    let path = temp_cache();
    let server = "http://localhost:1234/v1";
    std::fs::write(
        &path,
        r#"{"connections": {"lmstudio": {
            "server": "http://localhost:1234/v1",
            "fetched_at": 1,
            "models": [{"id": "qwen", "effort": {"levels": ["low", "high"]}}],
            "effort_unsupported": ["qwen"]
        }}}"#,
    )
    .unwrap();
    let cache = load_from(&path);
    assert_eq!(
        cache.entry("lmstudio", server).unwrap().models,
        vec![model("qwen", Some(&["low", "high"]))]
    );
    let conn = connection("lmstudio", "lmstudio", server, "qwen");
    assert!(cache.effort_unsendable_for(&conn).is_empty());
    assert!(!cache.effort_state(&conn).rejected);

    modify_at(&path, |_| {}).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("effort_unsupported"), "{written}");
    assert!(written.contains("qwen"));
}

#[test]
fn only_a_rejected_effort_field_sends_a_model_without_effort() {
    // GH100 product invariant 18a.
    let server = "http://localhost:1234/v1";
    let conn = connection("lmstudio", "lmstudio", server, "qwen");
    let style = conn
        .resolved_effort_style()
        .expect("LM Studio sends effort");
    let endpoint = rejections::endpoint_key("openai_compatible", server);
    let target = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some(style.key()),
        model: "qwen",
    };
    let (level_path, _) = style.paths();
    let level_path = level_path.unwrap().to_string();
    let mut cache = ModelCache::default();
    cache.record_success(
        "lmstudio",
        server,
        vec![model("qwen", Some(&["low", "high"]))],
        1,
    );
    cache.record(Rejection::new(
        target,
        RejectedItem::EffortValue {
            path: level_path.clone(),
            value: "xhigh".into(),
        },
    ));
    cache.record(Rejection::new(
        target,
        RejectedItem::ReplayField {
            path: "messages[].reasoning".into(),
        },
    ));
    assert!(
        !cache.effort_state(&conn).rejected,
        "a value or a reasoning field: other levels still go"
    );
    assert!(cache.effort_unsendable_for(&conn).is_empty());

    cache.record(Rejection::new(
        target,
        RejectedItem::EffortField { path: level_path },
    ));
    assert!(cache.effort_state(&conn).rejected);
    assert_eq!(cache.effort_unsendable_for(&conn), ["qwen"]);
    let mut object_style = conn.clone();
    object_style.effort_style = Some(EffortStyle::ReasoningObject);
    assert!(
        !cache.inspect(&object_style, "qwen").unsendable,
        "another send style on the same URL is separate"
    );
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

fn record_for(cache: &mut ModelCache, conn: &Connection, style: &str, item: RejectedItem) {
    let endpoint = rejections::endpoint_key(&conn.wire, &conn.base_url);
    cache.record(Rejection::new(
        Target {
            endpoint: &endpoint,
            wire: &conn.wire,
            style: Some(style),
            model: &conn.model,
        },
        item,
    ));
}

#[test]
fn inspecting_a_model_shows_the_level_sent_after_a_rejected_value() {
    let mut conn = connection("lmstudio", "lmstudio", "http://localhost:1234/v1", "qwen");
    conn.effort = Some("xhigh".into());
    conn.effort_levels = vec!["low".into(), "high".into(), "xhigh".into()];
    let mut cache = ModelCache::default();
    record_for(
        &mut cache,
        &conn,
        "reasoning_effort",
        RejectedItem::EffortValue {
            path: "reasoning_effort".into(),
            value: "xhigh".into(),
        },
    );
    let inspected = cache.inspect(&conn, "qwen");
    assert_eq!(inspected.levels, ["low", "high", "xhigh"]);
    assert_eq!(inspected.saved.as_deref(), Some("xhigh"));
    assert_eq!(inspected.effective.as_deref(), Some("high"));
    assert!(matches!(
        inspected.withheld.as_slice(),
        [Withheld::Rejected(_)]
    ));
    assert!(
        !inspected.unsendable,
        "a rejected value never earns the badge"
    );
    assert!(cache.effort_unsendable_for(&conn).is_empty());
}

#[test]
fn on_anthropic_a_model_is_unsendable_only_when_no_shape_is_left() {
    let conn = connection("anthropic", "anthropic", "", "claude-x");
    let mut cache = ModelCache::default();
    record_for(
        &mut cache,
        &conn,
        "output_config",
        RejectedItem::EffortShape {
            shape: crate::claude_thinking::EffortShape::AdaptiveThinking,
        },
    );
    assert!(
        !cache.inspect(&conn, "claude-x").unsendable,
        "output_config.effort is still left"
    );
    record_for(
        &mut cache,
        &conn,
        "output_config",
        RejectedItem::EffortField {
            path: "output_config.effort".into(),
        },
    );
    assert!(
        !cache.inspect(&conn, "claude-x").unsendable,
        "with no capability report, a thinking budget is still left (GH100 5o)"
    );
    record_for(
        &mut cache,
        &conn,
        "output_config",
        RejectedItem::EffortShape {
            shape: crate::claude_thinking::EffortShape::BudgetThinking,
        },
    );
    assert!(cache.inspect(&conn, "claude-x").unsendable);
    assert_eq!(cache.effort_unsendable_for(&conn), ["claude-x"]);
}

#[test]
fn a_level_only_a_thinking_shape_carries_goes_out_unless_the_switch_holds_it() {
    // GH100 #108 review, and #110: a budget-only model that doesn't take
    // `output_config.effort` (Haiku 4.5) is sent a budget for High now that
    // the thinking shapes are on. With the switch off, it's sent nothing: the
    // editor says so, and the badge stays for rejections only.
    let thinking = |types: &[&str], takes_effort| {
        Some(EffortSpec {
            levels: Some(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "off".into(),
            ]),
            thinking: Some(crate::claude_thinking::ThinkingCaps {
                types: types.iter().map(|t| t.to_string()).collect(),
                takes_effort,
            }),
            ..Default::default()
        })
    };
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![
            ModelInfo {
                id: "claude-budget".into(),
                effort: thinking(&["enabled", "disabled"], false),
                ..Default::default()
            },
            ModelInfo {
                id: "claude-budget-effort".into(),
                effort: thinking(&["enabled"], true),
                ..Default::default()
            },
            ModelInfo {
                id: "claude-adaptive".into(),
                effort: thinking(&["adaptive"], true),
                ..Default::default()
            },
        ],
        1,
    );
    let switched_on = |cache: &ModelCache, conn: &Connection, model: &str| {
        cache.inspect_query_with_shapes(&ModelQuery::of(conn, model), true)
    };
    let switched_off = |cache: &ModelCache, conn: &Connection, model: &str| {
        cache.inspect_query_with_shapes(&ModelQuery::of(conn, model), false)
    };
    let mut conn = connection("anthropic", "anthropic", ANTHROPIC, "claude-budget");
    conn.effort = Some("high".into());

    let high = switched_on(&cache, &conn, "claude-budget");
    assert_eq!(high.effective.as_deref(), Some("high"));
    assert!(!high.held_by_switch);
    assert!(!high.unsendable);
    let held = switched_off(&cache, &conn, "claude-budget");
    assert_eq!(held.effective.as_deref(), Some("high"));
    assert!(held.held_by_switch);
    assert!(!held.unsendable);
    assert!(cache.effort_unsendable_for(&conn).is_empty());

    // With High rejected, the level stepped down to goes out, or is the one
    // held.
    let mut stepped = cache.clone();
    let budget = connection("anthropic", "anthropic", ANTHROPIC, "claude-budget");
    record_for(
        &mut stepped,
        &budget,
        "output_config",
        RejectedItem::EffortValue {
            path: "output_config.effort".into(),
            value: "high".into(),
        },
    );
    let medium = switched_on(&stepped, &conn, "claude-budget");
    assert_eq!(medium.effective.as_deref(), Some("medium"));
    assert!(!medium.held_by_switch);
    assert!(!medium.level_rejected);
    let held = switched_off(&stepped, &conn, "claude-budget");
    assert_eq!(held.effective.as_deref(), Some("medium"));
    assert!(held.held_by_switch);

    // The switch holds nothing from these, on or off.
    assert!(!switched_off(&cache, &conn, "claude-budget-effort").held_by_switch);
    assert!(!switched_off(&cache, &conn, "claude-adaptive").held_by_switch);
    // Off still goes out as `thinking: disabled`.
    conn.effort = Some("off".into());
    assert!(!switched_off(&cache, &conn, "claude-budget").held_by_switch);
    // Never send isn't the switch.
    conn.effort = Some("high".into());
    conn.effort_style = Some(EffortStyle::Never);
    assert!(!switched_off(&cache, &conn, "claude-budget").held_by_switch);
}

#[test]
fn a_level_whose_only_shape_was_refused_is_not_sent_but_earns_no_badge() {
    // GH100 #108 review: a refused `thinking.type: disabled` leaves Off with no
    // shape, while High still goes out.
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![ModelInfo {
            id: "claude-can-disable".into(),
            effort: Some(EffortSpec {
                levels: Some(vec!["off".into(), "low".into(), "high".into()]),
                thinking: Some(crate::claude_thinking::ThinkingCaps {
                    types: vec!["adaptive".into(), "disabled".into()],
                    takes_effort: true,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        1,
    );
    let mut conn = connection("anthropic", "anthropic", ANTHROPIC, "claude-can-disable");
    conn.effort = Some("off".into());
    assert!(!cache.inspect(&conn, "claude-can-disable").level_rejected);
    record_for(
        &mut cache,
        &conn,
        "output_config",
        RejectedItem::EffortShape {
            shape: crate::claude_thinking::EffortShape::DisabledThinking,
        },
    );
    let off = cache.inspect(&conn, "claude-can-disable");
    assert_eq!(off.effective.as_deref(), Some("off"));
    assert!(off.level_rejected);
    assert!(!off.held_by_switch);
    assert!(!off.unsendable, "High still goes out");

    conn.effort = Some("high".into());
    assert!(!cache.inspect(&conn, "claude-can-disable").level_rejected);
}

#[test]
fn a_hand_added_level_the_model_cant_take_is_not_sent_and_earns_no_badge() {
    // GH100 #108 review: a model reported adaptive without `disabled` can't
    // turn thinking off, so a hand-added Off has no shape at all.
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![ModelInfo {
            id: "claude-sonnet-4-5".into(),
            effort: Some(EffortSpec {
                thinking: Some(crate::claude_thinking::ThinkingCaps {
                    types: vec!["adaptive".into()],
                    takes_effort: true,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        1,
    );
    let mut conn = connection("anthropic", "anthropic", ANTHROPIC, "claude-sonnet-4-5");
    conn.effort_levels = vec!["off".into(), "low".into(), "high".into()];
    conn.effort = Some("off".into());
    let off = cache.inspect(&conn, "claude-sonnet-4-5");
    assert_eq!(off.effective.as_deref(), Some("off"));
    assert!(off.level_not_taken);
    assert!(!off.level_rejected);
    assert!(!off.held_by_switch);
    assert!(!off.unsendable, "High still goes out");

    conn.effort = Some("high".into());
    assert!(!cache.inspect(&conn, "claude-sonnet-4-5").level_not_taken);

    // Nor when it's the only level: with nothing rejected, the server isn't to
    // blame.
    conn.effort_levels = vec!["off".into()];
    conn.effort = Some("off".into());
    let only_off = cache.inspect(&conn, "claude-sonnet-4-5");
    assert!(only_off.level_not_taken);
    assert!(!only_off.unsendable);
}

#[test]
fn the_inspector_reads_thinking_from_any_discovery_on_the_server_as_requests_do() {
    // GH100 #108 review: connection A discovered a budget-only model; B, on the
    // same server, hasn't. B's requests read A's report (`claude_thinking`), so
    // B's editor knows the model can't turn thinking off: a hand-added Off isn't
    // taken.
    let mut cache = ModelCache::default();
    cache.record_success(
        "a",
        ANTHROPIC,
        vec![ModelInfo {
            id: "claude-budget-only".into(),
            effort: Some(EffortSpec {
                levels: Some(vec!["low".into(), "high".into()]),
                thinking: Some(crate::claude_thinking::ThinkingCaps {
                    types: vec!["enabled".into()],
                    takes_effort: false,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        1,
    );
    let mut b = connection("b", "anthropic", ANTHROPIC, "claude-budget-only");
    b.effort_levels = vec!["off".into(), "high".into()];
    b.effort = Some("off".into());
    let off = cache.inspect(&b, "claude-budget-only");
    assert_eq!(off.effective.as_deref(), Some("off"));
    assert!(off.level_not_taken);
    // With no report, the model could turn it off.
    assert!(
        !ModelCache::default()
            .inspect(&b, "claude-budget-only")
            .level_not_taken
    );
}

#[test]
fn a_partial_report_offers_the_tables_levels_and_keeps_its_thinking() {
    // GH100 product invariant 3: an adaptive report without effort levels.
    let mut cache = ModelCache::default();
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![ModelInfo {
            id: "claude-partial".into(),
            effort: Some(EffortSpec {
                thinking: Some(crate::claude_thinking::ThinkingCaps {
                    types: vec!["adaptive".into(), "disabled".into()],
                    takes_effort: false,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        1,
    );
    let conn = connection("anthropic", "anthropic", ANTHROPIC, "claude-partial");
    assert_eq!(
        cache.inspect(&conn, "claude-partial").levels,
        ["low", "medium", "high", "xhigh", "max"]
    );
    let server = server_key("anthropic", ANTHROPIC);
    assert!(cache.thinking_on(&server, "claude-partial").is_some());
}

#[test]
fn a_repeated_id_takes_its_levels_and_thinking_from_whichever_row_reports_them() {
    // Review of #120: the first row may report only how the model thinks.
    let mut cache = ModelCache::default();
    let thinking = crate::claude_thinking::ThinkingCaps {
        types: vec!["adaptive".into()],
        takes_effort: true,
    };
    cache.record_success(
        "anthropic",
        ANTHROPIC,
        vec![
            ModelInfo {
                id: "claude-twice".into(),
                effort: Some(EffortSpec {
                    thinking: Some(thinking.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ModelInfo {
                id: "claude-twice".into(),
                effort: Some(EffortSpec {
                    levels: Some(vec!["high".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ],
        1,
    );
    let discovered = cache.effort_for("anthropic", "anthropic", ANTHROPIC, "claude-twice");
    assert_eq!(discovered.levels, Some(vec!["high".to_string()]));
    assert_eq!(discovered.thinking, Some(thinking));
}

#[test]
fn the_newest_report_on_a_server_decides_how_a_model_thinks() {
    // GH100 #109 review: an older partial report from one connection mustn't
    // shadow a newer full one from another on the same server.
    let report = |types: &[&str]| {
        vec![ModelInfo {
            id: "claude-shared".into(),
            effort: Some(EffortSpec {
                thinking: Some(crate::claude_thinking::ThinkingCaps {
                    types: types.iter().map(|t| t.to_string()).collect(),
                    takes_effort: false,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }]
    };
    let server = server_key("anthropic", ANTHROPIC);
    for (adaptive_at, budget_at, newest) in [(1, 2, "enabled"), (2, 1, "adaptive")] {
        let mut cache = ModelCache::default();
        cache.record_success("a", ANTHROPIC, report(&["adaptive"]), adaptive_at);
        cache.record_success("b", ANTHROPIC, report(&["enabled"]), budget_at);
        assert_eq!(
            cache.thinking_on(&server, "claude-shared").unwrap().types,
            [newest]
        );
    }
}

#[test]
fn a_repeated_id_without_a_report_doesnt_hide_the_one_with_it() {
    // GH100 #109 re-review: one listing names `m` twice, the report second.
    let mut cache = ModelCache::default();
    cache.record_success(
        "a",
        ANTHROPIC,
        vec![
            ModelInfo {
                id: "m".into(),
                effort: None,
                ..Default::default()
            },
            ModelInfo {
                id: "m".into(),
                effort: Some(EffortSpec {
                    thinking: Some(crate::claude_thinking::ThinkingCaps {
                        types: vec!["enabled".into()],
                        takes_effort: false,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ],
        1,
    );
    let server = server_key("anthropic", ANTHROPIC);
    assert_eq!(cache.thinking_on(&server, "m").unwrap().types, ["enabled"]);
}

#[test]
fn a_suggestion_shows_after_two_rescued_turns_and_effort_ones_follow_the_style() {
    // GH100 product invariant 14b.
    let server = "http://gh107-suggest.test/v1";
    let conn = connection("custom", "custom", server, "m");
    let endpoint = rejections::endpoint_key("openai_compatible", server);
    let target = Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model: "m",
    };
    let effort = Omission::Effort {
        style: "reasoning_effort".into(),
    };
    let cache = ModelCache::default();
    rejections::credit(target, effort.clone(), 1);
    rejections::credit(target, effort.clone(), 1);
    assert!(
        cache.inspect(&conn, "m").suggestions.is_empty(),
        "two retries in one turn count once"
    );
    rejections::credit(target, effort.clone(), 2);
    rejections::credit(target, Omission::Replay, 3);
    rejections::credit(target, Omission::Replay, 4);
    assert_eq!(
        cache.inspect(&conn, "m").suggestions,
        [effort, Omission::Replay]
    );
    // Another send style on the same URL: the reasoning one only.
    let mut object = conn.clone();
    object.effort_style = Some(EffortStyle::ReasoningObject);
    assert_eq!(cache.inspect(&object, "m").suggestions, [Omission::Replay]);
}

#[test]
fn a_cache_from_before_windows_were_read_still_loads_and_unknown_ones_arent_written() {
    let old = r#"{"connections": {"c": {"server": "http://s", "models": [{"id": "m"}]}}}"#;
    let cache: ModelCache = serde_json::from_str(old).unwrap();
    let limits = cache.limits_reported("c", "openai_compatible", "http://s/", "m");
    assert_eq!(limits, crate::limits::ModelLimits::default());
    let written = serde_json::to_string(&cache).unwrap();
    assert!(!written.contains("context_window") && !written.contains("max_output"));
}

#[test]
fn a_model_listed_twice_has_the_smaller_limits() {
    let mut cache = ModelCache::default();
    let row = |context_window, max_output| ModelInfo {
        id: "m".into(),
        context_window,
        max_output,
        ..Default::default()
    };
    let models = vec![
        row(Some(9000), None),
        row(Some(8000), Some(70)),
        row(None, None),
    ];
    cache.record_success("c", "http://s", models, 1);
    let limits = cache.limits_reported("c", "openai_compatible", "http://s", "m");
    assert_eq!(limits.context_window, Some(8000));
    assert_eq!(limits.max_output, Some(70));
}
