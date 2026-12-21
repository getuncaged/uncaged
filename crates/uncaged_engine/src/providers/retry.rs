//! Retrying a request a server rejected, by removing only what the error
//! names. Used by both HTTP wires. Spec: specs/GH100 (tech §3, product
//! invariants 6–11).
//!
//! An eligible error (a 400 or 422, or the same kind of validation failure
//! inside a stream before any output) is read against what the request
//! actually sent ([`classify`]). A classified error justifies a change that
//! is carried into every later retry of the request and recorded once the
//! request succeeds; an unnamed error gets trial retries that are never
//! recorded. Each retry is rebuilt from the original request plus those
//! changes, and at most two run.

use std::collections::HashSet;

use serde_json::Value;

use crate::claude_thinking::{EffortShape, covers};
use crate::effort::{Subject, Withheld};
use crate::rejections::{self, Omission, RejectedItem, Rejection, Target};

/// The most retries one request gets.
const MAX_RETRIES: usize = 2;

/// Shown with a missing-reasoning error that leaving out effort didn't fix
/// (product invariant 6).
pub(crate) const MISSING_REASONING_NOTE: &str = "The conversation's earlier turns lack reasoning \
     this server requires. A new conversation (or a model without thinking mode) avoids it.";

/// A replayed thinking block, as conversation drops identify it: a hash of its
/// signature, or of a redacted block's data.
pub(crate) type BlockId = u64;

/// The wire a request went out on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wire {
    Anthropic,
    ChatCompletions,
}

impl Wire {
    /// The wire's name in rejection records.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Wire::Anthropic => "anthropic",
            Wire::ChatCompletions => "openai_compatible",
        }
    }
}

/// What a request actually carried.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SentRequest {
    pub effort: Option<SentEffort>,
    /// The reasoning fields sent back on messages, by canonical path
    /// (`messages[].reasoning_content`, …).
    pub replay_fields: Vec<String>,
    /// Anthropic: the replayed thinking blocks, in the order they appear.
    pub replayed_blocks: Vec<ReplayedBlock>,
}

/// The effort a request carried.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SentEffort {
    /// The path that carries the level by name, and the level sent there.
    pub level: Option<(&'static str, String)>,
    /// Anthropic's thinking shape; `None` on Chat Completions.
    pub shape: Option<EffortShape>,
    /// The thinking type sent (`adaptive`, `enabled`, `disabled`), if any.
    pub thinking_type: Option<&'static str>,
    /// Every path the effort set, objects included.
    pub paths: Vec<&'static str>,
}

/// Where a replayed thinking block sat in the request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplayedBlock {
    pub message: usize,
    pub content: usize,
    pub id: BlockId,
}

/// What an eligible error says was wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Classified {
    /// The value sent at the level's path.
    InvalidValue {
        path: String,
        value: String,
    },
    /// A field that was sent, by canonical path.
    UnsupportedField {
        path: String,
    },
    /// The Anthropic thinking shape that was sent.
    ShapeRejected(EffortShape),
    /// Replayed thinking blocks refused for their signature or binding: the
    /// first invalid one and every later one, or all of them.
    Binding {
        blocks: Vec<BlockId>,
    },
    /// Something that wasn't sent is required. Never blamed on what was.
    MissingRequired {
        reasoning: bool,
    },
    /// About the whole request, or names something that wasn't sent.
    Unrelated,
    Unnamed,
}

/// Whether an error gets classified at all: an HTTP 400 or 422, or an
/// in-stream error with one of those codes. The type `invalid_request_error`
/// counts only when no status came with the error: a status wins, so a 429 or
/// a 5xx that calls itself an invalid request never leads to a retry. Rate
/// limits, server errors and overloads never do.
pub(crate) fn eligible(status: Option<u16>, kind: Option<&str>) -> bool {
    match status {
        Some(status) => matches!(status, 400 | 422),
        None => kind == Some("invalid_request_error"),
    }
}

/// Whether an error names the upstream that produced it (OpenRouter's
/// `error.metadata.provider_name`), so what it rejected came from behind a
/// router (product invariant 12a).
pub(crate) fn names_upstream(body: &str) -> bool {
    serde_json::from_str::<Value>(body).is_ok_and(|doc| {
        doc["error"]["metadata"]["provider_name"]
            .as_str()
            .is_some_and(|name| !name.trim().is_empty())
    })
}

/// One structured validation entry (pydantic/FastAPI's `detail[]`).
#[derive(Debug, Default)]
struct Detail {
    path: Option<String>,
    kind: String,
    message: String,
}

/// An error body, read leniently.
#[derive(Debug, Default)]
struct ErrorDoc {
    /// Everything readable, for the text rules: the message, then each
    /// validation entry's message.
    text: String,
    kind: Option<String>,
    code: Option<String>,
    /// OpenAI-style `error.param`, as a canonical path.
    param: Option<String>,
    details: Vec<Detail>,
}

fn parse_error(body: &str) -> ErrorDoc {
    let Ok(doc) = serde_json::from_str::<Value>(body) else {
        return ErrorDoc {
            text: body.to_string(),
            ..Default::default()
        };
    };
    let error = if doc["error"].is_object() {
        &doc["error"]
    } else {
        &doc
    };
    let string = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
    };
    let mut text = error["message"]
        .as_str()
        .or_else(|| doc["error"].as_str())
        .or_else(|| doc["detail"].as_str())
        .unwrap_or_default()
        .to_string();
    let details: Vec<Detail> = doc["detail"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| Detail {
            path: entry["loc"].as_array().and_then(|loc| loc_path(loc)),
            kind: entry["type"].as_str().unwrap_or_default().to_string(),
            message: entry["msg"].as_str().unwrap_or_default().to_string(),
        })
        .collect();
    for detail in &details {
        if !detail.message.is_empty() {
            text.push('\n');
            if let Some(path) = &detail.path {
                text.push_str(path);
                text.push_str(": ");
            }
            text.push_str(&detail.message);
        }
    }
    if text.trim().is_empty() {
        text = body.to_string();
    }
    ErrorDoc {
        text,
        kind: error["type"].as_str().map(str::to_string),
        code: string(&error["code"]),
        param: error["param"].as_str().map(normalize_path),
        details,
    }
}

/// For a missing-reasoning error, only repair the exact Chat field the
/// server named. Prefer validation paths over incidental text in the error.
pub(crate) fn requires_reasoning_content(body: &str) -> bool {
    let doc = parse_error(body);
    let is_content =
        |path: &str| matches!(path, "reasoning_content" | "messages[].reasoning_content");
    if let Some(detail) = doc.details.iter().find(|detail| detail.kind == "missing") {
        return detail.path.as_deref().is_some_and(is_content);
    }
    if let Some(param) = doc.param.as_deref().filter(|param| !param.is_empty()) {
        return is_content(param);
    }
    identifier_tokens(&doc.text)
        .iter()
        .any(|token| is_content(token))
}

/// A validation entry's `loc` as a canonical path: without the leading
/// `body`, and with array indices as `[]`.
fn loc_path(loc: &[Value]) -> Option<String> {
    let mut path = String::new();
    for part in loc {
        match part {
            Value::String(name) if path.is_empty() && name == "body" => {}
            Value::String(name) => {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(name);
            }
            Value::Number(_) => path.push_str("[]"),
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => {}
        }
    }
    (!path.is_empty()).then(|| normalize_path(&path))
}

/// A field name as written in an error, as a canonical path: lowercase,
/// without a leading `body.`, and with indices (`.3.`, `[3]`) as `[]`.
fn normalize_path(name: &str) -> String {
    let name = name.trim().to_ascii_lowercase();
    let name = name.strip_prefix("body.").unwrap_or(&name);
    let mut out = String::new();
    for segment in name.split('.') {
        if segment.is_empty() {
            continue;
        }
        // `messages.2` and OpenAI's `messages.[2]` → `messages[]`.
        if segment.chars().all(|c| c.is_ascii_digit())
            || (segment.starts_with('[') && segment.ends_with(']'))
        {
            out.push_str("[]");
            continue;
        }
        // A union member's tag (`thinking.adaptive.display`, as Anthropic's and
        // pydantic's validation name it) isn't a field of the body.
        if out == "thinking" && matches!(segment, "adaptive" | "enabled" | "disabled") {
            continue;
        }
        if !out.is_empty() {
            out.push('.');
        }
        // `messages[3]` → `messages[]`.
        match segment.find('[') {
            Some(open) if segment.ends_with(']') => {
                out.push_str(&segment[..open]);
                out.push_str("[]");
            }
            Some(_) | None => out.push_str(segment),
        }
    }
    out
}

/// A field the request carried, with the names an error may call it by.
struct SentField {
    path: String,
    aliases: Vec<String>,
    replay: bool,
}

fn sent_fields(sent: &SentRequest) -> Vec<SentField> {
    let mut fields = Vec::new();
    let effort_paths = sent.effort.iter().flat_map(|effort| effort.paths.iter());
    for path in effort_paths {
        let mut aliases = vec![path.to_string()];
        if let Some((_, last)) = path.rsplit_once('.')
            && last != "type"
        {
            aliases.push(last.to_string());
        }
        fields.push(SentField {
            path: path.to_string(),
            aliases,
            replay: false,
        });
    }
    for path in &sent.replay_fields {
        let mut aliases = vec![path.clone()];
        if let Some((_, last)) = path.rsplit_once('.') {
            aliases.push(last.to_string());
        }
        fields.push(SentField {
            path: path.clone(),
            aliases,
            replay: true,
        });
    }
    fields
}

/// The words an error text uses as field names: quoted or backticked, a
/// dotted path, the `path:` an Anthropic message starts with, a name after a
/// label (`argument`, `parameter`, `param`, `field`, `property`,
/// `supplied:`), or any `snake_case` word (kept only if it is an alias).
/// Lowercase and canonical.
fn identifier_tokens(text: &str) -> Vec<String> {
    let is_ident = |token: &str| {
        let mut chars = token.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '[' | ']'))
    };
    let mut tokens = Vec::new();
    let mut push = |token: &str| {
        let token = token.trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '(' | ')'));
        // Not an abbreviation such as "e.g".
        let abbreviation =
            token.contains('.') && token.split('.').all(|segment| segment.len() <= 1);
        if is_ident(token) && !abbreviation {
            let token = normalize_path(token);
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    };
    // Quoted or backticked: a quote that opens after a non-word character
    // and closes before one, so an apostrophe ("doesn't") isn't a quote.
    let bytes = text.as_bytes();
    let word = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_alphanumeric);
    for (open, quote) in text.char_indices() {
        if !matches!(quote, '`' | '\'' | '"') || (open > 0 && word(open - 1)) {
            continue;
        }
        let rest = &text[open + 1..];
        if let Some(len) = rest
            .char_indices()
            .find(|(at, c)| *c == quote && !word(open + 1 + at + 1))
            .map(|(at, _)| at)
        {
            push(&rest[..len]);
        }
    }
    // `path: message` at the start of a line.
    for line in text.lines() {
        if let Some((head, _)) = line.split_once(": ")
            && !head.contains(' ')
        {
            push(head);
        }
    }
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '"' | '\'' | '`'))
        .filter(|word| !word.is_empty())
        .collect();
    for (index, word) in words.iter().enumerate() {
        let bare = word.trim_end_matches(['.', ':']);
        let lower = word.to_ascii_lowercase();
        if matches!(
            lower.trim_end_matches(':'),
            "argument" | "parameter" | "param" | "field" | "property" | "supplied"
        ) && let Some(next) = words.get(index + 1)
        {
            push(next);
        }
        if bare.contains('_') || bare.contains('.') {
            push(bare);
        }
    }
    tokens
}

/// The sent fields the error text names, by canonical path: each token
/// matched against every sent field's aliases. A token matching an object
/// and a field under it counts once, for the more specific one.
fn named_fields<'a>(tokens: &[String], fields: &'a [SentField]) -> Vec<&'a SentField> {
    let mut named: Vec<&SentField> = Vec::new();
    for token in tokens {
        let mut matches: Vec<&SentField> = fields
            .iter()
            .filter(|field| field.aliases.iter().any(|alias| alias == token))
            .collect();
        // `reasoning` names the object, `reasoning.effort` the field in it:
        // the same field, once.
        if matches.len() > 1 {
            let deepest = matches
                .iter()
                .copied()
                .filter(|field| {
                    !matches
                        .iter()
                        .any(|other| other.path != field.path && covers(&field.path, &other.path))
                })
                .collect::<Vec<_>>();
            if deepest.len() == 1 {
                matches = deepest;
            }
        }
        for field in matches {
            if !named.iter().any(|seen| seen.path == field.path) {
                named.push(field);
            }
        }
    }
    // A field and the object above it, named by different tokens, are one.
    let specific: Vec<&SentField> = named
        .iter()
        .copied()
        .filter(|field| {
            !named
                .iter()
                .any(|other| other.path != field.path && covers(&field.path, &other.path))
        })
        .collect();
    specific
}

/// `text` with every mention of `model` blanked out, where it stands as a
/// whole ID: not inside a longer one or another word (a model `m` leaves
/// "argument" alone).
fn without_model(text: &str, model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    if model.is_empty() {
        return text.to_string();
    }
    let part_of_id =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&model) {
        let end = at + model.len();
        let before = rest[..at].chars().next_back();
        let after = rest[end..].chars().next();
        // A trailing `.` or `:` ends a sentence or a label, not the ID.
        let after_is_id = after.is_some_and(|c| {
            part_of_id(c)
                && !(matches!(c, '.' | ':')
                    && rest[end + 1..]
                        .chars()
                        .next()
                        .is_none_or(|c| !part_of_id(c)))
        });
        if before.is_some_and(part_of_id) || after_is_id {
            out.push_str(&rest[..end]);
        } else {
            out.push_str(&rest[..at]);
            out.push(' ');
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Whether `text` names the thinking type `kind` itself: as a word, or in a
/// path as `thinking`'s union tag, alone (`thinking.adaptive`) or on the type
/// field (`thinking.adaptive.type`). As the tag in front of another field
/// (`thinking.adaptive.display`), it names that field instead, and elsewhere in
/// a path (`tools.0.input_schema.properties.adaptive`) it's someone's name.
fn names_type(text: &str, kind: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.')))
        .any(|part| {
            let segments: Vec<&str> = part.trim_end_matches('.').split('.').collect();
            match segments.as_slice() {
                [word] => *word == kind,
                _ => segments.windows(2).enumerate().any(|(at, pair)| {
                    pair == ["thinking", kind] && matches!(&segments[at + 2..], [] | ["type"])
                }),
            }
        })
}

fn has_any(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| text.contains(phrase))
}

const UNSUPPORTED_REASONS: &[&str] = &[
    "unknown",
    "unrecognized",
    "unrecognised",
    "unsupported",
    "not supported",
    "does not support",
    "doesn't support",
    "extra",
    "not permitted",
    "not allowed",
];

const REFUSED_VALUE: &[&str] = &[
    "invalid value",
    "unsupported value",
    "not supported",
    "does not support",
    "doesn't support",
    "unsupported",
    "not one of",
    "must be one of",
    "should be",
    "not a valid",
    "invalid",
    "unknown variant",
    "expected",
];

const COMPARISONS: &[&str] = &[
    "must be greater than",
    "must be less than",
    "must be lower than",
    "must be smaller than",
    "must be larger than",
    "must be higher than",
    "must exceed",
    "must not exceed",
    "cannot exceed",
    "can't exceed",
    "must be below",
    "must be above",
];

/// Classify an eligible error against what the request sent. The first rule
/// that matches wins (product invariant 6).
pub(crate) fn classify(wire: Wire, body: &str, sent: &SentRequest, model: &str) -> Classified {
    let doc = parse_error(body);
    let text = doc.text.to_ascii_lowercase();
    let fields = sent_fields(sent);
    let tokens = identifier_tokens(&doc.text);
    let named = named_fields(&tokens, &fields);

    // 1. A signature or binding error, whatever field details it carries.
    if wire == Wire::Anthropic
        && !sent.replayed_blocks.is_empty()
        && doc
            .kind
            .as_deref()
            .is_none_or(|kind| kind == "invalid_request_error")
        && (text.contains("thinking` block")
            || text.contains("thinking block")
            || text.contains("redacted_thinking"))
        && (text.contains("signature") || text.contains("bound to a different conversation"))
    {
        return Classified::Binding {
            blocks: binding_blocks(&text, &sent.replayed_blocks),
        };
    }

    // 2. About the whole request.
    let whole = [
        "context_length_exceeded",
        "prompt is too long",
        "maximum context length",
        "context window",
        "content_filter",
        "content_policy_violation",
        "content policy",
    ];
    if has_any(&text, &whole)
        || doc
            .code
            .as_deref()
            .is_some_and(|code| whole.contains(&code))
    {
        return Classified::Unrelated;
    }

    // 3. Something that wasn't sent is required.
    let missing_detail = doc.details.iter().find(|detail| detail.kind == "missing");
    let missing_text = has_any(
        &text,
        &[
            " is missing",
            " are missing",
            "missing required",
            "missing field",
            " is required",
            " are required",
            "field required",
            "required field",
            "must be passed back to the api",
        ],
    );
    if missing_detail.is_some() || missing_text {
        let names_reasoning = |text: &str| text.contains("reasoning");
        let reasoning = match missing_detail {
            Some(detail) => detail.path.as_deref().is_some_and(names_reasoning),
            None => names_reasoning(&text),
        };
        return Classified::MissingRequired { reasoning };
    }

    // 4. A constraint between values: not a rejection of either.
    let field_like = tokens
        .iter()
        .filter(|token| token.contains('_') || token.contains('.'));
    if has_any(&text, COMPARISONS) && field_like.count() >= 2 {
        return Classified::Unnamed;
    }

    // 5. A refused value, or a refused Anthropic thinking type.
    if let Some(classified) =
        invalid_value_or_shape(wire, &doc, &text, &tokens, &named, sent, model)
    {
        return classified;
    }

    // 6. A field that was sent, with a reason.
    if let Some(path) = unsupported_field(&doc, &text, &named, &fields)
        .or_else(|| camel_case_field(&doc, &text, &tokens, &fields, model))
    {
        return Classified::UnsupportedField { path };
    }

    // 7. Names something that wasn't sent, or a validation problem elsewhere.
    let structured_elsewhere = doc
        .details
        .iter()
        .filter_map(|detail| detail.path.as_deref())
        .chain(doc.param.as_deref())
        .any(|path| {
            !fields
                .iter()
                .any(|field| covers(&field.path, path) || covers(path, &field.path))
        });
    let model = normalize_path(model);
    let names_other = named.is_empty()
        && tokens.iter().any(|token| {
            *token != model
                && !fields
                    .iter()
                    .any(|field| field.aliases.iter().any(|alias| alias == token))
                && (token.contains('_') || token.contains('.'))
        });
    if structured_elsewhere || names_other {
        return Classified::Unrelated;
    }

    // 8.
    Classified::Unnamed
}

/// The blocks a binding error rejects: the first invalid one it names (by
/// `messages.N.content.M`) and every later replayed block, or all of them.
fn binding_blocks(text: &str, replayed: &[ReplayedBlock]) -> Vec<BlockId> {
    let named = text.match_indices("messages.").find_map(|(start, _)| {
        let rest = &text[start + "messages.".len()..];
        let (message, rest) = rest.split_once('.')?;
        let rest = rest.strip_prefix("content.")?;
        let content: String = rest.chars().take_while(char::is_ascii_digit).collect();
        Some((
            message.parse::<usize>().ok()?,
            content.parse::<usize>().ok()?,
        ))
    });
    let first = named.and_then(|(message, content)| {
        replayed
            .iter()
            .position(|block| block.message == message && block.content == content)
    });
    replayed[first.unwrap_or(0)..]
        .iter()
        .map(|block| block.id)
        .collect()
}

fn invalid_value_or_shape(
    wire: Wire,
    doc: &ErrorDoc,
    text: &str,
    tokens: &[String],
    named: &[&SentField],
    sent: &SentRequest,
    model: &str,
) -> Option<Classified> {
    let effort = sent.effort.as_ref()?;
    let level_path = effort.level.as_ref().map(|(path, _)| *path);
    let value_at = |path: &str| -> Option<Classified> {
        if Some(path) == level_path {
            let (path, value) = effort.level.clone()?;
            return Some(Classified::InvalidValue {
                path: path.to_string(),
                value,
            });
        }
        if path == "thinking.type" || path == "thinking" {
            return effort.shape.map(Classified::ShapeRejected);
        }
        if path == "thinking.budget_tokens" {
            return Some(Classified::Unnamed);
        }
        None
    };

    // Structured: a validation reason meaning "not one of the allowed values",
    // or OpenAI's invalid-value codes, on a field that was sent.
    for detail in &doc.details {
        if matches!(detail.kind.as_str(), "literal_error" | "enum")
            && let Some(classified) = detail.path.as_deref().and_then(value_at)
        {
            return Some(classified);
        }
    }
    if doc
        .code
        .as_deref()
        .is_some_and(|code| matches!(code, "invalid_value" | "unsupported_value"))
        && let Some(classified) = doc.param.as_deref().and_then(value_at)
    {
        return Some(classified);
    }

    // A refused thinking type, even without a field path (invariant 9).
    if let Some(kind) = effort.thinking_type
        && (wire == Wire::Anthropic || !doc.details.is_empty())
        && !has_any(text, &["extra", "unknown", "unrecognized", "not permitted"])
    {
        // The model's own ID says nothing about the type refused: `acme-adaptive`
        // mustn't read as adaptive thinking (GH100 invariant 1).
        let refuses_type = names_type(&without_model(text, model), kind)
            && has_any(
                text,
                &[
                    "not supported",
                    "does not support",
                    "doesn't support",
                    "unsupported",
                ],
            );
        let not_allowed = tokens.iter().any(|token| token == "thinking.type")
            && has_any(
                text,
                &[
                    "input should be",
                    "not one of",
                    "must be one of",
                    "must be 'enabled'",
                    "must be \"enabled\"",
                    "must be `enabled`",
                    "invalid value",
                ],
            );
        if refuses_type || not_allowed {
            return effort.shape.map(Classified::ShapeRejected);
        }
    }

    // The value sent, named in the text with a refusal.
    let (_, value) = effort.level.as_ref()?;
    let value = value.to_ascii_lowercase();
    let quoted = ['`', '\'', '"']
        .iter()
        .any(|quote| text.contains(&format!("{quote}{value}{quote}")));
    let names_value = quoted || tokens.contains(&value);
    if !names_value || !has_any(text, REFUSED_VALUE) {
        return None;
    }
    // The error has to name the sent effort field too: a value alone could
    // be another field's (`temperature: invalid value 'high'`).
    let effort_named: Vec<&&SentField> = named.iter().filter(|field| !field.replay).collect();
    match effort_named.as_slice() {
        [] => None,
        [field] if Some(field.path.as_str()) == level_path => value_at(&field.path),
        [field] if covers(&field.path, level_path?) => value_at(level_path?),
        [field] => value_at(&field.path),
        _ => None,
    }
}

/// A sent field named in camelCase, as xAI names them ("Model … does not
/// support parameter reasoningEffort" for `reasoning_effort`). Read only when
/// it is the error's one name besides the model and nothing structured says
/// where the problem is; such an error then classifies as the same text with
/// the snake_case name does in [`unsupported_field`].
fn camel_case_field(
    doc: &ErrorDoc,
    text: &str,
    tokens: &[String],
    fields: &[SentField],
    model: &str,
) -> Option<String> {
    if !doc.details.is_empty() || doc.param.is_some() || !has_any(text, UNSUPPORTED_REASONS) {
        return None;
    }
    let model = normalize_path(model);
    let others: Vec<&String> = tokens.iter().filter(|token| **token != model).collect();
    let [token] = others.as_slice() else {
        return None;
    };
    let named: Vec<&SentField> = fields
        .iter()
        .filter(|field| {
            field
                .aliases
                .iter()
                .any(|alias| alias.contains('_') && **token == alias.replace('_', ""))
        })
        .collect();
    match named.as_slice() {
        [field] => Some(field.path.clone()),
        _ => None,
    }
}

fn unsupported_field(
    doc: &ErrorDoc,
    text: &str,
    named: &[&SentField],
    fields: &[SentField],
) -> Option<String> {
    // The sent field a structured path names: itself, or the deepest sent
    // object it sits under (an unknown key inside `reasoning` rejects it).
    let sent_path = |path: &str| {
        fields
            .iter()
            .filter(|field| covers(&field.path, path))
            .max_by_key(|field| field.path.len())
            .map(|field| field.path.clone())
    };
    for detail in &doc.details {
        if detail.kind == "extra_forbidden"
            && let Some(path) = detail.path.as_deref().and_then(sent_path)
        {
            return Some(path);
        }
    }
    if doc.code.as_deref().is_some_and(|code| {
        matches!(
            code,
            "unsupported_parameter" | "unknown_parameter" | "unrecognized_parameter"
        )
    }) && let Some(path) = doc.param.as_deref().and_then(sent_path)
    {
        return Some(path);
    }
    match named {
        [field] if has_any(text, UNSUPPORTED_REASONS) => Some(field.path.clone()),
        _ => None,
    }
}

/// What a request leaves out: saved rejections, the conversation's dropped
/// blocks, the changes justified so far and the current trial.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Omissions {
    /// Level values rejected.
    pub values: Vec<String>,
    /// Effort fields rejected, by path.
    pub fields: Vec<String>,
    /// Anthropic shapes refused.
    pub shapes: Vec<EffortShape>,
    /// Reasoning fields rejected, by path (`messages[].reasoning_content`).
    pub replay_fields: Vec<String>,
    /// Thinking blocks this conversation dropped, or this request stages.
    pub dropped_blocks: HashSet<BlockId>,
    /// Leave effort out.
    pub omit_effort: bool,
    /// Leave every replayed reasoning out.
    pub omit_replay: bool,
}

impl Omissions {
    fn add(&mut self, item: &RejectedItem) {
        match item {
            RejectedItem::EffortValue { value, .. } => push_new(&mut self.values, value.clone()),
            RejectedItem::EffortField { path } => push_new(&mut self.fields, path.clone()),
            RejectedItem::EffortShape { shape } => {
                if !self.shapes.contains(shape) {
                    self.shapes.push(*shape);
                }
            }
            RejectedItem::ReplayField { path } => push_new(&mut self.replay_fields, path.clone()),
        }
    }

    /// What saved rejections and a conversation's dropped blocks leave out.
    #[cfg(test)]
    pub(crate) fn saved(records: &[Rejection], dropped: HashSet<BlockId>) -> Self {
        let withheld: Vec<Withheld> = records.iter().cloned().map(Withheld::Rejected).collect();
        Self::from_withheld(&withheld, dropped)
    }

    /// What a request leaves out before any retry: everything [`withheld`]
    /// lists, and the conversation's `dropped` blocks.
    ///
    /// [`withheld`]: crate::effort::withheld
    pub(crate) fn from_withheld(withheld: &[Withheld], dropped: HashSet<BlockId>) -> Self {
        let mut omissions = Omissions {
            dropped_blocks: dropped,
            ..Default::default()
        };
        for entry in withheld {
            match entry {
                // The style itself sends nothing.
                Withheld::NeverSend | Withheld::ConversationDropped => {}
                Withheld::DontSend(Subject::Effort) => omissions.omit_effort = true,
                Withheld::DontSend(Subject::Reasoning) => omissions.omit_replay = true,
                Withheld::Rejected(rejection) => omissions.add(&rejection.item),
            }
        }
        omissions
    }

    /// Whether a reasoning field at `path` stays out.
    pub(crate) fn replay_field_out(&self, path: &str) -> bool {
        self.omit_replay || self.replay_fields.iter().any(|field| covers(field, path))
    }

    /// Whether any effort field covering one of `paths` was rejected.
    pub(crate) fn rejects_any(&self, paths: &[&str]) -> bool {
        paths
            .iter()
            .any(|path| self.fields.iter().any(|field| covers(field, path)))
    }
}

fn push_new(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// A trial: a change an unnamed error (or missing reasoning) tries, which is
/// never recorded and never carried into the next retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trial {
    None,
    /// An unnamed error's first trial: leave effort out.
    Effort,
    /// The first trial, when leaving effort out changes nothing: leave the
    /// reasoning out.
    Replay,
    /// An unnamed error's second trial: leave both out.
    Both,
    /// Missing reasoning in the history, with effort sent: leave effort out.
    /// Never counts toward a suggestion.
    MissingReasoning,
    /// The last retry after a rejected value leaves effort out instead of
    /// stepping down again (product invariant 7).
    LastAfterValue,
}

/// A change a classified error justified.
#[derive(Debug, Clone, PartialEq)]
enum Justified {
    /// Recorded once the request succeeds, in this run's list when its error
    /// came from behind a router.
    Item { item: RejectedItem, routed: bool },
    /// Staged thinking blocks, dropped for the conversation on success.
    Binding(Vec<BlockId>),
}

/// What to do after a failure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Next {
    /// Retry with the first of these trials whose body wasn't sent already.
    Retry(Vec<Trial>),
    /// Show the error, with a note when there is one.
    Stop { note: Option<&'static str> },
}

/// One request's retries.
#[derive(Debug)]
pub(crate) struct Retrier {
    saved: Omissions,
    justified: Vec<Justified>,
    trial: Trial,
    sent: Vec<Value>,
    unnamed_trials: usize,
    missing_tried: bool,
}

impl Retrier {
    pub(crate) fn new(saved: Omissions) -> Self {
        Retrier {
            saved,
            justified: Vec::new(),
            trial: Trial::None,
            sent: Vec::new(),
            unnamed_trials: 0,
            missing_tried: false,
        }
    }

    /// What the next request leaves out.
    pub(crate) fn omissions(&self) -> Omissions {
        let mut omissions = self.saved.clone();
        for change in &self.justified {
            match change {
                Justified::Item { item, .. } => omissions.add(item),
                Justified::Binding(blocks) => omissions.dropped_blocks.extend(blocks),
            }
        }
        match self.trial {
            Trial::None => {}
            Trial::Effort | Trial::MissingReasoning | Trial::LastAfterValue => {
                omissions.omit_effort = true;
            }
            Trial::Replay => omissions.omit_replay = true,
            Trial::Both => {
                omissions.omit_effort = true;
                omissions.omit_replay = true;
            }
        }
        omissions
    }

    /// Whether a body identical to `body` went out already.
    pub(crate) fn was_sent(&self, body: &Value) -> bool {
        self.sent.contains(body)
    }

    /// Note a body as sent.
    pub(crate) fn sending(&mut self, body: Value) {
        self.sent.push(body);
    }

    /// Use `trial` for the next request.
    pub(crate) fn set_trial(&mut self, trial: Trial) {
        self.trial = trial;
    }

    /// Reserve the single missing-history retry for a repaired Chat request.
    /// Keep the original effort and never credit an omission for this trial.
    pub(crate) fn try_history_repair(&mut self, body: &Value) -> bool {
        if self.missing_tried || self.sent.len() > MAX_RETRIES || self.was_sent(body) {
            return false;
        }
        self.missing_tried = true;
        self.trial = Trial::None;
        true
    }

    /// Decide what follows a classified failure. `routed`: the error came
    /// from behind a router.
    pub(crate) fn on_failure(
        &mut self,
        classified: Classified,
        routed: bool,
        sent: &SentRequest,
    ) -> Next {
        // The trial for missing reasoning is the only one it gets: whatever
        // its failure says, it's shown with the history note (product
        // invariant 6), not tried again some other way.
        if self.missing_tried {
            return Next::Stop {
                note: Some(MISSING_REASONING_NOTE),
            };
        }
        let missing_note = matches!(classified, Classified::MissingRequired { reasoning: true })
            .then_some(MISSING_REASONING_NOTE);
        if self.sent.len() > MAX_RETRIES {
            return Next::Stop { note: missing_note };
        }
        // The next request would be the last retry.
        let last = self.sent.len() == MAX_RETRIES;
        let mut justify = |item: RejectedItem| {
            self.justified.push(Justified::Item { item, routed });
        };
        match classified {
            Classified::Binding { blocks } => {
                self.justified.push(Justified::Binding(blocks));
                Next::Retry(vec![Trial::None])
            }
            Classified::InvalidValue { path, value } => {
                justify(RejectedItem::EffortValue { path, value });
                Next::Retry(vec![if last {
                    Trial::LastAfterValue
                } else {
                    Trial::None
                }])
            }
            Classified::ShapeRejected(shape) => {
                justify(RejectedItem::EffortShape { shape });
                Next::Retry(vec![Trial::None])
            }
            Classified::UnsupportedField { path } => {
                if sent.replay_fields.contains(&path) {
                    justify(RejectedItem::ReplayField { path });
                } else {
                    justify(RejectedItem::EffortField { path });
                }
                Next::Retry(vec![Trial::None])
            }
            Classified::MissingRequired { reasoning: true } if sent.effort.is_some() => {
                self.missing_tried = true;
                Next::Retry(vec![Trial::MissingReasoning])
            }
            Classified::MissingRequired { .. } | Classified::Unrelated => {
                Next::Stop { note: missing_note }
            }
            Classified::Unnamed => {
                self.unnamed_trials += 1;
                if self.unnamed_trials == 1 {
                    Next::Retry(vec![Trial::Effort, Trial::Replay])
                } else {
                    Next::Retry(vec![Trial::Both])
                }
            }
        }
    }

    /// The request succeeded (product invariant 6c): record what was
    /// justified, drop the staged blocks for the conversation, and credit the
    /// trial toward a suggestion when it left out exactly one item (14b).
    pub(crate) fn succeeded(
        self,
        target: Target,
        conversation_id: &str,
        turn: u64,
        effort_style: Option<&str>,
    ) {
        for change in self.justified {
            match change {
                Justified::Item { item, routed } => {
                    rejections::record(Rejection::new(target, item), routed);
                }
                Justified::Binding(blocks) => {
                    super::replay_fallback::drop_blocks(conversation_id, blocks)
                }
            }
        }
        let omission = match self.trial {
            Trial::Effort => effort_style.map(|style| Omission::Effort {
                style: style.to_string(),
            }),
            Trial::Replay => Some(Omission::Replay),
            Trial::None | Trial::Both | Trial::MissingReasoning | Trial::LastAfterValue => None,
        };
        if let Some(omission) = omission {
            rejections::credit(target, omission, turn);
        }
    }
}

#[cfg(test)]
#[path = "retry_tests.rs"]
mod tests;
