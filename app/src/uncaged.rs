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
    /// The selectable models for this connection, for the inline model menu: the
    /// preset's list plus the ones the provider reported, without duplicates.
    /// Always includes the active `model` so the menu can show it even when both
    /// are empty (custom endpoints).
    pub models: Vec<String>,
    pub cli_command: Vec<String>,
    /// The connection's effort, resolved for its current model.
    pub effort: EffortView,
    /// The editor's manual **Effort levels**, as saved.
    pub manual_effort_levels: Vec<String>,
    /// How effort is sent, when the connection changed it from its preset's (an
    /// [`EffortStyleOption::key`]); `None` follows the preset.
    pub effort_style: Option<String>,
    /// The output limit of every model without its own in `model_limits`.
    pub default_max_output: u32,
    /// The token limits set for single models, by model ID (#139).
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// The models of `models` that rejected the effort parameter since the last
    /// refresh; the menu marks them as not supporting effort.
    pub effort_unsupported_models: Vec<String>,
    /// When the connection's models were last discovered, or why that failed.
    pub discovery: DiscoveryView,
    /// The extra request headers. `None` for a connection that can't have any.
    pub headers: Option<SavedHeaders>,
    pub needs_key: bool,
    pub local: bool,
    /// "Ready" | "Needs key" | "Incomplete".
    pub status: String,
    pub usable: bool,
    /// Whether it's the one chosen in the app. Something else can answer: [`Self::answers`].
    pub is_active: bool,
    /// Whether it answers the agent's requests. None does while the engine is off, or runs
    /// an [`OutsideModel`].
    pub answers: bool,
}

/// The model that answers when it isn't a saved connection's (#202).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideModel {
    /// The model, or the provider's name when no model is set.
    pub name: String,
    /// The catalog preset it matches, for its logo.
    pub preset: String,
    pub endpoint: String,
    /// The variable that sets it, `None` when it comes from `engine.json`.
    pub variable: Option<&'static str>,
}

impl OutsideModel {
    /// Where it comes from.
    pub fn source(&self) -> &'static str {
        self.variable.unwrap_or("engine.json")
    }

    /// The model and where it comes from, for the model picker.
    pub fn label(&self) -> String {
        format!("{} · from {}", self.name, self.source())
    }
}

/// Why nothing goes out for the level in effect, though the model has levels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsent {
    /// The model takes the level only as thinking, which isn't sent while the Anthropic
    /// thinking-shapes switch is off (GH100 invariant 20; on since #110).
    HeldBySwitch(String),
    /// The server refused every way of sending the level, though other levels still go
    /// out.
    Rejected(String),
    /// The model has no way to take the level, such as a hand-added Off for a model
    /// that can't disable thinking.
    NotTaken(String),
}

impl Unsent {
    /// The level that isn't sent.
    pub fn level(&self) -> &str {
        match self {
            Unsent::HeldBySwitch(level) | Unsent::Rejected(level) | Unsent::NotTaken(level) => {
                level
            }
        }
    }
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
    /// The connection is set to never send effort (#75).
    pub never_sent: bool,
    /// No level can be sent to this model in the connection's send style: the server
    /// rejected every way of sending one (GH100 invariant 18a).
    pub rejected: bool,
    /// The user chose **Don't send an effort parameter** for this model (GH100 invariant
    /// 17).
    pub dont_send: bool,
    /// The level in effect, when nothing goes out for it though other levels may, and
    /// why. Rejected values are already taken off, so the level can be lower than
    /// `effective`.
    pub unsent: Option<Unsent>,
    /// **Don't send** suggestions for this model (GH100 invariant 14b).
    pub suggestions: Vec<EffortSuggestion>,
}

impl EffortView {
    /// Whether the picker offers an effort menu: the model has known levels, and the
    /// connection isn't **Never send**. Choosing a level, **Don't send** or a saved
    /// rejection never hides it (GH100 invariant 17).
    pub fn offered(&self) -> bool {
        !self.levels.is_empty() && !self.never_sent
    }

    /// Whether no effort parameter goes out for the chosen level: the user chose **Don't
    /// send**, the server rejected every way of sending one (GH100 invariants 16 and
    /// 18a), or the model takes it only as thinking, which the switch holds back. The picker then
    /// names no level as sent.
    pub fn nothing_sent(&self) -> bool {
        self.dont_send || self.rejected || self.unsent.is_some()
    }

    /// How the level sent with **Send effort (Auto)** shows: the level in effect, and the
    /// saved choice it stands in for when that one isn't sent as chosen.
    pub fn sent_label(&self) -> String {
        match &self.unsent {
            Some(Unsent::HeldBySwitch(level)) => {
                return format!("No effort yet (for {})", self.label_of(Some(level)));
            }
            Some(Unsent::Rejected(level) | Unsent::NotTaken(level)) => {
                return format!("No effort (for {})", self.label_of(Some(level)));
            }
            None => {}
        }
        if self.rejected && self.saved.is_some() {
            return format!("No effort (for {})", self.saved_label);
        }
        if self.adjusted {
            format!("{} (for {})", self.effective_label, self.saved_label)
        } else {
            self.effective_label.clone()
        }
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

/// What a per-model **Don't send** control is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortSubject {
    Effort,
    /// The reasoning sent back on later turns.
    Reasoning,
}

/// A suggestion to set **Don't send** for a model, after trial retries that left that
/// item out rescued two separate turns (GH100 invariant 14b).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortSuggestion {
    pub subject: EffortSubject,
    /// "Two recent turns succeeded after retrying without the effort parameter."
    pub text: String,
    /// The same, short enough for the picker's menu.
    pub menu_text: String,
    /// The control it offers: "Don't send an effort parameter".
    pub action_label: String,
}

/// Something that keeps effort or the reasoning out of a model's requests, as the editor
/// shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithheldNote {
    pub text: String,
    /// For a saved rejection, which one **Try again** clears: the record's identity, so a
    /// click clears the record shown even if another window cleared one before it.
    pub try_again: Option<String>,
}

/// One model of a saved connection, as the editor's model inspector shows it (GH100
/// invariant 15). Inspecting never changes which model requests use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelEffortView {
    pub model: String,
    /// Its levels, as labels.
    pub levels: Vec<String>,
    /// **Send effort** is **Don't send**.
    pub dont_send_effort: bool,
    /// **Send reasoning back** is **Don't send**.
    pub dont_send_reasoning: bool,
    /// What keeps effort or the reasoning out, in order of precedence.
    pub notes: Vec<WithheldNote>,
    pub suggestions: Vec<EffortSuggestion>,
}

/// The token limits a user set for one model on one connection (#139). `None` isn't
/// set: the window is unknown, and the output limit is the connection's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelLimits {
    /// The model's whole context: the conversation and the reply.
    pub context_window: Option<u32>,
    /// The most the model may answer with, its reasoning included.
    pub max_output: Option<u32>,
}

/// What's known about a model's token limits besides what the user set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnownLimits {
    /// What the provider or server reported.
    pub reported: ModelLimits,
    /// The least output limit requests carry, so the model's thinking leaves room for the
    /// reply; 0 when nothing raises the limit.
    pub output_floor: u32,
}

/// How much of its context window the model in use has for the conversation (#139).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveContext {
    pub connection_id: String,
    /// The most a conversation can take; `None` while the window isn't known.
    pub usable_input: Option<u32>,
    /// The part of the window held back for the reply.
    pub reserved_output: u32,
    /// Whether the server settles the window only when it loads the model.
    pub loads_on_demand: bool,
}

/// The label for **Don't send an effort parameter**.
pub const DONT_SEND_EFFORT_LABEL: &str = "Don't send an effort parameter";

/// The label for **Don't send reasoning back**.
pub const DONT_SEND_REASONING_LABEL: &str = "Don't send reasoning back";

/// How Default (send nothing) shows in the picker and editor.
pub const DEFAULT_EFFORT_LABEL: &str = "Default";

/// How a model that rejected effort is marked in the picker and editor.
pub const EFFORT_UNSUPPORTED_LABEL: &str = "doesn't support effort";

/// Model discovery's state for one connection, as the editor shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryView {
    /// When discovery last succeeded, in seconds since the Unix epoch.
    pub last_success: Option<u64>,
    /// Why the latest attempt failed, if it did.
    pub failure: Option<String>,
}

impl DiscoveryView {
    /// Whether discovery has run for the connection's current server at all.
    pub fn attempted(&self) -> bool {
        self.last_success.is_some() || self.failure.is_some()
    }

    /// The editor's line about it at time `now` (seconds since the Unix epoch): when
    /// the models were last refreshed, and the failure if the latest attempt failed.
    pub fn describe(&self, now: u64) -> String {
        let last = match self.last_success {
            Some(at) => format!(
                "Models last refreshed {}.",
                time_ago(now.saturating_sub(at))
            ),
            None => "Models haven't been refreshed yet.".to_string(),
        };
        match &self.failure {
            Some(failure) => {
                let failure = failure.trim().trim_end_matches('.');
                format!("Couldn't refresh models: {failure}. {last}")
            }
            None => last,
        }
    }
}

/// "just now", "5 minutes ago", "1 hour ago", "3 days ago".
fn time_ago(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => return "just now".to_string(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// The current time in seconds since the Unix epoch, for [`DiscoveryView::describe`].
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// A connection's saved request headers (#173), without their values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedHeaders {
    pub rows: Vec<HeaderRowView>,
    /// The file has something else than a list of headers, so there are no rows.
    pub unreadable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderRowView {
    pub name: String,
    pub kind: HeaderKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderKind {
    /// The conversation's session UUID.
    SessionUuid,
    /// A saved secret, and the URL it's for (see [`secret_is_for`]).
    Secret { destination: String },
    /// A value this version can't use.
    Unsupported,
}

/// The editor's changes to a connection's headers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderEdits {
    /// The rows the editor started from.
    pub before: Vec<HeaderRowView>,
    /// Every row to save, in order.
    pub rows: Vec<HeaderEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderEdit {
    pub name: String,
    pub value: HeaderValueEdit,
}

#[derive(Clone, PartialEq, Eq)]
pub enum HeaderValueEdit {
    SessionUuid,
    /// A secret typed into the editor.
    Secret(String),
    /// The value of the row at this index of [`HeaderEdits::before`].
    Keep(usize),
}

impl std::fmt::Debug for HeaderValueEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HeaderValueEdit::SessionUuid => f.write_str("SessionUuid"),
            HeaderValueEdit::Secret(_) => f.write_str("Secret(..)"),
            HeaderValueEdit::Keep(index) => write!(f, "Keep({index})"),
        }
    }
}

/// Which header couldn't be saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderFailure {
    /// The index in [`HeaderEdits::rows`]. `None` if it isn't about one row.
    pub row: Option<usize>,
    /// It's about the value, not the name.
    pub in_value: bool,
    pub reason: String,
}

/// Why a connection couldn't be saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveError {
    pub message: String,
    /// Set if a header is the reason.
    pub header: Option<HeaderFailure>,
}

impl From<String> for SaveError {
    fn from(message: String) -> Self {
        SaveError {
            message,
            header: None,
        }
    }
}

/// The fields the connection editor saves.
#[derive(Clone, Default)]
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
    /// The output limit of every model without its own; `None` keeps the current one.
    pub default_max_output: Option<u32>,
    /// The models whose token limits change, with both limits as they should be.
    /// Every other model keeps its own.
    pub model_limits: BTreeMap<String, ModelLimits>,
    /// The changes to the extra request headers; `None` keeps them.
    pub headers: Option<HeaderEdits>,
}

impl std::fmt::Debug for ConnectionEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectionEdit(..)")
    }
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

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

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

/// Who to tell when a connection changes. Each channel holds one message: changes that
/// come before it's read are read together.
static WATCHERS: Mutex<Vec<async_channel::Sender<()>>> = Mutex::new(Vec::new());

/// A message after each change to the connections, their models or what's known about
/// them, from this app. It may come from any thread.
pub fn watch_connections() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);
    if let Ok(mut watchers) = WATCHERS.lock() {
        watchers.push(tx);
    }
    rx
}

/// Call after the change is saved.
pub(crate) fn connections_changed() {
    ROSTER_GENERATION.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut watchers) = WATCHERS.lock() {
        watchers.retain(|tx| match tx.try_send(()) {
            Ok(()) | Err(async_channel::TrySendError::Full(())) => true,
            Err(async_channel::TrySendError::Closed(())) => false,
        });
    }
}

/// Profiles control permissions. The local engine selects the model for every turn.
pub fn active_profile_model() -> Option<String> {
    #[cfg(not(target_family = "wasm"))]
    {
        #[cfg(test)]
        std::env::var_os("UNCAGED_CONFIG")?;
        profile_model(uncaged_engine::active()?.provider)
    }
    #[cfg(target_family = "wasm")]
    None
}

#[cfg(not(target_family = "wasm"))]
fn profile_model(provider: uncaged_engine::ProviderConfig) -> Option<String> {
    use uncaged_engine::ProviderConfig;
    let model = match provider {
        ProviderConfig::Anthropic { model, .. }
        | ProviderConfig::OpenAiCompatible { model, .. } => model,
        ProviderConfig::Acp { model, .. } => model?,
    };
    (!model.trim().is_empty()).then_some(model)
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
        let (connections, outside) = connections_and_outside_model();
        connections
            .into_iter()
            .find(|c| c.answers)
            .map(|c| c.preset)
            .or_else(|| outside.map(|outside| outside.preset))
            .and_then(|preset| provider_logo(&preset))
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
    use std::collections::{HashMap, HashSet};
    use std::sync::{LazyLock, Mutex};

    use uncaged_engine::{
        Answering, Control, EffortStyle, ModelEffort, Omission, RejectedItem, Rejection, Subject,
        Withheld,
    };

    use super::{
        ActiveContext, CatalogSection, ConnectionEdit, ConnectionView, DiscoveryView,
        EffortStyleOption, EffortSubject, EffortSuggestion, EffortView, HeaderEdits, HeaderFailure,
        HeaderKind, HeaderRowView, HeaderValueEdit, KnownLimits, ModelEffortView, ModelLimits,
        OutsideModel, PresetView, SaveError, SavedHeaders, Unsent, WithheldNote,
        DONT_SEND_EFFORT_LABEL, DONT_SEND_REASONING_LABEL,
    };

    /// One worker per connection. The flag queues one more pass with the newest
    /// saved settings when a key or endpoint changes during a slow request.
    static DISCOVERING: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Default::default);

    /// Connections whose loaded models' windows are being checked, likewise.
    static CHECKING_WINDOWS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

    /// Connections whose models were discovered again since the app started, for a window
    /// that wasn't known.
    static REDISCOVERED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

    /// Run `work` for connection `id` on its own thread, unless it's already `running`.
    fn in_background(
        id: &str,
        running: &'static Mutex<HashSet<String>>,
        work: impl FnOnce(&str) + Send + 'static,
    ) {
        if !running
            .lock()
            .is_ok_and(|mut running| running.insert(id.to_string()))
        {
            return;
        }
        let id = id.to_string();
        std::thread::spawn(move || {
            work(&id);
            if let Ok(mut running) = running.lock() {
                running.remove(&id);
            }
        });
    }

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

    /// The host and port of `url`, without anything that can hold a secret: a user name and
    /// password, or a query.
    pub(super) fn host_label(url: &str) -> String {
        let stripped = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let host = stripped.split(['/', '?', '#']).next().unwrap_or(stripped);
        let host = host.rsplit('@').next().unwrap_or(host);
        if host.is_empty() {
            "no endpoint".to_string()
        } else {
            host.to_string()
        }
    }

    fn endpoint_label(c: &uncaged_engine::Connection) -> String {
        if c.wire != "cli" {
            host_label(&c.base_url)
        } else if c.cli_command.is_empty() {
            "no command".to_string()
        } else {
            c.cli_command.join(" ")
        }
    }

    pub(super) fn connection_view(
        c: &uncaged_engine::Connection,
        active_id: Option<&str>,
        cache: &uncaged_engine::ModelCache,
    ) -> ConnectionView {
        let status = cache.status_for(c);
        ConnectionView {
            id: c.id.clone(),
            preset: c.preset.clone(),
            label: c.label.clone(),
            wire: c.wire.clone(),
            base_url: c.base_url.clone(),
            endpoint: endpoint_label(c),
            model: c.model.clone(),
            // The preset's models, then the ones the provider reported, and the current one.
            models: cache.models_for(c),
            cli_command: c.cli_command.clone(),
            effort: {
                let view = effort_view_of(cache.effort_state(c));
                // A CLI agent takes effort as its own option and runs its own requests:
                // the per-model controls don't reach it.
                if c.wire == "cli" {
                    view
                } else {
                    let inspected = cache.inspect(c, &c.model);
                    EffortView {
                        dont_send: inspected.controls.effort == Control::DontSend,
                        unsent: unsent_of(&inspected),
                        suggestions: suggestions_of(&inspected),
                        ..view
                    }
                }
            },
            manual_effort_levels: c.effort_levels.clone(),
            effort_style: c.effort_style.map(|style| style.key().to_string()),
            default_max_output: c.max_tokens,
            model_limits: c
                .model_limits
                .iter()
                .map(|(model, limits)| {
                    let limits = ModelLimits {
                        context_window: limits.context_window,
                        max_output: limits.max_output,
                    };
                    (model.clone(), limits)
                })
                .collect(),
            effort_unsupported_models: cache.effort_unsendable_for(c),
            discovery: DiscoveryView {
                last_success: status.last_success,
                failure: status.failure.map(|(_, message)| message),
            },
            headers: (c.wire == "openai_compatible").then(|| {
                let rows = c.headers.rows();
                SavedHeaders {
                    unreadable: rows.is_none(),
                    rows: rows
                        .into_iter()
                        .flatten()
                        .map(|row| HeaderRowView {
                            name: row.name,
                            kind: match row.kind {
                                uncaged_engine::HeaderKind::SessionUuid => HeaderKind::SessionUuid,
                                uncaged_engine::HeaderKind::Secret { destination } => {
                                    HeaderKind::Secret { destination }
                                }
                                uncaged_engine::HeaderKind::Unsupported => HeaderKind::Unsupported,
                            },
                        })
                        .collect(),
                }
            }),
            needs_key: c.needs_key,
            local: c.local,
            status: c.status().to_string(),
            usable: c.usable(),
            is_active: active_id == Some(c.id.as_str()),
            // Takes the whole roster to know: `connections` sets it.
            answers: false,
        }
    }

    /// The level in effect that nothing goes out for, for an inspected model, if any.
    fn unsent_of(inspected: &ModelEffort) -> Option<Unsent> {
        let level = inspected.effective.clone()?;
        if inspected.held_by_switch {
            Some(Unsent::HeldBySwitch(level))
        } else if inspected.level_rejected {
            Some(Unsent::Rejected(level))
        } else if inspected.level_not_taken {
            Some(Unsent::NotTaken(level))
        } else {
            None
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
            never_sent: state.style == Some(EffortStyle::Never),
            rejected: state.rejected,
            dont_send: false,
            unsent: None,
            suggestions: Vec::new(),
        }
    }

    /// The **Don't send** suggestions for an inspected model, except for what's already
    /// set to **Don't send**.
    pub(super) fn suggestions_of(inspected: &ModelEffort) -> Vec<EffortSuggestion> {
        inspected
            .suggestions
            .iter()
            .filter_map(|omission| match omission {
                Omission::Effort { .. } if inspected.controls.effort.is_auto() => {
                    Some(EffortSuggestion {
                        subject: EffortSubject::Effort,
                        text: "Two recent turns succeeded after retrying without the effort \
                               parameter."
                            .to_string(),
                        menu_text: "Two turns needed effort left out".to_string(),
                        action_label: DONT_SEND_EFFORT_LABEL.to_string(),
                    })
                }
                Omission::Replay if inspected.controls.replay.is_auto() => Some(EffortSuggestion {
                    subject: EffortSubject::Reasoning,
                    text: "Two recent turns succeeded after retrying without sending reasoning \
                           back."
                        .to_string(),
                    menu_text: "Two turns needed reasoning left out".to_string(),
                    action_label: DONT_SEND_REASONING_LABEL.to_string(),
                }),
                Omission::Effort { .. } | Omission::Replay => None,
            })
            .collect()
    }

    /// When a rejection happened: "on Dec 1", or "this session" for one from behind a
    /// router, kept only until the app quits.
    pub(super) fn rejected_when(rejection: &Rejection) -> String {
        if rejection.session {
            return "this session".to_string();
        }
        format!("on {}", day_of(rejection.at))
    }

    /// A day in the local time zone, as "Dec 1".
    pub(super) fn day_of(at: u64) -> String {
        use chrono::TimeZone as _;
        i64::try_from(at)
            .ok()
            .and_then(|at| chrono::Local.timestamp_opt(at, 0).single())
            .map(|time| time.format("%b %-d").to_string())
            .unwrap_or_else(|| "an earlier day".to_string())
    }

    /// The editor's note for one thing that keeps effort or the reasoning out
    /// (GH100 invariants 14 and 18). `inspected` says what is sent instead.
    pub(super) fn withheld_note(withheld: &Withheld, inspected: &ModelEffort) -> String {
        let effort_blocked = inspected
            .withheld
            .iter()
            .any(|w| matches!(w, Withheld::NeverSend | Withheld::DontSend(Subject::Effort)))
            || inspected.unsendable;
        match withheld {
            Withheld::NeverSend => {
                "This connection never sends an effort parameter (Send effort as: Never)."
                    .to_string()
            }
            Withheld::DontSend(Subject::Effort) => {
                "You chose not to send an effort parameter to this model.".to_string()
            }
            Withheld::DontSend(Subject::Reasoning) => {
                "You chose not to send this model's reasoning back.".to_string()
            }
            Withheld::ConversationDropped => {
                "Some of this conversation's reasoning was refused, so it's no longer sent \
                 back."
                    .to_string()
            }
            Withheld::Rejected(rejection) => {
                let when = rejected_when(rejection);
                match &rejection.item {
                    RejectedItem::EffortValue { value, .. } => {
                        let level = uncaged_engine::effort_label(value);
                        let mut note = format!(
                            "This server rejected the {level} level for this model {when}."
                        );
                        if inspected.saved.as_deref() == Some(value.as_str()) && !effort_blocked {
                            // The lower level may have no shape that goes out
                            // either (GH100 #109 review).
                            match (&inspected.effective, unsent_of(inspected)) {
                                (Some(_), Some(Unsent::HeldBySwitch(level))) => {
                                    note.push_str(&format!(
                                        " This model takes {} only with thinking, which isn't \
                                         sent yet, so no level is sent.",
                                        uncaged_engine::effort_label(&level)
                                    ))
                                }
                                (Some(sent), None) => note.push_str(&format!(
                                    " {} is sent instead.",
                                    uncaged_engine::effort_label(sent)
                                )),
                                (Some(_), Some(Unsent::Rejected(_) | Unsent::NotTaken(_)))
                                | (None, _) => note.push_str(" No lower level is sent."),
                            }
                        }
                        note
                    }
                    RejectedItem::EffortField { path } => format!(
                        "This server doesn't accept `{path}` for this model (rejected {}). \
                         Requests go out without it.",
                        when.trim_start_matches("on ")
                    ),
                    RejectedItem::EffortShape { shape } => format!(
                        "This server refused {} for this model (rejected {}). The level goes \
                         out another way, if the model has one.",
                        shape_label(*shape),
                        when.trim_start_matches("on ")
                    ),
                    RejectedItem::ReplayField { path } => format!(
                        "This server doesn't accept this model's reasoning being sent back as \
                         `{}` (rejected {}). Requests go out without it.",
                        path.trim_start_matches("messages[]."),
                        when.trim_start_matches("on ")
                    ),
                }
            }
        }
    }

    fn shape_label(shape: uncaged_engine::EffortShape) -> &'static str {
        use uncaged_engine::EffortShape;
        match shape {
            EffortShape::AdaptiveThinking => "adaptive thinking",
            EffortShape::BudgetThinking => "a thinking budget",
            EffortShape::DisabledThinking => "turning thinking off",
            EffortShape::OutputConfigEffort => "output_config.effort",
            EffortShape::ReasoningEffort => "reasoning_effort",
            EffortShape::ReasoningObject => "the reasoning object",
        }
    }

    /// The editor's view of `model` on saved connection `id`.
    fn inspect(id: &str, model: &str) -> Option<ModelEffort> {
        let roster = uncaged_engine::roster();
        let conn = roster.connections.iter().find(|conn| conn.id == id)?;
        Some(uncaged_engine::load_model_cache().inspect(conn, model))
    }

    pub(super) fn model_effort_view(inspected: &ModelEffort) -> ModelEffortView {
        let notes = inspected
            .withheld
            .iter()
            .map(|withheld| WithheldNote {
                text: withheld_note(withheld, inspected),
                try_again: match withheld {
                    Withheld::Rejected(rejection) => Some(rejection_key(rejection)),
                    Withheld::NeverSend | Withheld::DontSend(_) | Withheld::ConversationDropped => {
                        None
                    }
                },
            })
            .collect();
        ModelEffortView {
            model: inspected.model.clone(),
            levels: inspected
                .levels
                .iter()
                .map(|level| uncaged_engine::effort_label(level))
                .collect(),
            dont_send_effort: inspected.controls.effort == Control::DontSend,
            dont_send_reasoning: inspected.controls.replay == Control::DontSend,
            notes,
            suggestions: suggestions_of(inspected),
        }
    }

    /// `model` of saved connection `id`, as the editor's model inspector shows it.
    pub fn model_effort(id: &str, model: &str) -> ModelEffortView {
        inspect(id, model)
            .map(|inspected| model_effort_view(&inspected))
            .unwrap_or_default()
    }

    /// Set **Send effort** or **Send reasoning back** for `model` of connection `id`.
    pub fn set_model_control(
        id: &str,
        model: &str,
        subject: EffortSubject,
        dont_send: bool,
    ) -> Result<(), String> {
        let subject = match subject {
            EffortSubject::Effort => Subject::Effort,
            EffortSubject::Reasoning => Subject::Reasoning,
        };
        let control = if dont_send {
            Control::DontSend
        } else {
            Control::Auto
        };
        let result = uncaged_engine::set_model_control(id, model, subject, control)
            .map_err(|e| e.to_string());
        super::connections_changed();
        result
    }

    /// A rejection's identity for **Try again**: what it was rejected for and where,
    /// without when, so the same record is found however it's listed.
    pub(super) fn rejection_key(rejection: &Rejection) -> String {
        serde_json::to_string(&(
            &rejection.endpoint,
            &rejection.wire,
            &rejection.style,
            &rejection.model,
            &rejection.item,
        ))
        .unwrap_or_default()
    }

    /// **Try again** on the rejection `key` ([`rejection_key`]) the inspector shows for
    /// `model` of connection `id`: the next request sends that item again. Nothing
    /// happens when that record is already gone.
    pub fn try_again(id: &str, model: &str, key: &str) -> Result<(), String> {
        let rejection = inspect(id, model).and_then(|inspected| {
            inspected
                .withheld
                .into_iter()
                .find_map(|withheld| match withheld {
                    Withheld::Rejected(rejection) if rejection_key(&rejection) == key => {
                        Some(rejection)
                    }
                    Withheld::Rejected(_)
                    | Withheld::NeverSend
                    | Withheld::DontSend(_)
                    | Withheld::ConversationDropped => None,
                })
        });
        match rejection {
            Some(rejection) => {
                let forgotten =
                    uncaged_engine::forget_rejection(&rejection).map_err(|e| e.to_string())?;
                // The effort sent can go up, and with it the space held back for the reply.
                if forgotten {
                    super::connections_changed();
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The effort the editor shows while it's being filled in: what connection
    /// `connection_id` (`None` for one not saved yet) from `preset` over `wire` to
    /// `base_url`, running `model` with `saved`, the manual levels typed so far and the
    /// send `style` chosen (a key; `None` follows the preset), would offer and send, with
    /// what discovery learned about that model on that server, or, for a CLI agent, the
    /// levels it advertised on that connection. A connection that isn't saved yet has
    /// discovered nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn effort_view(
        connection_id: Option<&str>,
        preset: &str,
        wire: &str,
        base_url: &str,
        model: &str,
        saved: Option<&str>,
        manual_levels: &[String],
        style: Option<&str>,
    ) -> EffortView {
        let model = model.trim();
        let connection_id = connection_id.filter(|id| !id.is_empty());
        let style = style.and_then(EffortStyle::from_key);
        let cache = connection_id.map(|_| uncaged_engine::load_model_cache());
        let discovered = cache
            .as_ref()
            .zip(connection_id)
            .map(|(cache, id)| cache.effort_for(id, wire, base_url, model))
            .unwrap_or_default();
        // What the request builder would make of the model: whether the server rejected
        // every way of sending a level (GH100 invariant 18a), the level left once rejected
        // values are taken off, whether nothing goes out for it, and the model's **Don't
        // send**. Only a saved connection has records and controls, and a CLI agent sends
        // its own requests.
        let controls = connection_id
            .and_then(|id| {
                uncaged_engine::roster()
                    .connections
                    .iter()
                    .find(|conn| conn.id == id)
                    .map(|conn| conn.controls_for(model))
            })
            .unwrap_or_default();
        let inspected = cache
            .as_ref()
            .zip(connection_id)
            .filter(|_| wire != "cli")
            .map(|(cache, id)| {
                cache.inspect_query(&uncaged_engine::ModelQuery {
                    id,
                    preset,
                    wire,
                    base_url,
                    model,
                    saved,
                    manual: manual_levels,
                    style,
                    controls,
                })
            });
        let rejected = inspected
            .as_ref()
            .is_some_and(|inspected| inspected.unsendable);
        let unsent = inspected.as_ref().and_then(unsent_of);
        let mut view = effort_view_of(uncaged_engine::resolve_known_effort(
            &uncaged_engine::EffortInputs {
                wire,
                preset,
                saved,
                manual: manual_levels,
                discovered: discovered.levels.as_deref(),
                rejected,
                style,
            },
            connection_id.unwrap_or_default(),
        ));
        // As the picker's `effort_state` does: the request takes rejected values off
        // before stepping down, so the level sent can be lower still.
        if let Some(inspected) = &inspected {
            if view.effective.is_some() && view.effective != inspected.effective {
                view.effective_label = effort_label(inspected.effective.as_deref());
                view.effective = inspected.effective.clone();
                view.adjusted = true;
            }
            view.dont_send = inspected.controls.effort == Control::DontSend;
        }
        EffortView { unsent, ..view }
    }

    /// What's known about `model`'s limits. Takes the editor's fields as they stand, like
    /// [`effort_view`]. A connection that isn't saved yet has no reported limits, but can
    /// have an output floor: how a model thinks is known per server, whichever connection
    /// found out.
    #[allow(clippy::too_many_arguments)]
    pub fn known_limits(
        connection_id: Option<&str>,
        preset: &str,
        wire: &str,
        base_url: &str,
        model: &str,
        saved: Option<&str>,
        manual_levels: &[String],
        style: Option<&str>,
    ) -> KnownLimits {
        // Only a saved connection has controls.
        let controls = connection_id
            .and_then(|id| {
                uncaged_engine::roster()
                    .connections
                    .iter()
                    .find(|conn| conn.id == id)
                    .map(|conn| conn.controls_for(model))
            })
            .unwrap_or_default();
        let cache = uncaged_engine::load_model_cache();
        let output_floor = cache
            .inspect_query(&uncaged_engine::ModelQuery {
                id: connection_id.unwrap_or_default(),
                preset,
                wire,
                base_url,
                model,
                saved,
                manual: manual_levels,
                style: style.and_then(EffortStyle::from_key),
                controls,
            })
            .output_floor;
        let reported = connection_id
            .map(|id| cache.limits_reported(id, wire, base_url, model))
            .unwrap_or_default();
        KnownLimits {
            reported: ModelLimits {
                context_window: reported.context_window,
                max_output: reported.max_output,
            },
            output_floor,
        }
    }

    /// The space the model in use has for the conversation. `None` when it isn't a saved
    /// connection's (one set up by hand, or by `UNCAGED_PROVIDER`), and for a CLI agent,
    /// which keeps its own context.
    pub fn active_context() -> Option<ActiveContext> {
        // Tests that don't set up a connection of their own must not see the developer's.
        #[cfg(test)]
        std::env::var_os("UNCAGED_CONNECTIONS")?;
        let conn = uncaged_engine::answering_connection()?;
        if conn.wire == "cli" {
            return None;
        }
        let limits = conn.limits_in(&uncaged_engine::load_model_cache(), &conn.model);
        Some(ActiveContext {
            connection_id: conn.id,
            usable_input: limits.usable_input(),
            reserved_output: limits.max_output.tokens,
            loads_on_demand: uncaged_engine::windows_need_loading(&conn.preset),
        })
    }

    /// About how many tokens a message from the user takes, by the texts it's made of.
    pub fn message_tokens<'a>(texts: impl IntoIterator<Item = &'a str>) -> u32 {
        uncaged_engine::message_tokens(texts)
    }

    /// Find out, in the background, how large the window of the model in use is. Call after
    /// a reply: a server that loads models on demand has it loaded then.
    pub fn check_window(context: &ActiveContext) {
        // Tests don't ask real servers.
        if cfg!(test) {
            return;
        }
        // Models found before windows were read (#139) have none. Asked for once: most
        // servers don't say.
        let id = &context.connection_id;
        let ask_again = context.usable_input.is_none()
            && REDISCOVERED
                .lock()
                .is_ok_and(|mut asked| asked.insert(id.clone()));
        if ask_again {
            discover_in_background(id);
        }
        // Also when asking again: a discovery that was already running can have asked
        // before the model was loaded. This one waits for it.
        if !context.loads_on_demand {
            return;
        }
        in_background(
            id,
            &CHECKING_WINDOWS,
            |id| match uncaged_engine::refresh_windows(id) {
                Ok(true) => super::connections_changed(),
                Ok(false) => {}
                Err(err) => log::info!("Uncaged: couldn't check the window of {id}: {err}"),
            },
        );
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

    /// Whether a secret saved for `destination` can be sent to a connection at `base_url`.
    pub fn secret_is_for(destination: &str, base_url: &str) -> bool {
        uncaged_engine::secret_is_for(destination, base_url)
    }

    /// The headers Uncaged sets itself for a connection at `base_url`.
    pub fn managed_headers(base_url: &str) -> Vec<String> {
        uncaged_engine::managed_headers(base_url)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn header_edits(edits: HeaderEdits) -> uncaged_engine::HeaderEdits {
        uncaged_engine::HeaderEdits {
            before: edits
                .before
                .into_iter()
                .map(|row| uncaged_engine::HeaderRow {
                    name: row.name,
                    kind: match row.kind {
                        HeaderKind::SessionUuid => uncaged_engine::HeaderKind::SessionUuid,
                        HeaderKind::Secret { destination } => {
                            uncaged_engine::HeaderKind::Secret { destination }
                        }
                        HeaderKind::Unsupported => uncaged_engine::HeaderKind::Unsupported,
                    },
                })
                .collect(),
            rows: edits
                .rows
                .into_iter()
                .map(|row| uncaged_engine::HeaderEdit {
                    name: row.name,
                    value: match row.value {
                        HeaderValueEdit::SessionUuid => {
                            uncaged_engine::HeaderEditValue::SessionUuid
                        }
                        HeaderValueEdit::Secret(secret) => {
                            uncaged_engine::HeaderEditValue::Secret(secret)
                        }
                        HeaderValueEdit::Keep(index) => {
                            uncaged_engine::HeaderEditValue::Keep(index)
                        }
                    },
                })
                .collect(),
        }
    }

    fn save_error(error: anyhow::Error) -> SaveError {
        let header = error
            .downcast_ref::<uncaged_engine::HeaderError>()
            .map(|error| HeaderFailure {
                row: error.row,
                in_value: match error.field {
                    uncaged_engine::HeaderField::Name => false,
                    uncaged_engine::HeaderField::Value => true,
                },
                reason: error.reason.to_owned(),
            });
        SaveError {
            message: error.to_string(),
            header,
        }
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
            max_tokens: edit.default_max_output,
            model_limits: edit
                .model_limits
                .into_iter()
                .map(|(model, limits)| {
                    let limits = uncaged_engine::ModelLimits {
                        context_window: limits.context_window,
                        max_output: limits.max_output,
                    };
                    (model, limits)
                })
                .collect(),
            headers: edit.headers.map(header_edits),
        }
    }

    /// The user's saved connections (seeding from an existing `engine.json` the
    /// first time so a hand-made setup shows up).
    pub fn connections() -> Vec<ConnectionView> {
        connections_and_outside_model().0
    }

    /// [`connections`], and the model that answers when it isn't one of theirs: one set up
    /// by hand, by a script or by `UNCAGED_PROVIDER`. From one read of the files, so at most
    /// one of them all is shown as answering.
    pub fn connections_and_outside_model() -> (Vec<ConnectionView>, Option<OutsideModel>) {
        // Tests that don't set up a connection of their own must not see the developer's.
        #[cfg(test)]
        if std::env::var_os("UNCAGED_CONNECTIONS").is_none() {
            return Default::default();
        }
        let roster = uncaged_engine::roster();
        let active = roster.active_id.clone();
        let cache = uncaged_engine::load_model_cache();
        let answering = uncaged_engine::answering(&roster);
        let answering_id = match &answering {
            Some(Answering::Saved(id)) => Some(id),
            Some(Answering::Outside(_)) | None => None,
        };
        let connections = roster
            .connections
            .iter()
            .map(|c| ConnectionView {
                answers: answering_id == Some(&c.id),
                ..connection_view(c, active.as_deref(), &cache)
            })
            .collect();
        let outside = match answering {
            Some(Answering::Outside(conn)) => Some(outside_model(*conn)),
            Some(Answering::Saved(_)) | None => None,
        };
        (connections, outside)
    }

    fn outside_model(conn: uncaged_engine::Connection) -> OutsideModel {
        let endpoint = endpoint_label(&conn);
        OutsideModel {
            name: if conn.model.trim().is_empty() {
                conn.label
            } else {
                conn.model
            },
            preset: conn.preset,
            endpoint,
            variable: uncaged_engine::overriding_variable(),
        }
    }

    /// What to say after switching to connection `id`: `message`, unless a variable keeps
    /// the switch from being used.
    pub fn switch_message(id: &str, message: String) -> String {
        let answers = connections().iter().any(|c| c.id == id && c.answers);
        match uncaged_engine::overriding_variable() {
            Some(variable) if !answers => {
                format!("Saved, but it isn't used while {variable} is set.")
            }
            Some(_) | None => message,
        }
    }

    /// Discover connection `id`'s models in the background (product invariant 12): after
    /// it's saved or activated. Nothing waits for it; requests use whatever is known.
    fn discover_in_background(id: &str) {
        schedule_discovery(id, |id| {
            if let Err(err) = discover_models(id) {
                log::info!("Uncaged: couldn't refresh the models of {id}: {err}");
            }
        });
    }

    /// A save while a worker is running requests one more pass, even if the
    /// first pass fails. Each pass reads the latest settings from disk.
    pub(super) fn schedule_discovery(
        id: &str,
        mut discover: impl FnMut(&str) + Send + 'static,
    ) -> Option<std::thread::JoinHandle<()>> {
        {
            let mut jobs = DISCOVERING.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pending) = jobs.get_mut(id) {
                *pending = true;
                return None;
            }
            jobs.insert(id.to_owned(), false);
        }
        let id = id.to_owned();
        Some(std::thread::spawn(move || loop {
            discover(&id);
            let mut jobs = DISCOVERING.lock().unwrap_or_else(|e| e.into_inner());
            if jobs.remove(&id) != Some(true) {
                break;
            }
            jobs.insert(id.clone(), false);
        }))
    }

    /// Create a connection from a catalog preset — or, if one already exists for
    /// that preset, switch to it instead of adding a duplicate. Returns the id.
    pub fn connect(preset_id: &str) -> Result<String, String> {
        let result = uncaged_engine::connect_or_focus(preset_id).map_err(|e| e.to_string());
        super::connections_changed();
        if let Ok(id) = &result {
            discover_in_background(id);
        }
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
            &uncaged_engine::ModelCache::default(),
        )
    }

    /// Whether a preset can be connected more than once (custom endpoints).
    pub fn preset_allows_multiple(preset_id: &str) -> bool {
        uncaged_engine::preset_allows_multiple(preset_id)
    }

    /// Add a connection from a preset with the editor's fields, in one write.
    /// Returns its id and whether it became active (only if it can run).
    pub fn add_configured(
        preset_id: &str,
        edit: ConnectionEdit,
    ) -> Result<(String, bool), SaveError> {
        let result = uncaged_engine::add_configured_connection(preset_id, connection_fields(edit))
            .map(|added| (added.id, added.active))
            .map_err(save_error);
        super::connections_changed();
        if let Ok((id, _)) = &result {
            discover_in_background(id);
        }
        result
    }

    /// Make a saved connection the active one that powers Agent Mode.
    pub fn activate(id: &str) -> Result<(), String> {
        let result = uncaged_engine::set_active_connection(id).map_err(|e| e.to_string());
        super::connections_changed();
        if result.is_ok() {
            discover_in_background(id);
        }
        result
    }

    /// Remove a saved connection.
    pub fn remove(id: &str) -> Result<(), String> {
        let result = uncaged_engine::remove_connection(id).map_err(|e| e.to_string());
        super::connections_changed();
        result
    }

    /// Overwrite a connection's editable fields. For `api_key`, a
    /// `Some(non-empty)` replaces the stored key and `Some("")` keeps it.
    /// Returns true if the stored key was dropped because the URL moved to a
    /// different server.
    pub fn update(id: &str, edit: ConnectionEdit) -> Result<bool, SaveError> {
        let result = uncaged_engine::update_connection(id, connection_fields(edit))
            .map(|outcome| outcome.key_cleared)
            .map_err(save_error);
        super::connections_changed();
        if result.is_ok() {
            discover_in_background(id);
        }
        result
    }
    /// Switch a connection to another model, keeping everything else (its effort choice
    /// included, so switching back restores it).
    pub fn set_model(id: &str, model: &str) -> Result<(), String> {
        let result = uncaged_engine::set_connection_model(id, model).map_err(|e| e.to_string());
        super::connections_changed();
        result
    }
    /// Set how hard the connection's model thinks: a level name, or `None` (Default),
    /// which sends nothing.
    pub fn set_effort(id: &str, effort: Option<&str>) -> Result<(), String> {
        let result = uncaged_engine::set_connection_effort(id, effort).map_err(|e| e.to_string());
        super::connections_changed();
        result
    }
    /// Ask the connection's provider which models it serves, and which effort levels they
    /// take, and record the answer in the model cache, so [`connections`] lists them. On
    /// failure the last good answer stays. Blocking: run it off the UI thread.
    pub fn discover_models(id: &str) -> Result<(), String> {
        let result = uncaged_engine::discover_models(id).map_err(|e| e.to_string());
        super::connections_changed();
        result
    }

    /// [`discover_models`], for the connection editor's **Refresh models** only: when
    /// it succeeds, what the connection's endpoint rejected is cleared too, so requests
    /// try those again. Blocking: run it off the UI thread.
    pub fn refresh_models(id: &str) -> Result<(), String> {
        let result = uncaged_engine::refresh_models(id).map_err(|e| e.to_string());
        super::connections_changed();
        result
    }

    /// Model discovery's state for connection `id`.
    pub fn discovery(id: &str) -> DiscoveryView {
        connections()
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| c.discovery)
            .unwrap_or_default()
    }
}

// ── wasm stubs (no local engine on the web build) ───────────────────────────

#[cfg(target_family = "wasm")]
mod imp {
    use super::{
        ActiveContext, CatalogSection, ConnectionEdit, ConnectionView, DiscoveryView,
        EffortStyleOption, EffortSubject, EffortView, KnownLimits, ModelEffortView, SaveError,
    };

    pub fn engine_active() -> bool {
        false
    }
    #[allow(clippy::too_many_arguments)]
    pub fn effort_view(
        _connection_id: Option<&str>,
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
    #[allow(clippy::too_many_arguments)]
    pub fn known_limits(
        _connection_id: Option<&str>,
        _preset: &str,
        _wire: &str,
        _base_url: &str,
        _model: &str,
        _saved: Option<&str>,
        _manual_levels: &[String],
        _style: Option<&str>,
    ) -> KnownLimits {
        KnownLimits::default()
    }
    pub fn active_context() -> Option<ActiveContext> {
        None
    }
    pub fn message_tokens<'a>(_texts: impl IntoIterator<Item = &'a str>) -> u32 {
        0
    }
    pub fn check_window(_context: &ActiveContext) {}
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
    pub fn connections_and_outside_model() -> (Vec<ConnectionView>, Option<OutsideModel>) {
        Default::default()
    }
    pub fn switch_message(_id: &str, message: String) -> String {
        message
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
    ) -> Result<(String, bool), SaveError> {
        Err("The local engine is not available on this build."
            .to_string()
            .into())
    }
    pub fn activate(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn remove(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn secret_is_for(_destination: &str, _base_url: &str) -> bool {
        false
    }
    pub fn managed_headers(_base_url: &str) -> Vec<String> {
        Vec::new()
    }
    pub fn update(_id: &str, _edit: ConnectionEdit) -> Result<bool, SaveError> {
        Err("The local engine is not available on this build."
            .to_string()
            .into())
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
    pub fn refresh_models(_id: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn model_effort(_id: &str, _model: &str) -> ModelEffortView {
        ModelEffortView::default()
    }
    pub fn set_model_control(
        _id: &str,
        _model: &str,
        _subject: EffortSubject,
        _dont_send: bool,
    ) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn try_again(_id: &str, _model: &str, _key: &str) -> Result<(), String> {
        Err("The local engine is not available on this build.".to_string())
    }
    pub fn discovery(_id: &str) -> DiscoveryView {
        DiscoveryView::default()
    }
}

pub use imp::{
    activate, active_context, add_configured, catalog_sections, check_window, connect, connections,
    connections_and_outside_model, discover_models, discovery, effort_styles, effort_view,
    engine_active, format_effort_levels, known_limits, managed_headers, message_tokens,
    model_effort, parse_effort_levels, preset_allows_multiple, preset_seed, refresh_models, remove,
    secret_is_for, set_effort, set_model, set_model_control, switch_message, try_again, update,
};

#[cfg(all(test, not(target_family = "wasm")))]
#[path = "uncaged_tests.rs"]
mod tests;
