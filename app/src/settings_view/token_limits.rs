//! The connection editor's **Context window** and **Maximum output** fields (#139):
//! what's typed in them for one model, whether it can be saved, and what they say. And
//! **Default maximum output**, for the models without their own.

use crate::uncaged::{KnownLimits, ModelLimits};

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

/// The **Default maximum output** field as it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultOutput {
    typed: Result<Option<u32>, InvalidTokens>,
    /// What a connection starts with, used while the field is empty.
    standard: u32,
}

impl DefaultOutput {
    pub fn new(text: &str, standard: u32) -> Self {
        DefaultOutput {
            typed: parse_tokens(text),
            standard,
        }
    }

    /// The field's text for a connection whose limit is `saved`.
    pub fn text_for(saved: u32, standard: u32) -> String {
        if saved == 0 || saved == standard {
            String::new()
        } else {
            format_tokens(saved)
        }
    }

    /// The limit, or `None` while what's typed has to be fixed first.
    pub fn tokens(&self) -> Option<u32> {
        self.typed.ok().map(|typed| typed.unwrap_or(self.standard))
    }

    pub fn note(&self) -> LimitNote {
        let (text, is_error, can_reset) = match self.typed {
            Ok(None) => ("For models without their own, below.", false, false),
            Ok(Some(_)) => (
                "Set by you, for models without their own, below.",
                false,
                true,
            ),
            Err(InvalidTokens) => (NOT_A_NUMBER, true, true),
        };
        LimitNote {
            text: text.to_string(),
            is_error,
            can_reset,
        }
    }
}

/// A model's two fields as they stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitFields {
    window: Result<Option<u32>, InvalidTokens>,
    output: Result<Option<u32>, InvalidTokens>,
    /// The connection's output limit, used when the model has none.
    default_output: u32,
    known: KnownLimits,
}

impl LimitFields {
    pub fn new(text: &LimitText, default_output: u32, known: KnownLimits) -> Self {
        LimitFields {
            window: parse_tokens(&text.window),
            output: parse_tokens(&text.output),
            default_output,
            known,
        }
    }

    /// The window the provider reported, shown in the empty field.
    pub fn detected_window(&self) -> Option<u32> {
        self.known.reported.context_window
    }

    /// The window in use: the user's, else the reported one.
    fn window_in_use(&self) -> Option<u32> {
        self.window.ok()?.or(self.detected_window())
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
        Some(configured.max(self.known.output_floor))
    }

    fn is_raised(&self) -> bool {
        self.output
            .is_ok_and(|output| output.unwrap_or(self.default_output) < self.known.output_floor)
    }

    /// The most the provider lets the model answer with, when requests ask for more.
    fn exceeded_maximum(&self) -> Option<u32> {
        let maximum = self.known.reported.max_output?;
        (self.sent_output()? > maximum).then_some(maximum)
    }

    /// What's wrong when the reply would take the whole window the user set. A reported
    /// window isn't their mistake to fix, so that's only a note (see
    /// [`Self::window_note`]).
    pub fn conflict(&self) -> Option<String> {
        let window = self.window.ok()??;
        let output = self.sent_output()?;
        if output < window {
            return None;
        }
        // Lowering the output doesn't help when thinking raises it again.
        let fix = if self.known.output_floor >= window {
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
        let window = self.window_in_use()?;
        let reply = self.sent_output()?;
        let conversation = window.checked_sub(reply).filter(|tokens| *tokens > 0)?;
        Some(Budget {
            conversation,
            reply,
        })
    }

    pub fn window_note(&self) -> LimitNote {
        let (text, is_error, can_reset) = match (self.window, self.detected_window()) {
            (Ok(None), None) => (
                "Not set. Enter the size your server uses.".to_string(),
                false,
                false,
            ),
            (Ok(None), Some(window)) => {
                let text = if self.sent_output().is_some_and(|output| output >= window) {
                    "Detected. The maximum output leaves no room for the conversation."
                } else {
                    "Detected."
                };
                (text.to_string(), false, false)
            }
            (Ok(Some(_)), None) => ("Set by you.".to_string(), false, true),
            (Ok(Some(_)), Some(window)) => (
                format!("Set by you. Detected: {}.", format_tokens(window)),
                false,
                true,
            ),
            (Err(InvalidTokens), _) => (NOT_A_NUMBER.to_string(), true, true),
        };
        LimitNote {
            text,
            is_error,
            can_reset,
        }
    }

    pub fn output_note(&self) -> LimitNote {
        let (text, is_error, can_reset) = match self.output {
            Err(InvalidTokens) => (NOT_A_NUMBER.to_string(), true, true),
            Ok(output) if self.exceeded_maximum().is_some() => (
                format!(
                    "Sent as {}. The provider allows {}, so requests may fail.",
                    format_tokens(self.sent_output().unwrap_or_default()),
                    format_tokens(self.exceeded_maximum().unwrap_or_default())
                ),
                false,
                output.is_some(),
            ),
            Ok(output) if self.is_raised() => (
                format!(
                    "Sent as {}, the least this model gets while thinking.",
                    format_tokens(self.known.output_floor)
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
