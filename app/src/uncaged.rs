//! Bridge to the local Uncaged engine.
//!
//! The `warp` app crate also compiles to wasm (the web-compiled terminal),
//! where `uncaged_engine` (tokio + native HTTP + filesystem) is not available.
//! This shim lets the settings UI, gate, and onboarding talk to the local
//! bring-your-own-model engine through plain-data view types on every target,
//! without sprinkling `cfg` at each call site.
//!
//! The view types are the contract the "Connect a model" settings gallery
//! renders: a grouped [catalog](catalog_sections) of connectable platforms and
//! the user's saved [connections](connections), one of which is active and
//! drives Agent Mode.

/// One connectable platform in the "Connect a model" gallery.
#[derive(Clone, Debug, Default)]
pub struct PresetView {
    pub id: String,
    pub label: String,
    pub blurb: String,
    /// "anthropic" | "openai_compatible" | "cli".
    pub wire: String,
    pub needs_key: bool,
    pub local: bool,
}

/// A gallery section grouping presets that connect the same way.
#[derive(Clone, Debug, Default)]
pub struct CatalogSection {
    pub title: String,
    pub subtitle: String,
    pub presets: Vec<PresetView>,
}

/// A saved connection as the settings UI sees it (no secrets — only whether a
/// key is stored).
#[derive(Clone, Debug, Default)]
pub struct ConnectionView {
    pub id: String,
    pub preset: String,
    pub label: String,
    /// "anthropic" | "openai_compatible" | "cli".
    pub wire: String,
    pub base_url: String,
    /// A short host/endpoint label for the row subtitle.
    pub endpoint: String,
    pub model: String,
    /// The selectable models for this connection's platform (from the preset),
    /// for the inline model menu. Always includes the active `model` so the
    /// menu can show it even when the preset list is empty (locally-discovered
    /// or custom endpoints).
    pub models: Vec<String>,
    pub cli_command: Vec<String>,
    /// The connection's effort, resolved for its current model.
    pub effort: EffortView,
    /// The editor's manual **Effort levels**, as saved.
    pub manual_effort_levels: Vec<String>,
    /// How effort is sent, when the connection changed it from its preset's (an
    /// [`EffortStyleOption::key`]); `None` follows the preset.
    pub effort_style: Option<String>,
    pub needs_key: bool,
    pub local: bool,
    /// "Ready" | "Needs key" | "Incomplete".
    pub status: String,
    pub usable: bool,
    pub is_active: bool,
}

/// A connection's effort for its current model, as the picker and editor show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffortView {
    /// The saved choice, in the provider's own name ("high", "xhigh", …); `None` is
    /// Default, which sends nothing. Kept across model switches.
    pub saved: Option<String>,
    /// How the saved choice shows ("XHigh"), or "Default".
    pub saved_label: String,
    /// The levels the current model supports, in order, as `(value, label)`. Empty when
    /// none are known.
    pub levels: Vec<(String, String)>,
    /// Whether `levels` came from the connection's manual field.
    pub manual: bool,
    /// The level sent for the current model; `None` sends nothing.
    pub effective: Option<String>,
    /// How the sent level shows ("High"), or "Default".
    pub effective_label: String,
    /// The saved choice isn't supported by the current model, so `effective` is lower.
    pub adjusted: bool,
    /// Effort isn't sent to this model yet: it needs its reasoning replayed in tool loops,
    /// and its request shape hasn't passed a tool loop (the replay gate, #74).
    pub held_back: bool,
    /// The connection is set to never send effort (#75).
    pub never_sent: bool,
}

impl EffortView {
    /// Whether the picker offers an effort menu: the model has known levels, and effort
    /// is sent to it (not held back, and the connection doesn't say never).
    pub fn offered(&self) -> bool {
        !self.levels.is_empty() && !self.held_back && !self.never_sent
    }

    /// The label of a level value, or "Default" for `None`.
    pub fn label_of(&self, value: Option<&str>) -> String {
        match value {
            None => DEFAULT_EFFORT_LABEL.to_string(),
            Some(value) => self
                .levels
                .iter()
                .find(|(level, _)| level == value)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| value.to_string()),
        }
    }
}

/// How Default (send nothing) shows in the picker and editor.
pub const DEFAULT_EFFORT_LABEL: &str = "Default";

/// The fields the connection editor saves.
#[derive(Clone, Debug, Default)]
pub struct ConnectionEdit {
    pub label: String,
    pub base_url: String,
    pub model: String,
    /// `Some(non-empty)` sets the key, `Some("")` keeps the stored one, `None` clears it.
    pub api_key: Option<String>,
    pub cli_command: Vec<String>,
    /// The effort choice; `None` is Default.
    pub effort: Option<String>,
    /// The manual **Effort levels**; empty for none.
    pub effort_levels: Vec<String>,
    /// How effort is sent (an [`EffortStyleOption::key`]); `None` follows the preset.
    pub effort_style: Option<String>,
}

/// A way a connection can send effort, as the editor lists it (#75).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortStyleOption {
    /// The name stored in `connections.json`: "reasoning_effort", "reasoning",
    /// "output_config" or "never".
    pub key: String,
    pub label: String,
    /// Whether this is the preset's style, used unless the connection changes it.
    pub is_default: bool,
}

// ── provider branding ───────────────────────────────────────────────────────
// The one place the app maps a provider to its logo. The wider brand surface
// (name, palette, the [ ❯_ ] mark) lives in `app/src/brand.rs`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Model lists the providers reported, by connection id. Filled by [`discover_models`]; read
/// when building each [`ConnectionView`].
#[cfg_attr(target_family = "wasm", allow(dead_code))]
static DISCOVERED_MODELS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<String, Vec<String>>>,
> = std::sync::LazyLock::new(Default::default);

use uncaged_core::ui::icons::Icon;

/// The vendor logo for a provider preset id, if it has one. `None` for
/// "custom"/unknown providers, which fall back to the Uncaged mark.
fn provider_logo(preset: &str) -> Option<Icon> {
    Some(match preset {
        "claude-code" | "anthropic" => Icon::ClaudeLogo,
        "gemini-cli" | "google" => Icon::GeminiLogo,
        "codex" | "openai" => Icon::OpenAILogo,
        "xai" => Icon::XLogo,
        "ollama" => Icon::OllamaLogo,
        "lmstudio" => Icon::LmStudioLogo,
        "openrouter" => Icon::OpenRouterLogo,
        "groq" => Icon::GroqLogo,
        "deepseek" => Icon::DeepSeekLogo,
        "mistral" => Icon::MistralLogo,
        "together" => Icon::TogetherLogo,
        _ => return None,
    })
}

/// The gallery/card icon for a preset — the vendor logo, or a generic glyph for
/// "custom".
pub fn preset_icon(preset: &str) -> Icon {
    provider_logo(preset).unwrap_or(Icon::Sliders)
}

// `active_provider_icon` is read on every AI-reply avatar render, but the roster
// lives on disk. Cache the result, invalidating whenever a connection is
// added / edited / activated / removed (all of which flow through this module).
static ROSTER_GENERATION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_ICON_CACHE: Mutex<(u64, Option<Icon>)> = Mutex::new((u64::MAX, None));

fn invalidate_active_provider_icon() {
    ROSTER_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// The logo of the platform currently answering, for the reply avatar. `None`
/// when the local engine isn't driving, or the active provider has no logo — in
/// both cases the caller falls back to the Uncaged mark.
pub fn active_provider_icon() -> Option<Icon> {
    let generation = ROSTER_GENERATION.load(Ordering::Relaxed);
    if let Ok(cache) = ACTIVE_ICON_CACHE.lock() {
        if cache.0 == generation {
            return cache.1;
        }
    }
    let icon = if engine_active() {
        connections()
            .into_iter()
            .find(|c| c.is_active)
            .and_then(|c| provider_logo(&c.preset))
    } else {
        None
    };
    if let Ok(mut cache) = ACTIVE_ICON_CACHE.lock() {
        *cache = (generation, icon);
    }
    icon
}

#[cfg(test)]
thread_local! {
    static ENGINE_ACTIVE_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(Some(true)) };
}

/// Test-only: pins [`engine_active`] for the current thread. Unit tests default
/// to an active engine (the state the AI-surface tests assume) instead of
/// reading the developer's real `~/.uncaged/engine.json` (or `UNCAGED_*` env),
/// which made results depend on the machine: green on a configured laptop, red
/// on a clean CI runner. Pass `None` to read the real config.
#[cfg(test)]
pub fn set_engine_active_for_test(active: Option<bool>) {
    ENGINE_ACTIVE_OVERRIDE.with(|cell| cell.set(active));
}

// ── native implementation ───────────────────────────────────────────────────
#[cfg(not(target_family = "wasm"))]
mod imp {
    use uncaged_engine::EffortStyle;

    use super::{
        CatalogSection, ConnectionEdit, ConnectionView, EffortStyleOption, EffortView, PresetView,
    };

    /// Whether the local Uncaged engine is configured and active.
    pub fn engine_active() -> bool {
        #[cfg(test)]
        if let Some(forced) = super::ENGINE_ACTIVE_OVERRIDE.with(std::cell::Cell::get) {
            return forced;
        }
        uncaged_engine::is_active()
    }

    fn wire_str(w: uncaged_engine::Wire) -> &'static str {
        match w {
            uncaged_engine::Wire::Anthropic => "anthropic",
            uncaged_engine::Wire::OpenAiCompatible => "openai_compatible",
            uncaged_engine::Wire::Cli => "cli",
        }
    }

    fn preset_view(p: &uncaged_engine::Preset) -> PresetView {
        PresetView {
            id: p.id.to_string(),
            label: p.label.to_string(),
            blurb: p.blurb.to_string(),
            wire: wire_str(p.wire).to_string(),
            needs_key: p.needs_key,
            local: p.local,
        }
    }

    /// The full catalog, grouped into the three gallery sections.
    pub fn catalog_sections() -> Vec<CatalogSection> {
        uncaged_engine::Group::ORDER
            .iter()
            .map(|g| CatalogSection {
                title: g.title().to_string(),
                subtitle: g.subtitle().to_string(),
                presets: uncaged_engine::presets_in(*g).map(preset_view).collect(),
            })
            .collect()
    }

    fn host_label(url: &str) -> String {
        let stripped = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let host = stripped.split('/').next().unwrap_or(stripped);
        if host.is_empty() {
            "no endpoint".to_string()
        } else {
            host.to_string()
        }
    }

    fn connection_view(c: &uncaged_engine::Connection, active_id: Option<&str>) -> ConnectionView {
        let preset = uncaged_engine::preset_by_id(&c.preset);
        let endpoint = if c.wire == "cli" {
            if c.cli_command.is_empty() {
                "no command".to_string()
            } else {
                c.cli_command.join(" ")
            }
        } else {
            host_label(&c.base_url)
        };
        // The menu's model list: the preset's known models, guaranteeing the
        // connection's current model is present (it may be a custom edit, or the
        // preset list may be empty for locally-discovered endpoints).
        let mut models: Vec<String> = preset.models.iter().map(|m| m.to_string()).collect();
        // Then whatever the provider itself reported serving, the last time it was asked.
        if let Some(discovered) = super::DISCOVERED_MODELS.lock().unwrap().get(&c.id) {
            for model in discovered {
                if !models.contains(model) {
                    models.push(model.clone());
                }
            }
        }
        if !c.model.trim().is_empty() && !models.iter().any(|m| m == &c.model) {
            models.insert(0, c.model.clone());
        }
        ConnectionView {
            id: c.id.clone(),
            preset: c.preset.clone(),
            label: c.label.clone(),
            wire: c.wire.clone(),
            base_url: c.base_url.clone(),
            endpoint,
            model: c.model.clone(),
            models,
            cli_command: c.cli_command.clone(),
            effort: effort_view_of(c.effort_state(None)),
            manual_effort_levels: c.effort_levels.clone(),
            effort_style: c.effort_style.map(|style| style.key().to_string()),
            needs_key: c.needs_key,
            local: c.local,
            status: c.status().to_string(),
            usable: c.usable(),
            is_active: active_id == Some(c.id.as_str()),
        }
    }

    fn effort_label(level: Option<&str>) -> String {
        level
            .map(uncaged_engine::effort_label)
            .unwrap_or_else(|| super::DEFAULT_EFFORT_LABEL.to_string())
    }

    fn effort_view_of(state: uncaged_engine::EffortState) -> EffortView {
        EffortView {
            saved_label: effort_label(state.saved.as_deref()),
            levels: state
                .levels
                .iter()
                .map(|level| (level.clone(), uncaged_engine::effort_label(level)))
                .collect(),
            manual: state.source == Some(uncaged_engine::LevelSource::Manual),
            effective_label: effort_label(state.effective.as_deref()),
            saved: state.saved,
            effective: state.effective,
            adjusted: state.adjusted,
            held_back: state.held_back,
            never_sent: state.style == Some(EffortStyle::Never),
        }
    }

    /// The effort the editor shows while it's being filled in: what a connection from
    /// `preset` over `wire` to `base_url`, running `model` with `saved`, the manual
    /// levels typed so far and the send `style` chosen (a key; `None` follows the
    /// preset), would offer and send.
    pub fn effort_view(
        preset: &str,
        wire: &str,
        base_url: &str,
        model: &str,
        saved: Option<&str>,
        manual_levels: &[String],
        style: Option<&str>,
    ) -> EffortView {
        effort_view_of(uncaged_engine::resolve_effort(
            &uncaged_engine::EffortInputs {
                wire,
                preset,
                base_url,
                model: model.trim(),
                saved,
                manual: manual_levels,
                discovered: None,
                style: style.and_then(EffortStyle::from_key),
            },
        ))
    }

    /// The ways a connection from `preset` over `wire` can send effort, with the
    /// preset's marked. Empty for CLI agents, which take effort as their own option.
    pub fn effort_styles(preset: &str, wire: &str) -> Vec<EffortStyleOption> {
        let default = EffortStyle::preset_default(preset, wire);
        EffortStyle::for_wire(wire)
            .iter()
            .map(|style| EffortStyleOption {
                key: style.key().to_string(),
                label: style.label().to_string(),
                is_default: Some(*style) == default,
            })
            .collect()
    }

    /// Parse the editor's **Effort levels** field (`low, medium, high`).
    pub fn parse_effort_levels(text: &str) -> Vec<String> {
        uncaged_engine::parse_effort_levels(text)
    }

    /// The **Effort levels** field's text for a saved list.
    pub fn format_effort_levels(levels: &[String]) -> String {
        uncaged_engine::format_effort_levels(levels)
    }

    fn connection_fields(edit: ConnectionEdit) -> uncaged_engine::ConnectionFields {
        uncaged_engine::ConnectionFields {
            label: edit.label,
            base_url: edit.base_url,
            model: edit.model,
            api_key: edit.api_key,
            cli_command: edit.cli_command,
            effort: edit.effort,
            effort_levels: edit.effort_levels,
            effort_style: edit.effort_style.as_deref().and_then(EffortStyle::from_key),
        }
    }

    /// The user's saved connections (seeding from an existing `engine.json` the
    /// first time so a hand-made setup shows up).
    pub fn connections() -> Vec<ConnectionView> {
        let roster = uncaged_engine::roster();
        let active = roster.active_id.clone();
        roster
            .connections
            .iter()
            .map(|c| connection_view(c, active.as_deref()))
            .collect()
    }

    /// Create a connection from a catalog preset — or, if one already exists for
    /// that preset, switch to it instead of adding a duplicate. Returns the id.
    pub fn connect(preset_id: &str) -> Result<String, String> {
        let result = uncaged_engine::connect_or_focus(preset_id).map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }

    /// What a new connection from `preset_id` starts as, before anything is
    /// saved: the editor opened by Connect is prefilled from this, and the
    /// connection is only added on Save (see [`add_configured`]).
    pub fn preset_seed(preset_id: &str) -> ConnectionView {
        let preset = uncaged_engine::preset_by_id(preset_id);
        connection_view(
            &uncaged_engine::Connection::from_preset(preset, String::new()),
            None,
        )
    }

    /// Whether a preset can be connected more than once (custom endpoints).
    pub fn preset_allows_multiple(preset_id: &str) -> bool {
        uncaged_engine::preset_allows_multiple(preset_id)
    }

    /// Add a connection from a preset with the editor's fields, in one write.
    /// Returns its id and whether it became active (only if it can run).
    pub fn add_configured(preset_id: &str, edit: ConnectionEdit) -> Result<(String, bool), String> {
        let result = uncaged_engine::add_configured_connection(preset_id, connection_fields(edit))
            .map(|added| (added.id, added.active))
            .map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }

    /// Make a saved connection the active one that powers Agent Mode.
    pub fn activate(id: &str) -> Result<(), String> {
        let result = uncaged_engine::set_active_connection(id).map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }

    /// Remove a saved connection.
    pub fn remove(id: &str) -> Result<(), String> {
        let result = uncaged_engine::remove_connection(id).map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }

    /// Overwrite a connection's editable fields. For `api_key`, a
    /// `Some(non-empty)` replaces the stored key and `Some("")` keeps it.
    /// Returns true if the stored key was dropped because the URL moved to a
    /// different server.
    pub fn update(id: &str, edit: ConnectionEdit) -> Result<bool, String> {
        let result = uncaged_engine::update_connection(id, connection_fields(edit))
            .map(|outcome| outcome.key_cleared)
            .map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }
    /// Switch a connection to another model, keeping everything else (its effort choice
    /// included, so switching back restores it).
    pub fn set_model(id: &str, model: &str) -> Result<(), String> {
        let result = uncaged_engine::set_connection_model(id, model).map_err(|e| e.to_string());
        super::invalidate_active_provider_icon();
        result
    }
    /// Set how hard the connection's model thinks: a level name, or `None` (Default),
    /// which sends nothing.
    pub fn set_effort(id: &str, effort: Option<&str>) -> Result<(), String> {
        uncaged_engine::set_connection_effort(id, effort).map_err(|e| e.to_string())
    }
    /// Ask the connection's provider which models it serves and remember the answer, so
    /// [`connections`] lists them. Blocking: run it off the UI thread.
    pub fn discover_models(id: &str) -> Result<(), String> {
        let models = uncaged_engine::discover_models(id).map_err(|e| e.to_string())?;
        super::DISCOVERED_MODELS
            .lock()
            .unwrap()
            .insert(id.to_string(), models);
        Ok(())
    }
}

// ── wasm stubs (no local engine on the web build) ───────────────────────────

#[cfg(target_family = "wasm")]
mod imp {
    use super::{CatalogSection, ConnectionEdit, ConnectionView, EffortStyleOption, EffortView};

    pub fn engine_active() -> bool {
        false
    }
    pub fn effort_view(
        _preset: &str,
        _wire: &str,
        _base_url: &str,
        _model: &str,
        _saved: Option<&str>,
        _manual_levels: &[String],
        _style: Option<&str>,
    ) -> EffortView {
        EffortView::default()
    }
    pub fn effort_styles(_preset: &str, _wire: &str) -> Vec<EffortStyleOption> {
        Vec::new()
    }
    pub fn parse_effort_levels(_text: &str) -> Vec<String> {
        Vec::new()
    }
    pub fn format_effort_levels(levels: &[String]) -> String {
        levels.join(", ")
    }
    pub fn catalog_sections() -> Vec<CatalogSection> {
        Vec::new()
    }
    pub fn connections() -> Vec<ConnectionView> {
        Vec::new()
    }
    pub fn connect(_preset_id: &str) -> Result<String, String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn preset_seed(_preset_id: &str) -> ConnectionView {
        ConnectionView::default()
    }
    pub fn preset_allows_multiple(_preset_id: &str) -> bool {
        false
    }
    pub fn add_configured(
        _preset_id: &str,
        _edit: ConnectionEdit,
    ) -> Result<(String, bool), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn activate(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn remove(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn update(_id: &str, _edit: ConnectionEdit) -> Result<bool, String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn set_model(_id: &str, _model: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn set_effort(_id: &str, _effort: Option<&str>) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn discover_models(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
}

pub use imp::{
    activate, add_configured, catalog_sections, connect, connections, discover_models,
    effort_styles, effort_view, engine_active, format_effort_levels, parse_effort_levels,
    preset_allows_multiple, preset_seed, remove, set_effort, set_model, update,
};

#[cfg(all(test, not(target_family = "wasm")))]
#[path = "uncaged_tests.rs"]
mod tests;
