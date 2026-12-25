//! The connection editor's **Context window** and **Maximum output** fields (#139):
//! what's typed in them for one model, whether it can be saved, and what they say.

use crate::uncaged::ModelLimits;

const NOT_A_NUMBER: &str = "Enter a whole number of tokens.";

/// The text of a model's two fields. Empty means not set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LimitText {
    pub window: String,
    pub output: String,
}

impl From<ModelLimits> for LimitText {
    fn from(limits: ModelLimits) -> Self {
        let text = |tokens: Option<u32>| tokens.map(format_tokens).unwrap_or_default();
        LimitText {
            window: text(limits.context_window),
            output: text(limits.max_output),
        }
    }
}

/// The text isn't a positive whole number of tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidTokens;

/// Reads a field: digits, with any commas and spaces between them. `None` for an empty one.
fn parse_tokens(text: &str) -> Result<Option<u32>, InvalidTokens> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let digits: String = text
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect();
    // `u32` also parses a leading `+`.
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(InvalidTokens);
    }
    match digits.parse() {
        Ok(0) | Err(_) => Err(InvalidTokens),
        Ok(tokens) => Ok(Some(tokens)),
    }
}

/// `28672` as `28,672`.
pub fn format_tokens(tokens: u32) -> String {
    let digits = tokens.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The line under a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitNote {
    pub text: String,
    pub is_error: bool,
    /// The field has something to reset.
    pub can_reset: bool,
}

/// How a window splits between the conversation and the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub conversation: u32,
    pub reply: u32,
}

/// A model's two fields as they stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitFields {
    window: Result<Option<u32>, InvalidTokens>,
    output: Result<Option<u32>, InvalidTokens>,
    /// The connection's output limit, used when the model has none.
    default_output: u32,
    /// The least output limit the model's thinking is sent with; 0 for none.
    output_floor: u32,
}

impl LimitFields {
    pub fn new(text: &LimitText, default_output: u32, output_floor: u32) -> Self {
        LimitFields {
            window: parse_tokens(&text.window),
            output: parse_tokens(&text.output),
            default_output,
            output_floor,
        }
    }

    /// The limits to save, or `None` while something typed has to be fixed first.
    pub fn limits(&self) -> Option<ModelLimits> {
        let limits = ModelLimits {
            context_window: self.window.ok()?,
            max_output: self.output.ok()?,
        };
        self.conflict().is_none().then_some(limits)
    }

    /// The output limit requests carry.
    fn sent_output(&self) -> Option<u32> {
        let configured = self.output.ok()?.unwrap_or(self.default_output);
        Some(configured.max(self.output_floor))
    }

    fn is_raised(&self) -> bool {
        self.output
            .is_ok_and(|output| output.unwrap_or(self.default_output) < self.output_floor)
    }

    /// What's wrong when the reply would take the whole window.
    pub fn conflict(&self) -> Option<String> {
        let window = self.window.ok()??;
        let output = self.sent_output()?;
        if output < window {
            return None;
        }
        // Lowering the output doesn't help when thinking raises it again.
        let fix = if self.output_floor >= window {
            "Raise the window."
        } else {
            "Raise the window or lower the output."
        };
        Some(format!(
            "A maximum output of {} leaves no room for the conversation in a window of {}. {fix}",
            format_tokens(output),
            format_tokens(window)
        ))
    }

    /// How the window splits, when it's known and has room for both.
    pub fn budget(&self) -> Option<Budget> {
        let window = self.window.ok()??;
        let reply = self.sent_output()?;
        let conversation = window.checked_sub(reply).filter(|tokens| *tokens > 0)?;
        Some(Budget {
            conversation,
            reply,
        })
    }

    pub fn window_note(&self) -> LimitNote {
        match self.window {
            Ok(None) => LimitNote {
                text: "Not set. Enter the size your server uses.".to_string(),
                is_error: false,
                can_reset: false,
            },
            Ok(Some(_)) => LimitNote {
                text: "Set by you.".to_string(),
                is_error: false,
                can_reset: true,
            },
            Err(InvalidTokens) => LimitNote {
                text: NOT_A_NUMBER.to_string(),
                is_error: true,
                can_reset: true,
            },
        }
    }

    pub fn output_note(&self) -> LimitNote {
        let (text, is_error, can_reset) = match self.output {
            Err(InvalidTokens) => (NOT_A_NUMBER.to_string(), true, true),
            Ok(output) if self.is_raised() => (
                format!(
                    "Sent as {}, the least this model gets while thinking.",
                    format_tokens(self.output_floor)
                ),
                false,
                output.is_some(),
            ),
            Ok(None) => (
                "Connection default. Includes reasoning.".to_string(),
                false,
                false,
            ),
            Ok(Some(_)) => ("Set by you. Includes reasoning.".to_string(), false, true),
        };
        LimitNote {
            text,
            is_error,
            can_reset,
        }
    }
}

#[cfg(test)]
#[path = "token_limits_tests.rs"]
mod tests;
