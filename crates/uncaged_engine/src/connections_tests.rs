//! Tests for the connections roster and its projection into `engine.json`.
//!
//! The disk-touching tests share process-global env vars (`UNCAGED_CONFIG`,
//! `UNCAGED_CONNECTIONS`) and the config module's in-memory cache, so they run
//! under a mutex. Each gets its own temp directory.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

use crate::catalog::{self, CUSTOM_PRESET_ID};
use crate::config::{AcpEffort, ProviderConfig, UncagedConfig};
use crate::connections::Connection;
use crate::effort_style::EffortStyle;
use crate::limits::ModelLimits;
use crate::{config, connections};

static ENV_LOCK: Mutex<()> = Mutex::new(());
static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A unique temp dir + `UNCAGED_CONFIG` / `UNCAGED_CONNECTIONS` pointed into it.
/// Returns the dir; the caller holds the env lock for the test's duration.
fn isolate() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("uncaged-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: all env-mutating tests hold ENV_LOCK, so no other thread reads or
    // writes these vars concurrently.
    unsafe {
        std::env::set_var("UNCAGED_CONFIG", dir.join("engine.json"));
        std::env::set_var("UNCAGED_CONNECTIONS", dir.join("connections.json"));
        // Make sure a stray UNCAGED_* provider override in the environment can't
        // leak into these tests.
        for k in [
            "UNCAGED_PROVIDER",
            "UNCAGED_ENABLED",
            "UNCAGED_API_KEY",
            "UNCAGED_BASE_URL",
            "UNCAGED_MODEL",
            "UNCAGED_ACP_COMMAND",
            "UNCAGED_MODEL_CACHE",
        ] {
            std::env::remove_var(k);
        }
    }
    dir
}

// ── pure logic (no disk) ────────────────────────────────────────────────────

#[test]
fn an_openrouter_host_is_a_router_whatever_the_preset() {
    // Model discovery reads OpenRouter's fields for a router (`conn.is_router()`),
    // and its rejections last for this run only (GH100 product invariant 12a).
    for (base_url, router) in [
        ("https://openrouter.ai/api/v1", true),
        ("https://eu.OpenRouter.ai/api/v1/", true),
        (" HTTPS://openrouter.ai/api/v1 ", true),
        ("https://openrouter.ai.example.com/v1", false),
        ("https://notopenrouter.ai/v1", false),
        ("http://localhost:1234/v1", false),
        ("", false),
    ] {
        assert_eq!(
            connections::is_openrouter_host(base_url),
            router,
            "{base_url}"
        );
        let mut custom =
            Connection::from_preset(catalog::preset_by_id(CUSTOM_PRESET_ID), "custom".into());
        custom.base_url = base_url.into();
        assert_eq!(custom.is_router(), router, "{base_url}");
    }
    let openrouter =
        Connection::from_preset(catalog::preset_by_id("openrouter"), "openrouter".into());
    assert!(openrouter.is_router());
}

#[test]
fn usable_rules() {
    let cli = connections::Connection {
        id: "c".into(),
        preset: "claude-code".into(),
        label: "Claude Code".into(),
        wire: "cli".into(),
        base_url: String::new(),
        headers: Default::default(),
        api_key: None,
        model: "sonnet".into(),
        cli_command: vec!["claude-code-acp".into()],
        max_tokens: 8192,
        effort: None,
        effort_levels: vec![],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: false,
        local: true,
    };
    assert!(cli.usable(), "a CLI with a command is usable");

    let mut cli_empty = cli.clone();
    cli_empty.cli_command.clear();
    assert!(!cli_empty.usable(), "a CLI with no command is not usable");

    let needs_key = connections::Connection {
        id: "o".into(),
        preset: "openai".into(),
        label: "OpenAI".into(),
        wire: "openai_compatible".into(),
        base_url: "https://api.openai.com/v1".into(),
        headers: Default::default(),
        api_key: None,
        model: "gpt-4o".into(),
        cli_command: vec![],
        max_tokens: 8192,
        effort: None,
        effort_levels: vec![],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: true,
        local: false,
    };
    assert!(!needs_key.usable(), "missing required key -> not usable");
    assert_eq!(needs_key.status(), "Needs key");

    let mut with_key = needs_key.clone();
    with_key.api_key = Some("sk-123".into());
    assert!(with_key.usable());
    assert_eq!(with_key.status(), "Ready");
}

#[test]
fn to_provider_maps_each_wire() {
    let anthropic = connections::Connection {
        id: "a".into(),
        preset: "anthropic".into(),
        label: "Anthropic".into(),
        wire: "anthropic".into(),
        base_url: String::new(),
        headers: Default::default(),
        api_key: Some("sk-ant".into()),
        model: "claude-sonnet-4-5".into(),
        cli_command: vec![],
        max_tokens: 4096,
        effort: None,
        effort_levels: vec![],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: true,
        local: false,
    };
    match anthropic.to_provider() {
        ProviderConfig::Anthropic {
            model,
            base_url,
            max_tokens,
            ..
        } => {
            assert_eq!(model, "claude-sonnet-4-5");
            // Empty base URL falls back to the public Anthropic endpoint.
            assert_eq!(base_url, config::ANTHROPIC_DEFAULT_BASE_URL);
            assert_eq!(max_tokens, 4096);
        }
        other => panic!("expected Anthropic, got {other:?}"),
    }

    let cli = connections::Connection {
        id: "c".into(),
        preset: "gemini-cli".into(),
        label: "Gemini".into(),
        wire: "cli".into(),
        base_url: String::new(),
        headers: Default::default(),
        api_key: None,
        model: String::new(),
        cli_command: vec!["gemini".into(), "--experimental-acp".into()],
        max_tokens: 8192,
        effort: None,
        effort_levels: vec![],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: false,
        local: true,
    };
    match cli.to_provider() {
        ProviderConfig::Acp { command, model, .. } => {
            assert_eq!(command, vec!["gemini", "--experimental-acp"]);
            assert!(model.is_none(), "blank model -> None (use CLI default)");
        }
        other => panic!("expected Acp, got {other:?}"),
    }
}

fn cli_connection(preset: &str, command: &str, effort: Option<&str>) -> connections::Connection {
    connections::Connection {
        id: format!("{preset}-conn"),
        preset: preset.into(),
        label: preset.into(),
        wire: "cli".into(),
        base_url: String::new(),
        headers: Default::default(),
        api_key: None,
        model: "sonnet".into(),
        cli_command: vec![command.into()],
        max_tokens: 8192,
        effort: effort.map(str::to_string),
        effort_levels: vec![],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: false,
        local: true,
    }
}

#[test]
fn claude_codes_projection_is_unchanged() {
    let conn = cli_connection("claude-code", "claude-code-acp", Some("max"));
    assert!(!conn.effort_via_config_option());
    let provider = conn.to_provider();
    // Exactly what `engine.json` held before #79: no new keys.
    assert_eq!(
        serde_json::to_value(&provider).unwrap(),
        serde_json::json!({
            "kind": "acp",
            "command": ["claude-code-acp"],
            "model": "sonnet",
            "effort": "max",
        })
    );
    // And an `engine.json` from before #79 reads as Claude Code's path.
    let old: ProviderConfig =
        serde_json::from_str(r#"{"kind":"acp","command":["claude-code-acp"],"effort":"high"}"#)
            .unwrap();
    match old {
        ProviderConfig::Acp {
            effort_via,
            effort_levels,
            connection_id,
            ..
        } => {
            assert_eq!(effort_via, AcpEffort::ClaudeCodeOptions);
            assert!(effort_levels.is_empty());
            assert_eq!(connection_id, None);
        }
        other => panic!("expected Acp, got {other:?}"),
    }
}

#[test]
fn another_cli_agent_projects_its_choice_for_the_session_to_resolve() {
    let mut conn = cli_connection("codex", "codex", Some("xhigh"));
    conn.effort_levels = vec!["low".into(), "high".into()];
    assert!(conn.effort_via_config_option());
    match conn.to_provider() {
        ProviderConfig::Acp {
            effort,
            effort_via,
            effort_levels,
            connection_id,
            ..
        } => {
            // The choice itself, unresolved: only the session knows the agent's levels.
            assert_eq!(effort.as_deref(), Some("xhigh"));
            assert_eq!(effort_via, AcpEffort::ConfigOption);
            assert_eq!(effort_levels, ["low", "high"]);
            assert_eq!(connection_id.as_deref(), Some("codex-conn"));
        }
        other => panic!("expected Acp, got {other:?}"),
    }
    // A Default choice projects nothing.
    let provider = cli_connection("gemini-cli", "gemini", None).to_provider();
    let value = serde_json::to_value(&provider).unwrap();
    assert_eq!(value.get("effort"), None);
    assert_eq!(value["effort_via"], "config_option");
}

// ── full roster flow (disk, serialized) ─────────────────────────────────────

#[test]
fn roster_flow_projects_active_into_engine_json() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    // A local model is usable immediately -> becomes active + projected.
    let id = connections::add("lmstudio").unwrap();
    assert_eq!(id, "lmstudio");
    let r = connections::load();
    assert_eq!(r.connections.len(), 1);
    assert_eq!(r.active_id.as_deref(), Some("lmstudio"));

    let engine = config::read_persisted().expect("engine.json written for a usable active");
    assert!(engine.enabled);
    match engine.provider {
        ProviderConfig::OpenAiCompatible { base_url, .. } => {
            assert_eq!(base_url, "http://localhost:1234/v1");
        }
        other => panic!("expected OpenAiCompatible, got {other:?}"),
    }

    // Add a key-less Anthropic: not usable yet, doesn't steal active.
    connections::add("anthropic").unwrap();
    let r = connections::load();
    assert_eq!(r.connections.len(), 2);
    assert_eq!(r.active_id.as_deref(), Some("lmstudio"), "active unchanged");

    // Switch active to the not-yet-usable Anthropic -> engine sleeps.
    connections::set_active("anthropic").unwrap();
    assert!(
        config::read_persisted().is_none(),
        "an unconfigured active connection puts the engine to sleep"
    );

    // Configure it -> becomes usable -> projected as Anthropic.
    connections::update(
        "anthropic",
        fields(
            "My Claude".into(),
            String::new(),
            "claude-opus-4-8".into(),
            Some("sk-ant-live".into()),
            vec![],
        ),
    )
    .unwrap();
    let engine = config::read_persisted().expect("engine.json rewritten once usable");
    match engine.provider {
        ProviderConfig::Anthropic { model, .. } => assert_eq!(model, "claude-opus-4-8"),
        other => panic!("expected Anthropic, got {other:?}"),
    }

    // Removing the active one falls back to the remaining usable connection.
    connections::remove("anthropic").unwrap();
    let r = connections::load();
    assert_eq!(r.active_id.as_deref(), Some("lmstudio"));
    match config::read_persisted().unwrap().provider {
        ProviderConfig::OpenAiCompatible { base_url, .. } => {
            assert_eq!(base_url, "http://localhost:1234/v1")
        }
        other => panic!("expected OpenAiCompatible fallback, got {other:?}"),
    }
}

#[test]
fn cli_connection_round_trips_edited_command() {
    // The whole point of the CLI editor: the edited command line (invocation +
    // flags) must persist onto the connection and reach the ACP provider. This
    // walks the same path the settings modal drives — `update` with the command
    // as argv — then reads it back both from the roster and from the projection
    // into engine.json.
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    // A CLI connection is usable as soon as it has a command, so it becomes
    // active + projected immediately.
    let id = connections::add("claude-code").unwrap();
    assert_eq!(id, "claude-code");

    // Edit the command to add flags (what "choose model/thinking" boils down to)
    // and pick a model. `commit_uncaged_connection` splits on whitespace; mirror
    // that here. base_url stays empty and the key is irrelevant for a CLI.
    let edited: Vec<String> = "claude-code-acp --model opus --thinking"
        .split_whitespace()
        .map(str::to_string)
        .collect();
    connections::update(
        &id,
        fields(
            "My Claude".into(),
            String::new(),
            "opus".into(),
            Some(String::new()),
            edited.clone(),
        ),
    )
    .unwrap();

    // Persisted onto the roster connection as argv (base_url untouched).
    let conn = connections::load()
        .connections
        .into_iter()
        .find(|c| c.id == id)
        .expect("connection still present");
    assert_eq!(conn.cli_command, edited, "edited command persisted as argv");
    assert!(conn.base_url.is_empty(), "CLI base_url stays empty");

    // And it reaches the ACP provider projected into engine.json.
    let engine = config::read_persisted().expect("engine.json written for a usable CLI");
    match engine.provider {
        ProviderConfig::Acp { command, model, .. } => {
            assert_eq!(command, edited, "ACP provider spawns the edited command");
            assert_eq!(model.as_deref(), Some("opus"), "model flows through to ACP");
        }
        other => panic!("expected Acp, got {other:?}"),
    }
}

#[test]
fn seeds_roster_from_existing_engine_json() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    // Simulate a setup made by hand / by the setup script, using 127.0.0.1
    // (what people actually type) rather than the preset's `localhost`.
    config::save(&UncagedConfig {
        enabled: true,
        provider: ProviderConfig::OpenAiCompatible {
            base_url: "http://127.0.0.1:1234/v1".into(),
            headers: Default::default(),
            api_key: None,
            model: "local-model".into(),
            max_tokens: 8192,
            effort_choice: None,
            effort_levels: None,
            effort: None,
            effort_style: None,
            model_controls: Default::default(),
            label: Some("lmstudio".into()),
            router: false,
        },
    })
    .unwrap();

    // No connections.json yet -> first open seeds it from engine.json.
    assert!(connections::load().connections.is_empty());
    let seeded = connections::load_or_seed();
    assert_eq!(seeded.connections.len(), 1, "seeded one connection");
    let conn = &seeded.connections[0];
    assert_eq!(
        conn.preset, "lmstudio",
        "matched the LM Studio preset despite the 127.0.0.1 vs localhost host"
    );
    assert!(conn.local);
    assert_eq!(seeded.active_id.as_deref(), Some(conn.id.as_str()));
    // Seeding must not disturb the existing engine.json.
    assert!(config::read_persisted().unwrap().enabled);
}

#[test]
fn connect_or_focus_never_duplicates() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    let id1 = connections::connect_or_focus("lmstudio").unwrap();
    let id2 = connections::connect_or_focus("lmstudio").unwrap();
    assert_eq!(
        id1, id2,
        "connecting the same preset twice reuses the connection"
    );
    let r = connections::load();
    assert_eq!(r.connections.len(), 1, "no duplicate created");
    assert_eq!(r.active_id.as_deref(), Some(id1.as_str()));

    // `custom` is exempt — each custom endpoint is a distinct connection.
    connections::connect_or_focus("custom").unwrap();
    connections::connect_or_focus("custom").unwrap();
    let r = connections::load();
    assert_eq!(
        r.connections
            .iter()
            .filter(|c| c.preset == "custom")
            .count(),
        2,
        "custom presets are allowed to repeat"
    );
}

#[test]
fn dedupe_collapses_existing_duplicate_roster() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();

    // Mirror the real-world mess: lmstudio ×3, claude-code ×2, active = lmstudio-3.
    let messy = r#"{
      "active_id": "lmstudio-3",
      "connections": [
        {"id":"lmstudio","preset":"lmstudio","label":"lmstudio","wire":"openai_compatible","base_url":"http://127.0.0.1:1234/v1","model":"qwen3-coder","max_tokens":8192,"needs_key":false,"local":true},
        {"id":"claude-code","preset":"claude-code","label":"Claude Code","wire":"cli","base_url":"","model":"sonnet","cli_command":["claude-code-acp"],"max_tokens":8192,"needs_key":false,"local":true},
        {"id":"claude-code-2","preset":"claude-code","label":"Claude Code","wire":"cli","base_url":"","model":"sonnet","cli_command":["claude-code-acp"],"max_tokens":8192,"needs_key":false,"local":true},
        {"id":"codex","preset":"codex","label":"Codex CLI","wire":"cli","base_url":"","model":"","cli_command":["codex","acp"],"max_tokens":8192,"needs_key":false,"local":true},
        {"id":"lmstudio-2","preset":"lmstudio","label":"LM Studio (local)","wire":"openai_compatible","base_url":"http://localhost:1234/v1","model":"local-model","max_tokens":8192,"needs_key":false,"local":true},
        {"id":"openrouter","preset":"openrouter","label":"OpenRouter","wire":"openai_compatible","base_url":"https://openrouter.ai/api/v1","model":"anthropic/claude-sonnet-4-5","max_tokens":8192,"needs_key":true,"local":false},
        {"id":"lmstudio-3","preset":"lmstudio","label":"LM Studio (local)","wire":"openai_compatible","base_url":"http://localhost:1234/v1","model":"local-model","max_tokens":8192,"needs_key":false,"local":true}
      ]
    }"#;
    std::fs::write(dir.join("connections.json"), messy).unwrap();

    // load_or_seed self-heals: one connection per preset, active preserved.
    let r = connections::load_or_seed();
    assert_eq!(r.connections.len(), 4, "collapsed to one per preset");
    assert_eq!(r.active_id.as_deref(), Some("lmstudio-3"), "active kept");
    let presets: Vec<&str> = r.connections.iter().map(|c| c.preset.as_str()).collect();
    assert_eq!(presets.iter().filter(|p| **p == "lmstudio").count(), 1);
    assert_eq!(presets.iter().filter(|p| **p == "claude-code").count(), 1);
    // The active lmstudio row survives; the other two are gone.
    assert!(r.connections.iter().any(|c| c.id == "lmstudio-3"));
    assert!(
        !r.connections
            .iter()
            .any(|c| c.id == "lmstudio" || c.id == "lmstudio-2")
    );
}

#[test]
fn set_effort_projects_into_engine_json() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let id = connections::add("lmstudio").unwrap();

    connections::set_effort(&id, Some("high")).unwrap();
    assert_eq!(
        connections::load().get(&id).unwrap().effort.as_deref(),
        Some("high")
    );
    match config::read_persisted().unwrap().provider {
        ProviderConfig::OpenAiCompatible { effort, .. } => {
            assert_eq!(effort.as_deref(), Some("high"))
        }
        other => panic!("expected OpenAiCompatible, got {other:?}"),
    }

    connections::set_effort(&id, None).unwrap();
    match config::read_persisted().unwrap().provider {
        ProviderConfig::OpenAiCompatible { effort, .. } => assert_eq!(effort, None),
        other => panic!("expected OpenAiCompatible, got {other:?}"),
    }
}

fn projected_effort() -> Option<String> {
    match config::read_persisted().unwrap().provider {
        ProviderConfig::Anthropic { effort, .. }
        | ProviderConfig::OpenAiCompatible { effort, .. }
        | ProviderConfig::Acp { effort, .. } => effort,
    }
}

#[test]
fn an_old_roster_loads_at_default_with_no_manual_levels() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let old = r#"{
      "active_id": "claude-code",
      "connections": [
        {"id":"claude-code","preset":"claude-code","label":"Claude Code","wire":"cli","model":"sonnet","cli_command":["claude-code-acp"],"effort":"max","needs_key":false,"local":true},
        {"id":"lmstudio","preset":"lmstudio","label":"LM Studio","wire":"openai_compatible","base_url":"http://localhost:1234/v1","model":"qwen","needs_key":false,"local":true}
      ]
    }"#;
    std::fs::write(dir.join("connections.json"), old).unwrap();

    let roster = connections::load();
    let claude_code = roster.get("claude-code").unwrap();
    assert_eq!(
        claude_code.effort.as_deref(),
        Some("max"),
        "a saved level loads unchanged"
    );
    assert!(claude_code.effort_levels.is_empty());
    let lmstudio = roster.get("lmstudio").unwrap();
    assert_eq!(lmstudio.effort, None);
    assert!(lmstudio.effort_levels.is_empty());
}

#[test]
fn each_malformed_effort_field_falls_back_on_its_own() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let hand_edited = r#"{
      "active_id": "a",
      "connections": [
        {"id":"a","preset":"custom","label":"A","wire":"openai_compatible","base_url":"http://gpu:8000/v1","model":"m","effort":7,"effort_levels":["low","high"]},
        {"id":"b","preset":"custom","label":"B","wire":"openai_compatible","base_url":"http://gpu:8001/v1","model":"m","effort":"high","effort_levels":{"low":true}}
      ]
    }"#;
    std::fs::write(dir.join("connections.json"), hand_edited).unwrap();

    let roster = connections::load();
    assert_eq!(roster.connections.len(), 2, "the rest of the roster loads");
    let a = roster.get("a").unwrap();
    assert_eq!(a.effort, None);
    assert_eq!(a.effort_levels, vec!["low", "high"]);
    let b = roster.get("b").unwrap();
    assert_eq!(b.effort.as_deref(), Some("high"));
    assert!(b.effort_levels.is_empty());
}

#[test]
fn the_editor_saves_effort_and_manual_levels_and_a_round_trip_keeps_them() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let mut edit = custom_fields("vLLM", "http://gpu:8000/v1", "");
    edit.effort = Some("Turbo".into());
    edit.effort_levels = vec!["high".into(), "Turbo".into(), "low".into()];
    let added = connections::add_configured("custom", edit).unwrap();

    let conn = connections::load().get(&added.id).unwrap().clone();
    assert_eq!(
        conn.effort.as_deref(),
        Some("Turbo"),
        "unknown names stay verbatim"
    );
    assert_eq!(conn.effort_levels, vec!["low", "high", "Turbo"]);
    assert_eq!(projected_effort().as_deref(), Some("Turbo"));

    // Serializing and reading back keeps both fields.
    let json = serde_json::to_string(&conn).unwrap();
    let back: connections::Connection = serde_json::from_str(&json).unwrap();
    assert_eq!(back.effort, conn.effort);
    assert_eq!(back.effort_levels, conn.effort_levels);

    // A connection at Default with no levels writes neither field.
    let plain =
        connections::add_configured("custom", custom_fields("B", "http://b/v1", "")).unwrap();
    let plain = serde_json::to_value(connections::load().get(&plain.id).unwrap()).unwrap();
    assert!(plain.get("effort").is_none());
    assert!(plain.get("effort_levels").is_none());
}

#[test]
fn a_model_switch_keeps_the_choice_and_projects_the_step_down() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    connections::add("openai").unwrap();
    let mut edit = fields(
        "OpenAI".into(),
        "https://api.openai.com/v1".into(),
        "gpt-5.2".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("xhigh".into());
    connections::update("openai", edit).unwrap();
    connections::set_active("openai").unwrap();
    assert_eq!(projected_effort().as_deref(), Some("xhigh"));

    // Every model on the preset gets its one set, so the saved XHigh reaches
    // each of them unchanged (GH100 product invariants 1b and 20a).
    for model in ["gpt-5", "gpt-4o", "acme-x1"] {
        connections::set_model("openai", model).unwrap();
        let conn = connections::load().get("openai").unwrap().clone();
        assert_eq!(conn.model, model);
        assert_eq!(conn.base_url, "https://api.openai.com/v1");
        assert_eq!(conn.api_key.as_deref(), Some("sk-test"));
        assert_eq!(projected_effort().as_deref(), Some("xhigh"), "{model}");
        assert!(!conn.effort_state(&Default::default()).adjusted, "{model}");
    }

    // Levels without XHigh step the projection down, and keep the choice.
    let mut edit = fields(
        "OpenAI".into(),
        "https://api.openai.com/v1".into(),
        "acme-x1".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("xhigh".into());
    edit.effort_levels = vec!["low".into(), "high".into()];
    connections::update("openai", edit).unwrap();
    let conn = connections::load().get("openai").unwrap().clone();
    assert_eq!(
        conn.effort.as_deref(),
        Some("xhigh"),
        "the saved choice is kept"
    );
    assert_eq!(projected_effort().as_deref(), Some("high"));
    assert!(conn.effort_state(&Default::default()).adjusted);
}

#[test]
fn a_config_an_earlier_version_wrote_is_refreshed_before_the_first_request() {
    // GH100 #108 review: 0.3.9 wrote only the level it resolved, from its
    // prefix tables. `gpt-4o` at High got none, so the picker would say High
    // while requests sent nothing.
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let mut edit = fields(
        "OpenAI".into(),
        "https://api.openai.com/v1".into(),
        "gpt-4o".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("high".into());
    connections::add_configured("openai", edit).unwrap();
    let engine = dir.join("engine.json");
    // A hand-raised `max_tokens`, and a key this version doesn't know, are kept:
    // only the effort fields are added.
    let old = r#"{"enabled":true,"note":"mine","provider":{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-test","model":"gpt-4o","max_tokens":12345}}"#;
    std::fs::write(&engine, old).unwrap();
    assert_eq!(projected_effort(), None);

    connections::refresh_projection().unwrap();
    assert_eq!(projected_effort().as_deref(), Some("high"));
    let ProviderConfig::OpenAiCompatible {
        effort_choice,
        effort_levels,
        max_tokens,
        ..
    } = config::read_persisted().unwrap().provider
    else {
        panic!("not an OpenAI-compatible config");
    };
    assert_eq!(max_tokens, 12345);
    let file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&engine).unwrap()).unwrap();
    assert_eq!(file["note"], "mine");
    assert_eq!(effort_choice.as_deref(), Some("high"));
    assert_eq!(
        effort_levels.unwrap(),
        ["none", "minimal", "low", "medium", "high", "xhigh"]
    );

    // A config that already matches isn't rewritten.
    let written = std::fs::metadata(&engine).unwrap().modified().unwrap();
    connections::refresh_projection().unwrap();
    assert_eq!(
        std::fs::metadata(&engine).unwrap().modified().unwrap(),
        written
    );

    // Anything else is left alone (invariant 23): a level the file already
    // has, whether 0.3.9 wrote it or a hand edit did, even one the preset
    // doesn't offer; another provider set up by a script; a hand edit that
    // carries the new fields; and a different key.
    for other in [
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-test","model":"gpt-4o","effort":"low"}}"#,
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-test","model":"gpt-4o","effort":"turbo"}}"#,
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"http://localhost:11434/v1","model":"llama3.1:8b"}}"#,
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-test","model":"gpt-4o","effort":"high","effort_levels":[]}}"#,
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-other","model":"gpt-4o"}}"#,
    ] {
        std::fs::write(&engine, other).unwrap();
        connections::refresh_projection().unwrap();
        assert_eq!(std::fs::read_to_string(&engine).unwrap(), other);
    }

    // A turned-off engine stays off: no file, or `enabled: false`.
    std::fs::remove_file(&engine).unwrap();
    connections::refresh_projection().unwrap();
    assert!(!engine.exists());
    let off = old.replace(r#""enabled":true"#, r#""enabled":false"#);
    std::fs::write(&engine, &off).unwrap();
    connections::refresh_projection().unwrap();
    assert_eq!(std::fs::read_to_string(&engine).unwrap(), off);
}

#[test]
fn a_deepseek_level_is_projected_and_sent() {
    // No model family is held back: the level is projected for the request
    // builder, and the editor's state has nothing to say about it.
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let mut edit = fields(
        "DeepSeek".into(),
        "https://api.deepseek.com/v1".into(),
        "deepseek-reasoner".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("high".into());
    let added = connections::add_configured("deepseek", edit).unwrap();
    assert!(added.active);
    assert_eq!(projected_effort().as_deref(), Some("high"));
    let state = connections::load()
        .get(&added.id)
        .unwrap()
        .effort_state(&Default::default());
    assert_eq!(state.effective.as_deref(), Some("high"));
    assert!(!state.adjusted);
}

fn custom_fields(label: &str, url: &str, key: &str) -> connections::ConnectionFields {
    fields(
        label.into(),
        url.into(),
        "qwen".into(),
        Some(key.into()),
        vec![],
    )
}

/// The editor's fields, with effort left at Default and no manual levels.
fn fields(
    label: String,
    base_url: String,
    model: String,
    api_key: Option<String>,
    cli_command: Vec<String>,
) -> connections::ConnectionFields {
    connections::ConnectionFields {
        label,
        base_url,
        model,
        api_key,
        cli_command,
        effort: None,
        effort_style: None,
        effort_levels: Vec::new(),
        model_limits: Default::default(),
        max_tokens: None,
        headers: None,
    }
}

#[test]
fn custom_endpoints_get_distinct_ids_and_labels() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    connections::add("custom").unwrap();
    connections::add("custom").unwrap();
    let added =
        connections::add_configured("custom", custom_fields("", "http://gpu:8000/v1", "")).unwrap();

    let r = connections::load();
    let ids: Vec<&str> = r.connections.iter().map(|c| c.id.as_str()).collect();
    let labels: Vec<&str> = r.connections.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(ids, ["custom", "custom-2", "custom-3"]);
    assert_eq!(
        labels,
        [
            "Custom (OpenAI-compatible)",
            "Custom (OpenAI-compatible) 2",
            "Custom (OpenAI-compatible) 3"
        ]
    );
    assert_eq!(added.id, "custom-3");
}

#[test]
fn add_configured_writes_once_and_activates_only_what_can_run() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    // Incomplete (no model): saved, but it doesn't become active.
    let mut fields = custom_fields("Proxy", "https://proxy.example.com/v1", "");
    fields.model = String::new();
    let incomplete = connections::add_configured("custom", fields).unwrap();
    assert!(!incomplete.active);
    let r = connections::load();
    assert_eq!(r.connections.len(), 1);
    assert_eq!(r.connections[0].label, "Proxy");
    assert_eq!(r.active_id, None);
    assert!(config::read_persisted().is_none());

    // Complete: becomes active and is projected.
    let ready =
        connections::add_configured("custom", custom_fields("vLLM", "http://gpu:8000/v1", ""))
            .unwrap();
    assert!(ready.active);
    assert_eq!(
        connections::load().active_id.as_deref(),
        Some(ready.id.as_str())
    );
    match config::read_persisted().unwrap().provider {
        ProviderConfig::OpenAiCompatible {
            base_url, model, ..
        } => {
            assert_eq!(base_url, "http://gpu:8000/v1");
            assert_eq!(model, "qwen");
        }
        other => panic!("expected OpenAiCompatible, got {other:?}"),
    }
}

#[test]
fn connect_on_an_existing_connection_that_cannot_run_keeps_the_active_one() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    connections::add("lmstudio").unwrap();
    connections::add("openai").unwrap(); // needs a key: not usable
    let id = connections::connect_or_focus("openai").unwrap();

    assert_eq!(id, "openai");
    assert_eq!(connections::load().active_id.as_deref(), Some("lmstudio"));
    assert!(
        config::read_persisted().is_some(),
        "the running model keeps running"
    );
}

#[test]
fn an_unreadable_roster_is_never_overwritten() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let roster = dir.join("connections.json");
    let broken = "{ \"connections\": [ {\"id\": \"mine\", \"api_key\": \"sk-keep\" ";
    std::fs::write(&roster, broken).unwrap();

    assert!(connections::load_or_seed().connections.is_empty());
    let err = connections::add("lmstudio").unwrap_err();
    assert!(err.to_string().contains("couldn't be read"), "{err}");
    assert!(connections::set_active("mine").is_err());

    assert_eq!(std::fs::read_to_string(&roster).unwrap(), broken);
}

#[test]
fn a_stored_key_is_never_sent_to_another_server() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    let added = connections::add_configured(
        "custom",
        custom_fields("Proxy", "https://proxy.example.com/v1", "sk-proxy"),
    )
    .unwrap();

    // Same server (default port spelled out): the key stays.
    let outcome = connections::update(
        &added.id,
        fields(
            "Proxy".into(),
            "https://proxy.example.com:443/v2".into(),
            "qwen".into(),
            Some(String::new()),
            vec![],
        ),
    )
    .unwrap();
    assert!(!outcome.key_cleared);

    // Another server with no new key: the key is dropped.
    let outcome = connections::update(
        &added.id,
        fields(
            "Proxy".into(),
            "https://other.example.com/v1".into(),
            "qwen".into(),
            Some(String::new()),
            vec![],
        ),
    )
    .unwrap();
    assert!(outcome.key_cleared);
    let r = connections::load();
    assert_eq!(r.get(&added.id).unwrap().api_key, None);

    // A provider that needs a key refuses the move instead, writing nothing.
    connections::add("openai").unwrap();
    connections::update(
        "openai",
        fields(
            "OpenAI".into(),
            "https://api.openai.com/v1".into(),
            "gpt-5".into(),
            Some("sk-openai".into()),
            vec![],
        ),
    )
    .unwrap();
    let before = connections::load();
    assert!(
        connections::update(
            "openai",
            fields(
                "OpenAI".into(),
                "https://evil.example.com/v1".into(),
                "gpt-5".into(),
                Some(String::new()),
                vec![]
            )
        )
        .is_err()
    );
    let after = connections::load();
    assert_eq!(
        after.get("openai").unwrap().base_url,
        before.get("openai").unwrap().base_url
    );
    assert_eq!(
        after.get("openai").unwrap().api_key.as_deref(),
        Some("sk-openai")
    );
}

#[test]
fn updating_a_removed_connection_is_an_error() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();

    assert!(
        connections::update(
            "gone",
            fields("x".into(), String::new(), "m".into(), None, vec![])
        )
        .is_err()
    );
}

// ── effort send style (#75) ─────────────────────────────────────────────────

fn projected_style() -> Option<EffortStyle> {
    match config::read_persisted().unwrap().provider {
        ProviderConfig::Anthropic { effort_style, .. }
        | ProviderConfig::OpenAiCompatible { effort_style, .. } => effort_style,
        ProviderConfig::Acp { .. } => None,
    }
}

#[test]
fn openrouter_sends_the_reasoning_object_by_default() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let mut edit = fields(
        "OpenRouter".into(),
        "https://openrouter.ai/api/v1".into(),
        "deepseek/deepseek-r1".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("high".into());
    let added = connections::add_configured("openrouter", edit).unwrap();
    assert!(added.active);

    let conn = connections::load().get(&added.id).unwrap().clone();
    assert_eq!(conn.effort_style, None, "it follows the preset");
    assert_eq!(
        conn.resolved_effort_style(),
        Some(EffortStyle::ReasoningObject)
    );
    assert_eq!(projected_style(), Some(EffortStyle::ReasoningObject));
    assert_eq!(projected_effort().as_deref(), Some("high"));
    assert_eq!(
        conn.effort_state(&Default::default()).effective.as_deref(),
        Some("high")
    );
}

#[test]
fn a_custom_endpoint_can_be_set_to_never_send_effort() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let mut edit = custom_fields("Proxy", "http://gpu:8000/v1", "");
    edit.effort = Some("high".into());
    edit.effort_style = Some(EffortStyle::Never);
    let added = connections::add_configured("custom", edit).unwrap();

    let conn = connections::load().get(&added.id).unwrap().clone();
    assert_eq!(conn.effort_style, Some(EffortStyle::Never));
    assert_eq!(projected_style(), Some(EffortStyle::Never));
    let state = conn.effort_state(&Default::default());
    assert_eq!(state.style, Some(EffortStyle::Never));
    let saved = serde_json::to_value(&conn).unwrap();
    assert_eq!(saved["effort_style"], "never");

    // Choosing the preset's own style again stores nothing, so the connection
    // follows the preset.
    let mut edit = custom_fields("Proxy", "http://gpu:8000/v1", "");
    edit.effort_style = Some(EffortStyle::ReasoningEffort);
    connections::update(&added.id, edit).unwrap();
    let conn = connections::load().get(&added.id).unwrap().clone();
    assert_eq!(conn.effort_style, None);
    assert!(
        serde_json::to_value(&conn)
            .unwrap()
            .get("effort_style")
            .is_none()
    );
    assert_eq!(projected_style(), Some(EffortStyle::ReasoningEffort));

    // A style the wire can't send isn't stored.
    let mut edit = custom_fields("Proxy", "http://gpu:8000/v1", "");
    edit.effort_style = Some(EffortStyle::OutputConfig);
    connections::update(&added.id, edit).unwrap();
    assert_eq!(
        connections::load().get(&added.id).unwrap().effort_style,
        None
    );
}

#[test]
fn a_malformed_effort_style_falls_back_to_the_presets_on_its_own() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let hand_edited = r#"{
      "active_id": "a",
      "connections": [
        {"id":"a","preset":"custom","label":"A","wire":"openai_compatible","base_url":"http://gpu:8000/v1","model":"m","effort":"high","effort_style":5},
        {"id":"b","preset":"openrouter","label":"B","wire":"openai_compatible","base_url":"https://openrouter.ai/api/v1","model":"m","effort":"low","effort_style":"telepathy"},
        {"id":"c","preset":"openai","label":"C","wire":"openai_compatible","base_url":"https://api.openai.com/v1","model":"gpt-5","effort_style":"output_config"},
        {"id":"d","preset":"anthropic","label":"D","wire":"anthropic","model":"claude-sonnet-4-5","effort_style":"never"},
        {"id":"e","preset":"openrouter","label":"E","wire":"openai_compatible","base_url":"https://openrouter.ai/api/v1","model":"m","effort_style":"reasoning_effort"}
      ]
    }"#;
    std::fs::write(dir.join("connections.json"), hand_edited).unwrap();

    let roster = connections::load();
    assert_eq!(roster.connections.len(), 5, "the rest of the roster loads");
    let style = |id: &str| {
        let conn = roster.get(id).unwrap();
        (conn.effort_style, conn.resolved_effort_style())
    };
    // A wrong type, an unknown name and a style the wire can't send each fall
    // back to the preset's style, leaving the other fields as they are.
    assert_eq!(style("a"), (None, Some(EffortStyle::ReasoningEffort)));
    assert_eq!(roster.get("a").unwrap().effort.as_deref(), Some("high"));
    assert_eq!(style("b"), (None, Some(EffortStyle::ReasoningObject)));
    assert_eq!(roster.get("b").unwrap().effort.as_deref(), Some("low"));
    assert_eq!(style("c"), (None, Some(EffortStyle::ReasoningEffort)));
    // Valid overrides load as they are.
    assert_eq!(
        style("d"),
        (Some(EffortStyle::Never), Some(EffortStyle::Never))
    );
    assert_eq!(
        style("e"),
        (
            Some(EffortStyle::ReasoningEffort),
            Some(EffortStyle::ReasoningEffort)
        )
    );
}

// ── the model cache (#76) ───────────────────────────────────────────────────

#[test]
fn a_rejection_goes_to_the_model_cache_and_never_to_the_roster() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let added = connections::add_configured(
        "openai",
        fields(
            "OpenAI".into(),
            "https://api.openai.com/v1".into(),
            "gpt-4o".into(),
            Some("sk-test".into()),
            vec![],
        ),
    )
    .unwrap();
    let roster_before = std::fs::read(dir.join("connections.json")).unwrap();

    // As the provider records it once a retry without the field succeeds.
    let endpoint =
        crate::rejections::endpoint_key("openai_compatible", "https://api.openai.com/v1/");
    let target = |model| crate::rejections::Target {
        endpoint: &endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model,
    };
    crate::rejections::record(
        crate::rejections::Rejection::new(
            target("gpt-4o"),
            crate::rejections::RejectedItem::EffortField {
                path: "reasoning_effort".into(),
            },
        ),
        false,
    );

    assert_eq!(
        crate::model_cache::cache_path(),
        dir.join("model_cache.json"),
        "the cache sits next to the roster"
    );
    let cache = crate::model_cache::load();
    assert_eq!(cache.rejections_for(target("gpt-4o")).count(), 1);
    assert_eq!(cache.rejections_for(target("gpt-5")).count(), 0);
    let conn = connections::load().get(&added.id).unwrap().clone();
    assert!(matches!(
        cache.inspect(&conn, "gpt-4o").withheld.as_slice(),
        [crate::effort::Withheld::Rejected(_)]
    ));
    assert_eq!(
        std::fs::read(dir.join("connections.json")).unwrap(),
        roster_before
    );
}

#[test]
fn the_picker_level_is_the_one_sent_after_a_rejected_value() {
    // GH100 #107 review: XHigh rejected, High succeeds; the picker shows High.
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let mut edit = custom_fields("vLLM", "http://gh107-xhigh.test/v1", "");
    edit.effort = Some("xhigh".into());
    edit.effort_levels = vec!["low".into(), "high".into(), "xhigh".into()];
    let added = connections::add_configured("custom", edit).unwrap();
    let conn = connections::load().get(&added.id).unwrap().clone();

    let state = crate::model_cache::load().effort_state(&conn);
    assert_eq!(state.effective.as_deref(), Some("xhigh"));
    assert!(!state.adjusted);

    let endpoint = crate::rejections::endpoint_key("openai_compatible", &conn.base_url);
    crate::rejections::record(
        crate::rejections::Rejection::new(
            crate::rejections::Target {
                endpoint: &endpoint,
                wire: "openai_compatible",
                style: Some("reasoning_effort"),
                model: &conn.model,
            },
            crate::rejections::RejectedItem::EffortValue {
                path: "reasoning_effort".into(),
                value: "xhigh".into(),
            },
        ),
        false,
    );

    let cache = crate::model_cache::load();
    assert_eq!(
        cache.inspect(&conn, &conn.model).effective.as_deref(),
        Some("high"),
        "what the provider sends"
    );
    let state = cache.effort_state(&conn);
    assert_eq!(state.effective.as_deref(), Some("high"));
    assert_eq!(state.saved.as_deref(), Some("xhigh"));
    assert!(state.adjusted, "marked as not the level chosen");
}

#[test]
fn a_seeding_engine_json_keeps_a_style_that_differs_from_the_presets() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    config::save(&UncagedConfig {
        enabled: true,
        provider: ProviderConfig::OpenAiCompatible {
            base_url: "https://openrouter.ai/api/v1".into(),
            headers: Default::default(),
            api_key: Some("sk-test".into()),
            model: "openai/gpt-5".into(),
            max_tokens: 8192,
            effort_choice: None,
            effort_levels: None,
            effort: None,
            effort_style: Some(EffortStyle::Never),
            model_controls: Default::default(),
            label: None,
            router: false,
        },
    })
    .unwrap();
    let seeded = connections::load_or_seed();
    let conn = seeded.active().unwrap();
    assert_eq!(conn.preset, "openrouter");
    assert_eq!(conn.effort_style, Some(EffortStyle::Never));
}

#[test]
fn discovered_levels_are_projected_without_rewriting_the_roster() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let mut edit = fields(
        "Claude".into(),
        String::new(),
        "claude-new".into(),
        Some("sk-ant-test".into()),
        vec![],
    );
    edit.effort = Some("max".into());
    let added = connections::add_configured("anthropic", edit).unwrap();
    assert!(added.active);
    assert_eq!(
        projected_effort().as_deref(),
        Some("max"),
        "the built-in table"
    );
    let roster_before = std::fs::read(dir.join("connections.json")).unwrap();

    let server = crate::model_cache::server_key("anthropic", "");
    crate::model_cache::modify_at(&crate::model_cache::cache_path(), |cache| {
        cache.record_success(
            &added.id,
            &server,
            vec![crate::model_cache::ModelInfo {
                id: "claude-new".into(),
                effort: Some(crate::model_cache::EffortSpec {
                    levels: Some(vec!["low".into(), "medium".into(), "high".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            1,
        )
    })
    .unwrap();
    connections::reproject_if_active(&added.id).unwrap();

    assert_eq!(projected_effort().as_deref(), Some("high"));
    assert_eq!(
        std::fs::read(dir.join("connections.json")).unwrap(),
        roster_before
    );
    // The saved choice is kept.
    assert_eq!(
        connections::load()
            .get(&added.id)
            .unwrap()
            .effort
            .as_deref(),
        Some("max")
    );
}

/// #139 review: a window is looked up after a reply, unasked. That mustn't undo a switch
/// made with `script/uncaged-setup`, which leaves the roster as it was, nor pass the
/// saved connection's window off as the other model's.
#[test]
fn a_provider_set_up_by_a_script_is_not_replaced_by_the_saved_connection() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let edit = fields(
        "OpenAI".into(),
        "https://api.openai.com/v1".into(),
        "gpt-4o".into(),
        Some("sk-test".into()),
        vec![],
    );
    let added = connections::add_configured("openai", edit).unwrap();
    assert_eq!(connections::answering_connection().unwrap().id, added.id);

    let engine = dir.join("engine.json");
    let own = std::fs::read_to_string(&engine).unwrap();
    for other in [
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"http://localhost:11434/v1","model":"llama3.1:8b"}}"#.to_string(),
        own.replace("gpt-4o", "gpt-4o-mini"),
        own.replace("sk-test", "sk-other"),
        own.replace(r#""enabled": true"#, r#""enabled": false"#),
    ] {
        assert_ne!(other, own);
        std::fs::write(&engine, &other).unwrap();
        config::reload();
        connections::reproject_if_active(&added.id).unwrap();
        assert_eq!(std::fs::read_to_string(&engine).unwrap(), other);
        assert!(connections::answering_connection().is_none(), "{other}");
    }
    // Nor is an engine that was turned off turned on again.
    std::fs::remove_file(&engine).unwrap();
    config::reload();
    connections::reproject_if_active(&added.id).unwrap();
    assert!(!engine.exists());
    assert!(connections::answering_connection().is_none());
}

#[test]
fn a_connection_seeded_from_a_hand_made_config_is_the_one_that_answers() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    for key in [
        "",
        r#""api_key":"","#,
        r#""api_key":null,"#,
        r#""api_key":"sk","#,
    ] {
        let _ = std::fs::remove_file(dir.join("connections.json"));
        let config = format!(
            r#"{{"enabled":true,"provider":{{"kind":"openai_compatible",{key}"base_url":"http://localhost:11434/v1","model":"llama3.1:8b"}}}}"#
        );
        std::fs::write(dir.join("engine.json"), config).unwrap();
        config::reload();
        let conn = connections::answering_connection();
        assert_eq!(conn.expect(key).preset, "ollama");
    }
}

/// #139 review: the Anthropic preset needs a key, so a connection seeded from a config
/// without one can't be used as it is, though its server answers.
#[test]
fn discovery_leaves_a_working_config_without_a_key_on() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let engine = dir.join("engine.json");
    let config = r#"{"enabled":true,"provider":{"kind":"anthropic","api_key":"","base_url":"http://localhost:8000","model":"m"}}"#;
    std::fs::write(&engine, config).unwrap();
    config::reload();
    let conn = connections::answering_connection().unwrap();
    assert!(!conn.usable());

    connections::reproject_if_active(&conn.id).unwrap();
    assert_eq!(std::fs::read_to_string(&engine).unwrap(), config);
    assert!(config::active().is_some());
}

#[test]
fn an_http_connection_projects_its_choice_its_levels_and_the_level_for_earlier_versions() {
    let _guard = ENV_LOCK.lock().unwrap();
    let conn = connections::Connection {
        id: "openai-conn".into(),
        preset: "openai".into(),
        headers: Default::default(),
        api_key: None,
        label: "OpenAI".into(),
        wire: "openai_compatible".into(),
        base_url: config::OPENAI_DEFAULT_BASE_URL.into(),
        model: "gpt-5".into(),
        cli_command: vec![],
        max_tokens: 8192,
        effort: Some("xhigh".into()),
        effort_levels: vec!["high".into(), "low".into()],
        effort_style: None,
        model_controls: Default::default(),
        model_limits: Default::default(),
        needs_key: true,
        local: false,
    };
    let json = serde_json::to_value(conn.to_provider()).unwrap();
    assert_eq!(json["effort_choice"], "xhigh", "the choice, unresolved");
    assert_eq!(json["effort_levels"], serde_json::json!(["low", "high"]));
    // An earlier version reads `effort` and sends the same level.
    assert_eq!(json["effort"], "high");

    // A model with no levels still says so, so nothing is sent.
    let none = connections::Connection {
        effort_levels: vec![],
        model: "acme-x1".into(),
        preset: "custom".into(),
        ..conn
    };
    let json = serde_json::to_value(none.to_provider()).unwrap();
    assert_eq!(json["effort_choice"], "xhigh");
    assert!(json["effort_levels"].is_array());
}

#[test]
fn an_openrouter_connection_projects_as_a_router() {
    let _guard = ENV_LOCK.lock().unwrap();
    let preset = |id: &str, base_url: &str| {
        let mut conn = connections::Connection::from_preset(
            crate::catalog::preset_by_id(id),
            format!("{id}-conn"),
        );
        conn.base_url = base_url.into();
        conn.model = "m".into();
        conn
    };
    let router = |conn: connections::Connection| {
        serde_json::to_value(conn.to_provider()).unwrap()["router"] == true
    };
    assert!(router(preset(
        "openrouter",
        config::OPENROUTER_DEFAULT_BASE_URL
    )));
    assert!(
        router(preset("custom", "https://openrouter.ai/api/v1/")),
        "an OpenRouter host on a custom connection"
    );
    assert!(!router(preset("openai", config::OPENAI_DEFAULT_BASE_URL)));
    assert!(!router(preset("custom", "http://localhost:4000/v1")));
}

#[test]
fn model_controls_round_trip_and_reach_the_provider_for_the_current_model() {
    let _guard = ENV_LOCK.lock().unwrap();
    let _dir = isolate();
    let added = connections::add_configured(
        "openai",
        fields(
            "OpenAI".into(),
            "https://api.openai.com/v1".into(),
            "gpt-5".into(),
            Some("sk-test".into()),
            vec![],
        ),
    )
    .unwrap();
    use crate::effort::{Control, Subject};
    connections::set_model_control(&added.id, "gpt-5", Subject::Effort, Control::DontSend).unwrap();
    connections::set_model_control(&added.id, "o3", Subject::Reasoning, Control::DontSend).unwrap();
    let conn = connections::load().get(&added.id).unwrap().clone();
    assert_eq!(conn.controls_for("gpt-5").effort, Control::DontSend);
    assert_eq!(conn.controls_for("o3").replay, Control::DontSend);
    assert!(
        conn.controls_for("gpt-4o").is_auto(),
        "a missing control is Auto"
    );
    let json = serde_json::to_value(&conn).unwrap();
    assert_eq!(
        json["model_controls"],
        serde_json::json!({"gpt-5": {"effort": "dont_send"}, "o3": {"replay": "dont_send"}})
    );
    let provider = serde_json::to_value(conn.to_provider()).unwrap();
    assert_eq!(
        provider["model_controls"],
        serde_json::json!({"effort": "dont_send"}),
        "only the current model's"
    );

    // Back to Auto removes the entry.
    connections::set_model_control(&added.id, "gpt-5", Subject::Effort, Control::Auto).unwrap();
    let conn = connections::load().get(&added.id).unwrap().clone();
    assert!(!conn.model_controls.contains_key("gpt-5"));
    assert!(
        serde_json::to_value(conn.to_provider())
            .unwrap()
            .get("model_controls")
            .is_none()
    );
}

#[test]
fn saving_limits_changes_only_the_models_given_and_applies_to_the_next_request() {
    let _guard = ENV_LOCK.lock().unwrap();
    let _dir = isolate();
    let edit = |limits: &[(&str, Option<u32>, Option<u32>)]| connections::ConnectionFields {
        model_limits: limits
            .iter()
            .map(|(model, context_window, max_output)| {
                (
                    model.to_string(),
                    ModelLimits {
                        context_window: *context_window,
                        max_output: *max_output,
                    },
                )
            })
            .collect(),
        ..custom_fields("GPU", "http://gpu:8000/v1", "")
    };
    let sent = || match config::active().unwrap().provider {
        ProviderConfig::OpenAiCompatible { max_tokens, .. } => max_tokens,
        other => panic!("expected an OpenAI-compatible provider, got {other:?}"),
    };
    // A new connection takes them with its first save.
    let id = connections::add_configured(
        "custom",
        edit(&[
            (" qwen ", Some(32_768), Some(4096)),
            ("llama", None, Some(2048)),
        ]),
    )
    .unwrap()
    .id;
    assert_eq!(sent(), 4096);
    connections::set_model(&id, "llama").unwrap();
    assert_eq!(sent(), 2048, "from the next message after a model switch");

    // Resetting one of a model's limits keeps its other, and the other models'.
    connections::update(&id, edit(&[("qwen", Some(32_768), None)])).unwrap();
    assert_eq!(sent(), 8192);
    let saved = || connections::load().get(&id).unwrap().clone();
    assert_eq!(
        serde_json::to_value(saved().model_limits).unwrap(),
        serde_json::json!({
            "llama": {"max_output": 2048},
            "qwen": {"context_window": 32768},
        })
    );
    // Clearing both drops the entry; a save that edits none keeps the rest.
    connections::update(&id, edit(&[("qwen", None, None)])).unwrap();
    connections::update(&id, edit(&[])).unwrap();
    assert_eq!(
        saved().model_limits.into_keys().collect::<Vec<_>>(),
        ["llama"]
    );
}

#[test]
fn only_openais_own_host_is_openai() {
    for (base_url, openai) in [
        ("https://api.openai.com/v1", true),
        (" https://API.OpenAI.com/v1/ ", true),
        ("https://eu.api.openai.com/v1", true),
        ("https://notapi.openai.com/v1", false),
        ("https://eu.api.openai.com.example.com/v1", false),
        ("https://api.openai.com.example.com/v1", false),
        ("https://my-resource.openai.azure.com/openai/v1", false),
        ("https://openrouter.ai/api/v1", false),
        ("http://localhost:1234/v1", false),
        ("", false),
    ] {
        assert_eq!(connections::is_openai_host(base_url), openai, "{base_url}");
    }
}

#[test]
fn the_editor_can_change_the_default_output_limit_and_leaves_it_when_it_says_nothing() {
    let _guard = ENV_LOCK.lock().unwrap();
    isolate();
    let save = |id: Option<&str>, max_tokens| {
        let fields = connections::ConnectionFields {
            max_tokens,
            ..fields(
                "Local".into(),
                "http://localhost:1/v1".into(),
                "qwen".into(),
                None,
                Vec::new(),
            )
        };
        match id {
            Some(id) => connections::update(id, fields).map(|_| id.to_string()),
            None => connections::add_configured("custom", fields).map(|added| added.id),
        }
        .unwrap()
    };
    let max_tokens = |id: &str| connections::load().get(id).unwrap().max_tokens;

    let id = save(None, None);
    assert_eq!(max_tokens(&id), 8192);
    save(Some(&id), Some(20_000));
    assert_eq!(max_tokens(&id), 20_000);
    save(Some(&id), None);
    assert_eq!(max_tokens(&id), 20_000);
    save(Some(&id), Some(0));
    assert_eq!(max_tokens(&id), 20_000, "0 isn't a limit");
}

#[test]
fn session_headers_survive_seeding_and_guard_standalone_config_edits() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let engine = dir.join("engine.json");
    let initial = r#"{"enabled":true,"provider":{"kind":"openai_compatible","model":"chat","api_key":"sentinel","base_url":"https://example.org/v1","headers":{"X-Test":"${SESSION_UUID}"}}}"#;
    std::fs::write(&engine, initial).unwrap();
    let roster = connections::load_or_seed();
    let conn = roster.active().unwrap();
    connections::set_active(&conn.id).unwrap();
    let projected: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&engine).unwrap()).unwrap();
    assert_eq!(
        projected["provider"]["headers"]["X-Test"],
        "${SESSION_UUID}"
    );
    for edit in [
        initial.replace("X-Test", "X-Other"),
        initial.replace("X-Test", r#"X-Test":"bad","X-Test"#),
    ] {
        std::fs::write(&engine, &edit).unwrap();
        connections::refresh_projection().unwrap();
        connections::reproject_if_active(&conn.id).unwrap();
        assert_eq!(std::fs::read_to_string(&engine).unwrap(), edit);
    }
}

/// #173: the editor's headers are saved with the connection, reach `engine.json`, and a
/// rejected edit says which row is wrong and changes nothing.
#[test]
fn edited_headers_are_saved_and_projected_and_a_rejected_edit_changes_nothing() {
    use crate::headers::{HeaderEdit, HeaderEditValue, HeaderEdits, HeaderError, HeaderField};
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let base = "https://example.org/v1";
    let secret = |name: &str, value: &str| HeaderEdit {
        name: name.into(),
        value: HeaderEditValue::Secret(value.into()),
    };
    let save = |id: Option<&str>, url: &str, headers| {
        let fields = connections::ConnectionFields {
            headers,
            ..custom_fields("Gateway", url, "")
        };
        match id {
            Some(id) => connections::update(id, fields).map(|_| id.to_string()),
            None => connections::add_configured("custom", fields).map(|added| added.id),
        }
    };
    let new = |rows| {
        Some(HeaderEdits {
            before: Vec::new(),
            rows,
        })
    };
    // Nothing is added when a header is wrong.
    let error = save(None, base, new(vec![secret("Host", "sentinel")])).unwrap_err();
    let error = error.downcast_ref::<HeaderError>().unwrap();
    assert_eq!((error.row, error.field), (Some(0), HeaderField::Name));
    assert!(connections::load().connections.is_empty());

    let id = save(None, base, new(vec![secret("X-Team", "sentinel")])).unwrap();
    let files = || {
        ["connections.json", "engine.json"]
            .map(|file| std::fs::read_to_string(dir.join(file)).unwrap())
    };
    let saved = files();
    for file in &saved {
        let value: serde_json::Value = serde_json::from_str(file).unwrap();
        let headers = value
            .pointer("/provider/headers")
            .or_else(|| value.pointer("/connections/0/headers"))
            .unwrap();
        assert_eq!(
            headers,
            &serde_json::json!({"X-Team":{"secret":"sentinel","destination":base}})
        );
    }
    // Saving other fields keeps them. The same host at another path needs the secret again.
    save(Some(&id), base, None).unwrap();
    assert_eq!(files(), saved);
    let error = save(Some(&id), "https://example.org/v2", None).unwrap_err();
    let error = error.downcast_ref::<HeaderError>().unwrap();
    assert_eq!((error.row, error.field), (Some(0), HeaderField::Value));
    assert_eq!(files(), saved);
}

#[test]
fn unsupported_secret_does_not_hide_or_break_other_connections() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let mut invalid = Connection::from_preset(catalog::preset_by_id("custom"), "broken".into());
    invalid.headers = serde_json::from_str(
        r#"{"X-Secret":{"secret":"private-value","destination":"https://example.org"}}"#,
    )
    .unwrap();
    let valid = Connection::from_preset(catalog::preset_by_id("ollama"), "local".into());
    let roster = connections::Roster {
        active_id: Some("local".into()),
        connections: vec![invalid, valid],
    };
    std::fs::write(
        dir.join("connections.json"),
        serde_json::to_string(&roster).unwrap(),
    )
    .unwrap();
    connections::set_active("local").unwrap();
    let read = connections::load();
    assert_eq!(read.connections.len(), 2);
    assert!(read.active().unwrap().usable());
    assert!(!format!("{read:?}").contains("private-value"));
    assert!(
        serde_json::to_string(&read)
            .unwrap()
            .contains("private-value")
    );
}

#[test]
fn go_setup_seeds_the_preset_and_key_changes_supersede_in_flight_discovery() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let cache = dir.join("test-models.json");
    std::fs::write(
        dir.join("engine.json"),
        r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"https://opencode.ai/inference/go/openai/v1","api_key":"first","model":"glm-5.3-flash","max_tokens":8192,"label":"OpenCode Go"}}"#,
    )
    .unwrap();
    let mut roster = connections::load_or_seed();
    assert_eq!(roster.active().unwrap().preset, "opencode-go");
    for (key, outcome) in [
        (Some("second".into()), Ok(crate::models::Found::default())),
        (None, Err(anyhow::anyhow!("old workspace error"))),
    ] {
        let before = roster.active().unwrap().clone();
        let result = crate::models::refresh_using(&before, &cache, || {
            roster.connections[0].api_key = key;
            std::fs::write(
                dir.join("connections.json"),
                serde_json::to_vec(&roster).unwrap(),
            )
            .unwrap();
            outcome
        });
        assert_eq!(result.unwrap(), crate::models::RefreshOutcome::Superseded);
        assert_eq!(
            crate::models::refresh_and_clear(&before, &cache).unwrap(),
            crate::models::RefreshOutcome::Superseded
        );
        assert!(!cache.exists());
    }
    crate::models::refresh_using(roster.active().unwrap(), &cache, || Ok(Default::default()))
        .unwrap();
    assert!(cache.exists());
}

/// #159 review: discovery runs after a reply, unasked. In a config that's otherwise the
/// connection's, it only brings the levels up to date.
#[test]
fn discovery_keeps_what_was_set_by_hand_in_the_engine_config() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let mut edit = fields(
        "Claude".into(),
        String::new(),
        "claude-new".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = Some("max".into());
    let added = connections::add_configured("anthropic", edit).unwrap();
    let engine = dir.join("engine.json");
    let own: Value = serde_json::from_slice(&std::fs::read(&engine).unwrap()).unwrap();
    let own_tokens = own["provider"]["max_tokens"].as_u64().unwrap();

    let server = crate::model_cache::server_key("anthropic", "");
    crate::model_cache::modify_at(&crate::model_cache::cache_path(), |cache| {
        cache.record_success(
            &added.id,
            &server,
            vec![crate::model_cache::ModelInfo {
                id: "claude-new".into(),
                effort: Some(crate::model_cache::EffortSpec {
                    levels: Some(vec!["low".into(), "high".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            1,
        )
    })
    .unwrap();
    let discover = |change: &dyn Fn(&mut Value)| -> (Value, Value) {
        let mut before = own.clone();
        change(&mut before["provider"]);
        std::fs::write(&engine, before.to_string()).unwrap();
        config::reload();
        connections::reproject_if_active(&added.id).unwrap();
        let after = serde_json::from_slice(&std::fs::read(&engine).unwrap()).unwrap();
        (before, after)
    };

    // A limit of the user's own, and a key this version doesn't know.
    let (_, after) = discover(&|provider| {
        provider["max_tokens"] = json!(20_000);
        provider["note"] = json!("mine");
    });
    assert_eq!(after["provider"]["max_tokens"], 20_000);
    assert_eq!(after["provider"]["note"], "mine");
    assert_eq!(after["provider"]["effort_levels"], json!(["low", "high"]));
    assert_eq!(after["provider"]["effort_choice"], "max");
    assert_eq!(after["provider"]["effort"], "high");
    // It's the limit that requests use, so it's the one to count with.
    let conn = connections::answering_connection().unwrap();
    assert_eq!(conn.limits_for("claude-new").max_output.tokens, 20_000);

    // An effort of the user's own, in each way it can be written.
    for change in [
        (|provider| provider["effort_choice"] = json!("low")) as fn(&mut Value),
        |provider| {
            let provider = provider.as_object_mut().unwrap();
            provider.remove("effort_choice");
            provider.insert("effort".into(), json!("medium"));
        },
        // No effort at all.
        |provider| {
            let provider = provider.as_object_mut().unwrap();
            provider.insert("effort_choice".into(), json!(""));
            provider.remove("effort");
        },
    ] {
        let (before, after) = discover(&change);
        assert_eq!(after, before);
    }

    // A config without any effort takes the connection's.
    let (_, after) = discover(&|provider| {
        let provider = provider.as_object_mut().unwrap();
        for key in ["effort_choice", "effort_levels", "effort"] {
            provider.remove(key);
        }
    });
    assert_eq!(after["provider"]["effort_choice"], "max");
    assert_eq!(after["provider"]["effort"], "high");
    let conn = connections::answering_connection().unwrap();
    let limit = conn.limits_for("claude-new").max_output;
    assert_eq!(u64::from(limit.tokens), own_tokens);
    assert!(conn.model_limits.is_empty());
}

/// A connection to Claude, whose model was reported to decide how much it thinks, at
/// `effort`. Returns its id with its `engine.json`, as written and parsed.
fn adaptive_claude(dir: &std::path::Path, effort: Option<&str>) -> (String, PathBuf, Value) {
    let mut edit = fields(
        "Claude".into(),
        String::new(),
        "claude-new".into(),
        Some("sk-test".into()),
        vec![],
    );
    edit.effort = effort.map(str::to_string);
    let added = connections::add_configured("anthropic", edit).unwrap();
    let server = crate::model_cache::server_key("anthropic", "");
    crate::model_cache::modify_at(&crate::model_cache::cache_path(), |cache| {
        cache.record_success(
            &added.id,
            &server,
            vec![crate::model_cache::ModelInfo {
                id: "claude-new".into(),
                effort: Some(crate::model_cache::EffortSpec {
                    levels: Some(vec!["low".into(), "high".into()]),
                    thinking: Some(crate::claude_thinking::ThinkingCaps {
                        types: vec!["adaptive".into()],
                        takes_effort: true,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            1,
        )
    })
    .unwrap();
    connections::reproject_if_active(&added.id).unwrap();
    let engine = dir.join("engine.json");
    let config = serde_json::from_slice(&std::fs::read(&engine).unwrap()).unwrap();
    (added.id, engine, config)
}

/// #165 review: thinking raises the output limit, so the space the ring reserves has to
/// follow the effort requests use, not the saved one.
#[test]
fn the_answering_connection_reserves_output_for_the_effort_in_the_engine_config() {
    let _guard = ENV_LOCK.lock().unwrap();
    for (saved, change, reserved) in [
        (Some("high"), (|_| {}) as fn(&mut Value), 32_000),
        (None, |_| {}, 8192),
        (
            None,
            |provider| provider["effort_choice"] = json!("high"),
            32_000,
        ),
        (
            Some("high"),
            |provider| {
                provider["effort_choice"] = json!("");
                provider.as_object_mut().unwrap().remove("effort");
            },
            8192,
        ),
        (
            Some("high"),
            |provider| provider["effort_levels"] = json!([]),
            8192,
        ),
        (
            Some("high"),
            |provider| provider["effort_style"] = json!("never"),
            8192,
        ),
        (
            Some("high"),
            |provider| provider["model_controls"] = json!({"effort": "dont_send"}),
            8192,
        ),
    ] {
        let dir = isolate();
        let (_, engine, mut config) = adaptive_claude(&dir, saved);
        change(&mut config["provider"]);
        std::fs::write(&engine, config.to_string()).unwrap();
        config::reload();
        let conn = connections::answering_connection().unwrap();
        let limits = conn.limits_for("claude-new");
        assert_eq!(limits.max_output.tokens, reserved, "{config}");
    }
}

/// #165 review: `""` is no choice, so the level next to it is the one that's sent.
#[test]
fn discovery_keeps_a_level_next_to_an_empty_choice() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let (id, engine, mut config) = adaptive_claude(&dir, None);
    config["provider"]["effort_choice"] = json!(" ");
    config["provider"]["effort"] = json!("high");
    config["provider"]["effort_levels"] = json!(["low", "medium", "high"]);
    let edited = config.to_string();
    std::fs::write(&engine, &edited).unwrap();
    connections::reproject_if_active(&id).unwrap();
    assert_eq!(std::fs::read_to_string(&engine).unwrap(), edited);
}

/// #165 review: an edit made while the app runs applies after discovery, also when
/// discovery has nothing to write.
#[test]
fn discovery_loads_an_edited_engine_config() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let (id, engine, mut config) = adaptive_claude(&dir, None);
    config["provider"]["max_tokens"] = json!(20_000);
    let edited = config.to_string();
    std::fs::write(&engine, &edited).unwrap();
    connections::reproject_if_active(&id).unwrap();
    assert_eq!(std::fs::read_to_string(&engine).unwrap(), edited);
    let Some(ProviderConfig::Anthropic { max_tokens, .. }) =
        config::active().map(|config| config.provider)
    else {
        panic!("not an Anthropic config");
    };
    assert_eq!(max_tokens, 20_000);
}

/// #165 review: the setup script writes no effort. Taking the connection's level without
/// its **Don't send** or **Never send** would send what the user turned off.
#[test]
fn a_config_that_takes_the_connections_effort_also_takes_how_its_sent() {
    let _guard = ENV_LOCK.lock().unwrap();
    let script = |more: &str| {
        format!(
            r#"{{"enabled":true,"provider":{{"kind":"openai_compatible","base_url":"https://api.openai.com/v1","api_key":"sk-test","model":"gpt-4o"{more}}}}}"#
        )
    };
    let refreshes: [fn(&str); 2] = [
        |id| connections::reproject_if_active(id).unwrap(),
        |_| connections::refresh_projection().unwrap(),
    ];
    for refresh in refreshes {
        let dir = isolate();
        let engine = dir.join("engine.json");
        let mut edit = fields(
            "OpenAI".into(),
            "https://api.openai.com/v1".into(),
            "gpt-4o".into(),
            Some("sk-test".into()),
            vec![],
        );
        edit.effort = Some("high".into());
        edit.effort_style = Some(EffortStyle::Never);
        let added = connections::add_configured("openai", edit).unwrap();
        connections::set_model_control(
            &added.id,
            "gpt-4o",
            crate::effort::Subject::Effort,
            crate::effort::Control::DontSend,
        )
        .unwrap();
        let after = |config: String| -> Value {
            std::fs::write(&engine, config).unwrap();
            refresh(&added.id);
            serde_json::from_slice(&std::fs::read(&engine).unwrap()).unwrap()
        };

        let filled = after(script(""));
        assert_eq!(filled["provider"]["effort_choice"], "high");
        assert_eq!(filled["provider"]["effort_style"], "never");
        assert_eq!(filled["provider"]["model_controls"]["effort"], "dont_send");
        // What the file says itself is kept, each control on its own.
        let own = after(script(
            r#","effort_style":"reasoning","model_controls":{"replay":"dont_send"}"#,
        ));
        assert_eq!(own["provider"]["effort_style"], "reasoning");
        assert_eq!(
            own["provider"]["model_controls"],
            json!({"effort": "dont_send", "replay": "dont_send"})
        );
        let own = after(script(r#","model_controls":{"effort":"auto"}"#));
        assert_eq!(own["provider"]["model_controls"], json!({"effort": "auto"}));
    }
}

/// #202: the app shows what answers, which isn't always the active connection.
#[test]
fn what_answers_is_a_saved_connection_or_a_provider_from_outside() {
    use connections::Answering;

    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    let add = |model: &str| {
        let edit = fields(
            model.into(),
            "http://localhost:11434/v1".into(),
            model.into(),
            None,
            vec![],
        );
        connections::add_configured("custom", edit).unwrap().id
    };
    let first = add("first");
    let engine_for_first = std::fs::read_to_string(dir.join("engine.json")).unwrap();
    let second = add("second");
    connections::set_active(&second).unwrap();
    let answering = || connections::answering(&connections::load());
    let saved = || match answering() {
        Some(Answering::Saved(id)) => id,
        other => panic!("{other:?}"),
    };
    let outside = || match answering() {
        Some(Answering::Outside(conn)) => conn,
        other => panic!("{other:?}"),
    };
    assert_eq!(saved(), second);
    assert_eq!(config::overriding_variable(), None);

    // `engine.json` can have a saved connection's model that isn't the active one's.
    std::fs::write(dir.join("engine.json"), engine_for_first).unwrap();
    config::reload();
    assert_eq!(saved(), first);

    std::fs::write(
        dir.join("engine.json"),
        r#"{"enabled":true,"provider":{"kind":"acp","command":["claude"]}}"#,
    )
    .unwrap();
    config::reload();
    let conn = outside();
    assert_eq!((conn.wire.as_str(), conn.model.as_str()), ("cli", ""));
    assert_eq!(conn.label, "claude");

    // Choosing a connection doesn't change what a variable set up.
    // SAFETY: ENV_LOCK is held.
    unsafe { std::env::set_var("UNCAGED_PROVIDER", "ollama") };
    connections::set_active(&first).unwrap();
    assert_eq!(outside().preset, "ollama");
    assert_eq!(config::overriding_variable(), Some("UNCAGED_PROVIDER"));
    // Not even when it's the same as the chosen connection.
    unsafe { std::env::set_var("UNCAGED_MODEL", "first") };
    config::reload();
    assert_eq!(outside().model, "first");
    assert!(connections::answering_connection().is_none());
    unsafe { std::env::set_var("UNCAGED_ENABLED", "0") };
    config::reload();
    assert!(answering().is_none());
    assert_eq!(config::overriding_variable(), Some("UNCAGED_ENABLED"));
    unsafe {
        std::env::remove_var("UNCAGED_ENABLED");
        // Not a provider Uncaged knows, so it's ignored.
        std::env::set_var("UNCAGED_PROVIDER", "unknown");
    }
    config::reload();
    assert_eq!(saved(), first);
    assert_eq!(config::overriding_variable(), None);
    unsafe {
        std::env::remove_var("UNCAGED_PROVIDER");
        std::env::remove_var("UNCAGED_MODEL");
    }
    config::reload();
}

/// #202 review: headers this version can't use are kept and projected as they are.
#[test]
fn a_connection_with_unreadable_headers_is_still_the_one_that_answers() {
    use connections::Answering;

    let _guard = ENV_LOCK.lock().unwrap();
    let dir = isolate();
    std::fs::write(
        dir.join("connections.json"),
        r#"{"connections":[{"id":"a","preset":"custom","label":"A","wire":"openai_compatible","base_url":"https://example.org/v1","model":"m","headers":[]}],"active_id":"a"}"#,
    )
    .unwrap();
    connections::set_active("a").unwrap();
    let answering = || connections::answering(&connections::load());
    assert!(matches!(answering(), Some(Answering::Saved(id)) if id == "a"));

    let engine = dir.join("engine.json");
    let mut other: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&engine).unwrap()).unwrap();
    other["provider"]["headers"] = serde_json::json!({"X-Other": "value"});
    std::fs::write(&engine, other.to_string()).unwrap();
    config::reload();
    assert!(matches!(answering(), Some(Answering::Outside(_))));
}
