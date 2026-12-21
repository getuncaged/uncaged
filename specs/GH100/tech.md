# Tech spec: send effort by default and learn from rejections

> Spec for #100. The product behavior is in `product.md` next to this file. Line references are at `main` @ `e4cff200`.

## Context

### The gate

- **`crates/uncaged_engine/src/replay_gate.rs`** (225 lines)
  - `replay_family` (`:97`) classifies a model by `claude` / `deepseek` / `kimi` in its ID, or by OpenRouter as the wire.
  - `replay_format` (`:117`).
  - `LIVE_CHECKS` (`:175`) holds a single entry, based on production use before thinking blocks were sent back (`:176-196`).
  - `allows` / `allows_with` (`:198-221`) never look at `LiveCheck.host`.
  - Tests are in `replay_gate_tests.rs` (285 lines).
- **`providers/mod.rs`**
  - `request_effort` (`:134-149`) asks the gate.
  - `claude_effort` (`:156-176`) passes the gate into `claude_thinking::choose`.
  - `sendable_effort` (`:180`) applies the saved effort rejection.
- **`claude_thinking.rs`**
  - `candidates` (`:206-227`) lists a model's shapes in order.
  - `choose` (`:231`) picks the first allowed one.
  - `held_back` (`:243`).
- **`effort.rs`**
  - `resolve` (`:216-249`) computes `EffortState.held_back` for the UI.
  - `effective` steps a saved choice down to a supported level (GH46 invariant 9).

### Fallbacks: current behavior and the bugs this spec fixes

- **`providers/openai.rs:96-145`**
  - Any 400 or 422 removes the reasoning first (`replay_fallback::chat_may_reject_replay`, `providers/replay_fallback.rs:64`).
  - Then a 400 matching `rejects_effort` removes effort.
  - Both change `body` cumulatively, so the request that finally succeeds after an effort-only rejection carries no reasoning. The test `when_effort_was_the_problem_the_effort_fallback_still_runs_and_replay_stays` (`openai_tests.rs:593-621`) asserts this three-request sequence.
- **`providers/anthropic.rs:98-135`**
  - `anthropic_rejects_replay` (`replay_fallback.rs:51-59`) matches signature and binding errors.
  - `remember_rejected` is called *before* the retry is sent (`:122`), and it's global to the model.
- **`providers/effort_fallback.rs:24-37`**
  - `rejects_effort` accepts any 400 containing `reasoning_effort`, `reasoning`, `output_config`, `effort` or `thinking`.
  - `strip_effort` (`:45`) removes every effort shape.
- **`providers/replay_fallback.rs:25-46`**: `REPLAY_REJECTED` is an in-memory global keyed by `base_url\nmodel`.
- **`model_cache.rs`**
  - `CachedDiscovery.effort_unsupported: Vec<String>` (`:50`).
  - `record_rejection` (`:332-358`).
  - `record_success` clears `effort_unsupported` for every connection with the same `server` (`:289-302`).
  - Discovery runs in the background on save and activate (`app/src/uncaged.rs:525`, `discover_in_background`).

### UI

- **`app/src/uncaged.rs`**: `EffortView.held_back` (`:94`), and `offered` (`:106`).
- **`app/src/settings_view/custom_inference_modal.rs:704-709`**: the held-back note.
- **`app/src/uncaged_tests.rs:81-189`**: held-back tests.

## Proposed changes

### 1. Remove the gate

- **Except for the Anthropic thinking shapes**, which wait behind one switch for the Claude manual check (Manual checks, below); until then Claude on the Anthropic wire keeps `output_config.effort` alone, as today.
- Delete `replay_gate.rs` and its tests. Keep any `replay_format` mapping that reasoning code still needs.
- **Keep the OpenRouter host check.** `GateWire::openai_compatible` (`replay_gate.rs:53-63`) is also how model discovery recognizes a custom connection pointed at an OpenRouter host (`models.rs:304`). Its other callers (`effort.rs:257`, `providers/openai.rs:98`) use it only for the gate, and go away with it.
  - Move it to a non-gate helper, e.g. `wire::is_openrouter(base_url)`, for discovery.
  - A test covers a custom (non-preset) connection whose base URL is `https://openrouter.ai/api/v1`: it still uses OpenRouter discovery.
  - **Send style (low impact, optional).** The default send style is chosen by preset, not host (`EffortStyle::preset_default`, `effort_style.rs:110-117`), so that custom connection defaults to top-level `reasoning_effort`. OpenRouter's API reference documents that as equivalent to `reasoning.effort`, so requests aren't broken. If it's aligned anyway, `preset_default` also returns `ReasoningObject` when `wire::is_openrouter(base_url)`, and an explicit style choice still wins.

### 1a. Levels that don't depend on names

- **`catalog.rs` tables (`:384-409`) get one entry per preset.**
  - `OPENAI_EFFORT` and `XAI_EFFORT` lose every prefix entry: `gpt-4`, `gpt-5`, `gpt-5-codex`, `gpt-5.1`, `gpt-5.2`, `grok-3`, `grok-3-mini` and `grok-4`.
    - `OPENAI_EFFORT` becomes `&[("", &["none", "minimal", "low", "medium", "high", "xhigh"])]`, the union of today's entries, so saved Off/Minimal/XHigh survive (product 20a).
    - `XAI_EFFORT` keeps only `("", LOW_MEDIUM_HIGH)`; every old entry was a subset of it.
  - `ANTHROPIC_EFFORT` and `CLAUDE_CODE_EFFORT` already have a single `""` entry.
  - `builtin_effort_levels`' prefix matching (`:427-434`) can then go.
  - A unit test asserts that every table has exactly one entry, so the fallback can't depend on the model ID again.
- **`effort::levels` (`effort.rs:194-213`)** keeps treating `discovered: Some(&[])` as final, but discovery may produce `Some(&[])` only from an explicit report.
  - Audit each parser against its own reasoning field (product invariant 1c). Absent means `None` (unknown, so the preset's set applies); present but saying "no reasoning" means `Some(empty)`:
    - OpenRouter (`openrouter_effort`, `models.rs:676-690`): no `reasoning` object and no `supported_parameters` → `None`; `supported_parameters` without any reasoning parameter → `Some(empty)`. Already so.
    - Ollama (`:390-392`, `:786-789`): no `capabilities` array → `None`; an array without `thinking` → `Some(empty)`. Already so.
    - LM Studio (`lmstudio_effort`, `:822-843`): the field is `capabilities.reasoning.allowed_options`, not `capabilities`. Missing → `None`, even when `capabilities` lists vision or tools (LM Studio < 0.4.8); `[]` → `Some(empty)`; populated → those levels. Already so, and pinned by `models_tests.rs:804`. Nothing is inferred from sibling models.
  - So no parser changes are expected. The audit adds a test per parser for "field absent" versus "field present, no reasoning", where one is missing.
- **`effort::effective` (`effort.rs:115-127`) gets three changes:**
  - **No step down into Off.** A choice ranked 1 or higher never resolves to a rank-0 level (`none`/`off`). If no positive level at or below it is offered, it resolves to `None`.
  - **On/off controls.** When the offered levels' only positive entry is unranked `on` (LM Studio `off, on`, `models_tests.rs:801`), any positive choice resolves to `on`.
  - **Off stays Off.** A choice of `none`/`off` resolves to the model's rank-0 level, as today.

### 1b. Anthropic shapes without names

- **`ThinkingMode::of` (`claude_thinking.rs:100-107`)** no longer looks at the ID. With `caps: None`, it returns a new `ThinkingMode::Unknown`.
  - `candidates(level, Unknown)` is `[Adaptive(level), OutputConfig(level), Budget(tokens)]` for a positive level, and `[Disabled]` for Off.
  - Which candidate comes next falls out of the field-based exclusion below:
    - an `EffortField { thinking }` (unknown/extra `thinking` or `thinking.type`) rules out Adaptive, Budget and Disabled, which leaves OutputConfig;
    - an `EffortField { output_config }` or `{ output_config.effort }` rules out Adaptive and OutputConfig, which leaves Budget (and Disabled for Off);
    - a `ShapeRejected(AdaptiveThinking)` (the adaptive *value* refused: "not supported", or `literal_error`/`enum`/"Input should be 'enabled' or 'disabled'" on `thinking.type`) moves on to OutputConfig, then Budget;
    - an `EffortField { thinking.display }` excludes nothing: Adaptive is rebuilt without `display` (it's optional).
  - That stays within the two-retry cap (product invariant 3).
- **`anthropic_effort` (`models.rs:602-616`)** keeps `thinking: Some(caps)` even when `capabilities.effort` is absent. Today `caps.offered_levels(reported)?` (`:607`) drops the whole spec, thinking types included. Without reported effort levels, the levels come from the table or the default, while the thinking types still decide the shapes.
- **Recording the disabled shape.** `EffortShape` (moved out of `replay_gate.rs`, e.g. to `claude_thinking.rs`) gains `DisabledThinking`, and `ClaudeEffort::Disabled.shape()` (`claude_thinking.rs:176`) returns it, so a rejected disabled shape can be recorded.
- **`ClaudeEffort::fields()`** returns every path each shape sets (`insert`, `claude_thinking.rs:181-200`), objects included:
  - Adaptive: `thinking`, `thinking.type`, `thinking.display` (optional), `output_config`, `output_config.effort`;
  - OutputConfig: `output_config`, `output_config.effort`;
  - Budget: `thinking`, `thinking.type`, `thinking.budget_tokens`;
  - Disabled: `thinking`, `thinking.type`.

  `choose` skips any candidate that sets a required field equal to, or under, a path with a saved `EffortField` rejection, or whose own shape has a saved `EffortShape` rejection (product invariant 8). A rejected optional field is left out of the candidate instead.
- `request_effort` drops the gate. Its other inputs are the controls and rejections (sections 5 and 6).
- `claude_thinking::choose` takes a "rejected shapes" set in place of `allows`. `held_back` goes away.
- `EffortState.held_back` / `EffortView.held_back` are removed. They're replaced by a list of `Withheld` reasons (section 7).

### 2. Inputs to the request builder

Today the active connection's level is resolved in the app and written into `engine.json` as one `effort: Option<String>` (`config.rs:70-77`, `:103-110`). With only that, the provider can't step down to the next lower level.

- **`ProviderConfig` (HTTP variants) gains:**
  - `effort_choice` (the saved choice, not the resolved level);
  - `effort_levels` (the current model's levels in order, from `effort::levels`);
  - `model_controls` (section 6);
  - `router`: the `openrouter` preset or an OpenRouter host (section 5).
- **No separate server field.** The rejection identity's endpoint is always normalized from the config's actual `base_url`, so editing the URL by hand can't leave a stale identity behind.
- **The `effort` field stays for compatibility.**
  - Writing: it's derived from the fields above.
  - Reading (product invariant 23):
    - `effort_choice` present: it's the choice, whatever `effort` says.
    - `effort_choice` absent and `effort` present (an earlier version's config, or a hand edit): `effort` is the choice. It resolves against `effort_levels` when that's present, even if empty; only when `effort_levels` is absent is `[effort]` used. So the configured level is sent from the first request, before discovery or Settings rewrite the config.
    - The `config.rs` module doc names `effort_choice` as the field to edit by hand.
- **Resolve at request time.** Each request calls `effort::resolve` with the saved choice, the levels, the controls and the current rejections read from the model cache (`model_cache::load` at request time, as `effort_fallback::known_unsupported` already does). So Try again and a newly recorded rejection take effect on the next request without the connection being saved again (product invariant 14a).

### 3. Retries

New `providers/retry.rs`, used by both wires.

```rust
struct SentRequest {                    // what this request actually carried
    effort: Option<SentEffort>,         // { level_path: "reasoning_effort" | "reasoning.effort" | "output_config.effort" | none,
                                        //   value, shape, paths: every path the shape set (ClaudeEffort::fields()) }
    replay_fields: Vec<String>,         // e.g. ["messages[].reasoning_content", "messages[].reasoning_details"]
    replayed_blocks: Vec<BlockId>,      // Anthropic: hashes of the replayed thinking blocks' signatures
}

enum Classified {
    InvalidValue { path: String, value: String },
    UnsupportedField { path: String },
    ShapeRejected(EffortShape),
    Binding { blocks: Vec<BlockId> },
    MissingRequired { reasoning: bool }, // never blamed on what was sent
    Unrelated,                          // names something not sent, or is about the whole request: surface, no change
    Unnamed,
}

fn classify(wire: Wire, status: StatusCode, body: &str, sent: &SentRequest) -> Classified;
```

- **Eligibility comes first.** `classify` is only called for an HTTP 400 or 422, or for an in-stream error whose `code` is 400 or 422 or whose type is `invalid_request_error`. Every other error, such as a 429, a 5xx or `overloaded_error`, whether as HTTP or inside the stream, returns straight to the caller as today.
- **Order.** `classify` tries these rules in a fixed order, and the first that matches wins. Rules 1 and 2 look at the error's type, code and message whatever structured field details it also carries. Structured details (below) only decide among rules 3–8, so a proxy that adds `error.param: "thinking"` to a signature error still gets `Binding`. Today's Anthropic path checks the replay error before the effort error for the same reason (`anthropic.rs:108-109`): a signature error mentions `thinking`, which is also an effort alias.
  1. **`Binding`**: an Anthropic `invalid_request_error` that names a thinking block together with its signature, or says it's bound to a different conversation (today's `anthropic_rejects_replay` wording, `replay_fallback.rs:51-59`), on a request that replayed blocks. "Invalid \`signature\` in \`thinking\` block" therefore never reaches the field rules.
  2. **The whole request (`Unrelated`)**: the context is too long (`context_length_exceeded`, Anthropic's "prompt is too long") or a content policy refused it (`content_filter`, `content_policy_violation`). It's shown with no retry, so a shorter request "succeeding" can't feed a 14b suggestion.
  3. **`MissingRequired`**: pydantic `missing`, or text saying a field is missing or required. `reasoning` is set when the missing field is a reasoning field, e.g. DeepSeek's and Kimi's "reasoning_content is missing in assistant tool call message".
  4. **A constraint between values (`Unnamed`)**, such as "\`max_tokens\` must be greater than \`thinking.budget_tokens\`", even though it names sent paths (below).
  5. **`InvalidValue` / `ShapeRejected`**.
  6. **`UnsupportedField`**. From message text, this needs a reason next to the field name (unknown, unrecognized, unsupported, not supported, extra, not permitted, not allowed) or a structured reason (`extra_forbidden`, an `unsupported_parameter`/`unknown_parameter` code with `error.param`). "Invalid" alone isn't one.
  7. **`Unrelated`**: names a field that wasn't sent, or a validation problem outside effort and reasoning.
  8. **`Unnamed`**.
- **Classifying.**
  - Structured details come first:
    - OpenAI-style `error.param` / `error.code`;
    - pydantic/FastAPI-style 422 `detail[]` with `loc` plus `type`: `literal_error` / `enum` mean an invalid value, `extra_forbidden` an unsupported field, `missing` a missing required field;
    - Anthropic `error.type` / `message`.
  - **The message text is the fallback.**
    - Records always store canonical paths (`messages[].reasoning_content`, `reasoning.effort`, …).
    - Each field in `SentRequest` has a list of aliases: its full path, its last segment (except the generic `type`), and, for a top-level object the effort shape added (`reasoning`, `thinking`, `output_config`), the object's name. A match on the object name rejects the whole object: the object's path is recorded, and it covers every field under it (`reasoning` covers `reasoning.effort`).
    - A field name found in the text is matched against the aliases of every sent field, and it's classified only on exactly one match. `reasoning_content` gives `messages[].reasoning_content`. `reasoning` gives `reasoning.effort` if only that was sent, `messages[].reasoning` if only that was sent, and `Unnamed` if both were.
    - **Only identifier tokens are matched.** A token counts as a field name only if it is:
      - quoted or backticked;
      - written as a full path;
      - right after a label: `argument`, `parameter`, `param`, `field`, `property`, or `supplied:`;
      - or a `snake_case` / dotted token that is itself an exact alias.

      A bare word such as `reasoning` or `effort` in running prose isn't one. Matching is longest-first: once `reasoning_effort` matches, the `reasoning` inside it, and the bare word in "… on reasoning models", don't add a match.
    - A value matches only the exact value sent.
    - The existing fixtures keep recovering in one retry: `openai_tests.rs:160` ("… supplied: reasoning"), `:502` (`UNKNOWN_FIELD`), and `effort_fallback_tests.rs:8`.
  - **`ShapeRejected` has its own rule,** because Anthropic's thinking errors can leave out the field path.
    - It needs an Anthropic `invalid_request_error`, or a 422 on `thinking.type`, that explicitly refuses the sent thinking type (`adaptive`, `enabled`, `disabled`) for the model: wording such as "not supported", "does not support" or "unsupported" next to that type, or a validation reason meaning "not one of the allowed values" for `thinking.type`.
    - A constraint between values, such as "`max_tokens` must be greater than `thinking.budget_tokens`" (fixture `anthropic_tests.rs:839`), is `Unnamed`. Its trial retry removes the thinking and puts the configured `max_tokens` back, and nothing is recorded.
    - The budget is already sized against `max_tokens` before sending: `insert` raises `max_tokens` to `budget_tokens + BUDGET_HEADROOM` (`claude_thinking.rs:191-196`). So this error means the server caps `max_tokens` below that, a limit Uncaged doesn't know: Anthropic discovery keeps only capabilities and levels. Clamping the budget up front is deferred until discovery records an output limit (Follow-ups). Until then the trial stays, and repeated trials raise the 14b suggestion.
    - Shapes are recorded one by one. `candidates(level, mode)` minus the recorded shapes decides whether a level can still be sent, so nothing becomes a model-wide `EffortField` from shapes running out.
  - **An Anthropic `UnsupportedField` on an effort field** (e.g. `output_config.effort`, fixture `effort_fallback_tests.rs:10`) is recorded as `EffortField { path }`. Its retry uses the next candidate that doesn't set that field (section 1b, `ClaudeEffort::fields()`): after Adaptive, that's Budget, not OutputConfig.
  - **`Binding` carries the blocks to stage.** When the error identifies the first invalid block (by message index or content index), that block's ID and the IDs of the replayed blocks after it in this request. Otherwise all replayed block IDs.
  - When a value and its field are both named, it's an invalid value only if the field is `SentEffort.level_path`. An invalid value elsewhere in the effort shape:
    - on `thinking.type` → `ShapeRejected(sent.shape)` (never a step down in level);
    - on `thinking.budget_tokens` → `Unnamed` (a constraint, as above).
  - **The validation reason separates a field from a shape on `thinking`.** `extra_forbidden` / "unknown" / "unrecognized" on `thinking` or `thinking.type` → `UnsupportedField { thinking }`; a refused value (`literal_error`, `enum`, "Input should be …", "… is not supported" next to the sent type) → `ShapeRejected`. No blanket rule for "any error on `thinking.type`".
  - Both 400 and 422 are covered.
- **The loop.**
  - It keeps `original: Value` and `justified: Vec<Change>`.
  - Each retry is `original + justified + (for Unnamed) one trial change`.
  - A trial change is never added to `justified`.
  - A candidate body equal to one already sent is skipped.
  - At most two retries.
  - **The final retry after a value rejection leaves effort out** (`Change::OmitEffort`), keeping the reasoning, rather than stepping down again (product invariant 7). A step-down is only tried when another retry would still remain after it.
  - **`Unnamed` trials, in order:** `OmitEffort`, then `OmitEffort + OmitReplay`. When the first would equal a body already sent (no effort was sent, or effort is already out), the trial is `OmitReplay`. The last trial removing both keeps today's recovery for a server that rejects effort and reasoning with the same generic 400 (`openai.rs:116-140` strips both, cumulatively).
  - **`MissingRequired { reasoning: true }`** allows one trial within the two-retry budget. For an explicit Chat Completions `reasoning_content` requirement, fill missing assistant fields with empty strings on the rejected body unless replay of that field is withheld. Otherwise omit effort if present. Neither trial earns 14b credit or records a rejection. Show the history note if the trial fails or no trial applies.
  - **14b credit** comes from the trial's own change, the difference between the successful body and `original + justified`. A turn counts toward a suggestion only when that difference is exactly one item, effort or reasoning. A trial that left out both counts toward neither. Justified changes don't count: they're recorded rejections, and later requests leave them out anyway. So after a named reasoning rejection, a turn rescued by the effort-only trial counts toward the effort note.
- **Deleted.** `effort_fallback.rs` (`known_unsupported`, `rejects_effort`, `strip_effort`, `remember_unsupported`) and the replay checks in `replay_fallback.rs` (`known_rejected`, `remember_rejected`, `anthropic_rejects_replay`, `chat_may_reject_replay`) go, along with their up-front calls (`providers/mod.rs:180`, `anthropic.rs:103`, `openai.rs:105`) and both providers' fallback loops. `anthropic_rejects_replay`'s wording becomes the `Binding` rule above. The saved rejections (section 5) and conversation drops (section 4) replace the rest.
- **Recording.** Changes in `justified` are recorded in the model cache only after the request completes successfully. `Binding` is recorded in conversation state (section 4).

#### What "succeeds" means (`providers/openai.rs`, `providers/anthropic.rs`)

- **OpenAI-compatible** (`openai.rs:227-236`) currently treats any non-null `finish_reason` as a normal end. It changes to:
  - `finish_reason: "error"` and an SSE `error` payload produce `ProviderEvent::Error`, with the error's code kept for the eligibility check;
  - only a normal end (a non-error finish and the stream closing or `[DONE]`) counts as success;
  - a stream that ends with no `finish_reason` at all still sends `ProviderEvent::Done`, as today, but returns "completed, unconfirmed", so nothing is recorded (product invariant 6c).
  - Existing fixture `a_rejected_reasoning_object_is_retried_without_it` (`openai_tests.rs:155-165`) answers its retry with `data: [DONE]` only. It's updated to send a chunk with `finish_reason: "stop"` before `[DONE]`, so it still checks field-name recovery and recording. A separate test pins the `[DONE]`-only behavior.
- **Anthropic** (`anthropic.rs:146-163`) currently sends `ProviderEvent::Done` when the byte stream ends, even without `message_stop` (`:161-162`). It changes to:
  - an EOF before `message_stop` produces `ProviderEvent::Error` ("stream ended early");
  - only `message_stop` counts as success;
  - an in-stream `error` event (e.g. `overloaded_error`) is an error, eligible only if it's `invalid_request_error`.
- **The retry loop** commits records only on success.
- **Retries only before output.** A retry is allowed only while nothing has been passed on to the app yet: no text, reasoning or tool-call events. In practice that means before the first event. After that, an error ends the turn visibly.

Tests are rewritten around the new sequences. `openai_tests.rs:593` changes from three requests to two, with reasoning kept on the second.

#### A rejected `reasoning_details` falls back to the received text

- `add_reasoning` sends accepted `reasoning_details` together with original `reasoning_content`, suppressing a redundant `reasoning` summary. The stream accumulator prioritizes `reasoning_content` across chunks and separates display text from replay text.
- When `messages[].reasoning_details` is withheld (a trial, a justified change, or a saved `ReplayField`), a block that recorded a `text_field` is written under `text_field.key()`. Its text is the one accumulated from that field as received, not text derived from the details. The block must keep that original text separately from any display text.
- After origin and omission checks, the presence of `reasoning_content` permits filling missing assistant tool-call fields with empty strings. Include final answers when tools are enabled. A details-only block supplies no text for this purpose.

### 4. Thinking blocks dropped for one conversation

`run_turn` builds a new provider every turn (`engine.rs:31-34`), so this can't live on the provider or on its `Conversation`.

- **Storage:** a process-wide `CONVERSATION_DROPS: Mutex<HashMap<ConversationId, HashSet<BlockId>>>` in `providers/replay_fallback.rs`. It replaces `REPLAY_REJECTED`. `BlockId` is a hash of a thinking block's signature, or of a redacted block's data.
- **On a binding or signature error:** the blocks named by `Classified::Binding` are *staged* on the retry. The retry leaves them out, and earlier replayed blocks are kept. They're added to the conversation's set only once the retry completes (`message_stop`). If the retry fails, the staged IDs are thrown away, and the set is unchanged.
- **When building a request:** blocks in the conversation's set are left out. All other thinking blocks, including ones produced after the error, are sent back.
- **Lifetime:** the map lives only in memory. After a restart the old blocks are sent once more, and the same recovery happens again (product invariant 10).

### 5. Rejection records

`model_cache.rs`:

```rust
struct Rejection {
    endpoint: String,        // normalized: scheme+host+port+path, lowercase host, no trailing slash
    wire: String,
    style: Option<String>,   // the send style, for effort items
    model: String,           // exact ID
    item: RejectedItem,      // EffortField { path } | EffortValue { path, value } | EffortShape(EffortShape incl. DisabledThinking) | ReplayField { path }
    at: u64,
}
```

- **Storage:** `rejections: Vec<Rejection>` at the cache's top level, not under a connection, so connections that share an endpoint share the record.
- **Behind a router, for the app session only** (product invariant 12a). A rejection is kept in a process-wide in-memory list instead, and never written to the cache, when:
  - the connection is a router: the `openrouter` preset or an OpenRouter host (the test `models.rs:302-305` already uses for discovery), or a server whose discovery found LiteLLM's `/model_group/info` (`models.rs:443-456`). Discovery saves that as `router: true` on the cached entry, and the request path reads it with the rest of the model cache (section 2). `to_provider()` sets `ProviderConfig.router` from the first test (section 2);
  - or the error says which upstream produced it (OpenRouter's `error.metadata.provider_name`).

  Each justified change carries whether its error was routed, from the error that justified it, so on success it's committed to the right list, whatever later retries returned. Lookup and **Try again** use both lists, with the same `Rejection::matches`.
- **One identity function** (`Rejection::matches(endpoint, wire, style, model, item)`) is used for recording, lookup and clearing.
- **Clearing:**
  - `record_success` no longer touches rejections.
  - `uncaged::discover_models` (`app/src/uncaged.rs:630`) stays non-destructive. The picker also calls it on first open (`profile_model_selector.rs:406`), and so does `discover_in_background`.
  - A new `uncaged::refresh_models(id)` is called only from `CustomEndpointModalAction::RefreshModels` (`custom_inference_modal.rs:1607`). It runs discovery and, on success, clears that endpoint's rejections.
  - **Try again** removes exactly one record.
- **Migration:** the `effort_unsupported` field is removed from `CachedDiscovery`. Serde ignores it when reading an old cache (no `deny_unknown_fields`), and since the struct no longer has it, it isn't written back. Model lists, levels and thinking capabilities are kept (product invariant 21).
- **Downgrade:** an earlier version reading the new cache ignores `rejections` and writes the cache back without it, so downgrading drops saved rejections. They're learned again after upgrading.
- **The Don't send suggestion** (product invariant 14b) isn't a rejection.
  - It's a process-wide, in-memory `HashMap<SuggestionKey, HashSet<TurnId>>`.
  - The key is `(endpoint, wire, model, Omission::Effort { style })` or `(endpoint, wire, model, Omission::Replay)`.
  - A turn is added only when it completes after a successful trial retry that left out exactly that one item (section 3).
  - Once the set holds two turns, the suggestion shows in the editor always, and in the picker only when `offered()` is true.

### 6. Per-model controls

- `Connection` (`connections.rs`) gains `model_controls: BTreeMap<String, ModelControls { effort: Control, replay: Control }>`, with `Control::{Auto, DontSend}`, `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`. It's passed to the provider through `to_provider()` (section 2).
- **Precedence** is decided in one function, `effort::withheld(inputs) -> Vec<Withheld>`. The request builder and the UI both call it, so they never disagree:
  - for effort: `NeverSend`, then `UserDontSend`, then `Rejected(Rejection)`;
  - for reasoning: `UserDontSend`, then `Rejected(Rejection)`, then `ConversationDropped`.

### 7. UI

- **Editor effort section.**
  - The connection-wide effort choice and send style come first.
  - Below them, visually separate, is a model selector: the configured rows plus discovered IDs, defaulting to the connection's active model.
  - `resolve_effort` (`custom_inference_modal.rs:564-619`, called by `refresh_effort`) splits in two:
    - the connection-wide part keeps populating `effort_dropdown` from the **active** model (today `self.model_rows.first()`, `:568-572`);
    - a new inspection part resolves the **selected** model for the section below.

    Selecting a model never touches `effort_dropdown`, `effort_choice` or `Connection.model`.
  - Then that model's levels, its two Auto / Don't send controls, its `Withheld` notes (each rejection with **Try again**), and any 14b suggestion.
  - The new controls follow #99's `rebuild_dropdown` rule: a dropdown is never rebuilt while it's handling its own click (#98).
- **The picker.** `EffortView::offered` becomes `!levels.is_empty() && !never_sent`, so the menu stays reachable whatever the user chose.
  - The menu gains **Don't send an effort parameter**, checked while it's set.
  - **Send effort (Auto)** restores the saved level.
  - This is separate from the existing **Off** level (`effort.rs` `label`: `none`/`off`), which sends an explicit "thinking disabled".
- **The "doesn't support effort" badge.** `effort_unsupported_for` (`model_cache.rs:250-260`) is replaced by `effort_unsendable_for(conn)`, which feeds `ConnectionView.effort_unsupported_models` (`app/src/uncaged.rs:60`, `:395`) and the picker badge (`profile_model_selector.rs:475-484`). It lists a model only when no level can be sent under the connection's send style: an `EffortField` rejection that rules out every candidate shape, or every offered level or shape rejected. A rejected value, a rejected shape, or a `ReplayField` never adds a model.

## Testing and validation

| Product | Test |
|---|---|
| 1, 2, success 1 | Engine integration test: fake discovery returns `acme-x1`, the level is High, and a two-turn tool loop against a fake server checks `reasoning_effort` on both requests and `reasoning_content` on the second. |
| 3, 9, success 4 | `anthropic_tests.rs`: the adaptive shape gets a 400 naming `thinking.type`, the retry uses `output_config.effort`, and only the shape is recorded. |
| 6, 8, success 2 | `openai_tests.rs`: the fake server rejects `reasoning_effort` with a 400 naming it, and 400s any tool history without `reasoning_content`. Two requests; the second keeps `reasoning_content`; only `EffortField` is recorded. |
| 6a, 6b (Unnamed) | A 400 naming nothing: the trial removes effort and keeps the reasoning; nothing is saved even if the trial works. A trial whose body equals one already sent is skipped. |
| 6a, success 5w | A server that 400s, naming nothing, any request carrying effort or reasoning: the third request carries neither and succeeds, nothing is saved, and neither 14b count moves. A 400 with `context_length_exceeded`: shown, one request only. |
| 6, success 5u | `retry::classify` with adaptive thinking and replayed blocks sent: "Invalid \`signature\` in \`thinking\` block" gives `Binding`, never `UnsupportedField { thinking }`. With a budget sent, "\`max_tokens\` must be greater than \`thinking.budget_tokens\`" gives `Unnamed`. `anthropic_tests.rs`: after the signature retry succeeds, adaptive thinking is still sent on the next turn and no field is saved. |
| 6, success 5v | `openai_tests.rs` verifies a single retry filling missing `reasoning_content` on the first tool follow-up with and without effort. When the field is already present, the retry omits effort. Neither trial earns credit. |
| 12a, success 5x | A classified effort rejection on each of: the `openrouter` preset with a custom host; a custom connection to an OpenRouter host; a server whose cached discovery has `router: true` (LiteLLM), with an error lacking `provider_name`; and a plain custom connection whose error carries `metadata.provider_name`. In each, the next request in the same process leaves it out, and the cache written to disk has no `rejections` entry. A simulated restart (session list cleared, cache reloaded from disk) sends effort again. **Try again** clears the in-memory record. A retry sequence whose first rejection was routed and second wasn't commits each to its own list. |
| 6, success 5u | `retry::classify`: a response with `error.param: "thinking"` and the message "Invalid \`signature\` in \`thinking\` block" gives `Binding`. A `context_length_exceeded` code with `error.param: "messages"` gives `Unrelated`. |
| 14b, success 5h | Mixed retry: the server names `messages[].reasoning_content` as unknown, then answers the retry with a 400 naming nothing, then accepts the effort-only trial. The `ReplayField` is recorded, and the turn counts toward the effort note only. |
| 6a, success 5a | The server rejects `reasoning_effort` by name, then `messages[].reasoning_content` by name. The third request removes both and succeeds, and both are saved. |
| 6, success 5c | `retry::classify` table: a 400 and a 422 (`detail[].loc` + `literal_error`) naming `reasoning_effort` = `xhigh` give an invalid value; `extra_forbidden` on a field that was sent gives an unsupported field; `missing` gives a missing required field; an error on an unrelated field (e.g. `temperature`) is unrelated; the cache is untouched for the last three. A 422 `literal_error` on `thinking.type` after adaptive was sent gives `ShapeRejected(AdaptiveThinking)`, not `InvalidValue`. |
| 6c, success 5b | A 400, then a retry that gets HTTP 200 followed by an SSE `error` / `finish_reason: "error"`: `ProviderEvent::Error`, the cache is unchanged. A failure after the first text or tool-call event isn't retried. |
| 7, 14a, success 3, 5d | Through `to_provider()` → the provider: manual levels `medium, xhigh`, the choice is XHigh, and the server rejects `xhigh` by value. The retry is at `medium` and only `EffortValue { reasoning_effort, xhigh }` is saved. After `forget`, the next request (same `ProviderConfig`, no re-save) sends `xhigh`. |
| 10, success 5 | Three turns in one conversation, each through a fresh provider. Turn 2 hits a binding error: its replayed blocks are staged, the retry omits them, and they're committed after `message_stop`. Turn 3 omits only those blocks and sends back the ones produced in turns 2 and 3. Conversation B sends everything back, and nothing is saved to disk. |
| 10, success 5g | Three old blocks, and the binding error names the second (by index). The first recovery attempt fails: the conversation set is unchanged. A later successful recovery keeps block 1 and commits blocks 2 and 3. |
| 6 (eligibility), success 5e | A 400 followed by a retry with HTTP 200 and an in-stream `{"error":{"code":429}}` before output: the 429 surfaces, there are no more requests, and the cache is untouched. Anthropic: the retry stream ends without `message_stop`, giving `ProviderEvent::Error` and an untouched cache. |
| 9, success 5f | Anthropic: Off (`thinking.type = disabled`) is rejected with a message naming `disabled` and no path. Only `EffortShape("disabled")` is recorded. A request at High then sends adaptive thinking. |
| 14b, success 5h | Two turns complete after the effort trial: the suggestion shows. Two trials within one turn: it doesn't. The rejection records are unchanged either way. Two effort turns under one send style don't show a suggestion for another connection to the same URL with a different style. With **Never send** and two replay trials, the suggestion shows in the editor and not in the hidden picker menu. |
| 9, success 5j | Budget-only model: High's budget gets the `max_tokens` > `budget_tokens` error, and Low's budget is accepted. The High turn completes on the trial (no thinking, configured `max_tokens`), and nothing is recorded. A Low request still sends its budget. |
| 6, success 5k | `retry::classify`: the existing text-only fixtures map to `messages[].reasoning_content`, `reasoning_effort` and `reasoning` (the object alias, covering `reasoning.effort`). "… supplied: reasoning" gives `messages[].reasoning` when only that was sent, and `Unnamed` when both were sent. |
| 7, success 5l | Levels `xhigh, high, medium, low`, and the server accepts only `low` or no effort. Turn 1: `xhigh`, `high`, then no effort with the reasoning kept; it completes; only `xhigh` and `high` are recorded. Turn 2: `medium`, then `low`; it completes; `medium` is recorded. |
| 6c, success 5m | A classified rejection, then a retry stream of `data: [DONE]` only: the turn ends with `Done`, and the cache is unchanged. |
| §1 | A custom connection with base URL `https://openrouter.ai/api/v1` still uses OpenRouter discovery after `replay_gate.rs` is gone. |
| 15 | Manual and `custom_inference_modal_tests.rs`: picking a discovered model in the effort selector shows its levels and controls, and leaves `Connection.model` unchanged after Save. |
| 23, success 5i | A `ProviderConfig` deserialized from `{"effort":"high", …}` without the new fields: the first request sends `reasoning_effort: "high"`. `{"effort":"high","effort_levels":["low","medium","high"]}` with no `effort_choice` sends `high`. `{"effort_choice":"low","effort":"high", …}` sends `low`. The rejection endpoint comes from `base_url`. |
| 1b, 20a, success 5t | Through `to_provider()` on the `openai` preset with ID-only discovery: saved `none`, `minimal` and `xhigh` each go out unchanged on the first request. |
| 11 | The server names `messages[].reasoning` as unknown and the retry succeeds: only `ReplayField { messages[].reasoning }` is saved, and `reasoning_details` is still sent. If the retry fails, nothing is saved. |
| 12, 13, success 7 | `model_cache` tests: identity matching across endpoint, wire, style, model and item; `record_success` keeps rejections; explicit refresh clears them; a repointed URL starts clean; two styles on one URL stay separate. |
| success 6 | Persistence: write the cache, then load it from disk in a fresh `ModelCache` with no global state (the global set is gone). The first request omits the item; `forget` brings it back. |
| 15–18 | `app/src/uncaged_tests.rs`: the `withheld` precedence table, `offered()` after choosing a level, and the notes for each `Withheld`. Manual: screenshots. |
| 19–22 | `connections_tests.rs`: round-trips, invalid values ignored with a warning. `model_cache` tests: a cache saved by the old version loads with its models and levels kept and `effort_unsupported` dropped, and writing it back leaves the field out. |
| 17 | `uncaged_tests.rs`: with **Don't send** set, `offered()` is still true and the menu shows the item checked. **Send effort (Auto)** restores the saved level. The **Off** level is unaffected. |
| success 8 | The existing Default request-body snapshot tests stay unchanged. |
| 1a–1d, success 0 | **Paired-alias test**, the main acceptance test. One fake endpoint serves identical capabilities under a familiar ID and an opaque one (`gpt-5-example` / `acme-x1` on the `openai` preset and `grok-4-fast` / `acme-x1` on `xai`, both with ID-only discovery; `deepseek-v4` / `acme-x1` on a custom connection; `claude-x` / `acme-x1` on the Anthropic wire without capabilities). Through `connection_view` → the picker → `to_provider()` → the request: the same levels offered, the same shape sent at High, the same reasoning sent back on turn 2, and identical Default bodies. |
| 1b, success 1a | `catalog` test: every table has exactly one entry. `gpt-4o`, `gpt-5-example` and `acme-x1` on `openai` (and `grok-4`, `acme-x1` on `xai`), with ID-only discovery, offer identical menus. Per parser, on its own reasoning field (§1a): absent gives `None` (preset's set); present without reasoning gives `Some([])`. LM Studio: `capabilities` with vision/tools but no `reasoning` stays `None` (`models_tests.rs:804`); `allowed_options: []` gives `Some([])`. |
| 1d, success 1b | `effort_tests.rs`: `effective(Some("high"), ["off","on"]) == Some("on")`; `effective(Some("low"), ["none","low","medium","high"]) == Some("low")`; with `low` rejected, `None`, not `Some("none")`; `effective(Some("off"), ["off","on"]) == Some("off")`. |
| 3, success 5p | `claude_thinking` tests: `ThinkingMode::of("acme-x1", None) == of("claude-x", None) == Unknown`, with candidates `[Adaptive, OutputConfig, Budget]` (positive) and `[Disabled]` (Off). `anthropic_tests.rs`, for both IDs: a proxy rejecting `thinking` gets `output_config.effort` alone on the retry, and that's still sent on turn 2; a model rejecting `output_config.effort` gets a budget on the retry. One case per invariant 3 table row: "Unrecognized request argument supplied: thinking" and a 422 `extra_forbidden` at `["body","thinking"]` → `output_config.effort` alone; "`thinking.type`: Input should be 'enabled' or 'disabled'" → OutputConfig at the same level (no step down); `output_config` unsupported → budget; `thinking.display` unsupported → adaptive without `display`, and only `EffortField { thinking.display }` is saved. `models.rs` test: a `/v1/models` entry with `thinking.types` and no `effort` keeps its `ThinkingCaps`. |
| 8, success 5o | `anthropic_tests.rs`: unknown capabilities (candidates `[Adaptive, OutputConfig, Budget]`); a 400 naming `output_config.effort` as unsupported; the retry sends `thinking: {type: "enabled", budget_tokens}` with no `output_config`. Only `EffortField { output_config.effort }` is saved, and Off still sends `disabled`. |
| 6, success 5n | `retry::classify` with both `reasoning_effort` and `messages[].reasoning` sent: "reasoning_effort is only supported on reasoning models" gives `UnsupportedField { reasoning_effort }`; "This model does not support reasoning effort" gives `Unnamed`. |
| 11, success 5q | `openai_tests.rs`: turn 1 streams `reasoning_content` and `reasoning_details`; turn 2 gets a 400 naming `reasoning_details`; the retry carries `reasoning_content` with the original text. A details-only block contributes no replay text. |
| 13, success 5r | App test: save a rejection, then call `discover_models` (the picker's first-open path), and the rejection remains. `refresh_models` clears it. |
| 15, 18a, success 5s | `custom_inference_modal_tests.rs`: inspecting a discovered model leaves `effort_dropdown`'s items, its selection and `effort_choice` unchanged. `uncaged_tests.rs`: an `EffortValue("xhigh")` rejection doesn't add the model to `effort_unsupported_models`. |

**Manual checks before merging:**
- A multi-turn tool loop at High through an OpenAI-compatible server for one DeepSeek model and one Kimi model, and one OpenRouter reasoning model. Request bodies are checked.
- **Claude on the Anthropic API** (product invariant 20). A tool loop at High on an adaptive model, and one on a budget-only model such as Haiku 4.5. Midway through each, a `cd` into another repository and a branch switch, so the system prompt's working directory and branch change between requests (`render_environment`, `system_prompt.rs:113-151`). The tool list in the prompt can also change per request (`:98-103`). Report how many requests needed a signature or binding retry. **Threshold:** at most 1 retry in 20 tool requests. Until a run meets it, the adaptive and budget shapes stay behind one switch that starts off (a constant such as `ANTHROPIC_THINKING_SHAPES` in `claude_thinking.rs`), and Claude on the Anthropic wire keeps today's `output_config.effort` alone. The rest of §1, removing `replay_gate.rs`, goes ahead regardless. If the rate is higher, the switch stays off and the shapes move to a follow-up.
