//! Recovering when a provider rejects the effort parameter.
//!
//! Not every model accepts the effort levels it's offered: a non-reasoning
//! OpenAI model, a local server or an older Claude model answers an `effort` /
//! `reasoning_effort` it doesn't support with HTTP 400. Without this, every turn
//! on that connection fails. Instead the request is sent once more without the
//! parameter, and the rejection is recorded in the model cache
//! ([`crate::model_cache`]), so later turns, in this run of the app and the next,
//! skip it from the start until the connection's models are refreshed. Spec:
//! specs/GH46 (product invariant 10).

use crate::model_cache;

/// Whether to leave effort out for this model: it rejected it before.
pub(super) fn known_unsupported(base_url: &str, model: &str) -> bool {
    model_cache::effort_rejected(base_url, model)
}

/// Whether an error response says the effort parameter was the problem: a 400
/// whose body names the parameter. Other errors surface as before.
pub(super) fn rejects_effort(status: reqwest::StatusCode, body: &str) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let body = body.to_ascii_lowercase();
    [
        "reasoning_effort",
        "reasoning",
        "output_config",
        "effort",
        "thinking",
    ]
    .iter()
    .any(|parameter| body.contains(parameter))
}

/// Remember that this model rejected effort, until its models are refreshed.
pub(super) fn remember_unsupported(base_url: &str, model: &str) {
    tracing::info!("uncaged: {model} doesn't take an effort setting; sending requests without it");
    model_cache::record_effort_rejection(base_url, model);
}

#[cfg(test)]
#[path = "effort_fallback_tests.rs"]
mod tests;
