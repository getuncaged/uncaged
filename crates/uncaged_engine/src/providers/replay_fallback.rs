//! Thinking blocks a conversation stopped sending back. Spec: specs/GH100
//! (tech §4, product invariant 10).
//!
//! Anthropic's preserved thinking accepts a replayed thinking block only while
//! the conversation before it is unchanged. When a request's blocks are
//! refused for their signature or binding, the retry leaves out the first
//! refused block and every later one ([`super::retry`]). Once that retry
//! completes, those blocks stay out of every later request in the same
//! conversation; other conversations are unaffected. The record lives only in
//! memory: after a restart the blocks are sent once more, and the same
//! recovery happens again.
//!
//! `run_turn` builds a new provider every turn, so this can't live on the
//! provider.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{LazyLock, Mutex};

use super::retry::BlockId;

static CONVERSATION_DROPS: LazyLock<Mutex<HashMap<String, HashSet<BlockId>>>> =
    LazyLock::new(Default::default);

fn drops() -> std::sync::MutexGuard<'static, HashMap<String, HashSet<BlockId>>> {
    CONVERSATION_DROPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A replayed block's id: a hash of its signature, or of a redacted block's
/// data.
pub(super) fn block_id(signature_or_data: &str) -> BlockId {
    let mut hasher = DefaultHasher::new();
    signature_or_data.hash(&mut hasher);
    hasher.finish()
}

/// The blocks `conversation_id` no longer sends back.
pub(super) fn dropped(conversation_id: &str) -> HashSet<BlockId> {
    drops().get(conversation_id).cloned().unwrap_or_default()
}

/// Stop sending `blocks` back in `conversation_id`: a retry without them
/// completed.
pub(super) fn drop_blocks(conversation_id: &str, blocks: Vec<BlockId>) {
    if blocks.is_empty() {
        return;
    }
    tracing::info!(
        "uncaged: a thinking block was refused for its signature; this conversation no longer \
         sends it back"
    );
    drops()
        .entry(conversation_id.to_string())
        .or_default()
        .extend(blocks);
}

#[cfg(test)]
#[path = "replay_fallback_tests.rs"]
mod tests;
