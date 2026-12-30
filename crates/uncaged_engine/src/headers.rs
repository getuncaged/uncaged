//! Connection-owned inference headers. Only a whole-value placeholder is
//! supported. Keep malformed entries round-trippable for repair.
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

fn endpoint(base: &str) -> Option<String> {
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

impl fmt::Debug for StoredHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredHeaders(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    SessionUuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rules(BTreeMap<String, Source>);

impl StoredHeaders {
    pub(crate) fn is_empty(&self) -> bool {
        matches!(&self.0, Stored::Object(rows) if rows.is_empty())
    }

    pub(crate) fn validate(&self, base: &str) -> Result<Rules, String> {
        let Stored::Object(rows) = &self.0 else {
            return Err("Connection headers must be an object".into());
        };
        let mut rules = BTreeMap::new();
        for (i, (name, value)) in rows.iter().enumerate() {
            let invalid = |reason: &str| format!("Connection headers[{i}]: {reason}");
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid("invalid header name"))?;
            if matches!(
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
            ) {
                return Err(invalid("reserved header name"));
            }
            let source = match value {
                Stored::Scalar(Value::String(s)) if s == "${SESSION_UUID}" => Source::SessionUuid,
                _ => return Err(invalid("unsupported header source")),
            };
            if rules.insert(name.to_string(), source).is_some() {
                return Err(invalid("duplicate header name"));
            }
        }
        if !rules.is_empty() && endpoint(base).is_none() {
            return Err(
                "Connection headers require an HTTP(S) base URL without credentials, query or fragment".into(),
            );
        }
        Ok(Rules(rules))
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
            if *source != Source::SessionUuid {
                return Err("Connection headers conflict with a managed header".into());
            }
            headers.insert(
                USER_AGENT,
                HeaderValue::from_str(p.user_agent).map_err(|_| "Invalid client identity")?,
            );
        }
        if !rules.is_empty() {
            let id = ids.get(endpoint(base).ok_or("Invalid session endpoint")?);
            for (name, source) in rules {
                let mut value = match source {
                    Source::SessionUuid => {
                        HeaderValue::from_str(&id.to_string()).expect("UUID is ASCII")
                    }
                };
                value.set_sensitive(true);
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).expect("validated header"),
                    value,
                );
            }
        }
        Ok(headers)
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
