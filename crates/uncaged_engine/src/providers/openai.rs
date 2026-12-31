//! OpenAI-compatible Chat Completions provider (streaming, with tool calls).
//!
//! One implementation covers a lot of ground: hosted OpenAI, OpenRouter, and —
//! because they all speak the same Chat Completions dialect — local servers
//! like Ollama (`/v1`), LM Studio, llama.cpp's server, and vLLM. Connection
//! headers are resolved before the first attempt and reused for retries.

use std::collections::BTreeMap;

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use super::retry::{self, Next, Omissions, Retrier, SentEffort, SentRequest, Wire};
use super::sse::SseDecoder;
use super::{
    Provider, ProviderEvent, ReplayFilter, StreamEnd, cut_off_message, error_kind, next_turn,
    request_effort, token_count, usage_event, with_note,
};
use crate::effort::{self, ModelControls, RequestEffort, WithheldInputs};
use crate::effort_style::EffortStyle;
use crate::model::{Conversation, NeutralMsg};
use crate::reasoning::{
    ChatTextField, Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
    details_text, merge_reasoning_detail,
};
use crate::rejections::{self, Target};
use crate::{connections, model_cache};

#[derive(Clone)]
pub struct OpenAiProvider {
    pub headers: Result<HeaderMap, String>,
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub max_tokens: u32,
    /// The saved choice and the model's levels; the level is resolved per request.
    pub effort: RequestEffort,
    /// How the effort is sent: `reasoning_effort`, OpenRouter's `reasoning`
    /// object, or never.
    pub effort_style: EffortStyle,
    /// The endpoint routes requests to upstreams it picks (OpenRouter), so
    /// what it rejects is kept for this run of the app only.
    pub router: bool,
    /// The user's **Send effort** and **Send reasoning back** for `model`.
    pub controls: ModelControls,
}

impl Provider for OpenAiProvider {
    fn stream(&self, conversation: Conversation) -> BoxStream<'static, ProviderEvent> {
        let (tx, rx) = mpsc::unbounded();
        let provider = self.clone();
        tokio::spawn(async move {
            if let Err(err) = provider.run(conversation, &tx).await {
                let _ = tx.unbounded_send(ProviderEvent::Error(
                    provider.safe_message(&err.to_string()),
                ));
            }
        });
        rx.boxed()
    }

    fn replay_filter(&self) -> ReplayFilter {
        let origin = self.origin();
        let endpoint = self.endpoint();
        let omissions = self.saved_omissions(self.target(&endpoint));
        Box::new(move |block| {
            let mut message = json!({});
            add_reasoning(&mut message, [block], &origin, &omissions);
            message != json!({})
        })
    }
}

impl OpenAiProvider {
    /// The Chat Completions request body. `effort` is the level to send; `None`
    /// leaves the body as it was before effort.
    #[cfg(test)]
    fn request_body(&self, conversation: &Conversation, effort: Option<&str>) -> Value {
        self.request_body_without(conversation, effort, &Omissions::default())
    }

    /// [`Self::request_body`], with the reasoning fields `omissions` leaves out.
    fn request_body_without(
        &self,
        conversation: &Conversation,
        effort: Option<&str>,
        omissions: &Omissions,
    ) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": build_messages(conversation, &self.origin(), omissions),
            "stream": true,
        });
        // OpenAI's reasoning models refuse `max_tokens`, its older name for this.
        let output_limit = if connections::is_openai_host(&self.base_url) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[output_limit] = json!(self.max_tokens);
        if let Some(effort) = effort {
            self.effort_style.insert(&mut body, effort);
        }
        let tools = build_tools(conversation);
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!("auto");
        }
        body
    }

    /// The request for `omissions`, and what it carries.
    fn build(&self, conversation: &Conversation, omissions: &Omissions) -> (Value, SentRequest) {
        let effort = request_effort(&self.effort, omissions, self.effort_style);
        let body = self.request_body_without(conversation, effort.as_deref(), omissions);
        let (level_path, paths) = self.effort_style.paths();
        let sent = SentRequest {
            effort: effort.map(|level| SentEffort {
                level: level_path.map(|path| (path, level)),
                shape: None,
                thinking_type: None,
                paths: paths.to_vec(),
            }),
            replay_fields: replay_fields_in(&body),
            replayed_blocks: Vec::new(),
        };
        (body, sent)
    }

    /// Who produces this provider's reasoning, and so whose reasoning it
    /// sends back.
    fn origin(&self) -> ReasoningOrigin {
        ReasoningOrigin::new(ReasoningWire::ChatCompletions, &self.base_url, &self.model)
    }

    fn endpoint(&self) -> String {
        rejections::endpoint_key(Wire::ChatCompletions.key(), &self.base_url)
    }

    /// Who rejections are recorded for, at [`Self::endpoint`].
    fn target<'a>(&'a self, endpoint: &'a str) -> Target<'a> {
        Target {
            endpoint,
            wire: Wire::ChatCompletions.key(),
            style: Some(self.effort_style.key()),
            model: &self.model,
        }
    }

    /// What a request to `target` leaves out before any retry.
    fn saved_omissions(&self, target: Target) -> Omissions {
        // Chat Completions has no signed blocks for a conversation to drop.
        let withheld = effort::withheld(&WithheldInputs {
            style: Some(self.effort_style),
            controls: self.controls,
            rejections: &rejections::lookup(target),
            conversation_dropped: false,
        });
        Omissions::from_withheld(&withheld, Default::default())
    }

    fn safe_message(&self, text: &str) -> String {
        let values = self
            .headers
            .iter()
            .flat_map(HeaderMap::values)
            .filter(|v| v.is_sensitive())
            .filter_map(|v| v.to_str().ok());
        let key = crate::headers::credential(&self.base_url, self.api_key.as_deref());
        crate::headers::scrub(text, key.into_iter().chain(values))
    }

    fn request(&self, body: &Value) -> anyhow::Result<reqwest::RequestBuilder> {
        let headers = self.headers.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
        let (client, base_url) = if headers.is_empty() {
            let base_url = self.base_url.trim_end_matches('/').to_owned();
            (reqwest::Client::new(), base_url)
        } else {
            let client = reqwest::Client::builder()
                .redirect(Policy::none())
                .build()?;
            // Exactly the URL the headers were checked for.
            let base_url = crate::headers::endpoint(&self.base_url)
                .ok_or_else(|| anyhow::anyhow!("Invalid URL for connection headers"))?;
            (client, base_url)
        };
        let url = format!("{base_url}/chat/completions");
        let mut builder = client
            .post(url)
            .headers(headers.clone())
            .header("content-type", "application/json")
            .json(body);
        if let Some(key) = &self.api_key
            && !key.is_empty()
        {
            builder = builder.bearer_auth(key);
        }
        Ok(builder)
    }

    async fn run(
        &self,
        conversation: Conversation,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<()> {
        if let Err(reason) = &self.headers {
            anyhow::bail!("{reason}");
        }
        let wire = Wire::ChatCompletions;
        let endpoint = self.endpoint();
        let style = self.effort_style.key();
        let target = self.target(&endpoint);
        let discovered_router =
            model_cache::load().is_router(&model_cache::server_key(wire.key(), &self.base_url));
        let mut retrier = Retrier::new(self.saved_omissions(target));
        let turn = next_turn();
        let (mut body, mut sent) = self.build(&conversation, &retrier.omissions());
        loop {
            retrier.sending(body.clone());
            let (status, kind, error_body, message) = match self.attempt(&body, tx).await? {
                StreamEnd::Completed { confirmed } => {
                    if confirmed {
                        retrier.succeeded(target, "", turn, Some(style));
                    }
                    return Ok(());
                }
                StreamEnd::Rejected {
                    status,
                    kind,
                    body,
                    message,
                } => (status, kind, body, message),
            };
            if !retry::eligible(status, kind.as_deref()) {
                anyhow::bail!("{message}");
            }
            let classified = retry::classify(wire, &error_body, &sent, &self.model);
            if matches!(
                classified,
                retry::Classified::MissingRequired { reasoning: true }
            ) {
                // Diagnose replay gaps without logging prompts, reasoning, or tool data.
                let mut assistant_turns = 0;
                let mut missing = 0;
                let mut empty = 0;
                for msg in body["messages"].as_array().into_iter().flatten() {
                    if msg["role"] == "assistant" {
                        assistant_turns += 1;
                        match msg["reasoning_content"].as_str() {
                            None => missing += 1,
                            Some("") => empty += 1,
                            Some(_) => {}
                        }
                    }
                }
                tracing::warn!(
                    "Provider requires reasoning history: {assistant_turns} assistant turns, \
                     {missing} missing reasoning_content, {empty} empty"
                );
                // On the first follow-up there may be no replayable field yet.
                // Only an explicit requirement can establish it in that case.
                if missing > 0
                    && retry::requires_reasoning_content(&error_body)
                    && !retrier
                        .omissions()
                        .replay_field_out("messages[].reasoning_content")
                    && let Some(messages) = body["messages"].as_array_mut()
                    && fill_missing_content(messages, true)
                    && retrier.try_history_repair(&body)
                {
                    sent.replay_fields = replay_fields_in(&body);
                    continue;
                }
            }
            let routed = rejections::routed(
                self.router,
                discovered_router,
                retry::names_upstream(&error_body),
            );
            let trials = match retrier.on_failure(classified, routed, &sent) {
                Next::Retry(trials) => trials,
                Next::Stop { note } => return Err(with_note(message, note)),
            };
            let next = trials.into_iter().find_map(|trial| {
                retrier.set_trial(trial);
                let (body, sent) = self.build(&conversation, &retrier.omissions());
                (!retrier.was_sent(&body)).then_some((body, sent))
            });
            match next {
                Some(next) => (body, sent) = next,
                None => anyhow::bail!("{message}"),
            }
        }
    }

    /// Send one request and pass its stream on.
    async fn attempt(
        &self,
        body: &Value,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<StreamEnd> {
        let response = self.request(body)?.send().await?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Ok(StreamEnd::Rejected {
                status: Some(status.as_u16()),
                kind: error_kind(&text),
                // The event boundary scrubs the final diagnostic once, including
                // errors returned after streaming has already started.
                message: format!("OpenAI-compatible API error {status}: {text}"),
                body: text,
            });
        }
        let mut decoder = SseDecoder::new();
        let mut stream = StreamState::new(self.origin());
        let mut bytes = response.bytes_stream();
        let mut emitted = false;
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk?;
            for payload in decoder.push(&chunk) {
                let mut events = Vec::new();
                let done = stream.on_payload(&payload, &mut events);
                emitted |= !events.is_empty();
                for event in events {
                    let _ = tx.unbounded_send(event);
                }
                if let Some(error) = stream.error.take() {
                    let message = format!("OpenAI-compatible API error: {}", error.message);
                    // Once output has started, an error ends the turn.
                    if emitted {
                        anyhow::bail!("{message}");
                    }
                    return Ok(StreamEnd::Rejected {
                        status: error.code,
                        kind: error.kind,
                        body: payload,
                        message,
                    });
                }
                if done {
                    return Ok(StreamEnd::Completed {
                        confirmed: stream.finished_normally,
                    });
                }
            }
        }
        let mut events = Vec::new();
        stream.finish(&mut events);
        for event in events {
            let _ = tx.unbounded_send(event);
        }
        Ok(StreamEnd::Completed {
            confirmed: stream.finished_normally,
        })
    }
}

/// An error reported inside the stream.
struct StreamError {
    code: Option<u16>,
    kind: Option<String>,
    message: String,
}

impl StreamError {
    fn from_value(error: &Value) -> Self {
        let code = match &error["code"] {
            Value::Number(code) => code.as_u64().and_then(|code| u16::try_from(code).ok()),
            Value::String(code) => code.parse().ok(),
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        };
        StreamError {
            code,
            kind: error["type"].as_str().map(str::to_string),
            message: error["message"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| error.to_string()),
        }
    }
}

/// Raises Chat Completions stream chunks into [`ProviderEvent`]s.
struct StreamState {
    origin: ReasoningOrigin,
    tools: BTreeMap<i64, ToolAccum>,
    flushed: bool,
    /// The reasoning block in progress: reasoning streams before the reply,
    /// and the block ends when the reply's text or tool calls start.
    reasoning: Option<ReasoningAccum>,
    /// A `finish_reason` other than `"error"` arrived: the stream can end
    /// normally (product invariant 6c).
    finished_normally: bool,
    /// The reply hit its output limit (`finish_reason` `"length"`): how many
    /// tool calls it carried, which aren't run. A call cut off by the limit
    /// has partial arguments. The turn ends with an error, not
    /// [`ProviderEvent::Done`] (#124).
    cut_off: Option<usize>,
    /// The request's size by the server's count (`usage.prompt_tokens`), from
    /// the last chunk that had one.
    input_tokens: Option<u64>,
    /// An error arrived inside the stream: an `error` payload, or a
    /// `finish_reason` of `"error"`.
    error: Option<StreamError>,
}

#[derive(Default)]
struct ReasoningAccum {
    text_field: Option<ChatTextField>,
    /// What the text field carried, as received.
    field_text: String,
    details: Vec<Value>,
    /// Display text includes details or another field that must stay out of replay.
    has_other_text: bool,
}

impl StreamState {
    fn new(origin: ReasoningOrigin) -> Self {
        Self {
            origin,
            tools: BTreeMap::new(),
            flushed: false,
            reasoning: None,
            finished_normally: false,
            cut_off: None,
            input_tokens: None,
            error: None,
        }
    }

    /// Handles one `data:` payload, adding what it produced to `out`. Returns
    /// whether the stream is done.
    fn on_payload(&mut self, payload: &str, out: &mut Vec<ProviderEvent>) -> bool {
        if payload == "[DONE]" {
            self.finish(out);
            return true;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return false;
        };
        if let Some(error) = event.get("error").filter(|error| error.is_object()) {
            self.error = Some(StreamError::from_value(error));
            return true;
        }
        // Some servers send it unasked, in a last chunk without choices.
        if let Some(input_tokens) = token_count(&event["usage"]["prompt_tokens"]) {
            self.input_tokens = Some(input_tokens);
        }
        let Some(choice) = event.get("choices").and_then(|c| c.get(0)) else {
            return false;
        };
        if let Some(delta) = choice.get("delta") {
            self.on_reasoning(delta, out);
            if let Some(content) = delta.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                self.end_reasoning(out);
                out.push(ProviderEvent::TextDelta(content.to_string()));
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array)
                && !calls.is_empty()
            {
                self.end_reasoning(out);
                for call in calls {
                    accumulate_tool_call(call, &mut self.tools);
                }
            }
        }
        let finish_reason = choice
            .get("finish_reason")
            .filter(|reason| !reason.is_null());
        if finish_reason.is_some_and(|reason| reason == "error") {
            let error = choice
                .get("error")
                .or_else(|| event.get("error"))
                .cloned()
                .unwrap_or_else(|| json!({ "message": "the stream ended with an error" }));
            self.error = Some(StreamError::from_value(&error));
            return true;
        }
        if finish_reason.is_some() {
            self.finished_normally = true;
        }
        if let Some(reason) = finish_reason
            && !self.flushed
        {
            if reason == "length" {
                // Reasoning still open was cut off too: it's shown as
                // finished, but can't be sent back.
                if self.reasoning.take().is_some() {
                    out.push(ProviderEvent::ReasoningEnd(None));
                }
                let calls = std::mem::take(&mut self.tools);
                self.cut_off = Some(calls.values().filter(|call| !call.name.is_empty()).count());
            } else {
                self.end_reasoning(out);
                flush_tool_calls(&mut self.tools, out);
            }
            self.flushed = true;
        }
        false
    }

    /// The stream ended: close what's open and finish the turn.
    fn finish(&mut self, out: &mut Vec<ProviderEvent>) {
        self.end_reasoning(out);
        if !self.flushed {
            flush_tool_calls(&mut self.tools, out);
        }
        out.extend(self.input_tokens.take().map(usage_event));
        out.push(match self.cut_off {
            Some(dropped) => ProviderEvent::CutOff(cut_off_message(dropped)),
            None => ProviderEvent::Done,
        });
    }

    /// Reads a delta's reasoning fields. Servers name the text differently:
    /// `reasoning_content` (DeepSeek, Kimi, vLLM, llama.cpp) or `reasoning`
    /// (OpenRouter, Ollama, LM Studio). OpenRouter also sends
    /// `reasoning_details`, the structured form it wants back.
    fn on_reasoning(&mut self, delta: &Value, out: &mut Vec<ProviderEvent>) {
        let text_of = |key| {
            delta
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let text = match (text_of("reasoning_content"), text_of("reasoning")) {
            (Some(text), _) => Some((ChatTextField::ReasoningContent, text)),
            (None, Some(text)) => Some((ChatTextField::Reasoning, text)),
            (None, None) => None,
        };
        let details = delta
            .get("reasoning_details")
            .and_then(Value::as_array)
            .filter(|details| !details.is_empty());
        if text.is_none() && details.is_none() {
            return;
        }

        let block = self.reasoning.get_or_insert_default();
        match text {
            Some((field, text)) => {
                // A proxy may stream a summary separately before or after the
                // original content. Keep only the latter for exact replay.
                if block.text_field.is_some_and(|previous| previous != field) {
                    block.has_other_text = true;
                    if field == ChatTextField::ReasoningContent {
                        block.field_text.clear();
                        block.text_field = Some(field);
                    }
                }
                if *block.text_field.get_or_insert(field) == field {
                    block.field_text.push_str(text);
                }
                out.push(ProviderEvent::ReasoningDelta(text.to_string()));
            }
            None => {
                // Only the structured form: show its readable parts.
                let shown = details.map(|d| details_text(d)).unwrap_or_default();
                if !shown.is_empty() {
                    block.has_other_text = true;
                    out.push(ProviderEvent::ReasoningDelta(shown));
                }
            }
        }
        for fragment in details.into_iter().flatten() {
            merge_reasoning_detail(&mut block.details, fragment);
        }
    }

    fn end_reasoning(&mut self, out: &mut Vec<ProviderEvent>) {
        if let Some(block) = self.reasoning.take() {
            out.push(ProviderEvent::ReasoningEnd(Some(ReasoningReplay {
                origin: self.origin.clone(),
                payload: ReasoningPayload::ChatCompletions {
                    text_field: block.text_field,
                    // The text goes back in its field only as that field's
                    // text exactly as received (GH100 invariant 11): when
                    // some shown text came from details, it's kept apart.
                    field_text: (block.text_field.is_some() && block.has_other_text)
                        .then_some(block.field_text),
                    details: block.details,
                },
            })));
        }
    }
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    args: String,
}

fn accumulate_tool_call(call: &Value, accum: &mut BTreeMap<i64, ToolAccum>) {
    let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
    let entry = accum.entry(index).or_default();
    if let Some(id) = call.get("id").and_then(Value::as_str)
        && !id.is_empty()
    {
        entry.id = id.to_string();
    }
    if let Some(function) = call.get("function") {
        if let Some(name) = function.get("name").and_then(Value::as_str)
            && !name.is_empty()
        {
            entry.name = name.to_string();
        }
        if let Some(args) = function.get("arguments").and_then(Value::as_str) {
            entry.args.push_str(args);
        }
    }
}

fn flush_tool_calls(accum: &mut BTreeMap<i64, ToolAccum>, out: &mut Vec<ProviderEvent>) {
    for (_, tool) in std::mem::take(accum) {
        if tool.name.is_empty() {
            continue;
        }
        let input = if tool.args.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&tool.args).unwrap_or_else(|_| json!({}))
        };
        let id = if tool.id.is_empty() {
            crate::request_parse::new_id()
        } else {
            tool.id
        };
        out.push(ProviderEvent::ToolCall {
            id,
            name: tool.name,
            input,
        });
    }
}

fn build_tools(conversation: &Conversation) -> Vec<Value> {
    conversation
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.schema,
                }
            })
        })
        .collect()
}

/// Replays this origin's reasoning on its assistant message, respecting
/// omissions for each field. OpenRouter's details replace its `reasoning`
/// summary, but DeepSeek requires `reasoning_content` even when a proxy
/// also supplied structured details.
fn add_reasoning<'a>(
    message: &mut Value,
    reasoning: impl IntoIterator<Item = &'a Reasoning>,
    origin: &ReasoningOrigin,
    omissions: &Omissions,
) {
    let details_out = omissions.replay_field_out(REPLAY_DETAILS);
    let mut texts: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut details = Vec::new();
    for block in reasoning {
        match block.payload_for(origin) {
            Some(ReasoningPayload::ChatCompletions {
                text_field,
                field_text,
                details: block_details,
            }) => {
                if !block_details.is_empty() && !details_out {
                    details.extend(block_details.iter().cloned());
                    if matches!(text_field, Some(ChatTextField::Reasoning)) {
                        continue;
                    }
                }
                if let Some(field) = text_field
                    && !omissions.replay_field_out(&replay_path(field.key()))
                {
                    // The field's text exactly as received: the block's
                    // text, unless some of that was read out of details.
                    texts
                        .entry(field.key())
                        .or_default()
                        .push_str(field_text.as_deref().unwrap_or(&block.text));
                }
            }
            Some(
                ReasoningPayload::AnthropicThinking { .. }
                | ReasoningPayload::AnthropicRedactedThinking { .. },
            )
            | None => {}
        }
    }
    if !details.is_empty() {
        message["reasoning_details"] = Value::Array(details);
    }
    for (key, text) in texts {
        message[key] = json!(text);
    }
}

/// The message fields replayed reasoning travels in.
const REPLAY_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_details"];

/// `reasoning_details`' path, as rejections name it.
const REPLAY_DETAILS: &str = "messages[].reasoning_details";

/// A message field's path, as rejections name it.
fn replay_path(key: &str) -> String {
    format!("messages[].{key}")
}

/// The reasoning fields the request body sends back, by path.
fn replay_fields_in(body: &Value) -> Vec<String> {
    REPLAY_FIELDS
        .iter()
        .filter(|field| {
            body["messages"].as_array().is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message.get(**field).is_some())
            })
        })
        .map(|field| replay_path(field))
        .collect()
}

fn build_messages(
    conversation: &Conversation,
    origin: &ReasoningOrigin,
    omissions: &Omissions,
) -> Vec<Value> {
    let mut out = Vec::new();
    out.push(json!({ "role": "system", "content": conversation.system_prompt }));
    let mut uses_reasoning_content = false;

    for message in &conversation.messages {
        match message {
            NeutralMsg::User(text) => out.push(json!({ "role": "user", "content": text })),
            NeutralMsg::Assistant(turn) => {
                if !turn.is_sendable() {
                    continue;
                }
                let mut msg = json!({ "role": "assistant" });
                msg["content"] = json!(turn.text());
                let tool_calls: Vec<Value> = turn
                    .tool_uses()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": call.input.to_string(),
                            }
                        })
                    })
                    .collect();
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = Value::Array(tool_calls);
                }
                add_reasoning(&mut msg, turn.reasoning(), origin, omissions);
                uses_reasoning_content |= msg.get("reasoning_content").is_some();
                out.push(msg);
            }
            NeutralMsg::ToolResults(results) => {
                for r in results {
                    out.push(json!({
                        "role": "tool",
                        "tool_call_id": r.id,
                        "content": r.content,
                    }));
                }
            }
        }
    }
    if uses_reasoning_content {
        fill_missing_content(&mut out, !conversation.tools.is_empty());
    }
    out
}

/// Inspect serialized messages after origin filtering. A tool-enabled request
/// can require this field even on a previous final answer. Never borrow text
/// from details or another model to fill a gap.
fn fill_missing_content(messages: &mut [Value], all_assistants: bool) -> bool {
    let mut changed = false;
    for message in messages {
        if message["role"] == "assistant"
            && (all_assistants || message.get("tool_calls").is_some())
            && message.get("reasoning_content").is_none()
        {
            message["reasoning_content"] = json!("");
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
#[path = "openai_tests.rs"]
mod tests;
