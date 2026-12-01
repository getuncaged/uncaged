//! Recovering when a provider rejects the effort parameter.
//!
//! The effort levels are fixed per wire, but not every model accepts them: a
//! non-reasoning OpenAI model, a local server or an older Claude model answers
//! an `effort` / `reasoning_effort` / `reasoning` it doesn't support with HTTP
//! 400. Without this, every turn on that connection fails. Instead the request
//! is sent once more without the parameter, and the model is remembered so
//! later turns skip it from the start (until the app restarts, or the setting
//! changes to a model that takes it). An endpoint that always rejects it is
//! better set to never send effort (#75). Spec: specs/GH46.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use serde_json::Value;

static EFFORT_UNSUPPORTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn key(base_url: &str, model: &str) -> String {
    format!("{}\n{model}", base_url.trim_end_matches('/'))
}

/// Whether to leave effort out for this model: it rejected it before.
pub(super) fn known_unsupported(base_url: &str, model: &str) -> bool {
    EFFORT_UNSUPPORTED
        .lock()
        .is_ok_and(|set| set.contains(&key(base_url, model)))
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
/// top-level `reasoning_effort`, OpenRouter's `reasoning` object and Anthropic's
/// `output_config.effort` (the rest of `output_config`, if any, stays).
pub(super) fn strip_effort(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.remove("reasoning_effort");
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

/// Remember that this model rejected effort.
pub(super) fn remember_unsupported(base_url: &str, model: &str) {
    tracing::info!("uncaged: {model} doesn't take an effort setting; sending requests without it");
    if let Ok(mut set) = EFFORT_UNSUPPORTED.lock() {
        set.insert(key(base_url, model));
    }
}

#[cfg(test)]
#[path = "effort_fallback_tests.rs"]
mod tests;
