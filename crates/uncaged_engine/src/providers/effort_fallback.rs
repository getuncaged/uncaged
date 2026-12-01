//! Recovering when a provider rejects the effort parameter.
//!
//! Not every model accepts the effort levels it's offered: a non-reasoning
//! OpenAI model, a local server or an older Claude model answers an `effort` /
//! `reasoning_effort` / `reasoning` it doesn't support with HTTP 400. Without
//! this, every turn on that connection fails. Instead the request is sent once
//! more without the parameter, and the rejection is recorded in the model cache
//! ([`crate::model_cache`]), so later turns, in this run of the app and the next,
//! skip it from the start until the connection's models are refreshed. An
//! endpoint that always rejects it is better set to never send effort (#75).
//! Spec: specs/GH46 (product invariant 10).

use serde_json::Value;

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

/// Take effort off a request body, in every style it can be sent in: a
/// top-level `reasoning_effort`, OpenRouter's `reasoning` object, and
/// Anthropic's `thinking` and `output_config.effort` (the rest of
/// `output_config`, if any, stays). Anthropic's raised `max_tokens` is the
/// provider's to put back.
pub(super) fn strip_effort(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.remove("reasoning_effort");
    object.remove("thinking");
    object.remove("reasoning");
    if let Some(output_config) = object
        .get_mut("output_config")
        .and_then(Value::as_object_mut)
    {
        output_config.remove("effort");
        if output_config.is_empty() {
            object.remove("output_config");
        }
    }
}

/// Remember that this model rejected effort, until its models are refreshed.
pub(super) fn remember_unsupported(base_url: &str, model: &str) {
    tracing::info!("uncaged: {model} doesn't take an effort setting; sending requests without it");
    model_cache::record_effort_rejection(base_url, model);
}

#[cfg(test)]
#[path = "effort_fallback_tests.rs"]
mod tests;
