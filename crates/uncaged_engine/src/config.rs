//! Uncaged engine configuration.
//!
//! This is the single source of truth that decides (a) whether the local
//! engine is active at all, and (b) which backend powers it. The settings UI
//! writes this file; the engine reads it. Everything is intentionally simple
//! JSON so it can be edited by hand or by a few clicks in Settings.
//!
//! Resolution order:
//!   1. `$UNCAGED_CONFIG` if set, else `~/.uncaged/engine.json`.
//!   2. Environment overrides (handy for quick experiments / CI):
//!        - `UNCAGED_ENABLED=1|0`
//!        - `UNCAGED_PROVIDER=anthropic|openai|ollama|lmstudio|openrouter|openai_compatible|acp`
//!        - `UNCAGED_API_KEY=...`
//!        - `UNCAGED_MODEL=...`
//!        - `UNCAGED_BASE_URL=...`
//!        - `UNCAGED_ACP_COMMAND=...` (space-separated argv)
//!
//! Effort: on the HTTP providers, `effort_choice` is the level to edit by hand.
//! `effort` is written for earlier versions, and is read as the choice only
//! when `effort_choice` is absent or empty. To send no effort (Default), choose
//! Default in the app, or set `effort_choice` to `""` and remove `effort`.
//! Removing every effort field isn't enough: a file with none of them gets the
//! connection's saved choice written back on the next launch
//! ([`crate::connections::refresh_projection`]).

use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::effort::ModelControls;
use crate::effort_style::EffortStyle;

/// The default Anthropic API base. Uncaged only talks to the public
/// Messages API; no Warp endpoint is involved.
pub const ANTHROPIC_DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// A sensible default for hosted OpenAI.
pub const OPENAI_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Ollama's OpenAI-compatible endpoint.
pub const OLLAMA_DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";
/// LM Studio's OpenAI-compatible endpoint.
pub const LMSTUDIO_DEFAULT_BASE_URL: &str = "http://localhost:1234/v1";
/// OpenRouter's OpenAI-compatible endpoint.
pub const OPENROUTER_DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Top-level engine configuration persisted to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UncagedConfig {
    /// When false, the engine is dormant and Warp falls back to its normal
    /// server path (so a user can flip back to Warp's hosted agent at will).
    #[serde(default)]
    pub enabled: bool,

    /// The selected backend.
    pub provider: ProviderConfig,
}

/// The backend that powers Agent Mode.
///
/// `OpenAiCompatible` is deliberately the workhorse: OpenAI, OpenRouter,
/// Ollama, LM Studio, llama.cpp and vLLM all speak the same Chat Completions
/// dialect, so a single variant + base URL covers "any API" and "any local
/// model". `Anthropic` gets its own variant because the Messages API differs.
/// `Acp` delegates the whole agent loop to a CLI you already pay for.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ProviderConfig {
    #[serde(rename = "anthropic")]
    Anthropic {
        api_key: String,
        /// e.g. "claude-sonnet-4-5", "claude-opus-4-1".
        model: String,
        #[serde(default = "anthropic_base_url")]
        base_url: String,
        #[serde(default = "default_max_tokens")]
        max_tokens: u32,
        /// The connection's saved effort choice; `None` is Default. Resolved
        /// against `effort_levels` each time a request is built
        /// ([`crate::effort::RequestEffort`]). The field to edit by hand.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_effort"
        )]
        effort_choice: Option<String>,
        /// The current model's effort levels, in order; empty when it has none.
        /// Absent (an earlier version's config): the choice is sent as it is.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_optional_levels"
        )]
        effort_levels: Option<Vec<String>>,
        /// The level `effort_choice` resolves to for `model`, written so an
        /// earlier version reading this file sends the same level. Read as the
        /// choice only when `effort_choice` is absent.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_effort"
        )]
        effort: Option<String>,
        /// How the effort is sent ([`crate::effort_style`]). `None`, or a style
        /// this wire can't send, uses the wire's usual one: `output_config.effort`.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort_style::deserialize_style"
        )]
        effort_style: Option<EffortStyle>,
        /// The user's **Send effort** and **Send reasoning back** for `model`
        /// (GH100 product invariant 15). Missing: **Auto**.
        #[serde(default, skip_serializing_if = "ModelControls::is_auto")]
        model_controls: ModelControls,
    },
    /// Any OpenAI Chat Completions-compatible endpoint.
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible {
        #[serde(default, skip_serializing_if = "crate::StoredHeaders::is_empty")]
        headers: crate::StoredHeaders,
        /// Full base URL including the `/v1` suffix, e.g.
        /// `https://api.openai.com/v1` or `http://localhost:11434/v1`.
        base_url: String,
        /// Optional — local servers (Ollama/LM Studio/llama.cpp) usually need no key.
        #[serde(default)]
        api_key: Option<String>,
        /// e.g. "gpt-4o", "llama3.1:8b", "qwen2.5-coder:32b".
        model: String,
        #[serde(default = "default_max_tokens")]
        max_tokens: u32,
        /// A human label purely for logging/telemetry ("openai", "ollama", ...).
        #[serde(default)]
        label: Option<String>,
        /// The endpoint routes each request to an upstream it picks: the
        /// `openrouter` preset or an OpenRouter host. What it rejects is kept
        /// for this run of the app only ([`crate::rejections`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        router: bool,
        /// The connection's saved effort choice; `None` is Default. Resolved
        /// against `effort_levels` each time a request is built
        /// ([`crate::effort::RequestEffort`]). The field to edit by hand.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_effort"
        )]
        effort_choice: Option<String>,
        /// The current model's effort levels, in order; empty when it has none.
        /// Absent (an earlier version's config): the choice is sent as it is.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_optional_levels"
        )]
        effort_levels: Option<Vec<String>>,
        /// The level `effort_choice` resolves to for `model`, written so an
        /// earlier version reading this file sends the same level. Read as the
        /// choice only when `effort_choice` is absent.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_effort"
        )]
        effort: Option<String>,
        /// How the effort is sent ([`crate::effort_style`]). `None`, or a style
        /// this wire can't send, uses the wire's usual one: `reasoning_effort`.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort_style::deserialize_style"
        )]
        effort_style: Option<EffortStyle>,
        /// The user's **Send effort** and **Send reasoning back** for `model`
        /// (GH100 product invariant 15). Missing: **Auto**.
        #[serde(default, skip_serializing_if = "ModelControls::is_auto")]
        model_controls: ModelControls,
    },
    /// Delegate to a CLI agent over the Agent Client Protocol (stdio JSON-RPC).
    /// e.g. command = ["claude-code-acp"] or ["gemini", "--experimental-acp"].
    #[serde(rename = "acp")]
    Acp {
        command: Vec<String>,
        #[serde(default)]
        model: Option<String>,
        /// The effort; `None` sends nothing. With [`AcpEffort::ClaudeCodeOptions`]
        /// it's the level to send, resolved for `model` from the connection's choice
        /// ([`crate::effort`]). With [`AcpEffort::ConfigOption`] it's the choice
        /// itself, resolved when a session starts against the levels the agent
        /// advertises, which only the session knows.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::effort::deserialize_effort"
        )]
        effort: Option<String>,
        /// How the effort reaches the agent.
        #[serde(default, skip_serializing_if = "AcpEffort::is_claude_code_options")]
        effort_via: AcpEffort,
        /// The connection's manual **Effort levels**, which replace the levels the
        /// agent advertises ([`AcpEffort::ConfigOption`] only).
        #[serde(
            default,
            skip_serializing_if = "Vec::is_empty",
            deserialize_with = "crate::effort::deserialize_levels"
        )]
        effort_levels: Vec<String>,
        /// The roster connection this was projected from, under which the options
        /// the agent advertises are remembered for the picker
        /// ([`AcpEffort::ConfigOption`] only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection_id: Option<String>,
    },
}

/// How a CLI agent is given its effort.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpEffort {
    /// Claude Code: `effort` in the Agent SDK options at `session/new`
    /// (`_meta.claudeCode.options`). Also what an `engine.json` written before
    /// #79 means.
    #[default]
    ClaudeCodeOptions,
    /// Every other agent: the session config option with category
    /// `thought_level`, set with `session/set_config_option`
    /// ([`crate::acp_config`]).
    ConfigOption,
}

impl AcpEffort {
    fn is_claude_code_options(&self) -> bool {
        *self == AcpEffort::ClaudeCodeOptions
    }
}

fn anthropic_base_url() -> String {
    ANTHROPIC_DEFAULT_BASE_URL.to_string()
}
fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProviderConfig(..)")
    }
}

impl UncagedConfig {
    /// A short human description of the active backend, for logs and the
    /// settings UI status line.
    pub fn describe(&self) -> String {
        match &self.provider {
            ProviderConfig::Anthropic { model, .. } => format!("Anthropic · {model}"),
            ProviderConfig::OpenAiCompatible {
                model,
                label,
                base_url,
                ..
            } => {
                let who = label.clone().unwrap_or_else(|| base_url.clone());
                format!("{who} · {model}")
            }
            ProviderConfig::Acp { command, .. } => {
                format!(
                    "CLI agent · {}",
                    command.first().cloned().unwrap_or_default()
                )
            }
        }
    }
}

/// The canonical on-disk config path (`$UNCAGED_CONFIG` or
/// `~/.uncaged/engine.json`).
pub fn config_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("UNCAGED_CONFIG") {
        return PathBuf::from(explicit);
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".uncaged").join("engine.json")
}

static ACTIVE: RwLock<Option<UncagedConfig>> = RwLock::new(None);
static LOADED: RwLock<bool> = RwLock::new(false);

/// Returns the active engine config if (and only if) the engine is enabled and
/// has a valid backend. `None` means "let Warp's normal server path run".
pub fn active() -> Option<UncagedConfig> {
    {
        let loaded = *LOADED.read().unwrap();
        if !loaded {
            reload();
        }
    }
    ACTIVE.read().unwrap().clone()
}

/// Re-reads config from disk + environment. The settings UI calls this after
/// writing a new config so changes take effect without a restart.
pub fn reload() {
    let cfg = load_from_disk_and_env();
    *ACTIVE.write().unwrap() = cfg.filter(|c| c.enabled);
    *LOADED.write().unwrap() = true;
}

/// Persists a config to disk and refreshes the in-memory cache.
///
/// The file holds the active connection's key, so it is written atomically and
/// privately: a failed write leaves the previous config in place (#48).
pub fn save(config: &UncagedConfig) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(config)?;
    crate::fsutil::write_private_atomic(&config_path(), json.as_bytes())?;
    reload();
    Ok(())
}

/// Read the persisted on-disk config (`engine.json`) as-is — ignoring
/// environment overrides and the `enabled` flag. The connections roster uses
/// this to seed itself from a setup made by hand or by the setup script.
pub fn read_persisted() -> Option<UncagedConfig> {
    read_file_config()
}

/// Put the engine to sleep by removing the on-disk config, then refresh the
/// in-memory cache. Used when the roster has no usable active connection so an
/// unconfigured provider never half-activates.
pub fn disable() -> anyhow::Result<()> {
    let path = config_path();
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    reload();
    Ok(())
}

fn load_from_disk_and_env() -> Option<UncagedConfig> {
    let mut config = read_file_config();

    // Environment overrides win over the file, so a quick `UNCAGED_*` export
    // can flip behavior without editing JSON.
    if let Some(env_cfg) = read_env_config() {
        config = Some(env_cfg);
    }

    // `UNCAGED_ENABLED` can force-enable/disable whatever was loaded.
    if let Some(enabled) = enabled_by_env()
        && let Some(c) = config.as_mut()
    {
        c.enabled = enabled;
    }
    config
}

fn enabled_by_env() -> Option<bool> {
    let flag = std::env::var("UNCAGED_ENABLED").ok()?;
    Some(matches!(flag.as_str(), "1" | "true" | "yes" | "on"))
}

/// The environment variable that keeps a saved choice of model from being used, if one
/// does: `UNCAGED_PROVIDER` with a provider of its own, or `UNCAGED_ENABLED` when it
/// turns the engine off.
pub fn overriding_variable() -> Option<&'static str> {
    if enabled_by_env() == Some(false) {
        Some("UNCAGED_ENABLED")
    } else {
        is_provider_from_env().then_some("UNCAGED_PROVIDER")
    }
}

/// Whether `UNCAGED_PROVIDER` sets up the provider, whatever `engine.json` says.
pub(crate) fn is_provider_from_env() -> bool {
    read_env_config().is_some()
}

fn read_file_config() -> Option<UncagedConfig> {
    let path = config_path();
    let contents = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<UncagedConfig>(&contents) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            tracing::warn!(
                "uncaged: failed to parse {} at {}:{}",
                path.display(),
                err.line(),
                err.column()
            );
            None
        }
    }
}

fn read_env_config() -> Option<UncagedConfig> {
    let provider = std::env::var("UNCAGED_PROVIDER").ok()?;
    let api_key = std::env::var("UNCAGED_API_KEY").ok();
    let model = std::env::var("UNCAGED_MODEL").ok();
    let base_url = std::env::var("UNCAGED_BASE_URL").ok();

    let provider = match provider.as_str() {
        "anthropic" => ProviderConfig::Anthropic {
            api_key: api_key.unwrap_or_default(),
            model: model.unwrap_or_else(|| "claude-sonnet-4-5".to_string()),
            base_url: base_url.unwrap_or_else(anthropic_base_url),
            max_tokens: DEFAULT_MAX_TOKENS,
            effort_choice: None,
            effort_levels: None,
            effort: None,
            effort_style: None,
            model_controls: ModelControls::default(),
        },
        "openai" | "openrouter" | "ollama" | "lmstudio" | "openai_compatible" => {
            let default_base = match provider.as_str() {
                "openai" => OPENAI_DEFAULT_BASE_URL,
                "openrouter" => OPENROUTER_DEFAULT_BASE_URL,
                "ollama" => OLLAMA_DEFAULT_BASE_URL,
                "lmstudio" => LMSTUDIO_DEFAULT_BASE_URL,
                _ => OPENAI_DEFAULT_BASE_URL,
            };
            ProviderConfig::OpenAiCompatible {
                base_url: base_url.unwrap_or_else(|| default_base.to_string()),
                api_key,
                model: model.unwrap_or_else(|| "gpt-4o".to_string()),
                max_tokens: DEFAULT_MAX_TOKENS,
                label: Some(provider.clone()),
                headers: Default::default(),
                router: provider == "openrouter",
                effort_choice: None,
                effort_levels: None,
                effort: None,
                effort_style: None,
                model_controls: ModelControls::default(),
            }
        }
        "acp" => {
            let command = std::env::var("UNCAGED_ACP_COMMAND")
                .ok()?
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            ProviderConfig::Acp {
                command,
                model,
                effort: None,
                effort_via: AcpEffort::default(),
                effort_levels: Vec::new(),
                connection_id: None,
            }
        }
        _ => return None,
    };

    Some(UncagedConfig {
        enabled: true,
        provider,
    })
}
