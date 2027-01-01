//! Connection-owned inference headers. A value is a whole-value placeholder or a
//! secret bound to the URL it was entered for. Keep malformed entries
//! round-trippable for repair.
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;

use crate::rejections;

pub(crate) const GO_BASE: &str = "https://opencode.ai/inference/go/openai/v1";
const GO_MODELS: &str = "https://opencode.ai/inference/go/v1/models";
static CLIENT: OnceLock<&'static str> = OnceLock::new();

const SESSION_PLACEHOLDER: &str = "${SESSION_UUID}";

/// Set once at native startup. Standalone engine users have their own identity.
pub fn set_client_user_agent(name: &'static str) -> anyhow::Result<()> {
    HeaderValue::from_str(name)?;
    anyhow::ensure!(
        *CLIENT.get_or_init(|| name) == name,
        "client identity already set"
    );
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Profile<'a> {
    pub session_header: &'static str,
    pub models: &'a str,
    pub user_agent: &'a str,
}

pub(crate) fn profile(base: &str) -> Option<Profile<'static>> {
    (endpoint(base).as_deref() == Some(GO_BASE)).then(|| Profile {
        session_header: "x-opencode-session",
        models: GO_MODELS,
        user_agent: CLIENT
            .get()
            .copied()
            .unwrap_or(concat!("Uncaged-Engine/", env!("CARGO_PKG_VERSION"))),
    })
}

/// The headers Uncaged sets itself for a connection at `base`, besides the ones
/// every request has. The editor shows them read-only.
pub fn managed_headers(base: &str) -> Vec<&'static str> {
    profile(base)
        .map(|profile| profile.session_header)
        .into_iter()
        .collect()
}

/// Whether a secret saved for `destination` can be sent to a connection at `base`.
pub fn secret_is_for(destination: &str, base: &str) -> bool {
    endpoint(base).as_deref() == Some(destination)
}

/// The one spelling of a base URL that headers can be used with. Secrets are bound to
/// it, and a request with headers is sent to it, not to the URL as it was typed.
pub(crate) fn endpoint(base: &str) -> Option<String> {
    let url = Url::parse(base.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| rejections::endpoint_key("openai_compatible", base))
}

/// Describe a redirect without exposing the response body or the full Location.
/// Relative targets are resolved for display only.
pub(crate) fn redirect_message(url: &Url, headers: &HeaderMap) -> String {
    let destination = headers
        .get(reqwest::header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .and_then(|location| url.join(location).ok())
        .filter(|target| matches!(target.scheme(), "http" | "https"))
        .map(|target| format!(" to {}", target.origin().ascii_serialization()))
        .unwrap_or_default();
    format!(
        "The server redirected the request{destination}. Check the final API base URL and path in Settings."
    )
}

/// Clones belong to the same conversation. Independent of its debugging ID.
#[derive(Default, Clone)]
pub struct SessionIds(Arc<Mutex<BTreeMap<String, Uuid>>>);

impl fmt::Debug for SessionIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.0.lock().unwrap_or_else(PoisonError::into_inner).len();
        f.debug_struct("SessionIds").field("count", &count).finish()
    }
}

impl SessionIds {
    pub fn restore(saved: &BTreeMap<String, String>) -> Self {
        let ids = saved
            .iter()
            .filter_map(|(base, id)| {
                let uuid = Uuid::parse_str(id).ok()?;
                (uuid.get_version_num() == 4 && endpoint(base).as_ref() == Some(base))
                    .then(|| (base.clone(), uuid))
            })
            .collect();
        Self(Arc::new(Mutex::new(ids)))
    }

    pub fn snapshot(&self) -> BTreeMap<String, String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(base, id)| (base.clone(), id.to_string()))
            .collect()
    }

    fn get(&self, endpoint: String) -> Uuid {
        *self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(endpoint)
            .or_insert_with(Uuid::new_v4)
    }
}

// A JSON map would lose duplicate names before validation. An ordered list
// survives serde's internally tagged ProviderConfig, even for future sources.
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum Stored {
    Object(
        #[serde(deserialize_with = "read_pairs", serialize_with = "write_pairs")]
        Vec<(String, Stored)>,
    ),
    Array(Vec<Stored>),
    Scalar(Value),
}

fn read_pairs<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<(String, Stored)>, D::Error> {
    struct Pairs;
    impl<'de> Visitor<'de> for Pairs {
        type Value = Vec<(String, Stored)>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut pairs = Vec::new();
            while let Some(pair) = map.next_entry()? {
                pairs.push(pair);
            }
            Ok(pairs)
        }
    }
    de.deserialize_map(Pairs)
}

fn write_pairs<S: Serializer>(pairs: &[(String, Stored)], se: S) -> Result<S::Ok, S::Error> {
    let mut map = se.serialize_map(Some(pairs.len()))?;
    for (name, value) in pairs {
        map.serialize_entry(name, value)?;
    }
    map.end()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub struct StoredHeaders(Stored);

impl Default for StoredHeaders {
    fn default() -> Self {
        Self(Stored::Object(Vec::new()))
    }
}

impl StoredHeaders {
    /// Whether both are written the same way, valid or not.
    pub(crate) fn is_saved_as(&self, other: &Self) -> bool {
        serde_json::to_string(self)
            .ok()
            .zip(serde_json::to_string(other).ok())
            .is_some_and(|(this, other)| this == other)
    }
}

impl fmt::Debug for StoredHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredHeaders(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Source {
    SessionUuid,
    /// Only made for the endpoint it's bound to, so equal sources in two sets of
    /// rules for one endpoint have equal bindings.
    Secret(HeaderValue),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Rules(BTreeMap<String, Source>);

impl fmt::Debug for Rules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Rules(..)")
    }
}

/// A saved header as the editor sees it. It never holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRow {
    pub name: String,
    pub kind: HeaderKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderKind {
    /// The conversation's session UUID.
    SessionUuid,
    /// A saved secret, and the URL it's for (see [`secret_is_for`]).
    Secret { destination: String },
    /// A value this version can't use. It's kept until it's replaced or removed.
    Unsupported,
}

/// The editor's changes to a connection's headers.
#[derive(Clone, Default)]
pub struct HeaderEdits {
    /// The rows the editor started from, so headers changed elsewhere in the
    /// meantime aren't overwritten.
    pub before: Vec<HeaderRow>,
    /// Every row that should be saved, in order. A saved row that isn't listed is
    /// deleted.
    pub rows: Vec<HeaderEdit>,
}

#[derive(Clone)]
pub struct HeaderEdit {
    pub name: String,
    pub value: HeaderEditValue,
}

#[derive(Clone)]
pub enum HeaderEditValue {
    SessionUuid,
    /// A secret typed into the editor.
    Secret(String),
    /// The value of the row at this index of [`HeaderEdits::before`].
    Keep(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderField {
    Name,
    Value,
}

/// Why headers can't be saved. It holds no name or value from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderError {
    /// The row of [`HeaderEdits::rows`], or of the saved headers if they weren't
    /// edited. `None` if it isn't about one row.
    pub row: Option<usize>,
    pub field: HeaderField,
    pub reason: &'static str,
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.row {
            Some(row) => write!(f, "Header {}: {}", row + 1, self.reason),
            None => f.write_str(self.reason),
        }
    }
}

impl std::error::Error for HeaderError {}

/// Whether only Uncaged or the HTTP client can set this header.
fn is_reserved(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization"
            | "content-type"
            | "user-agent"
            | "host"
            | "content-length"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// The secret and the endpoint it's bound to, if `value` has that shape.
fn stored_secret(value: &Stored) -> Option<(&str, &str)> {
    let Stored::Object(fields) = value else {
        return None;
    };
    match fields.as_slice() {
        [
            (first, Stored::Scalar(Value::String(a))),
            (second, Stored::Scalar(Value::String(b))),
        ] => match (first.as_str(), second.as_str()) {
            ("secret", "destination") => Some((a, b)),
            ("destination", "secret") => Some((b, a)),
            _ => None,
        },
        _ => None,
    }
}

fn store_secret(secret: &str, destination: &str) -> Stored {
    let text = |text: &str| Stored::Scalar(Value::String(text.to_owned()));
    Stored::Object(vec![
        ("secret".to_owned(), text(secret)),
        ("destination".to_owned(), text(destination)),
    ])
}

fn is_session_placeholder(value: &Stored) -> bool {
    matches!(value, Stored::Scalar(Value::String(s)) if s == SESSION_PLACEHOLDER)
}

/// The source a stored value stands for at `endpoint`, or why it can't be used.
fn parse_source(value: &Stored, endpoint: Option<&str>) -> Result<Source, &'static str> {
    if is_session_placeholder(value) {
        return Ok(Source::SessionUuid);
    }
    let (secret, destination) = stored_secret(value).ok_or("unsupported header source")?;
    if endpoint != Some(destination) {
        return Err("the secret was saved for another URL, enter it again in Settings");
    }
    if secret.is_empty() {
        return Err("empty secret value");
    }
    secret_value(secret)
        .map(Source::Secret)
        .ok_or("invalid secret value")
}

/// `secret` as a header value. It's plain ASCII without spaces around it, so that a
/// server that repeats it repeats it as it was saved, and [`scrub`] finds it.
fn secret_value(secret: &str) -> Option<HeaderValue> {
    if secret.is_empty() || !secret.is_ascii() || secret != secret.trim() {
        return None;
    }
    let mut value = HeaderValue::from_str(secret).ok()?;
    value.set_sensitive(true);
    Some(value)
}

impl StoredHeaders {
    pub(crate) fn is_empty(&self) -> bool {
        matches!(&self.0, Stored::Object(rows) if rows.is_empty())
    }

    pub(crate) fn validate(&self, base: &str) -> Result<Rules, String> {
        let Stored::Object(rows) = &self.0 else {
            return Err("Connection headers must be an object".into());
        };
        let endpoint = endpoint(base);
        let mut rules = BTreeMap::new();
        for (i, (name, value)) in rows.iter().enumerate() {
            let invalid = |reason: &str| format!("Connection headers[{i}]: {reason}");
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid("invalid header name"))?;
            if is_reserved(&name) {
                return Err(invalid("reserved header name"));
            }
            let source = parse_source(value, endpoint.as_deref()).map_err(invalid)?;
            if rules.insert(name.to_string(), source).is_some() {
                return Err(invalid("duplicate header name"));
            }
        }
        if !rules.is_empty() && endpoint.is_none() {
            return Err(
                "Connection headers require an HTTP(S) base URL without credentials, query or fragment".into(),
            );
        }
        Ok(Rules(rules))
    }

    /// The saved rows for the editor, or `None` if the headers aren't an object.
    pub fn rows(&self) -> Option<Vec<HeaderRow>> {
        let Stored::Object(rows) = &self.0 else {
            return None;
        };
        let kind = |value: &Stored| {
            if is_session_placeholder(value) {
                return HeaderKind::SessionUuid;
            }
            match stored_secret(value) {
                // One that was damaged by hand can't be used at any URL.
                Some((secret, destination))
                    if secret_value(secret).is_some()
                        && secret_is_for(destination, destination) =>
                {
                    HeaderKind::Secret {
                        destination: destination.to_owned(),
                    }
                }
                Some(_) | None => HeaderKind::Unsupported,
            }
        };
        let rows = rows.iter().map(|(name, value)| HeaderRow {
            name: name.clone(),
            kind: kind(value),
        });
        Some(rows.collect())
    }

    /// The saved secrets, usable or not, to keep them out of messages.
    pub(crate) fn secrets(&self) -> impl Iterator<Item = &str> {
        let rows = match &self.0 {
            Stored::Object(rows) => rows.as_slice(),
            Stored::Array(_) | Stored::Scalar(_) => &[],
        };
        rows.iter()
            .filter_map(|(_, value)| stored_secret(value))
            .map(|(secret, _)| secret)
    }

    /// These headers with the editor's changes, for a connection that moves from
    /// `old_base` to `new_base`. `None` for `edits` changes nothing.
    ///
    /// Everything typed is checked like a request would. A row kept as it was may
    /// be unusable, so that it doesn't block unrelated changes, but a secret never
    /// follows the connection to another URL.
    pub(crate) fn edited(
        &self,
        edits: Option<&HeaderEdits>,
        old_base: &str,
        new_base: &str,
    ) -> Result<Self, HeaderError> {
        let error = |row, field, reason| HeaderError { row, field, reason };
        let changed_elsewhere = error(
            None,
            HeaderField::Name,
            "The headers were changed elsewhere. Reopen the connection to edit them.",
        );
        let Stored::Object(saved) = &self.0 else {
            // Nothing the editor could show, so there's nothing to change either.
            return match edits {
                Some(edits) if !edits.rows.is_empty() => Err(error(
                    None,
                    HeaderField::Name,
                    "The saved headers can't be read. Correct them in connections.json.",
                )),
                Some(_) | None => Ok(self.clone()),
            };
        };
        let kept;
        let rows = match edits {
            Some(edits) => {
                if self.rows().as_ref() != Some(&edits.before) {
                    return Err(changed_elsewhere);
                }
                &edits.rows
            }
            None => {
                kept = saved
                    .iter()
                    .enumerate()
                    .map(|(i, (name, _))| HeaderEdit {
                        name: name.clone(),
                        value: HeaderEditValue::Keep(i),
                    })
                    .collect::<Vec<_>>();
                &kept
            }
        };
        let old_endpoint = endpoint(old_base);
        let new_endpoint = endpoint(new_base);
        let moved = old_endpoint != new_endpoint;
        if new_endpoint.is_none() && moved && !rows.is_empty() {
            return Err(bad_url());
        }
        let managed = managed_headers(new_base);
        let mut out: Vec<(String, Stored)> = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let name_error = |reason| error(Some(i), HeaderField::Name, reason);
            let value_error = |reason| error(Some(i), HeaderField::Value, reason);
            let typed = row.name.trim();
            let original = match &row.value {
                HeaderEditValue::Keep(index) => Some(saved.get(*index).ok_or(changed_elsewhere)?),
                HeaderEditValue::SessionUuid | HeaderEditValue::Secret(_) => None,
            };
            if let Some((_, value)) = original
                && let Some((_, destination)) = stored_secret(value)
                && moved
                && new_endpoint.as_deref() != Some(destination)
            {
                return Err(value_error(
                    "Enter the value again. A saved secret is only sent to the URL it was \
                     entered for.",
                ));
            }
            // A row that's kept word for word was there before.
            if let Some((name, value)) = original
                && name == &row.name
            {
                if managed
                    .iter()
                    .any(|header| header.eq_ignore_ascii_case(name))
                    && moved
                    && !is_session_placeholder(value)
                {
                    return Err(name_error("Uncaged sets this header itself at this URL."));
                }
                out.push((name.clone(), value.clone()));
                continue;
            }
            if typed.is_empty() {
                return Err(name_error("Enter a name."));
            }
            let name = HeaderName::from_bytes(typed.as_bytes())
                .map_err(|_| name_error("Use only letters, digits and hyphens."))?;
            if is_reserved(&name) {
                return Err(name_error("Uncaged sets this header itself."));
            }
            let Some(new_endpoint) = &new_endpoint else {
                return Err(bad_url());
            };
            // A later row that wasn't changed was there first, so the error is about this
            // one. Any other later row is compared with this one in its own turn.
            let unchanged_later = rows[i + 1..].iter().filter(|later| match later.value {
                HeaderEditValue::Keep(index) => saved
                    .get(index)
                    .is_some_and(|(original, _)| original == &later.name),
                HeaderEditValue::SessionUuid | HeaderEditValue::Secret(_) => false,
            });
            if out
                .iter()
                .map(|(other, _)| other)
                .chain(unchanged_later.map(|later| &later.name))
                .any(|other| name.as_str().eq_ignore_ascii_case(other.trim()))
            {
                return Err(name_error("This header is already in the list."));
            }
            let value = match (&row.value, original) {
                (HeaderEditValue::Keep(_), Some((name_before, value))) => {
                    if !name_before.eq_ignore_ascii_case(typed) {
                        return Err(value_error("Enter the value again for the new name."));
                    }
                    value.clone()
                }
                (HeaderEditValue::Keep(_), None) => return Err(changed_elsewhere),
                (HeaderEditValue::SessionUuid, _) => {
                    Stored::Scalar(Value::String(SESSION_PLACEHOLDER.to_owned()))
                }
                (HeaderEditValue::Secret(secret), _) => {
                    let secret = secret.trim();
                    if secret.is_empty() {
                        return Err(value_error("Enter a value."));
                    }
                    if secret_value(secret).is_none() {
                        return Err(value_error(
                            "Use only plain letters, digits and symbols, on one line.",
                        ));
                    }
                    if managed.contains(&name.as_str()) {
                        return Err(name_error("Uncaged sets this header itself at this URL."));
                    }
                    store_secret(secret, new_endpoint)
                }
            };
            out.push((typed.to_owned(), value));
        }
        Ok(Self(Stored::Object(out)))
    }

    pub(crate) fn resolve(
        &self,
        base: &str,
        profile: Option<Profile<'_>>,
        ids: &SessionIds,
    ) -> Result<HeaderMap, String> {
        let Rules(mut rules) = self.validate(base)?;
        let mut headers = HeaderMap::new();
        if let Some(p) = profile {
            // Coalesce an identical rule. Never overwrite a different source.
            let source = rules
                .entry(p.session_header.to_owned())
                .or_insert(Source::SessionUuid);
            if !matches!(source, Source::SessionUuid) {
                return Err("Connection headers conflict with a managed header".into());
            }
            headers.insert(
                USER_AGENT,
                HeaderValue::from_str(p.user_agent).map_err(|_| "Invalid client identity")?,
            );
        }
        for (name, source) in rules {
            let value = match source {
                Source::SessionUuid => {
                    let id = ids.get(endpoint(base).ok_or("Invalid session endpoint")?);
                    let mut value = HeaderValue::from_str(&id.to_string()).expect("UUID is ASCII");
                    value.set_sensitive(true);
                    value
                }
                Source::Secret(value) => value,
            };
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("validated header"),
                value,
            );
        }
        Ok(headers)
    }
}

fn bad_url() -> HeaderError {
    HeaderError {
        row: None,
        field: HeaderField::Name,
        reason: "Headers need an http(s) API base URL without a user name, query or fragment.",
    }
}

/// Local servers commonly use dummy bearer tokens. Treat only known loopback
/// placeholders as ordinary words so instructions like "ollama pull" survive.
pub(crate) fn credential<'a>(base: &str, key: Option<&'a str>) -> Option<&'a str> {
    let key = key.filter(|key| !key.is_empty())?;
    if matches!(key, "ollama" | "none" | "EMPTY")
        && Url::parse(base)
            .is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    {
        return None;
    }
    Some(key)
}

/// Gateways can embed escaped JSON inside a plain-text or HTML error.
/// Normalize printable Unicode escapes even when the whole body isn't JSON.
fn normalize_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((prefix, suffix)) = rest.split_once(r"\u") {
        out.push_str(prefix);
        if let Some(digits) = suffix.get(..4)
            && let Ok(code) = u32::from_str_radix(digits, 16)
            && let Some(ch) = char::from_u32(code)
            && !ch.is_control()
        {
            out.push(ch);
            rest = &suffix[4..];
        } else {
            out.push_str(r"\u");
            rest = suffix;
        }
    }
    out.push_str(rest);
    out
}

/// Scrub before shortening a diagnostic. Scan only the original message so
/// overlapping values are covered and replacement markers are never rescanned.
pub(crate) fn scrub<'a>(text: &str, values: impl IntoIterator<Item = &'a str>) -> String {
    let mut patterns = Vec::new();
    for value in values.into_iter().filter(|s| !s.is_empty()) {
        patterns.push(normalize_escapes(value));
        if let Ok(escaped) = serde_json::to_string(value) {
            patterns.push(normalize_escapes(&escaped[1..escaped.len() - 1]));
        }
    }
    if patterns.is_empty() {
        return text.to_owned();
    }
    patterns.sort_unstable();
    patterns.dedup();
    let message = normalize_escapes(text);
    let mut out = String::new();
    let mut end = 0;
    for (index, _) in message.char_indices() {
        for pattern in &patterns {
            if message[index..].starts_with(pattern) {
                if index >= end {
                    out.push_str(&message[end..index]);
                    out.push_str("[redacted]");
                }
                end = end.max(index + pattern.len());
            }
        }
    }
    out.push_str(&message[end..]);
    out
}

#[cfg(test)]
#[path = "headers_tests.rs"]
mod tests;
