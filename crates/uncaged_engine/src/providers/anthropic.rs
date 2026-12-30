//! Anthropic Messages API provider (streaming, with tool use).

use std::collections::HashMap;
use std::mem;

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::retry::{self, Next, Omissions, ReplayedBlock, Retrier, SentEffort, SentRequest, Wire};
use super::sse::SseDecoder;
use super::{
    Provider, ProviderEvent, ReplayFilter, StreamEnd, claude_effort, cut_off_message, error_kind,
    next_turn, replay_fallback, token_count, usage_event, window_full_message, with_note,
};
use crate::claude_thinking::{ClaudeEffort, ThinkingMode};
use crate::effort::{self, ModelControls, RequestEffort, WithheldInputs};
use crate::effort_style::EffortStyle;
use crate::model::{AssistantPart, Conversation, NeutralMsg};
use crate::reasoning::{
    Reasoning, ReasoningOrigin, ReasoningPayload, ReasoningReplay, ReasoningWire,
};
use crate::rejections::{self, Target};
use crate::{connections, model_cache};

#[derive(Clone)]
pub struct AnthropicProvider {
    pub api_key: String,
    pub model: String,
    pub base_url: String,
    pub max_tokens: u32,
    /// The saved choice and the model's levels; the level is resolved per request.
    pub effort: RequestEffort,
    /// Whether the effort is sent (`output_config`, in the shape the model's
    /// thinking takes; see [`crate::claude_thinking`]), or never.
    pub effort_style: EffortStyle,
    /// Whether the adaptive and budget thinking shapes may be sent:
    /// [`crate::claude_thinking::ANTHROPIC_THINKING_SHAPES`] outside tests.
    pub thinking_shapes: bool,
    /// The conversation this turn belongs to: thinking blocks it dropped stay
    /// out ([`super::replay_fallback`]).
    pub conversation_id: String,
    /// The user's **Send effort** and **Send reasoning back** for `model`.
    pub controls: ModelControls,
}

impl Provider for AnthropicProvider {
    fn stream(&self, conversation: Conversation) -> BoxStream<'static, ProviderEvent> {
        let (tx, rx) = mpsc::unbounded();
        let provider = self.clone();
        tokio::spawn(async move {
            if let Err(err) = provider.run(conversation, &tx).await {
                // Keep the original response for retry classification. Only the final
                // diagnostic leaves the provider, including errors after output starts.
                let message = crate::headers::scrub(&err.to_string(), [provider.api_key.as_str()]);
                let _ = tx.unbounded_send(ProviderEvent::Error(message));
            }
        });
        rx.boxed()
    }

    fn replay_filter(&self) -> ReplayFilter {
        let origin = self.origin();
        let endpoint = self.endpoint();
        let omissions = self.saved_omissions(self.target(&endpoint));
        Box::new(move |block| reasoning_block(block, &origin, &omissions).is_some())
    }
}

impl AnthropicProvider {
    /// The Messages request body. `effort` is what to send for the level;
    /// `None` leaves the body as it was before effort.
    #[cfg(test)]
    fn request_body(&self, conversation: &Conversation, effort: Option<&ClaudeEffort>) -> Value {
        self.request_body_without(conversation, effort, &Omissions::default())
    }

    /// [`Self::request_body`], without the thinking blocks `omissions` leaves
    /// out.
    fn request_body_without(
        &self,
        conversation: &Conversation,
        effort: Option<&ClaudeEffort>,
        omissions: &Omissions,
    ) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": conversation.system_prompt,
            "messages": build_messages(&conversation.messages, &self.origin(), omissions),
            "tools": build_tools(conversation),
            "stream": true,
        });
        if let Some(effort) = effort {
            effort.insert_without(&mut body, &omissions.fields);
            let mode = ThinkingMode::of(
                model_cache::claude_thinking(&self.base_url, &self.model).as_ref(),
            );
            body["max_tokens"] = json!(self.max_tokens.max(effort.output_floor(mode)));
        }
        body
    }

    /// What this request carries for the configured level, if anything.
    #[cfg(test)]
    fn effort(&self) -> Option<ClaudeEffort> {
        self.effort_without(&Omissions::default())
    }

    /// What this request carries for the level, once `omissions` is applied.
    fn effort_without(&self, omissions: &Omissions) -> Option<ClaudeEffort> {
        claude_effort(
            &self.effort,
            omissions,
            self.effort_style,
            &self.base_url,
            &self.model,
            self.thinking_shapes,
        )
    }

    /// The request for `omissions`, and what it carries.
    fn build(&self, conversation: &Conversation, omissions: &Omissions) -> (Value, SentRequest) {
        let effort = self.effort_without(omissions);
        let body = self.request_body_without(conversation, effort.as_ref(), omissions);
        let sent = SentRequest {
            effort: effort.map(|effort| SentEffort {
                level: effort
                    .level()
                    .map(|(path, level)| (path, level.to_string())),
                shape: Some(effort.shape()),
                thinking_type: effort.thinking_type(),
                paths: effort.fields_without(&omissions.fields),
            }),
            replay_fields: Vec::new(),
            replayed_blocks: replayed_blocks_in(&body),
        };
        (body, sent)
    }

    /// Who produces this provider's reasoning, and so whose reasoning it
    /// sends back.
    fn origin(&self) -> ReasoningOrigin {
        ReasoningOrigin::new(ReasoningWire::Anthropic, &self.base_url, &self.model)
    }

    fn endpoint(&self) -> String {
        rejections::endpoint_key(Wire::Anthropic.key(), &self.base_url)
    }

    /// Who rejections are recorded for, at [`Self::endpoint`].
    fn target<'a>(&'a self, endpoint: &'a str) -> Target<'a> {
        Target {
            endpoint,
            wire: Wire::Anthropic.key(),
            style: Some(self.effort_style.key()),
            model: &self.model,
        }
    }

    /// What a request to `target` leaves out before any retry.
    fn saved_omissions(&self, target: Target) -> Omissions {
        let dropped = replay_fallback::dropped(&self.conversation_id);
        let withheld = effort::withheld(&WithheldInputs {
            style: Some(self.effort_style),
            controls: self.controls,
            rejections: &rejections::lookup(target),
            conversation_dropped: !dropped.is_empty(),
        });
        Omissions::from_withheld(&withheld, dropped)
    }

    async fn send(&self, body: &Value) -> anyhow::Result<reqwest::Response> {
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        Ok(super::inference_client()?
            .post(url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .json(body)
            .send()
            .await?)
    }

    async fn run(
        &self,
        conversation: Conversation,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<()> {
        let wire = Wire::Anthropic;
        let endpoint = self.endpoint();
        let style = self.effort_style.key();
        let target = self.target(&endpoint);
        let discovered_router =
            model_cache::load().is_router(&model_cache::server_key(wire.key(), &self.base_url));
        let mut saved = self.saved_omissions(target);
        // Anthropic accepts a thinking block back only under the system
        // prompt and tools it was made with, and a passive suggestion has
        // its own. Sent, every block would be refused, and the retry would
        // drop them from the conversation's own later requests too.
        saved.omit_replay |= conversation.passive_suggestion;
        let mut retrier = Retrier::new(saved);
        let turn = next_turn();
        let (mut body, mut sent) = self.build(&conversation, &retrier.omissions());
        loop {
            retrier.sending(body.clone());
            let (status, kind, error_body, message) = match self.attempt(&body, tx).await? {
                StreamEnd::Completed { confirmed } => {
                    if confirmed {
                        retrier.succeeded(target, &self.conversation_id, turn, Some(style));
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
            // The Anthropic wire has no router preset, but OpenRouter serves it too.
            let routed = rejections::routed(
                connections::is_openrouter_host(&self.base_url),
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
        let response = self.send(body).await?;
        super::check_response(&response)?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Ok(StreamEnd::Rejected {
                status: Some(status.as_u16()),
                kind: error_kind(&text),
                message: format!("Anthropic API error {status}: {text}"),
                body: text,
            });
        }
        let mut decoder = SseDecoder::new();
        let mut stream = StreamState::new(self.origin());
        let mut bytes = response.bytes_stream();
        while let Some(chunk) = bytes.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(err) => {
                    for event in stream.take_held_without_calls().0 {
                        let _ = tx.unbounded_send(event);
                    }
                    return Err(err.into());
                }
            };
            for payload in decoder.push(&chunk) {
                let Ok(event) = serde_json::from_str::<Value>(&payload) else {
                    continue;
                };
                let mut events = Vec::new();
                let finished = stream.on_event(&event, &mut events)?;
                for event in events {
                    let _ = tx.unbounded_send(event);
                }
                if let Some((kind, message)) = stream.error.take() {
                    // Once output has started, an error ends the turn.
                    if stream.started {
                        anyhow::bail!("{message}");
                    }
                    return Ok(StreamEnd::Rejected {
                        status: None,
                        kind,
                        body: payload,
                        message,
                    });
                }
                if finished {
                    return Ok(StreamEnd::Completed { confirmed: true });
                }
            }
        }
        // Only `message_stop` completes a message (product invariant 6c).
        for event in stream.take_held_without_calls().0 {
            let _ = tx.unbounded_send(event);
        }
        anyhow::bail!("the Anthropic stream ended early, before the message was complete")
    }
}

/// Raises Anthropic stream events into [`ProviderEvent`]s, one content block
/// at a time.
struct StreamState {
    origin: ReasoningOrigin,
    /// The content blocks in progress, by index.
    blocks: HashMap<i64, Block>,
    /// An `error` event arrived: its type and message.
    error: Option<(Option<String>, String)>,
    /// The first finished tool call and every event after it, in order, held
    /// until `message_stop`: only then is it known whether the reply was cut
    /// off ([`Self::stop_reason`]). Holding what follows the call too keeps
    /// each thinking block in its place among the calls.
    held: Vec<ProviderEvent>,
    /// Whether the reply has produced anything, held or not: after that, an
    /// error ends the turn instead of being retried.
    started: bool,
    /// Why the reply stopped, from `message_delta`.
    stop_reason: Option<String>,
    /// The request's size, from the last `usage` that had it: `message_start`'s,
    /// which `message_delta`'s totals replace.
    input_tokens: Option<u64>,
}

/// A content block in progress.
enum Block {
    /// Streamed `tool_use` input JSON.
    ToolUse(ToolAccum),
    /// A `thinking` block. Its text streams out as it arrives (or is held,
    /// after a tool call: [`StreamState::held`]); the signature
    /// arrives (in one or more `signature_delta`s) just before it stops.
    Thinking { signature: String },
    /// A `redacted_thinking` block: it arrives whole in its start event.
    RedactedThinking { data: String },
}

impl StreamState {
    fn new(origin: ReasoningOrigin) -> Self {
        Self {
            origin,
            blocks: HashMap::new(),
            error: None,
            held: Vec::new(),
            started: false,
            stop_reason: None,
            input_tokens: None,
        }
    }

    /// Handles one stream event, adding what it produced to `out`, or holding
    /// it from the first tool call on ([`Self::held`]). Returns whether the
    /// message is complete.
    fn on_event(&mut self, event: &Value, out: &mut Vec<ProviderEvent>) -> anyhow::Result<bool> {
        let mut raised = Vec::new();
        let finished = self.raise(event, &mut raised)?;
        self.started |= !raised.is_empty();
        for event in raised {
            if self.held.is_empty() && !matches!(event, ProviderEvent::ToolCall { .. }) {
                out.push(event);
            } else {
                self.held.push(event);
            }
        }
        if !finished {
            return Ok(false);
        }
        // Claude 4.5 and later stop at the end of the window too, instead of
        // refusing a request whose output limit doesn't fit.
        let cut_off: Option<fn(usize) -> String> = match self.stop_reason.as_deref() {
            Some("max_tokens") => Some(cut_off_message),
            Some("model_context_window_exceeded") => Some(window_full_message),
            Some(_) | None => None,
        };
        let usage = self.input_tokens.take().map(usage_event);
        if self.error.is_none() && cut_off.is_none() {
            out.extend(mem::take(&mut self.held));
            out.extend(usage);
            out.push(ProviderEvent::Done);
            return Ok(true);
        }
        // The turn ends with an error: show what came, but run no call. One
        // cut off by the limit has partial input.
        let (rest, dropped) = self.take_held_without_calls();
        out.extend(rest);
        if let Some(message) = cut_off.filter(|_| self.error.is_none()) {
            out.extend(usage);
            out.push(ProviderEvent::CutOff(message(dropped)));
        }
        Ok(true)
    }

    /// For a reply that ends in an error: the held events without the tool
    /// calls, which aren't run, and how many calls were dropped. Blocks still
    /// open are closed too: a block cut off by `max_tokens` gets no
    /// `content_block_stop`. An open thinking block ends without replay data,
    /// and an open tool call is dropped.
    fn take_held_without_calls(&mut self) -> (Vec<ProviderEvent>, usize) {
        let mut rest = Vec::new();
        let mut dropped = 0;
        for event in mem::take(&mut self.held) {
            match event {
                ProviderEvent::ToolCall { .. } => dropped += 1,
                ProviderEvent::TextDelta(_)
                | ProviderEvent::ReasoningDelta(_)
                | ProviderEvent::ReasoningEnd(_)
                | ProviderEvent::Usage { .. }
                | ProviderEvent::Done
                | ProviderEvent::CutOff(_)
                | ProviderEvent::Error(_) => rest.push(event),
            }
        }
        let mut open: Vec<_> = self.blocks.drain().collect();
        open.sort_by_key(|(index, _)| *index);
        for (_, block) in open {
            match block {
                Block::ToolUse(_) => dropped += 1,
                // Only once output has started: before, the request may be
                // retried, and nothing of this reply was shown.
                Block::Thinking { .. } | Block::RedactedThinking { .. } => {
                    if self.started {
                        rest.push(ProviderEvent::ReasoningEnd(None));
                    }
                }
            }
        }
        (rest, dropped)
    }

    /// The request's size: cached input is counted apart, and takes as much of the
    /// window.
    fn read_usage(&mut self, usage: &Value) {
        let input_tokens = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|key| token_count(&usage[key]))
        .fold(0, u64::saturating_add);
        if input_tokens > 0 {
            self.input_tokens = Some(input_tokens);
        }
    }

    /// Raises one stream event into `out`. Returns whether the message is
    /// complete (`message_stop`, or an `error` in [`Self::error`]).
    fn raise(&mut self, event: &Value, out: &mut Vec<ProviderEvent>) -> anyhow::Result<bool> {
        let index = event.get("index").and_then(Value::as_i64).unwrap_or(0);
        let str_field = |value: Option<&Value>, key: &str| {
            value
                .and_then(|v| v.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => self.read_usage(&event["message"]["usage"]),
            Some("content_block_start") => {
                let block = event.get("content_block");
                match block.and_then(|b| b.get("type")).and_then(Value::as_str) {
                    Some("tool_use") => {
                        self.blocks.insert(
                            index,
                            Block::ToolUse(ToolAccum {
                                id: str_field(block, "id"),
                                name: str_field(block, "name"),
                                json: String::new(),
                            }),
                        );
                    }
                    Some("thinking") => {
                        // The start event carries empty fields; anything in
                        // them is the block's first chunk.
                        let thinking = str_field(block, "thinking");
                        if !thinking.is_empty() {
                            out.push(ProviderEvent::ReasoningDelta(thinking));
                        }
                        self.blocks.insert(
                            index,
                            Block::Thinking {
                                signature: str_field(block, "signature"),
                            },
                        );
                    }
                    Some("redacted_thinking") => {
                        self.blocks.insert(
                            index,
                            Block::RedactedThinking {
                                data: str_field(block, "data"),
                            },
                        );
                    }
                    Some(_) | None => {}
                }
            }
            Some("content_block_delta") => {
                let delta = event.get("delta");
                match delta.and_then(|d| d.get("type")).and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) =
                            delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                        {
                            out.push(ProviderEvent::TextDelta(text.to_string()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let (Some(Block::ToolUse(accum)), Some(partial)) = (
                            self.blocks.get_mut(&index),
                            delta
                                .and_then(|d| d.get("partial_json"))
                                .and_then(Value::as_str),
                        ) {
                            accum.json.push_str(partial);
                        }
                    }
                    Some("thinking_delta") => {
                        let thinking = str_field(delta, "thinking");
                        if !thinking.is_empty() {
                            out.push(ProviderEvent::ReasoningDelta(thinking));
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(Block::Thinking { signature }) = self.blocks.get_mut(&index) {
                            signature.push_str(&str_field(delta, "signature"));
                        }
                    }
                    Some(_) | None => {}
                }
            }
            Some("content_block_stop") => match self.blocks.remove(&index) {
                Some(Block::ToolUse(accum)) => {
                    let input = if accum.json.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&accum.json).unwrap_or_else(|_| json!({}))
                    };
                    out.push(ProviderEvent::ToolCall {
                        id: accum.id,
                        name: accum.name,
                        input,
                    });
                }
                Some(Block::Thinking { signature }) => {
                    // Without a signature the block can't be sent back: the
                    // API rejects a thinking block it can't verify.
                    let replay = (!signature.is_empty()).then(|| ReasoningReplay {
                        origin: self.origin.clone(),
                        payload: ReasoningPayload::AnthropicThinking { signature },
                    });
                    out.push(ProviderEvent::ReasoningEnd(replay));
                }
                Some(Block::RedactedThinking { data }) => {
                    let replay = (!data.is_empty()).then(|| ReasoningReplay {
                        origin: self.origin.clone(),
                        payload: ReasoningPayload::AnthropicRedactedThinking { data },
                    });
                    out.push(ProviderEvent::ReasoningEnd(replay));
                }
                None => {}
            },
            Some("message_delta") => {
                self.read_usage(&event["usage"]);
                if let Some(reason) = event
                    .get("delta")
                    .and_then(|delta| delta.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(reason.to_string());
                }
            }
            Some("message_stop") => return Ok(true),
            Some("error") => {
                let error = event.get("error");
                let message = error
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown Anthropic stream error");
                let kind = error
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.error = Some((kind, message.to_string()));
                return Ok(true);
            }
            Some(_) | None => {}
        }
        Ok(false)
    }
}

struct ToolAccum {
    id: String,
    name: String,
    json: String,
}

fn build_tools(conversation: &Conversation) -> Vec<Value> {
    conversation
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.schema,
            })
        })
        .collect()
}

/// A tool-call id in the form Anthropic accepts (`^[a-zA-Z0-9_-]+$`). Other
/// providers issue ids like Kimi's `run_shell_command:1`, which stay in the
/// conversation's history; without this, switching that conversation to an
/// Anthropic connection would fail with a 400.
fn tool_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The content block that sends `reasoning` back to `origin`, unchanged, or
/// `None` if another model produced it (or it isn't an Anthropic block), or
/// `omissions` leaves it out: all replayed reasoning, or this block.
fn reasoning_block(
    reasoning: &Reasoning,
    origin: &ReasoningOrigin,
    omissions: &Omissions,
) -> Option<Value> {
    if omissions.omit_replay {
        return None;
    }
    let payload = reasoning.payload_for(origin)?;
    let id = match payload {
        ReasoningPayload::AnthropicThinking { signature } => replay_fallback::block_id(signature),
        ReasoningPayload::AnthropicRedactedThinking { data } => replay_fallback::block_id(data),
        ReasoningPayload::ChatCompletions { .. } => return None,
    };
    if omissions.dropped_blocks.contains(&id) {
        return None;
    }
    match payload {
        ReasoningPayload::AnthropicThinking { signature } => Some(json!({
            "type": "thinking",
            "thinking": reasoning.text,
            "signature": signature,
        })),
        ReasoningPayload::AnthropicRedactedThinking { data } => Some(json!({
            "type": "redacted_thinking",
            "data": data,
        })),
        ReasoningPayload::ChatCompletions { .. } => None,
    }
}

/// The replayed thinking blocks in a request body, in order, with where
/// each sits.
fn replayed_blocks_in(body: &Value) -> Vec<ReplayedBlock> {
    let mut blocks = Vec::new();
    for (message, entry) in body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for (content, block) in entry["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = match block.get("type").and_then(Value::as_str) {
                Some("thinking") => block["signature"].as_str(),
                Some("redacted_thinking") => block["data"].as_str(),
                Some(_) | None => None,
            };
            if let Some(id) = id {
                blocks.push(ReplayedBlock {
                    message,
                    content,
                    id: replay_fallback::block_id(id),
                });
            }
        }
    }
    blocks
}

/// Lower neutral messages into Anthropic's role/content-block format, merging
/// consecutive same-role turns (Anthropic requires strict alternation).
///
/// An assistant turn's thinking blocks go back with it, in the order and
/// place the model produced them, when `origin` (this connection's model)
/// produced them; blocks from another model are dropped.
fn build_messages(
    messages: &[NeutralMsg],
    origin: &ReasoningOrigin,
    omissions: &Omissions,
) -> Vec<Value> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();

    let mut push = |role: &str, mut blocks: Vec<Value>| {
        if let Some((last_role, last_blocks)) = out.last_mut()
            && last_role == role
        {
            last_blocks.append(&mut blocks);
            return;
        }
        out.push((role.to_string(), blocks));
    };

    for message in messages {
        match message {
            NeutralMsg::User(text) => {
                push("user", vec![json!({ "type": "text", "text": text })]);
            }
            NeutralMsg::Assistant(turn) => {
                if !turn.is_sendable() {
                    continue;
                }
                // In the order the model produced them: the thinking blocks
                // are bound to the turn as it was (#122).
                let blocks = turn
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::Text(text) if text.is_empty() => None,
                        AssistantPart::Text(text) => Some(json!({ "type": "text", "text": text })),
                        AssistantPart::ToolUse(call) => Some(json!({
                            "type": "tool_use",
                            "id": tool_id(&call.id),
                            "name": call.name,
                            "input": call.input,
                        })),
                        AssistantPart::Reasoning(reasoning) => {
                            reasoning_block(reasoning, origin, omissions)
                        }
                    })
                    .collect();
                push("assistant", blocks);
            }
            NeutralMsg::ToolResults(results) => {
                let blocks = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": tool_id(&r.id),
                            "content": r.content,
                            "is_error": r.is_error,
                        })
                    })
                    .collect();
                push("user", blocks);
            }
        }
    }

    out.into_iter()
        .map(|(role, mut content)| {
            // Anthropic wants an assistant message with thinking to start
            // with it, so a message that starts with anything else (text or
            // a tool call) sends none of its thinking. A turn Claude made
            // with thinking starts with it, so it keeps all of it, thinking
            // between its tool calls included. But two turns merge into one
            // message when what was between them drops out (a turn with
            // nothing to send, a stray result), and then the second one's
            // thinking can't go back.
            let is_thinking = |block: &Value| {
                matches!(
                    block["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                )
            };
            if role == "assistant"
                && !content.first().is_some_and(is_thinking)
                && content.iter().any(is_thinking)
            {
                content.retain(|block| !is_thinking(block));
            }
            json!({ "role": role, "content": content })
        })
        .collect()
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
