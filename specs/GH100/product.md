# Send effort by default and learn from rejections

> Spec for #100. The implementation plan is in `tech.md` next to this file.

## Summary

Hosted providers, routers and local servers add models faster than Uncaged can review them one by one. When a new model uses an API Uncaged already supports, a user should be able to connect it, choose an effort level, and have Uncaged send that choice on the first request.

- Default stays unchanged.
- If a provider rejects the request, Uncaged should recover where it can and explain what changed.
- Provider- or model-specific handling is added only when a reproducible incompatibility calls for it.

Today, Uncaged can withhold the chosen level based on the model's name, even when the server supports it. Concretely, this proposal removes the replay gate (#74), which withholds the chosen level from whole model families until a check has been recorded by hand for each one. Instead:

- Uncaged sends the resolved level to any model, in the connection's send style.
- Reasoning keeps being sent back on every tool turn, as it is since #82.
- When a server rejects something, the retry removes only what the error points to, rebuilt from the original request, so a working tool history is never thrown away.
- Only a confirmed, server-level rejection is remembered across conversations. Each one is kept per model and per thing rejected (field, value or request shape), and it's visible and reversible.
- A per-model **Don't send** control is the user's way out. There is no built-in list of model-name exceptions.

## Why

Uncaged is a bring-your-own-model client for hosted providers, routing services, self-hosted endpoints and local runtimes, and new providers, models and aliases appear every day. Uncaged shouldn't be in the business of approving each one. Its controls have to do what they say, for models and servers Uncaged has never seen. Exceptions belong in code only when there's a documented protocol difference or a reproducible incompatibility.

- **The same model can behave differently depending on its name.**
  - On a generic OpenAI-compatible connection, a model ID containing `deepseek` is held back.
  - Serve the same weights under an alias such as `my-local-model`, and the check no longer applies.
  - The server, the model and the request format are identical. Only the name differs. A name is a poor reason to override what the user chose.
- **The failure is a broken promise, not a broken chat.** With the gate, a user can usually still chat with their model. What fails is the control: they pick High, their server may well support it, and Uncaged sends nothing. A user who can't trust the effort control can't trust the client.
- **How often servers reject effort doesn't change the conclusion.**
  - **Default** sends no effort parameter, so anyone who never touches the control is unaffected.
  - Once someone explicitly chooses a level, sending it is the reasonable first attempt. A compatible server gets the requested behavior right away.
  - With an incompatible server, Uncaged tries to recover, and shows the server's error if the retries fail. A confirmed rejection is remembered and shown, so the cost is paid once.
  - This holds even if some local runtimes commonly reject the parameter.
- **The retry and caching rules below serve this purpose.** They make an unfamiliar model useful on the first try, and they make the client's behavior understandable when that try fails.

## Problem

Since #82 the engine sends reasoning back in tool loops for every model. On top of that, the replay gate (`crates/uncaged_engine/src/replay_gate.rs`) withholds the *effort level* from some models:

- **What it covers.** Any model whose ID contains `claude`, `deepseek` or `kimi`, and every model on OpenRouter.
- **How a model is let through.** Only when a manually recorded "live check" for its family, wire and request shape has passed (`LIVE_CHECKS`).

This causes several problems:

1. **It matches brand names, not models.**
   - A family entry vouches for every model whose ID contains the word, including models released after the check.
   - An ID that doesn't contain the word isn't checked at all, so renaming or aliasing a model changes what Uncaged sends to it.
2. **Users have no supported override in Uncaged.** Unblocking a family takes a code change and a release. Someone who controls the server could serve the model under another name, but a user should be able to keep the model's real ID and still have their effort choice honored.
3. **The one recorded pass proves little.** The single entry (Claude, `output_config.effort`, Anthropic) is based on production use *before* Uncaged sent thinking blocks back.
   - The entry records a host, but the decision only looks at family, wire and request shape.
   - So a Claude-named model on an untested proxy inherits the pass, while a working DeepSeek server stays blocked.
4. **It doesn't prevent the failure it's meant to prevent.**
   - The concern is a server that quietly drops the reasoning sent back to it.
   - Models also reason at Default effort, and that reasoning is sent back the same way, so it's lost whether or not effort was sent.
   - No client can detect a silent drop.
5. **It's confusing.**
   - The editor offers levels, then says "Not sent to this model yet …".
   - The picker hides its effort menu as soon as a level is chosen.
6. **Names also decide things before the gate is reached.** Removing the gate alone isn't enough. Two earlier decisions are also made from the model's name:
   - **Which levels are offered.** The built-in tables give some ID prefixes no levels at all, e.g. `gpt-4`, `grok-3` and `grok-4` on the `openai` and `xai` presets (`catalog.rs:390-406`). A future model whose ID starts `grok-4` gets no effort menu, while an opaque alias on the same preset gets Low/Medium/High.
   - **Which Anthropic request shape is tried.** When discovery hasn't reported a model's thinking capabilities, an ID containing `claude` is treated as adaptive and anything else as not thinking (`claude_thinking.rs:100-107`). So an alias on the same server is never offered the shape the server accepts.

### Existing fallback bugs this spec also fixes

These are on `main` today, independent of the gate:

1. **The retry order loses history.**
   - On any 400, the OpenAI-compatible path removes the reasoning first. Each retry then builds on the already-modified body (`providers/openai.rs:116-140`).
   - If only effort was the problem, the request that finally succeeds carries neither effort nor reasoning (test `openai_tests.rs:593`).
   - A server that *requires* `reasoning_content` in tool history, as DeepSeek's thinking mode documents, would fail on that retry, even though removing effort alone would have worked.
2. **A conversation error turns off replay everywhere.**
   - Anthropic's "bound to a different conversation" error can follow a change to the system prompt or tools, and Uncaged rebuilds both every turn.
   - The Anthropic path records the rejection before the retry has even succeeded (`providers/anthropic.rs:122`).
   - That turns off replay for the model in every later conversation.
3. **One bad value turns off every level.**
   - Any 400 that mentions `reasoning`, `effort` or `thinking` counts as rejecting effort (`providers/effort_fallback.rs:24-37`).
   - The response removes every form of the effort parameter, so a rejected `xhigh` also takes away `high`.
4. **Routine use erases what was learned.** Any successful discovery clears saved rejections for every connection on that server (`model_cache.rs:301`), and saving or activating a connection runs discovery in the background.
5. **A step down can turn reasoning off.**
   - When the chosen level isn't offered, the next lower level is picked by rank, and `none`/`off` rank lowest (`effort.rs:30-41`, `:115-127`).
   - So High on a model offering `off, on` resolves to `off`, because `on` has no rank, and Low on `none, medium` resolves to `none`.
   - The user asked for reasoning, and Uncaged explicitly turns it off.

## Who is responsible for what

- **The client** sends reasoning back:
  - in the field the model expects;
  - unmodified, and byte-identical where it is signed;
  - in order;
  - without mixing in another model's reasoning.

  It also keeps that history intact when it retries.
- **The server** passes that field through.
- **The gray area.** `reasoning_content` is a vendor extension, not part of OpenAI's Chat Completions schema. Still, a server that offers a model with tool calling should keep that model's reasoning contract, and silently dropping the field is a server bug.
- **What the client can't do.** It can't detect a silent drop. Omitting the reasoning on purpose leaves the model with the same missing context, so the client has no fix to offer beyond making it visible and switchable.

## Evidence: other open-source agents

| | opencode (`ad5336e`) | oh-my-pi (`91bd9df8`) | Uncaged today |
|---|---|---|---|
| Sends reasoning back | Always, in the field it arrived in. Per-model and per-provider `compatibility.reasoningField` / `requireReasoning` (`packages/ai/src/protocols/openai-chat.ts:436-497`) | Wherever a per-model compatibility flag says so. The flags are derived from host and model-ID rules (`packages/catalog/src/compat/resolve.ts:556-568`) and rule files (`compat/rules/**.kdl`) | Always (#82) |
| Effort for DeepSeek and Kimi | Sent. DeepSeek has its own adapter (`packages/core/src/variant.ts:132-139`) | Sent. Sending reasoning back is treated as a compatibility requirement | Withheld until a check is recorded by hand |
| Gate | None | Only for *unclassified* models on servers that report no capabilities. Levels are offered, start off, and the user opts in (`resolve.ts:1188-1232`) | Withholds *known* families, with no opt-in |
| Effort rejected | (none found) | Retried without it or remapped, remembered per endpoint and model, in memory | Retried without it, saved until any discovery |
| Sent-back reasoning rejected | Anthropic and Bedrock signature handling only | Anthropic: two-step retry. `reasoning_content`: no retry | Retried without it, in memory |

## Goals

1. Uncaged sends the resolved level in the outgoing request unless the user turned effort off for that model, the connection never sends effort, or the server confirmed it rejects it. Whether a router (OpenRouter's default routing, for example) honors the parameter is outside Uncaged's control.
2. A retry for an error that names what it rejects never removes more of the request than that. A tool history that works is never stripped to work around an effort problem: when the error names nothing, reasoning is left out only after leaving out effort alone has failed.
3. Everything Uncaged stops sending is visible in the editor, is limited to one model and one rejected item, and can be undone.
4. A confirmed rejection is paid for once: it's remembered across restarts, and routine use doesn't clear it. Behind a router, where the next request may reach a different upstream, it's remembered for the app session (invariant 12a).
5. With the level at Default, and given the same history and no applicable switch or rejection, requests are byte-for-byte what they are today.

## Non-goals

1. Per-model level *configuration*, a per-model chosen level, or a models.dev catalog. Those belong to a separate spec on models.dev-backed connections. Making the levels Uncaged offers independent of model names *is* in scope here (invariants 1a–1d).
2. Detecting silent drops by a server.
3. A built-in exception list of models or servers. It's deferred until a case is reproducible *and* has a demonstrated workaround. See Follow-ups.
4. CLI agents. They run their own loop and keep their own effort options (#79).

## Behavior

### Which levels are offered

The rule throughout: **when two model IDs have the same endpoint and the same capabilities, renaming the model doesn't change what the user can do.**

1a. **Sources of levels, in order:**
   1. the connection's manual **Effort levels** field;
   2. the levels the server explicitly reports for the model;
   3. a built-in table entry for a documented vocabulary (invariant 1b);
   4. otherwise, a **default set: Low, Medium, High**.

   A model with unknown support is offered its preset's set (or the default set), and is never offered nothing.
1b. **One fallback set per preset, whatever the ID.**
   - When the server reports nothing, every model on a preset gets that preset's single fallback set. There are no entries keyed on ID prefixes, whether they add levels or remove them. So `gpt-5-example` and `acme-x1` on the `openai` preset offer exactly the same menu.
   - A preset's set is its documented vocabulary, the same for every ID:
     - `openai`: **Off, Minimal, Low, Medium, High, XHigh** (`none` to `xhigh`). That's the union Uncaged already offers across OpenAI model names, so no saved choice is lost on upgrade (invariant 20a).
     - Anthropic wire: `low` to `max`, as today.
     - Every other preset, and generic OpenAI-compatible connections: the default set.
   - A value a model doesn't take is learned from its first rejection (invariant 7), and a model that doesn't take effort at all from its first field rejection (invariant 8). Neither is predicted from the name.
1c. **Missing metadata isn't a report.** When the server gives no capability information for a model, support is unknown, and the model gets its preset's set. When the server does give capability information, and it says the model has no reasoning control, the model is offered no levels. The manual field still overrides it.
   - What counts is the specific reasoning field, not the presence of other metadata. For example, an LM Studio model that lists vision and tool capabilities but no `capabilities.reasoning` is unknown, as today (LM Studio added that field in 0.4.8). An explicitly empty list of options means no levels.
1d. **A level that asks for reasoning never turns it off.**
   - **Off** (`none`/`off`) is sent only when the user chose **Off**.
   - When the chosen level isn't offered, or is rejected, the step down goes only to lower levels that still ask for reasoning.
   - Where a model's only reasoning control is on/off (e.g. levels `off, on`), any level other than **Off** is sent as its `on` value.
   - When no suitable level remains, no effort is sent.
   - A chosen level that is offered is sent as it is. Low stays Low where Low is offered.

### Sending effort

1. On the HTTP wires, the resolved level is sent to every model in the connection's send style. No model family or ID decides whether it is sent. The only exceptions, in this order:
   1. the connection's send style is **Never send**, which always wins for effort;
   2. the user turned effort **Off** for this model (invariant 15);
   3. a confirmed rejection applies to this model and level (invariants 7–9).
2. **Default** sends no effort or thinking parameter.
3. On the Anthropic wire, each model has an ordered list of request shapes, as in #77: adaptive thinking, a thinking budget, or `output_config.effort`. The model's first shape is tried first, and no shape needs a recorded check. If that shape is rejected, the next one is tried (invariants 8–9).
   - **Known capabilities.** When discovery reported how the model thinks, the shapes follow that report, as in #77. Partial reports are kept: thinking types reported without effort information still decide the shapes.
   - **Unknown capabilities.** With no report, every model ID is treated the same way, whether or not it contains `claude`.
     - Adaptive thinking is tried first. It sends three fields in two objects: `thinking.type = adaptive`, `thinking.display`, and `output_config.effort`.
     - **What comes next depends on what was rejected.** A field the server doesn't know and a value it refuses mean different things:

       | The server says | Uncaged learns | Next attempt |
       |---|---|---|
       | `thinking` is an unknown or extra field | the `thinking` field is rejected | `output_config.effort` alone |
       | the thinking type sent isn't supported, or `thinking.type` must be `enabled` or `disabled` | only that shape is rejected; the level and the other shapes stay eligible | `output_config.effort`, then a budget |
       | `output_config` or `output_config.effort` is unsupported | that field is rejected | a thinking budget |
       | `thinking.display` is unsupported | that field alone is rejected; nothing about adaptive thinking | adaptive thinking without `display` |
       | `max_tokens` must exceed `thinking.budget_tokens` | nothing (a constraint between values, invariant 9) | unnamed trial |

     - So a proxy that takes only `output_config.effort` keeps receiving the level, as it does today, and a budget-only model gets its budget.
     - **Off** is sent as `thinking.type = disabled`.
   - Rejected shapes are recorded, so later turns start from the shape that works, within the normal retry limit (invariant 6a).
   - **Off**'s disabled shape can be recorded as rejected like any other shape.

### Sending reasoning back

4. Reasoning a model returns is sent back on later requests of the same tool loop, in the field it arrived in. This is unchanged from #82. The exceptions are:
   - the user turned it **Off** for this model;
   - a confirmed server rejection applies (invariant 11);
   - it was dropped for the current conversation (invariant 10).
5. Effort and reasoning are independent. Turning one off never turns the other off.

### Retrying a rejected request

6. **How an error is classified.** An error response is a 400 or 422, or an error that arrives inside a stream before any output (invariant 6c). Uncaged reads it against what the request actually sent. Structured details come first: a field path such as OpenAI's `error.param`, or a validation entry's `loc` and `type`. The message text is only a fallback. Each error falls into one class:
   - **Invalid value.** The error names the field that carries the effort level (`reasoning_effort`, `reasoning.effort` or `output_config.effort`) *and* the value Uncaged sent, or gives a validation reason meaning "not one of the allowed values" for that field. The value is what was rejected (e.g. `reasoning_effort` = `xhigh`). A refused value in `thinking.type` isn't a level: it rejects the shape that sent it (invariant 9).
   - **Unsupported field.** The error names a field Uncaged sent, with a reason such as unknown, unrecognized, extra or not permitted. That exact field is what was rejected. Fields are recorded by path, e.g. `reasoning_effort`, `reasoning.effort`, `messages[].reasoning_content`, `messages[].reasoning` or `messages[].reasoning_details`.
   - **Missing required field.** The error says something Uncaged *didn't* send is required. Nothing Uncaged sent is blamed, and nothing is recorded.
     - **Missing reasoning in the history.** If a Chat Completions server explicitly requires `reasoning_content`, Uncaged retries once with an empty string for each missing assistant field, keeping effort unchanged. Withheld fields stay withheld. When no such repair is possible and effort was sent, the one retry omits effort instead. This counts toward the two retries in invariant 6a and records no rejection. On failure or when neither change is available, the error explains that earlier turns lack required reasoning and suggests a new conversation or a model without thinking mode.
   - **Signature or binding** (Anthropic). A thinking block's signature or conversation binding was refused. The replayed blocks of that request are what was rejected (invariant 10).
   - **About the whole request.** The context is too long, or a content policy refused it. It's shown, with no retry.
   - **Unnamed.** Nothing above matches.

   **The order classes are checked in.** The first match wins:
   1. signature or binding;
   2. about the whole request;
   3. missing required field;
   4. a constraint between values (invariant 9), which counts as unnamed;
   5. invalid value, or a rejected Anthropic shape;
   6. unsupported field;
   7. names something not sent;
   8. unnamed.

   The first two are checked before any field details the error carries. So "Invalid \`signature\` in \`thinking\` block" is a signature error, never a rejected `thinking` field, even though `thinking` is also part of the effort shape, and even if a proxy adds `thinking` as the error's field. An unsupported field also needs a reason next to the name (unknown, unrecognized, unsupported, extra, not permitted); "invalid" alone isn't one.

   **Matching names in the message text.** Rejections are stored under the field's full path, e.g. `messages[].reasoning_content`. When an error gives only a field name in its message text (e.g. "Unrecognized request argument supplied: reasoning_content"), the name is matched against the *aliases* of every field the request actually carried.
   - Each sent field's aliases are its full path and its last segment (except a generic segment such as `type`).
   - A top-level object that the effort shape added (`reasoning`, `thinking`, `output_config`) is also an alias, for the whole object. A rejection of the object covers every field under it.
   - The error is classified only when exactly one sent field matches. If the name matches more than one, the error is unnamed. For example, `reasoning` is ambiguous when both `reasoning.effort` (alias `reasoning`) and `messages[].reasoning` (last segment `reasoning`) were sent.
   - **An alias counts only where the text uses it as a field name.** That means quoted or backticked, written as the full path, or after a label such as "argument", "parameter", "field" or "supplied:".
     - An ordinary English word in a sentence doesn't count. In "reasoning_effort is only supported on reasoning models", the first word names a field and the second describes the model.
     - When a more specific identifier that was sent (e.g. `reasoning_effort`) matches, a shorter alias inside it, or nearby, doesn't add a second match.
     - Prose such as "does not support reasoning effort" names no field, so it's unnamed. Its first trial removes effort and keeps the reasoning.

   An error that names something Uncaged didn't send, or a validation problem unrelated to effort or reasoning, changes nothing. The error is shown, and nothing is recorded.

   **Which errors are eligible.** Only an HTTP 400 or 422, or an in-stream error that is the same kind of validation failure, gets classified and retried. That means an in-stream error with code 400 or 422, or of type `invalid_request_error`.

   Rate limits (429), server and gateway errors (5xx), overloads, and in-stream errors with those codes are shown as they are today. They never lead to a retry with effort or history removed, even when they arrive inside an HTTP 200 stream before any output.
6a. **Retries.**
   - At most two retries run per request.
   - Each change justified by a *classified* error is carried into every later retry of that request. For example, if effort is rejected and then the reasoning field is rejected on the retry, the third request removes both.
   - An **unnamed** error leads to trial retries, each built from the original request plus the changes justified so far. The first trial removes effort and keeps the reasoning; the next removes both. That keeps today's recovery for a server that rejects effort and reasoning with the same generic error.
   - A retry whose body would be identical to one already sent is skipped.
6b. **What gets recorded.** Only classified rejections are recorded, each one once the request carrying its change has succeeded (invariant 6c). An unnamed error is never recorded as something the model can't take. A trial that works only helps the current request.
6c. **What "succeeds" means.** A request succeeds only when its response stream completes normally on that wire:
   - **OpenAI-compatible:** a `finish_reason` other than `"error"`, no error event, and the stream ending normally or with `[DONE]`. A stream that ends (or sends `[DONE]`) without any `finish_reason` still ends the turn as it does today, but it doesn't count as success for recording: nothing is saved from it.
   - **Anthropic:** a `message_stop` event. A stream that ends without one, e.g. cut off by the connection, is a failure.

   OpenRouter, for example, can answer HTTP 200 and then report an error inside the stream.
   - An error inside the stream after HTTP 200, or a stream cut short, is a failed request. It's shown as an error.
   - Retries only happen before any text, reasoning or tool call has been passed on. Once output has started, an error ends the turn visibly with no automatic retry, and nothing is recorded.
7. **A rejected level value.**
   - The request is retried at the next lower level the model offers that still asks for reasoning (invariant 1d), or with no effort when there's none.
   - **The last retry is kept for leaving effort out.** If the request is down to its final retry and the failure before it was a value rejection, that retry leaves effort out and keeps the reasoning, instead of trying another value. So a turn never fails just because it ran out of retries while stepping down.
   - Only the values the server actually rejected are recorded. Other levels stay selectable, and the effective level is marked as adjusted (GH46 invariant 9). Later turns start from the highest level not yet rejected, so the remaining levels are tried over the next turns.
8. **A rejected effort field.**
   - The field is recorded as rejected for that model and send style, by path. The request is retried without it, keeping the reasoning.
   - It rules out only the request shapes that send that field, or a field under it. For example, on the Anthropic wire a rejected `output_config.effort` rules out adaptive thinking and `output_config.effort` alone (both send it); a thinking budget, or the disabled shape for **Off**, can still be tried. A rejected `thinking` rules out adaptive, budget and disabled, leaving `output_config.effort` alone.
   - An optional field is dropped instead of ruling out its shape. A rejected `thinking.display` means adaptive thinking is sent without it.
   - Effort as a whole stops being sent only when no shape for the level is left. On Chat Completions there is one shape, so a rejected `reasoning_effort` means no effort.
9. **A rejected Anthropic shape.**
   - A shape is recorded as rejected only when the error explicitly refuses the thinking type it sent (adaptive, enabled or disabled) for the model, even without a field path: it's **unsupported**, or a validation error says `thinking.type` isn't one of the allowed values.
   - The validation reason decides between a shape and a field. A refused *value* in `thinking.type` rejects that shape only. An unknown or extra `thinking` (or `thinking.type`) field is a field rejection (invariant 8).
   - An error about a *constraint between values* doesn't count. For example, "`max_tokens` must be greater than `thinking.budget_tokens`" doesn't show that a different budget would fail. It's retried as an unnamed error, and nothing is recorded. A retry that drops a thinking budget puts the configured `max_tokens` back.
   - The request is retried with the next shape for the current level (e.g. `output_config.effort` after adaptive thinking), or without effort when the current level has no shape left. Only that shape is recorded.
   - A shape rejection never becomes a model-wide effort rejection. Whether a level can still be sent is worked out from its own shapes. For example, if the **Off** level's only shape (`thinking.type = disabled`) is rejected, **High** still goes out through adaptive thinking.
10. **Reasoning history rejected within one conversation.**
    - On a signature or binding error, the retry leaves out the rejected thinking blocks:
      - where the error identifies the first invalid block, that block and every later replayed block in the request;
      - otherwise, every replayed block in the request.

      Earlier blocks in the request are kept.
    - Those blocks are counted as rejected only once the retry completes (invariant 6c). Then they stay out of every later request in that conversation. If the retry fails, the conversation's state is unchanged.
    - Thinking blocks produced after the error are sent back normally.
    - Nothing is saved to disk, and other conversations are unaffected.
    - If the app restarts, the old blocks are sent once more, and the same recovery happens again.
11. **A reasoning field the server doesn't support.**
    - When the error classifies a reasoning field as unsupported (invariant 6) and the request without it succeeds, that exact field is recorded for that model.
    - Later requests leave out that field only. Other reasoning fields, e.g. `reasoning_details` when `messages[].reasoning` was rejected, are still sent.
    - Chat Completions replays `reasoning_content` alongside accepted `reasoning_details`. Structured details replace the `reasoning` summary. If the server rejects details, only the original accepted text field goes back. When both text fields arrive, `reasoning_content` takes priority regardless of chunk order. Display text derived from details never supplies replay text.
    - When at least one assistant message replays `reasoning_content` for the same wire, endpoint and model, missing fields on assistant tool calls become empty strings. With tools enabled this applies to all assistant messages, including final replies. This can change earlier serialized messages when the first evidence appears or a field is rejected. Stored history stays unchanged.

### Remembering rejections

12. **What a rejection is tied to.** A saved rejection is identified by:
    - the endpoint, normalized;
    - the wire;
    - the send style, for effort;
    - the exact model ID;
    - what was rejected: an effort field by path, one value of an effort field, one Anthropic shape, or one reasoning field by path.

    Recording, looking up and clearing all use that same identity. A rejection never affects another model, another endpoint, another send style, or a different rejected item.
12a. **Behind a router, a rejection lasts for the app session.** A router such as OpenRouter or LiteLLM can send the next request for the same model to a different upstream provider, one that accepts what the last one rejected. So a rejection is kept only until the app quits when any of these hold:
    - the connection is the OpenRouter preset or points at an OpenRouter host;
    - discovery recognized the server as LiteLLM;
    - the error says which upstream produced it. It has the same identity, note and **Try again**, and its note says it's for this session.
13. **Only two actions clear a saved rejection:**
    - the user pressing **Refresh models**;
    - **Try again** on that rejection.

    Background discovery keeps it, including discovery after saving or activating a connection, and the discovery the picker starts when opened on a connection that has none yet. Only the **Refresh models** button in the editor counts as a refresh. Repointing a connection to a new endpoint doesn't carry the old endpoint's rejections over, because the identity no longer matches.

    Rejections don't expire. A timer would keep re-sending requests that fail on servers that haven't changed. The editor shows when each rejection happened, so after a server upgrade the user can Try again that one item.
14. **Showing a rejection.** The editor names each saved rejection for the selected model and offers **Try again**, for example:
    - "This server rejected the XHigh level for this model on Dec 1. High is sent instead. [Try again]"
    - "This server doesn't accept this model's reasoning being sent back (rejected Dec 1). Requests go out without it. [Try again]"

    **Try again** clears that one record. The next request sends it again, without the connection being saved again.
14a. **Requests always see the current state.** Each request is built from the connection's saved choice, the current model's levels in order, the user's per-model controls, and the saved rejections as they stand at that moment. So Try again, a recorded rejection, or a changed control takes effect on the next request.
14b. **Suggesting Don't send after repeated unnamed errors.**
    - Sometimes a turn completes only after a trial retry that left out effort, following an unnamed error. When that has happened on two *separate completed turns* for the same endpoint, wire, send style and model, with the same omission, a note appears for that model. For example: "Two recent turns succeeded after retrying without the effort parameter. [Don't send an effort parameter]"
    - The same applies to reasoning, offering **Don't send reasoning back**. The send style isn't part of the match for reasoning.
    - The note always appears in the editor's effort section. It also appears in the picker's effort menu whenever that menu is shown. When it isn't, e.g. with **Never send**, the note is in the editor only.
    - The count is kept for this app session only. Two retries within one turn count once.
    - A turn counts only when its trial itself left out that one item. A trial that left out both effort and reasoning counts toward neither note, and so does the retry for missing reasoning in the history (invariant 6). Something already left out because of a named rejection doesn't count either way, since it's recorded and stays out. So if reasoning was rejected by name, and the turn then succeeded only once a trial left out effort, it counts toward the effort note.
    - Nothing is saved to the rejection records. The user decides.

### User control

15. **The controls.**
    - The editor's effort section has one **model selector**. It defaults to the connection's active model and lists the configured models and the discovered IDs, including those without a Model row.
    - Picking a model there only *inspects* that model: its levels, notes and controls. It doesn't change which model requests use.
    - The connection-wide effort choice stays visibly separate from the per-model controls below it. Its dropdown always shows the levels of the connection's active model. Inspecting another model never changes that dropdown's items, its selection, or the saved choice.
    - For that model there are two controls, **Send effort** and **Send reasoning back**. Each is **Auto** (the default: send, subject to saved rejections) or **Don't send**.
    - The wording is deliberately not "Off", because **Off** is already an effort level. It sends an explicit "thinking disabled" where the model supports that.
    - They are stored on the connection, per model ID.
16. **Order of precedence for effort**, from first to last: the connection's **Never send**, the user's **Don't send**, a saved rejection, then sending. For reasoning, the user's **Don't send**, a saved rejection, the current conversation's rejected blocks, then sending. Setting **Don't send** back to **Auto** doesn't clear saved rejections; only **Try again** does.

### Picker and editor

17. The picker shows the effort menu whenever the current model has levels and the connection isn't **Never send**.
    - Choosing a level never hides the menu.
    - The menu has a **Don't send an effort parameter** item for the current model. While it's set, the menu stays reachable and shows that state, and choosing **Send effort (Auto)** restores the saved level.
18. The editor no longer shows the "Not sent to this model yet …" note. Its note reports only what actually applies under invariant 16.
18a. The picker's "doesn't support effort" badge on a model appears only when no level can be sent to that model under the connection's send style. A rejected value (e.g. XHigh), a rejected shape, or a rejected reasoning field never earns the badge.

### Upgrading and robustness

19. Saved connections load unchanged. A missing control counts as **Auto**.
20. **The visible change on upgrade.** A model that was held back with a saved level other than Default starts receiving that level.
    - There's no notice when it's first sent. The user already chose the level, and the picker's label shows the level in effect.
    - **Claude on the Anthropic wire changes the most.** Today a Claude model with a non-Default level gets `output_config.effort` alone, and a budget-only model that doesn't take it, such as Haiku 4.5, gets nothing. After this change each gets its first shape (invariant 3): adaptive thinking, or a thinking budget. That means thinking tokens on the bill, and signed thinking blocks sent back in tool loops. The system prompt carries the working directory and git branch, so a refused block (invariant 10) may be more common than on other wires. A pre-merge check measures this (tech spec). Until it shows at most 1 retry in 20 tool requests, these shapes stay behind one switch that starts off, and Claude on the Anthropic wire keeps today's `output_config.effort` alone; budget-only models keep getting nothing. If the rate is higher, the switch stays off and the shapes move to a follow-up.
    - The release notes say explicitly that an existing non-Default choice may now take effect, and that Claude models now think at that level, and point to **Don't send an effort parameter**.
20a. **Levels that came from a name.** The `openai` and `xai` prefix entries go away (invariant 1b). No saved choice is lost:
    - every level an `openai` name used to add (`none`, `minimal`, `xhigh`) is in the preset's set, so a saved Off, Minimal or XHigh reaches the first request unchanged, even when discovery returns only IDs;
    - every `xai` name entry was a subset of Low, Medium, High.
    - What changes: models that used to offer fewer levels (e.g. `gpt-4o`, `grok-4`) now offer the preset's set. Default still sends nothing; a chosen level the model can't take is learned from the first rejection.
21. **Old saved effort rejections are discarded once, on upgrade.** Today's list of model names per server isn't reliable: it was saved before the retry was known to work, copied to every connection on the same server, and doesn't record a send style. Cached discovery data (model lists and levels) is kept. Real rejections are learned again under the new rules on the next request. Downgrading to an earlier version drops the new rejections the same way.
22. Hand-edited invalid control values are ignored with a warning, and the connection keeps working.
23. **An older or hand-edited `engine.json` keeps its level.** A config written by an earlier version, or by hand, may carry `"effort": "high"` without the new choice field. It sends that level from the first request after upgrading, before any discovery or a visit to Settings, until the app writes a new config.
    - This holds even when the file already lists the model's levels (written by the new version, then hand-edited). Those levels are used to resolve it; an explicitly empty list still means no levels.
    - When the file has both, the new choice field wins, and the config's doc comment names it as the field to edit.
    - Rejections are tied to the endpoint in the config's actual base URL, so editing the URL by hand never leaves a stale identity behind.

## Success criteria

0. **Renaming a model changes nothing.** This is the main check.
   - **Setup.** One fake endpoint serves the same model under two IDs with identical capabilities: one familiar-looking (e.g. `gpt-5-example`, `grok-4-fast`, `claude-x`) and one opaque (e.g. `acme-x1`).
   - **For each ID,** High is selected through the normal picker path.
   - **Both IDs:**
     - offer the same choices, comparing the whole menu, not just whether High is present;
     - send the same request shape;
     - send back the same reasoning on the next tool turn.
   - **Default is unchanged for both.**
   - **It runs on three setups:**
     - a named Chat Completions preset (`openai` or `xai`) with discovery returning only IDs;
     - a generic OpenAI-compatible connection;
     - the Anthropic wire without capability metadata.
1. **An unfamiliar model ID.** Discovery returns only an opaque ID (no `deepseek`, `kimi` or `claude` in it). Choosing High in the picker puts the effort field on the outgoing request, and the next tool turn sends back the reasoning returned by the previous one.
1a. **Levels without metadata.**
   - On the `openai` and `xai` presets, with ID-only discovery, models whose IDs start `gpt-4` or `grok-4` offer at least Low, Medium and High.
   - A model whose server reports capabilities without any reasoning control offers no levels, unless the manual field is filled.
   - An LM Studio model listing other capabilities but no `capabilities.reasoning` offers the default set, as today.
1b. **No step down into Off.**
   - High on a model offering `off, on` sends `on`.
   - Low on `none, low, medium, high` sends `low`.
   - With `low` rejected on that model, a chosen Low sends no effort, not `none`.
2. **Effort rejected, history required.** A mock rejects the effort parameter and also requires `reasoning_content` in tool history.
   - It succeeds on the second request, with the history intact.
   - Only an effort rejection is recorded.
3. **A value rejected.** A mock rejects `xhigh` only. The turn succeeds at `high`, only `xhigh` is recorded, and `high` stays selectable.
4. **An Anthropic shape rejected.** A mock rejects adaptive thinking and accepts `output_config.effort`. The turn succeeds with `output_config.effort`, and only the adaptive shape is recorded.
5. **A conversation-scoped error.** Three turns run in one conversation, and the second one hits a binding error.
   - The rejected blocks stay out of turn 3.
   - Thinking blocks produced in turns 2 and 3 are sent back.
   - A second conversation on the same model sends all of its reasoning back.
5a. **Two classified rejections.** The server rejects `reasoning_effort` by name, then rejects `messages[].reasoning_content` by name on the retry.
   - The third request removes both and succeeds.
   - Both are recorded.
5b. **An error inside the stream.** A 400 is followed by a retry that gets HTTP 200 and then an error in the stream.
   - The turn shows an error.
   - The saved rejections are unchanged.
   - A failure after output or a tool call has started is never retried automatically.
5c. **Classification.**
   - A 400 and a 422 that name `reasoning_effort` with the value `xhigh` are both recorded as a rejected value, not a rejected field.
   - A 422 for an unrelated field, and one saying a required field is missing, leave the saved rejections untouched.
5d. **The real connection path.**
   - The connection has manual levels `medium, xhigh`, a chosen level of XHigh, and a server that rejects `xhigh`.
   - The request goes out at `medium`, and only `xhigh` is recorded.
   - After Try again, the next request sends `xhigh` again, without the connection being saved again.
5e. **Errors that aren't eligible.**
   - A 400 is followed by a retry that gets HTTP 200 and then an in-stream 429 before any output. The turn shows the 429, nothing more is retried, and the saved rejections are unchanged.
   - An Anthropic retry whose stream ends without `message_stop` is treated the same way.
5f. **One shape can't disable another level.** A mock rejects `thinking.type = disabled`. With **Off** chosen, the turn succeeds without it and only that shape is recorded. Switching to **High** then sends adaptive thinking.
5g. **Partial binding recovery.**
   - The request carries three old thinking blocks, and the binding error names the second.
   - The first recovery attempt fails. The conversation's state is unchanged.
   - When a later recovery succeeds, the first block is kept, and the second and third are left out of later turns.
5h. **Suggesting Don't send.**
   - Two completed turns, each succeeding only after the effort trial retry, show the suggestion.
   - Two trials within one turn don't.
   - A turn where reasoning was rejected by name, and then only the effort trial succeeded, counts toward the effort note only.
   - The suggestion never appears in the saved rejections.
5i. **An old or hand-edited `engine.json`.**
   - A config holding only `"effort": "high"` sends `high` on the first request after upgrading.
   - A hand-edited `"effort": "high"` next to a populated level list, with no choice field, sends `high`.
   - A file whose choice field and `effort` disagree sends the choice field's level.
5j. **A budget constraint isn't a rejection.**
   - On a budget-only Claude model, a mock rejects High's budget with "`max_tokens` must be greater than `thinking.budget_tokens`" and accepts Low's.
   - The High turn completes on retry, with the configured `max_tokens` put back, and nothing is recorded.
   - Low still sends its budget.
5k. **Field names in message text.**
   - The existing fixtures still recover in one retry and are recorded under the full path:
     - "Unrecognized request argument supplied: reasoning_content" maps to `messages[].reasoning_content`;
     - "… supplied: reasoning_effort" maps to `reasoning_effort`.
   - "… supplied: reasoning":
     - maps to `reasoning.effort` (through its `reasoning` alias) when only the effort object was sent;
     - maps to `messages[].reasoning` when only that was sent;
     - is unnamed when both were sent.
5l. **Running out of levels.**
   - The connection offers `xhigh, high, medium, low`, and the server accepts only `low` or no effort.
   - Starting at XHigh, the turn sends `xhigh`, then `high`, then no effort, keeping the reasoning. It completes, and only `xhigh` and `high` are recorded.
   - The next turn sends `medium`, then `low`. It completes, and `medium` is recorded.
5m. **A stream with no finish reason.** After a classified rejection, the retry's stream sends only `[DONE]`. The turn ends as it does today, and nothing is recorded.
5n. **Prose isn't a field name.** Both `reasoning_effort` and `messages[].reasoning` were sent.
   - "reasoning_effort is only supported on reasoning models" is an effort-field rejection. The reasoning is kept.
   - "This model does not support reasoning effort" is unnamed. The trial removes effort and keeps the reasoning, and nothing is recorded.
5o. **An Anthropic field rules out only its shapes.**
   - A model without capability metadata rejects `output_config.effort` by name.
   - The retry sends `thinking: {type: "enabled", budget_tokens}` and succeeds.
   - Only `output_config.effort` is recorded, and **Off** can still send the disabled shape.
5p. **Anthropic without capability metadata.** Opaque and `claude-…` IDs behave identically in each case.
   - A proxy that rejects `thinking` and accepts `output_config.effort`: adaptive is tried, then `output_config.effort` alone, which succeeds. High keeps reaching the proxy on later turns.
   - A budget-only model that rejects `output_config.effort`: adaptive is tried, then a thinking budget, which succeeds.
   - **Off** sends `thinking.type = disabled`.
   - A discovery report that lists thinking types but no effort information still decides the shapes.
   - Each of these errors leads to the next attempt in invariant 3's table, within the retry limit: "Unrecognized request argument supplied: thinking"; a 422 `extra_forbidden` at `["body", "thinking"]`; "`thinking.type`: Input should be 'enabled' or 'disabled'" (a shape rejection, never a step down in level); `output_config` unsupported; `thinking.display` unsupported (adaptive retried without `display`).
5q. **Rejected details fall back to received text.**
   - A turn streamed both `reasoning_content` and `reasoning_details`, and the server rejects `messages[].reasoning_details`.
   - The retry sends that block's original `reasoning_content` and succeeds.
   - A details-only block supplies no text. The assistant message can still receive an empty string under invariant 11.
5r. **Opening the picker keeps rejections.** A rejection is saved, and the picker is then opened on a connection whose discovery hasn't completed. The rejection is still there. Only the editor's **Refresh models** clears it.
5s. **Editor and badge.**
   - Inspecting another model in the editor leaves the connection-wide Effort dropdown's items, selection and saved choice unchanged.
   - A model with only `xhigh` rejected shows no "doesn't support effort" badge in the picker.
5t. **Saved OpenAI levels survive.** On the `openai` preset with ID-only discovery, a saved Off, Minimal and XHigh each reach the first request unchanged (`none`, `minimal`, `xhigh`).
5u. **Signature errors aren't field rejections.**
   - Adaptive thinking and replayed blocks are sent, and the server answers "Invalid \`signature\` in \`thinking\` block".
   - The retry leaves out the replayed blocks and keeps adaptive thinking. Nothing about `thinking` is recorded, and the next turn still sends adaptive thinking.
   - "\`max_tokens\` must be greater than \`thinking.budget_tokens\`" is never recorded as a rejected field either.
5v. **Missing reasoning in the history isn't a dead end.**
   - The history has a tool call without reasoning, effort is sent, and the server answers "reasoning_content is missing in assistant tool call message".
   - With or without effort, the retry adds an empty `reasoning_content` to missing assistant messages and preserves the rest of the request. Nothing is recorded and no suggestion is counted.
   - If every assistant message already has the field or it is withheld, retry once without effort when present. Otherwise show the history note.
5w. **A generic error for both.**
   - A server rejects any request carrying effort or reasoning with a 400 that names nothing.
   - The third request carries neither and succeeds, as today. Nothing is recorded, and neither Don't send note is counted.
   - A "context length exceeded" 400 is shown, with no retry.
5x. **Behind a router.**
   - On an OpenRouter connection (including the OpenRouter preset pointed at another host), a rejected effort field is left out of later requests in the same app session.
   - It isn't in the saved cache, and after a restart effort is sent again.
   - The same holds on a server discovery recognized as LiteLLM, even when its error doesn't name the upstream, and on any connection whose error names the upstream provider.
6. **Persistence.** After a confirmed rejection, the saved model cache is reloaded in a fresh process, with no state left in memory, and the first request already leaves the rejected item out. **Try again** brings it back.
7. **Survives discovery.**
   - Background discovery after a save keeps saved rejections.
   - Two connections to the same URL with different send styles keep separate effort rejections.
   - A connection repointed to a new URL starts clean.
8. With every connection at Default and no switches or rejections, request bodies match the current version on all wires.

## Open questions

None open. Settled during review:

1. **Repeated unnamed errors.** Never saved. Invariant 14b suggests **Don't send** after two completed turns.
2. **Where the controls live.** One model selector in the editor's effort section (invariant 15).
3. **Expiry.** None. Only Try again or an explicit Refresh models clears a rejection (invariant 13).
4. **Telling the user on first send.** Release notes and the picker's level label only (invariant 20).
5. **How broad a preset's fallback set is.** `openai` gets `none` to `xhigh` for every model; other presets and generic connections get Low/Medium/High; the Anthropic wire keeps `low` to `max` (invariant 1b). A narrower `openai` set would have turned a saved Off into Default, letting a model reason again after the user turned it off. Unsupported values cost one rejection per value per model (invariant 7).
6. **Rejections behind a router.** Kept for the app session rather than needing two confirmations (invariant 12a). This is simpler, and a restart sends the item again.
7. **Unnamed errors that hit both.** The last trial leaves out effort and reasoning together, keeping today's recovery (invariant 6a).

## Follow-ups

- **Clamping a thinking budget up front.** This needs discovery to record a model's output limit, which it doesn't today. Until then, a budget the server's `max_tokens` cap can't fit is handled by the unnamed trial (invariant 9).
- **A built-in exception list,** added only with a reproducible case and a demonstrated workaround. Omitting reasoning that a server drops anyway doesn't help the model, so a silent-drop report alone doesn't justify an entry.
