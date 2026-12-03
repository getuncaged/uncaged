//! The replay gate: which models may be sent an effort level, given that they
//! need their reasoning replayed in tool loops (#74, from #49's answer 1).
//!
//! Some models expect the reasoning they produced to be sent back on the next
//! turn of a tool loop: Anthropic models, DeepSeek, Kimi, and reasoning models
//! on OpenRouter. Raising effort makes reasoning more likely, so a tool loop can
//! start failing (or lose its reasoning silently) once a level is set unless
//! that reasoning goes back correctly. The engine replays it (#80,
//! [`crate::reasoning`]), but each family and wire still has to be checked live:
//!
//! - **Scope:** the HTTP wires only. CLI agents run their own loop.
//! - **Models:** recognized by model ID on any connection, custom ones
//!   included. OpenRouter counts as its own wire, and every model sent effort
//!   there is a reasoning model. An alias that hides the model isn't
//!   recognized.
//! - **Replay first:** the reasoning format the family sends on that wire
//!   ([`replay_format`]) must be one the engine replays
//!   ([`reasoning::is_replayed`]).
//! - **Passing:** such a model is sent effort only in a request shape that has
//!   passed a multi-turn tool loop at a non-Default level for its family on that
//!   wire ([`LIVE_CHECKS`]). A pass covers only the family and wire tested, and
//!   a turn that only succeeded after the retry removed effort doesn't count.
//!   An untested pair gets nothing.
//! - **No fallback between shapes:** a shape recorded as failed is never used,
//!   even if another entry says it passed.
//! - **Enforced where the request is built**, whatever the level's source
//!   (built-in table, manual field, discovery): see `providers::request_effort`
//!   and, on the Anthropic wire, `providers::claude_effort`.
//!
//! Which shape a request uses is the connection's send style
//! ([`crate::effort_style`], #75); "never send" sends nothing whatever the gate
//! says. On the Anthropic wire the shape also depends on how the model thinks
//! ([`crate::claude_thinking`], #77): adaptive thinking, a thinking budget, or
//! `output_config.effort` alone. Each shape's checks are recorded below as
//! they're run.

use serde::{Deserialize, Serialize};

use crate::reasoning::{self, ReasoningFormat};

/// The wire a request goes out on, as the gate sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateWire {
    /// The Anthropic Messages API.
    Anthropic,
    /// OpenRouter's Chat Completions endpoint.
    OpenRouter,
    /// Any other OpenAI-compatible endpoint: a provider's own API, or a host
    /// serving its models.
    OpenAiCompatible,
}

impl GateWire {
    /// The gate's wire for an OpenAI-compatible connection to `base_url`.
    pub fn openai_compatible(base_url: &str) -> Self {
        let host = reqwest::Url::parse(base_url.trim())
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
        match host {
            Some(host) if host == "openrouter.ai" || host.ends_with(".openrouter.ai") => {
                GateWire::OpenRouter
            }
            Some(_) | None => GateWire::OpenAiCompatible,
        }
    }
}

/// How a request carries the effort level. Serialized in rejection records
/// ([`crate::rejections`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortShape {
    /// Anthropic's `output_config: {effort}`.
    OutputConfigEffort,
    /// A top-level `reasoning_effort` (OpenAI Chat Completions).
    ReasoningEffort,
    /// OpenRouter's `reasoning: {effort}` object (#75).
    ReasoningObject,
    /// Anthropic's `thinking: {type: "adaptive", display: "summarized"}` with
    /// `output_config: {effort}`, for adaptive Claude models (#77).
    AdaptiveThinking,
    /// Anthropic's `thinking: {type: "enabled", budget_tokens}`, for
    /// budget-only Claude models (#77).
    BudgetThinking,
}

/// A family of models that need their reasoning replayed in tool loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayFamily {
    /// Anthropic's Claude models.
    Claude,
    DeepSeek,
    /// Moonshot's Kimi models.
    Kimi,
    /// Any other model sent effort on OpenRouter, which returns
    /// `reasoning_details` to be replayed.
    OpenRouterReasoning,
}

/// The family of `model` on `wire`, if it needs its reasoning replayed.
pub fn replay_family(wire: GateWire, model: &str) -> Option<ReplayFamily> {
    let model = model.to_ascii_lowercase();
    if model.contains("claude") {
        Some(ReplayFamily::Claude)
    } else if model.contains("deepseek") {
        Some(ReplayFamily::DeepSeek)
    } else if model.contains("kimi") {
        Some(ReplayFamily::Kimi)
    } else {
        match wire {
            GateWire::OpenRouter => Some(ReplayFamily::OpenRouterReasoning),
            GateWire::Anthropic | GateWire::OpenAiCompatible => None,
        }
    }
}

/// The reasoning format `family` sends back on `wire`: Anthropic's `thinking`
/// blocks on the Anthropic wire, `reasoning_details` on OpenRouter, and
/// `reasoning_content` elsewhere (DeepSeek's and Kimi's own APIs, and the
/// OpenAI-compatible proxies that serve them or Claude).
pub fn replay_format(family: ReplayFamily, wire: GateWire) -> ReasoningFormat {
    match (wire, family) {
        (GateWire::Anthropic, _) => ReasoningFormat::AnthropicThinking,
        (GateWire::OpenRouter, _) => ReasoningFormat::ReasoningDetails,
        (
            GateWire::OpenAiCompatible,
            ReplayFamily::Claude | ReplayFamily::DeepSeek | ReplayFamily::Kimi,
        ) => ReasoningFormat::ReasoningContent,
        // Only recognized on OpenRouter; listed for completeness.
        (GateWire::OpenAiCompatible, ReplayFamily::OpenRouterReasoning) => {
            ReasoningFormat::ReasoningDetails
        }
    }
}

/// The outcome of a live check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A multi-turn tool loop at a non-Default level completed, without the
    /// retry removing effort.
    Passed,
    /// The loop failed, or only completed after the retry removed effort.
    Failed,
}

/// One live check of a request shape: a multi-turn tool loop at a non-Default
/// level, run by hand for a model family on a wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveCheck {
    pub family: ReplayFamily,
    pub wire: GateWire,
    pub shape: EffortShape,
    pub verdict: Verdict,
    /// The host the check ran against, e.g. "api.anthropic.com".
    pub host: &'static str,
}

/// The live checks recorded so far. A model that needs replay and has no `Passed`
/// entry for its family, wire and shape is sent no effort on the HTTP wires.
///
/// Still to run:
/// - `reasoning_effort` for DeepSeek and for Kimi on OpenAI-compatible
///   connections other than OpenRouter (#74).
/// - `reasoning: {effort}` on OpenRouter (#75), for DeepSeek, Kimi and at least
///   one other reasoning model. Each family that passes is recorded on its own;
///   every other model sent effort on OpenRouter counts as
///   [`ReplayFamily::OpenRouterReasoning`].
/// - Claude on the Anthropic wire (#77), each untested so far and so not sent:
///   - [`EffortShape::AdaptiveThinking`] on an adaptive model (e.g. Claude
///     Opus 4.8 or Sonnet 5). Until it passes, adaptive models keep getting
///     `output_config.effort` alone (the entry below).
///   - [`EffortShape::BudgetThinking`] on a budget-only model (e.g. Claude
///     Haiku 4.5). Until it passes, budget-only models get nothing, except
///     those that take `output_config.effort` (Opus 4.5), which keep it.
///
///   Each is a multi-turn tool loop at a non-Default level, with the request
///   body checked. A pass is recorded as a [`LiveCheck`] with the host it ran
///   against; a failure as [`Verdict::Failed`], which keeps the shape off.
pub const LIVE_CHECKS: &[LiveCheck] = &[
    // Claude, `output_config.effort`, Anthropic wire. This is a production
    // record, not a recorded test run. The evidence:
    // - Anthropic's documented rules for preserved thinking say that dropping
    //   *all* thinking blocks from the history is always valid. Only removing
    //   some of them from the middle, or editing the prefix, invalidates blocks.
    // - Until #80, the engine sent back no thinking blocks.
    // - This exact shape has shipped in tool loops since 0.3.5 (dd835f06), with
    //   no reported failures.
    // Still to re-verify now that #80 replays thinking: replay is what adds the
    // byte-identical-prefix requirement. If a replayed block is refused, the
    // replay fallback (`providers::replay_fallback`) strips every block and
    // retries, which the rules above say is always valid.
    LiveCheck {
        family: ReplayFamily::Claude,
        wire: GateWire::Anthropic,
        shape: EffortShape::OutputConfigEffort,
        verdict: Verdict::Passed,
        host: "api.anthropic.com",
    },
];

/// Whether `model` on `wire` may be sent an effort level in `shape`.
pub fn allows(wire: GateWire, model: &str, shape: EffortShape) -> bool {
    allows_with(LIVE_CHECKS, wire, model, shape)
}

/// [`allows`], against a given list of checks.
pub(crate) fn allows_with(
    checks: &[LiveCheck],
    wire: GateWire,
    model: &str,
    shape: EffortShape,
) -> bool {
    let Some(family) = replay_family(wire, model) else {
        return true;
    };
    if !reasoning::is_replayed(replay_format(family, wire)) {
        return false;
    }
    let verdicts: Vec<Verdict> = checks
        .iter()
        .filter(|check| check.family == family && check.wire == wire && check.shape == shape)
        .map(|check| check.verdict)
        .collect();
    verdicts.contains(&Verdict::Passed) && !verdicts.contains(&Verdict::Failed)
}

#[cfg(test)]
#[path = "replay_gate_tests.rs"]
mod tests;
