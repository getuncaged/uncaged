//! # Uncaged Engine
//!
//! A local, bring-your-own-model agent harness for the Uncaged fork of the
//! open-source Warp client. It replaces Warp's proprietary server-side
//! inference (`/ai/multi-agent`) so the native Agent Mode UI is driven by the
//! user's own backend — a hosted API (Anthropic / OpenAI), any OpenAI-compatible
//! local server (Ollama, LM Studio, llama.cpp, vLLM), or a CLI agent over ACP.
//!
//! ## How it plugs in
//!
//! Warp's client funnels every Agent Mode turn through one function,
//! the app's `generate_multi_agent_output` (`app/src/ai/agent/api/impl.rs`). That
//! function calls [`run_if_active`]; if a model is connected, the request is handed to
//! [`run_turn`], otherwise the turn fails with a "connect a model" message. There is
//! no path to Warp's servers. The client's request/response
//! pipeline, native tool execution, and permission UI are all unchanged — only
//! the inference source moves onto the user's machine.
//!
//! ## What the engine does and doesn't own
//!
//! The engine is "inference + tool-call event protocol" only. Warp's client
//! already owns the full tool loop (it runs shell commands in the user's PTY,
//! reads/edits files, calls MCP servers, and feeds results back as the next
//! turn). So the engine just: parses the request into a neutral conversation,
//! authors a system prompt and tool schemas (which Warp's server normally keeps
//! private), calls the model, and streams the result back as the `ResponseEvent`
//! actions the UI renders.

use std::sync::Once;

mod acp_config;
mod catalog;
mod claude_thinking;
mod code_search;
mod config;
mod connections;
mod effort;
mod effort_style;
mod engine;
mod estimate;
mod fsutil;
mod headers;
mod limits;
mod model;
mod model_cache;
mod models;
mod proto;
mod providers;
mod reasoning;
mod rejections;
mod request_parse;
mod system_prompt;
mod tools;
mod wire;

#[cfg(test)]
mod connections_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

pub use acp_config::resolve_effort as resolve_known_effort;
pub use catalog::{
    CUSTOM_PRESET_ID, Group, PRESETS, Preset, Wire, allows_multiple as preset_allows_multiple,
    preset_by_id, presets_in,
};
pub use claude_thinking::EffortShape;
pub use code_search::{
    SearchFn as CodeSearchFn, SearchRequest as CodeSearchRequest, start as start_code_search_server,
};
pub use config::{
    ANTHROPIC_DEFAULT_BASE_URL, AcpEffort, LMSTUDIO_DEFAULT_BASE_URL, OLLAMA_DEFAULT_BASE_URL,
    OPENAI_DEFAULT_BASE_URL, OPENROUTER_DEFAULT_BASE_URL, ProviderConfig, UncagedConfig, active,
    config_path, overriding_variable, reload, save,
};
pub use connections::{
    Added, Answering, Connection, ConnectionFields, Roster, UpdateOutcome, add as add_connection,
    add_configured as add_configured_connection, answering, answering_connection, connect_or_focus,
    load as load_roster, load_or_seed as roster, remove as remove_connection,
    set_active as set_active_connection, set_effort as set_connection_effort,
    set_model as set_connection_model, set_model_control, update as update_connection,
};
pub use effort::{
    Control, EffortInputs, EffortState, LevelSource, ModelControls, Subject, Withheld,
    format_levels as format_effort_levels, label as effort_label,
    parse_levels as parse_effort_levels, resolve as resolve_effort,
};
pub use effort_style::EffortStyle;
pub use engine::{EngineStream, run_turn};
pub use estimate::message_tokens;
pub use limits::{Limit, LimitSource, ModelLimits, TokenLimits};
pub use model_cache::{
    DiscoveredEffort, DiscoveryStatus, ModelCache, ModelEffort, ModelQuery,
    load as load_model_cache, merged_models,
};
pub use models::{
    discover as discover_models, refresh_models, refresh_windows, windows_need_loading,
};
pub use rejections::{Omission, RejectedItem, Rejection, forget_rejection};

/// Local state shared across this conversation's requests, outside agent metadata.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    pub sessions: SessionIds,
}

pub use headers::{
    HeaderEdit, HeaderEditValue, HeaderEdits, HeaderError, HeaderField, HeaderKind, HeaderRow,
    SessionIds, StoredHeaders, managed_headers, secret_is_for, set_client_user_agent,
};

/// Whether the local engine is currently active (enabled with a valid backend).
/// When `false`, callers should fall back to Warp's normal server path.
pub fn is_active() -> bool {
    config::active().is_some()
}

/// Convenience used at the seam: if the local engine is active, run the turn
/// locally and return its event stream; otherwise return `None` so the caller
/// uses Warp's server.
pub fn run_if_active(
    request: &uncaged_agent_api::Request,
    options: &RunOptions,
) -> Option<EngineStream> {
    static REFRESHED: Once = Once::new();
    REFRESHED.call_once(|| {
        if let Err(err) = connections::refresh_projection() {
            tracing::warn!("uncaged: couldn't refresh engine.json from the connections: {err}");
        }
    });
    let config = config::active()?;
    Some(engine::run_turn(&config, request, options))
}
