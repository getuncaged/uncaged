//! Recovering when a provider rejects the reasoning we send back.
//!
//! Replaying reasoning (see `crate::reasoning`) can fail in ways the engine
//! can't rule out up front:
//!
//! - **Anthropic's preserved thinking** (Claude Opus 5.5, Sonnet 5.5, Fable
//!   5.1/5.2, on accounts where it is enforced) accepts a thinking block only
//!   while `system`, the tools and every earlier message are byte-identical
//!   to when the block was produced. Otherwise it answers 400 ("Invalid
//!   `signature` in `thinking` block. The block is bound to a different
//!   conversation…"). Removing every thinking block is always valid; removing
//!   some from the middle is not.
//! - **OpenAI-compatible servers** may reject a message field they don't know
//!   (`reasoning_content`, `reasoning`, `reasoning_details`).
//!
//! Either way the request is sent once more without any replayed reasoning,
//! and the model is remembered so later requests skip replay from the start
//! (until the app restarts). This runs before the effort fallback, whose
//! error matching ("thinking", "reasoning") would otherwise take the blame
//! and turn effort off instead.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

static REPLAY_REJECTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn key(base_url: &str, model: &str) -> String {
    format!("{}\n{model}", base_url.trim_end_matches('/'))
}

/// Whether to leave replayed reasoning out for this model: it was rejected
/// before.
pub(super) fn known_rejected(base_url: &str, model: &str) -> bool {
    REPLAY_REJECTED
        .lock()
        .is_ok_and(|set| set.contains(&key(base_url, model)))
}

/// Remember that this model rejected replayed reasoning.
pub(super) fn remember_rejected(base_url: &str, model: &str) {
    tracing::info!(
        "uncaged: {model} rejected the reasoning sent back to it; sending requests without it"
    );
    if let Ok(mut set) = REPLAY_REJECTED.lock() {
        set.insert(key(base_url, model));
    }
}

/// Whether an Anthropic error response rejects a replayed thinking block: a
/// 400 that names a `thinking` block and its signature or its binding.
pub(super) fn anthropic_rejects_replay(status: reqwest::StatusCode, body: &str) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let body = body.to_ascii_lowercase();
    let names_a_block = body.contains("thinking` block") || body.contains("thinking block");
    names_a_block
        && (body.contains("signature") || body.contains("bound to a different conversation"))
}

/// Whether a Chat Completions error response may be rejecting replayed
/// reasoning. Servers word an unknown field in many ways, so any 400 (or the
/// 422 of a validating server) counts; the retry tells.
pub(super) fn chat_may_reject_replay(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::BAD_REQUEST
        || status == reqwest::StatusCode::UNPROCESSABLE_ENTITY
}

#[cfg(test)]
#[path = "replay_fallback_tests.rs"]
mod tests;
