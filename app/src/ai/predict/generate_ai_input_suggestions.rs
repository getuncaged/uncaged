//! Types for Next Command suggestions. The response shape mirrors Warp's GenerateAIInputSuggestions
//! endpoint; Uncaged builds it locally from command history and the completer.

mod api;

pub use api::*;

/// Context needed for a Next Command suggestion that remains constant regardless of what
/// the user has typed in the input. This is reused as the user edits the input and generates new suggestions.
#[derive(Clone)]
pub struct NextCommandContext {
    pub next_commands: Vec<String>,
}

#[cfg(test)]
#[path = "generate_ai_input_suggestions_tests.rs"]
mod tests;
