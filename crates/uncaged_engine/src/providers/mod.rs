//! Backend providers: the thing that actually talks to a model.
//!
//! Every provider lowers a neutral `Conversation` into its own wire format,
//! streams the response, and raises it back into `ProviderEvent`s. The engine
//! is provider-agnostic above this line.

mod acp;
mod anthropic;
#[cfg(test)]
#[path = "fake_server_tests.rs"]
mod fake_server;
mod openai;
mod replay_fallback;
mod retry;
mod sse;

use std::sync::atomic::{AtomicU64, Ordering};

use futures::stream::BoxStream;
use retry::Omissions;
use serde_json::Value;

use crate::claude_thinking::{self, ClaudeEffort, ThinkingMode};
use crate::config::{ProviderConfig, UncagedConfig};
use crate::effort::RequestEffort;
use crate::effort_style::EffortStyle;
use crate::model::Conversation;
use crate::model_cache;
use crate::reasoning::ReasoningReplay;
use crate::replay_gate::{self, GateWire, LiveCheck};

/// A normalized streaming event from any provider.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    /// A chunk of assistant prose.
    TextDelta(String),
    /// A chunk of the model's reasoning, for the reasoning block in progress
    /// (the first chunk after [`ProviderEvent::ReasoningEnd`] starts a new one).
    ReasoningDelta(String),
    /// The reasoning block in progress is complete. A block can end without
    /// any text (Anthropic's omitted display, a redacted block). Carries what
    /// is needed to send the block back on later turns, if the stream gave it.
    ReasoningEnd(Option<ReasoningReplay>),
    /// A fully-assembled tool call the model wants to make.
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    /// The turn finished normally.
    Done,
    /// The provider failed; carries a user-facing message.
    Error(String),
}

/// A backend that can stream a turn. Implementations spawn their own work and
/// return a stream of events, so the engine just consumes.
pub trait Provider: Send + Sync {
    fn stream(&self, conversation: Conversation) -> BoxStream<'static, ProviderEvent>;
}

/// Construct the provider selected by config. `conversation_id` keys the CLI/ACP
/// session pool so a tab reuses one agent session across turns (ignored by the
/// stateless HTTP providers, which rebuild full history from each request).
/// `working_directory` is where a CLI agent's session works (also ignored by HTTP providers).
pub fn build(
    config: &UncagedConfig,
    conversation_id: &str,
    working_directory: Option<&str>,
) -> Box<dyn Provider> {
    match &config.provider {
        ProviderConfig::Anthropic {
            api_key,
            model,
            base_url,
            max_tokens,
            effort_choice,
            effort_levels,
            effort,
            effort_style,
            model_controls,
        } => Box::new(anthropic::AnthropicProvider {
            api_key: api_key.clone(),
            model: model.clone(),
            base_url: base_url.clone(),
            max_tokens: *max_tokens,
            effort: RequestEffort::from_config(
                effort_choice.as_deref(),
                effort.as_deref(),
                effort_levels.as_deref(),
            ),
            effort_style: EffortStyle::for_request(
                *effort_style,
                "anthropic",
                EffortStyle::OutputConfig,
            ),
            live_checks: replay_gate::LIVE_CHECKS,
            conversation_id: conversation_id.to_string(),
            controls: *model_controls,
        }),
        ProviderConfig::OpenAiCompatible {
            base_url,
            api_key,
            model,
            max_tokens,
            effort_choice,
            effort_levels,
            effort,
            effort_style,
            router,
            model_controls,
            ..
        } => Box::new(openai::OpenAiProvider {
            base_url: base_url.clone(),
            api_key: api_key.clone(),
            model: model.clone(),
            max_tokens: *max_tokens,
            effort: RequestEffort::from_config(
                effort_choice.as_deref(),
                effort.as_deref(),
                effort_levels.as_deref(),
            ),
            effort_style: EffortStyle::for_request(
                *effort_style,
                "openai_compatible",
                EffortStyle::openai_compatible_default(base_url),
            ),
            // A hand-written config or `UNCAGED_PROVIDER` pointed at an OpenRouter
            // host is a router too (GH100 product invariant 12a).
            router: *router || is_openrouter_host(base_url),
            controls: *model_controls,
        }),
        ProviderConfig::Acp {
            command,
            model,
            effort,
            effort_via,
            effort_levels,
            connection_id,
        } => Box::new(acp::AcpProvider {
            command: command.clone(),
            model: model.clone(),
            effort: effort.clone(),
            effort_via: *effort_via,
            effort_levels: effort_levels.clone(),
            connection_id: connection_id.clone(),
            conversation_id: conversation_id.to_string(),
            working_directory: working_directory.map(str::to_string),
        }),
    }
}

/// The effort level to put on a Chat Completions request, if any: the level
/// once rejected values are taken off ([`RequestEffort::level_without`]),
/// unless the connection never sends effort ([`EffortStyle::Never`]), the
/// request leaves effort out (a trial, or a rejected field of this style), or
/// the replay gate holds it back for this model, wire and the style's shape.
fn request_effort(
    effort: &RequestEffort,
    omissions: &Omissions,
    wire: GateWire,
    style: EffortStyle,
    model: &str,
) -> Option<String> {
    // "Never send" wins over everything, a shape that passed the gate included.
    let shape = style.shape()?;
    if omissions.omit_effort || omissions.rejects_any(style.paths().1) {
        return None;
    }
    let level = effort.level_without(&omissions.values)?;
    if !replay_gate::allows(wire, model, shape) {
        log_held_back(model);
        return None;
    }
    Some(level)
}

/// What an Anthropic request carries for its effort level, if anything: as
/// [`request_effort`], but the shape follows how the model thinks
/// ([`claude_thinking`], #77), from its last known capabilities, skipping the
/// shapes refused and those that send a rejected field, and falls back to what
/// the model was sent before #77 while the replay gate holds its own shape
/// back. `checks` is the gate's record ([`replay_gate::LIVE_CHECKS`]).
fn claude_effort(
    effort: &RequestEffort,
    omissions: &Omissions,
    style: EffortStyle,
    base_url: &str,
    model: &str,
    checks: &[LiveCheck],
) -> Option<ClaudeEffort> {
    // "Never send" wins over everything, as above.
    style.shape()?;
    if omissions.omit_effort {
        return None;
    }
    let level = effort.level_without(&omissions.values)?;
    let mode = ThinkingMode::of(
        model,
        model_cache::claude_thinking(base_url, model).as_ref(),
    );
    let allows = |shape| replay_gate::allows_with(checks, GateWire::Anthropic, model, shape);
    if claude_thinking::held_back(&level, mode, allows) {
        log_held_back(model);
    }
    claude_thinking::choose_excluding(&level, mode, allows, &omissions.shapes, &omissions.fields)
}

/// Whether `base_url` is an OpenRouter host, whatever the wire: what is rejected
/// behind it lasts for this run of the app only (GH100 product invariant 12a).
pub(crate) fn is_openrouter_host(base_url: &str) -> bool {
    GateWire::openai_compatible(base_url) == GateWire::OpenRouter
}

/// How one request attempt ended.
#[derive(Debug)]
enum StreamEnd {
    /// The stream ended. `confirmed`: it ended normally on its wire (product
    /// invariant 6c), so what the retries justified can be recorded.
    Completed { confirmed: bool },
    /// An error before any output: an HTTP error, or one inside the stream.
    /// `message` is what's shown if it isn't retried.
    Rejected {
        status: Option<u16>,
        kind: Option<String>,
        body: String,
        message: String,
    },
}

/// A failed request's message, with its note.
fn with_note(message: String, note: Option<&str>) -> anyhow::Error {
    match note {
        Some(note) => anyhow::anyhow!("{message}\n\n{note}"),
        None => anyhow::anyhow!("{message}"),
    }
}

/// A new turn's id, for counting the turns a trial rescued.
fn next_turn() -> u64 {
    static TURNS: AtomicU64 = AtomicU64::new(0);
    TURNS.fetch_add(1, Ordering::Relaxed)
}

/// An error body's `error.type`, if it has one.
fn error_kind(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("error")?
        .get("type")?
        .as_str()
        .map(str::to_string)
}

fn log_held_back(model: &str) {
    tracing::debug!(
        "uncaged: not sending effort to {model}: it needs its reasoning replayed in tool \
         loops, and this request shape hasn't passed a tool loop for it yet"
    );
}
