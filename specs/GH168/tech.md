# Tech spec: a model and effort for each conversation

Implements `product.md` in this folder. Numbers in parentheses are its behavior invariants. Line references are to `main` @ `1320075b`.

**"Connection" here is what the app will call a provider** (22b). The code keeps its names, `Connection`, `connections.json` and `connections.rs`, because older versions and scripts read the file. In the code, `providers/` holds the wire protocols.

Some paths are shortened below: `lib.rs`, `config.rs`, `connections.rs`, `model_cache.rs`, `reasoning.rs` and `providers/acp.rs` are in `crates/uncaged_engine/src/`. `uncaged.rs`, `terminal/…`, `settings_view/…` and `ai/…` are in `app/src/`.

## Context

### How a request gets its model today

1. `connections.json` holds the roster: `active_id` and the connections (`connections.rs:363`). Each connection has one `model` and one `effort` (`connections.rs:45`), plus `model_controls` and `model_limits` by model ID.
2. Every change to the roster goes through `modify`, which projects the active connection into `engine.json` (`connections.rs:848`). `config.rs` keeps that file, with `UNCAGED_*` overrides applied, in a global `ACTIVE` (`config.rs:288`).
3. The app builds a request and calls `run_if_active` (`ai/agent/api/impl.rs:144`). That reads the global config each time (`lib.rs:128`), and the turn runs with whatever it holds (`engine.rs:34`).

A turn with tools makes many requests, and each repeats step 3. Automatic retries do too: `ResponseStream` keeps its `RequestParams` (`ai/blocklist/controller/response_stream.rs:87`), but the config isn't part of them.

### What else assumes one active connection

**The engine**

| Where | What it does |
|---|---|
| `connections.rs:517`, `:848` | Every change to the roster rewrites `engine.json` from the active connection, or deletes it. It doesn't check who wrote the file |
| `connections.rs:628`, `:648` | A new usable connection, or connecting an existing one again, becomes active |
| `connections.rs:820` | Removing the active connection activates another |
| `connections.rs:411`, `:500` | Repairing duplicates can activate a survivor. Seeding makes a connection from `engine.json` active |
| `connections.rs:903`, `:915`, `:944` | `answering_connection`, `reproject_if_active` and `refresh_projection` |
| `lib.rs:111` | `is_active` is false without an active connection |

**The app**

| Where | What it does |
|---|---|
| `settings_view/ai_page.rs:1800`, `:1976` | Connecting, and **saving any edit**, activates the connection |
| `settings_view/ai_page.rs:1815`, `:6397`, `:6539` | **Use**, the "Active" badge, and "In use" in the gallery |
| `settings_view/ai_page.rs:1841` | "Set context window" opens the active connection, also when it's reached from a conversation's ring (`agent_input_footer/mod.rs:1298`, `workspace/view.rs:20086`) |
| `root_view.rs:1647`, `:1687`, `:1694` | Onboarding checks for an active connection, and activates |
| `crates/onboarding/src/slides/ai_access_slide.rs:319`, `:351` | Onboarding's own **Use** button and badge |
| `terminal/profile_model_selector.rs:242`, `:264`, `:528`, `:2161` | Footer button, effort menu, model menu, and their actions, which write to the roster |
| `terminal/profile_model_selector.rs:490` | Only the active connection's models are discovered when the menu opens |
| `ai/blocklist/agent_view/agent_input_footer/mod.rs:473`, `:849` | Context ring, from `uncaged::active_context()` (`uncaged.rs:1077`) |
| `terminal/view.rs:5461` | Context use in the conversation details |
| `ai/blocklist/agent_view/orchestration_pill_bar.rs:130` | Provider icon. `active_provider_icon` (`uncaged.rs:443`) caches one icon for the whole app |
| `terminal/input.rs:3495`, `terminal/input/models/view.rs:185` | `/model` opens Settings, and the inline selector refers to it |
| `settings/ai.rs:1189`, `settings/onboarding.rs:29`, `ai/request_usage_model.rs:125` | Depend on `engine_active()` |

### What already fits

- **Conversations have local state that's saved with them.** `provider_sessions` (#136) is held by the conversation (`ai/agent/conversation.rs:230`), passed through `RequestParams` (`ai/agent/api.rs:63`) to `RunOptions` (`lib.rs:103`), and saved in the JSON column `AgentConversationData` (`crates/persistence/src/model.rs:1067`). It never enters the request's metadata. The model choice can take the same path, with no database migration.
- **A conversation exists before its first message.** The agent view creates it on entry (`ai/blocklist/agent_view/controller.rs:767`), so a model picked first has a place to go.
- **Reasoning is replayed only to its origin**: the same wire, base URL and model (`reasoning.rs:41`). Switching models is safe for history (35).
- **Learned rejections** are keyed by endpoint and model, not by connection (GH100). They work unchanged.

### Warp's per-pane model preferences

`LLMPreferences` (`ai/llms.rs`) has a default per profile and an override per terminal view, and requests carry the result in `ModelConfig.base`. The local engine ignores it. See the first decision below.

### Bugs this has to fix

Found by reading the code. None has been reproduced.

- **CLI sessions survive a switch.** They're stored by conversation ID only (`providers/acp.rs:75`), and `run` doesn't compare the command (`:172`). After a switch from one CLI agent to another, the conversation keeps talking to the first. If the effort changed too, the second is started with the first one's session ID (`:190`).
- **Suggestions reach CLI sessions.** A background suggestion runs through the same provider. An agent that keeps its own history gets it as a message in the live session.
- **Connection IDs are reused.** `unique_id` takes the first free name (`connections.rs:383`). Remove `custom` and add another endpoint, and it's `custom` again. That's harmless while nothing refers to an ID for long, but conversations will.

## Decisions

### The choice belongs to the conversation, not to `LLMPreferences`

| | On the conversation | Through `LLMPreferences` |
|---|---|---|
| Key | Conversation | Terminal view: a pane showing another conversation would keep the old one's model |
| Saved | With the conversation | With the pane's snapshot |
| Model list | The roster and the model cache | Would need made-up `LLMInfo` entries for each connection, model and effort |
| Existing path | `provider_sessions` | Server model lists, routers and upgrade rules that don't apply here |

**On the conversation.** `LLMPreferences` stays as it is for the code that still reads it.

### The default is the active connection and its model

`active_id` and that connection's `model` already are one model on one connection. They become the default, with no new field:

- Existing files need no conversion (46).
- `engine.json` stays the projection of the default (48).
- An older version reads the same files and sees the same model (51).

The cost is that `Connection::model` means "the default model" on the default connection, and only "the model to suggest" on the others. Doc comments will say so. An explicit `default` field would be clearer, but the two would have to be kept in step for as long as older versions are supported.

## Proposed changes

**The rule behind all of this:** every request that carries a conversation's history has a destination that was fixed before the request was made, and can be checked. A missing, unreadable or changed destination stops the request. Nothing falls back to the default.

### 1. The choice (`connections.rs`, `lib.rs`)

```rust
/// What a conversation runs on.
pub struct ModelChoice {
    pub source: ModelSource,          // serves as the identity of the destination
    pub model: String,                // empty: a CLI agent's own default
    pub effort: Option<EffortChoice>, // None: the model's saved effort
}

pub enum ModelSource {
    /// A saved connection, by its `uid` (section 2).
    Connection { uid: String },
    /// A provider set up in `engine.json` or by `UNCAGED_PROVIDER`, that isn't the saved
    /// default. `destination` is a hash of the wire and the whole address, or of the
    /// command's arguments.
    External { destination: String },
}

/// `ProviderDefault` sends no effort. That differs from having picked none.
pub enum EffortChoice { ProviderDefault, Level(String) }

pub enum ChoiceError {
    EngineOff,
    NoConnections,
    NoDefault,
    ConnectionRemoved,
    ConnectionNotReady { label: String, missing: Missing }, // key, address, command
    SetupChanged,       // an external setup that's gone or points elsewhere
    RosterUnreadable,
    SetupUnreadable,
    NotChosen,          // messages, but no known model (47)
}

/// The choice a new conversation starts with.
pub fn default_choice() -> Result<ModelChoice, ChoiceError>;

/// The config `choice` runs with.
pub fn resolve(choice: &ModelChoice) -> Result<UncagedConfig, ChoiceError>;
```

**`resolve`**

1. Engine off: `EngineOff`. See the table in section 2.
2. `External`: the current external setup, if its fingerprint matches. The path counts, since one host can lead to several providers (`/team-a/v1`, `/team-b/v1`). A trailing slash doesn't. The conversation's model and effort are put into it. Otherwise `SetupChanged` (49a).
3. `Connection`: the connection with that `uid`, or an error. It never tries another (41).
4. Check that its access is complete. This is a new check of the key, address and command, without `model`: `usable()` also wants the connection's own `model` set (`connections.rs:164`), which says nothing about the one chosen here.
5. Build the config with `to_provider` on a copy of the connection, with `model` and `effort` replaced by the resolved ones.
6. Only if this is the default connection **and** the default model, and `engine.json` still runs it (`runs`, `connections.rs:887`), take over the values changed by hand there, as if they were that model's own: output limit, effort levels, effort style and controls, and the effort if the conversation has none of its own. The same function as PR #166 does this. Two connections with the same address, model and key both match `runs`, so the `uid` decides.

`resolve` reads the files when they've changed, not the copy in memory, so a second copy of Uncaged or a script is noticed at the next request.

**Room for sign-ins.** A subscription provider would be a connection whose key is a token that's renewed. The `uid` stays the same, keys are read for every request, and a choice never holds one (52), so conversations wouldn't notice a renewal. An expired sign-in would be one more `Missing` value.

**One function works out the effort**, for requests, `engine.json`, the footer and the limits: the conversation's, else the model's, else the connection's (29, 30). Levels are then stepped down as now (`effort::effective`). **Don't send** is applied last and wins (30a). For `ProviderDefault`, both `effort_choice` and `effort` have to be empty, because `RequestEffort::from_config` uses the second when the first is missing (`effort.rs:172`).

**Errors aren't retried.** `AIApiError::Other` counts as recoverable (`ai/api_error.rs:103`), so a removed connection would be tried again. `ChoiceError` gets its own variant that isn't.

`RunOptions` gains `choice`. From phase 3 it isn't optional, so no caller can leave it out and get the default. Until then `run_if_active` stays as it is.

### 2. The default and `engine.json` (`connections.rs`, `config.rs`)

`config::active()` returns `None` for a missing, disabled and unreadable file alike. It's replaced by a state that tells them apart:

| Setup | New conversations | Conversations with a choice |
|---|---|---|
| `"enabled": false`, no `UNCAGED_PROVIDER`, no `UNCAGED_ENABLED=1` | Engine off | Engine off |
| Valid `UNCAGED_PROVIDER` | That setup, `External`, even if a saved connection has the same address | Their own |
| Unknown `UNCAGED_PROVIDER`, or `acp` without a command | Ignored, as today. The rows for the file apply | Their own |
| `UNCAGED_ENABLED` set | Applied last, as today: `1`, `true`, `yes` and `on` turn the setup on, anything else turns the engine off | The same |
| The file describes the default | The default | Their own |
| The file describes something else | That setup, `External` | Their own |
| No file | The default from `connections.json`. Today the engine is off then | Their own |
| An unreadable file, no valid `UNCAGED_PROVIDER` | `SetupUnreadable`, as it might say `"enabled": false` | `SetupUnreadable` |
| `connections.json` unreadable | `External` if the file or variables give one, else `RosterUnreadable` | `External` works, others `RosterUnreadable` |

**When `engine.json` is written (48a).** `runs` compares the server or command, the model, the key and the headers. A file for which it matches the default is the default's file, also with other values changed by hand. Any other file is someone else's.

- A change to the default, or to its connection, updates the default's file. Removing that connection removes it, because the file contains that connection's key.
- Other changes to the roster no longer touch the file.
- Someone else's file is left alone, except when the user chooses a default.
- Before the file is replaced by another default, values changed by hand are saved as the old default model's own settings (50a).
- **The file is written first, then the roster**, under the roster's lock. If writing the file fails, nothing has changed, and the error is shown. If the roster can't be written after that, the old file is put back. If Uncaged is killed in between, the file already runs what the user chose, or is missing, and both are valid rows of the table above.

**Roster changes**

- **A connection gets a `uid` (43)**, a random value that's never reused. `id` stays as it is. Conversations refer to the `uid` only. Older versions don't know the field and drop it when they save, so a connection they changed or added can't pass for an earlier one: the next start gives every connection without a `uid` a new one, and conversations ask (47, 51). Two connections with the same `uid`, as after copying entries by hand, both get new ones.
- Seeding, repairing and assigning a `uid` happen in one step under the lock, and the saved roster is returned. `load_or_seed` seeds twice today (`connections.rs:531`), which would give two different values.
- **Servers without a key.** A connection made from a working `engine.json` without a key gets `needs_key: false`. The Anthropic preset sets it to true today (`connections.rs:1032`), so such a connection only works while it's the active one.
- **Settings that models inherit (28a).** New fields on `Connection`: `model_settings: BTreeMap<String, ModelSettings>`, `controls: ModelControls` and `context_window: Option<u32>`.

  ```rust
  /// What a model has instead of its connection's settings. `None` inherits.
  pub struct ModelSettings {
      pub effort: Option<EffortChoice>,     // `ProviderDefault` sends none
      pub effort_levels: Option<Vec<String>>,
      pub effort_style: Option<EffortStyle>,
      pub send_effort: Option<Control>,
      pub send_reasoning: Option<Control>,
      pub headers: StoredHeaders,           // added to the connection's
      pub shown: Option<bool>,              // Show in menu (21), not inherited
  }
  ```

  `model_limits` stays as it is. `model_controls` is still read, and written for older versions when a control is **Don't send**. In it, a missing entry and **Auto** are the same, which was fine without a provider setting. Now a model needs an explicit **Auto** to differ from a provider's **Don't send**, so `model_settings` holds it, and wins if both have a value.
- **One function, `settings_for(connection, model)`**, applies the order in 28a and returns the values with where each came from. `to_provider`, `engine.json`, the editors, the footer and the limits all use it, so none can disagree. A size known for the model wins over the connection's `context_window` (28c).
- **Headers (28d)** are merged there by normalized name, before the validation from #136, which then checks the result. Secrets on a model are bound to the connection's address like its own. `runs` compares the merged headers of the default model, and `engine.json` gets those too, since it holds one model.
- The new fields are read leniently, like `model_limits`, so one bad value can't make the whole file unreadable. A header that can't be read blocks requests for the models it applies to, as in #136, instead of being left out.
- `set_default(id, model)` replaces `set_active` and `set_model`, in one write.
- `add_configured` and `connect_or_focus` make a connection the default only when there's none (4, 5). `Added.active` becomes two values, `ready` and `is_default`: the app reads it today as "can run", and would tell people that a working connection can't.
- `remove` clears `active_id` (6), and so does repairing duplicates if it drops the active one.

**`is_active()`** decides whether AI features are on at all (`settings/ai.rs:1189`). From phase 3 it's: the engine isn't off, and there's an external setup or a connection with complete access. Otherwise the menu for choosing a model would disappear exactly when it's needed (44).

### 3. CLI agents (`providers/acp.rs`, `acp_config.rs`)

- **Session identity.** `AcpSession` records the choice's `source`, the command and how effort is sent. A different one ends the session. This is checked before the effort check that resumes a session, so an ID never reaches another agent (38). `providers::build` gets the `source` from `RunOptions`, because Claude Code's config carries no connection today (`connections.rs:340`).
- **Leaving.** `acp.rs` never hears about a turn on an HTTP model, so the engine's entry point ends the session of a conversation whose turn goes elsewhere. Suggestions never end one.
- **Key.** Sessions are kept by the app's conversation ID, passed in `RunOptions`. Today's key is the server token, or a new ID without one (`request_parse.rs:199`). Rewinding to the start clears the token, and the session would be lost but still running. Rewinding ends it.
- **Agent's own default.** Returning to it after an explicit model can't be sent to a live session. Today it's skipped, and noted as done (`:206`). The session is reopened instead: Claude Code resumes it, others start a new one, with the note from invariant 37.
- **A refused model (39a).** `select_model` returns one of three results: accepted, refused, or not supported by the agent. After a refusal the prompt isn't sent. Without support for switching, the agent runs with its own model, and the footer shows "Agent's own default". Today all three look the same (`:486`).
- **Reported models.** The agent's `model` option and `availableModels` are remembered with the model cache, so they're also known after a restart (39). Discovery skips CLI agents today (`models.rs:187`).
- **Levels per model.** What an agent advertises is kept by connection only (`acp_config.rs:194`), so two conversations with different models would overwrite each other's. It's kept by connection and model. The level to go back to is read after the model is selected, not before.
- **Suggestions.** `RunOptions` says that a request is a suggestion, and the engine then doesn't call a provider with `sends_conversation() == false` (15a). The request alone isn't enough: `is_passive_suggestion` (`tools.rs:236`) doesn't recognize the older `AutoCodeDiffQuery`, which goes out as an ordinary query.

### 4. The conversation (`crates/persistence/src/model.rs`, `ai/agent/conversation.rs`)

One optional field in `AgentConversationData`: `model_choice`.

| Saved | Next message |
|---|---|
| A choice | Uses it |
| None, and the conversation has no messages | Uses what the footer shows, which starts as the default |
| None, and the conversation has messages | `NotChosen`: the user is asked (47) |

**Everything that isn't a readable choice ends in the last two rows.** So it doesn't matter why it's missing: an old conversation, an older version that dropped it, a damaged value, or metadata that can't be read at all. The four places that read this data (`conversation_loader.rs:78`, `:386`, `lib.rs:1107`, `persistence/agent.rs:136`) turn any error into "no data". The field has its own deserializer that never fails, so a bad choice doesn't also drop session IDs and usage.

**The turn**, in memory only:

```rust
struct Turn {
    id: TurnId,          // new for every turn
    choice: ModelChoice, // with its effort always set, as worked out at the start
    answered: bool,      // a model's reply finished normally
}
```

- The fixed effort means that a change in Settings can't alter a running turn (12, 32).
- **Saving.** `model_choice` is saved when it changes, with the same explicit write that pinning uses, and when a turn starts (8, 9). If saving isn't possible, as in shared sessions or with session restore turned off, the choice lasts as long as the conversation is open.
- **Copies.** Both forks (`history_model.rs:1360`, `:1459`) copy `model_choice`. So does `handle_conversation_split` (`:1270`), though the local engine doesn't ask for splits today. The turn isn't copied. The other places that build this data get an explicit `None`.
- **Wasm.** The engine isn't built there. `persistence` has its own type, which `AIConversation` keeps on every platform, so a wasm build saves what it read. `provider_sessions` isn't a model for this: wasm replaces it with an empty value (`ai/agent/conversation.rs:3226`). Only the conversion to the engine's type is left out.
- **Redrawing.** A new history event, `ConversationModelChanged { conversation_id }`, tells the footers.

### 5. Sending (`ai/blocklist/controller.rs`)

Every request says why it's sent. `is_auto_resume_after_error` can't decide this: it's false when a command ends after the user took over (`terminal/view.rs:8599`), and when a command is handed back (`block/cli_controller.rs:463`), though the agent continues by itself in both.

```rust
enum TurnOrigin {
    /// The user asked for this. Starts a turn with the conversation's `model_choice`.
    User,
    /// The agent goes on by itself, in the turn that started the work. If that isn't the
    /// conversation's current turn, nothing is sent.
    Continuation(TurnId),
    /// A background suggestion. About a conversation: only for its current turn, and only
    /// if that's `answered`. Without one, it uses the default.
    Suggestion(Option<TurnId>),
}
```

| Request | Origin |
|---|---|
| A message, also from the queue, or about a running command | `User` |
| An accepted suggestion (`send_passive_suggestion_result`, `:1278`) | `User` |
| Resume and retry buttons (`terminal/view.rs:5406`) | `User` |
| Tool results (`send_follow_up_for_conversation`, `:1351`) | `Continuation` |
| Automatic resume after an error (`:1505`) | `Continuation` |
| A command ended after a takeover, or was handed back | `Continuation` |
| Automatic retry in `ResponseStream` | Resends the same `RequestParams`, with the choice in them |
| Suggestions about a conversation (`:1585`) | `Suggestion` with the turn, checked again after files were collected (15) |
| Suggestions without a conversation, also `AutoCodeDiffQuery`, which starts its own (`:1519`) | `Suggestion` without a turn. A conversation made for it keeps the default it used |

The parameter has no default value, so a new caller has to decide.

**Why a turn has an ID (12c).** The agent starts a command on model A. The user takes over, switches to B and sends a new message, which ends the agent's hold on the command but not the command (`engine.rs:254`). When it finishes, the callback knows only the conversation (`terminal/view.rs:8557`), and would continue it on B. So the turn's ID is stored with each action and running command, and in the pending automatic resume, and is compared when they come back. A question about the command starts a new turn, which takes the command over.

**After a restart** there's no turn, so nothing continues by itself. Commands that were running are restored as cancelled (`ai/blocklist/action_model.rs:639`).

**A message during a turn** cancels the rest of that turn and takes finished tool results along (`:604`). They're part of the history by then, and go to the new turn's model (12a).

**Check first, then change anything (40).** Several callers cancel work, take tool results, or remove a queued row before the send can fail. A queued prompt is removed even if it was never sent (`terminal/view.rs:4313`). The choice is resolved before any of that, and sending returns whether it was accepted. Only then is the row removed. **During a turn** the choice is resolved again for every request, and compaction does so between its passes (#149). A connection that was removed, or an engine that was turned off, stops the turn. Retries inside a single provider call aren't checked again.

PR #160 adds the same kind of check in the same places, so both become one step: does this message have a destination, and does it fit?

### 6. The app's view of a choice (`uncaged.rs`)

- `context_for(&ModelChoice)` replaces `active_context()`. `provider_icon_for(&ModelChoice)` replaces `active_provider_icon()`, with a cache by connection.
- `ConnectionView` gets `is_default` for `is_active`, and `models: Vec<ModelView>` with each model's name, limits, effort and whether it's listed.
- A new conversation's first message carries the choice its footer shows. It isn't looked up again when sending (2).
- `activate`, `set_model` and `set_effort` are removed. With `active_context()` and `active_provider_icon()` gone as well, a caller that still means "the active connection" doesn't compile.
- `connections_changed()` remains the signal for roster changes. The footer listens to it (#167) for the default, limits and names, and to `ConversationModelChanged` for the choice.
- Views read files when they draw today. With models in every row, `connections()` should return a snapshot that's rebuilt when `ROSTER_GENERATION` changes.

### 7. The footer (`terminal/profile_model_selector.rs`, `agent_input_footer/`)

- The label, effort menu and model menu read the conversation shown in their terminal view.
- `ChooseModel { connection_id, model }` replaces `SelectUncagedConnection` and `SelectUncagedModel`. It clears the effort only if the model really changes (31). `SelectUncagedEffort` updates the conversation. Neither writes to the roster (7).
- `SetUncagedEffortControl` moves to Settings (30a), where the model editor already has it.
- An action names the conversation it was opened for. If another is shown by then, it does nothing. The #167 fix already closes an effort menu in that case.
- Opening the menu discovers models for every connection that was never asked, not only one.
- "Set context window" passes the conversation's connection and model.
- `/model` opens this menu (20), and the inline selector no longer refers to Settings.
- Search: the app has `FilterableDropdown`, used in Settings. Whether it fits in the footer, or the inline menu used by `/model` is the better base, is decided in phase 4.

### 8. Settings and onboarding (`settings_view/ai_page.rs`, `custom_inference_modal.rs`, `crates/onboarding`)

- `connection_row` becomes an expandable card (22). The fixed pools of 16 row buttons, indexed by position, are replaced by child views keyed by connection ID and model ID. With model rows, an index could point at another model after a list refresh.
- The groups in 22a are the catalog's `Group` (`catalog.rs:21`), which the gallery for adding one uses already. Its titles change to match.
- Long lists are drawn with the app's list element, not as one column of hundreds of rows.
- The "Per model" part of `custom_inference_modal.rs` moves to a model editor. It keeps the same checks for limits (#139) and the same rejection notes (GH100). Fields that don't reach a CLI agent aren't shown for one (25).
- The connection editor keeps access and the settings that models inherit (26). Both editors use the same fields for these, and the model's shows where a value comes from (28b).
- Making a model the default while an editor is open must not lose unsaved input. The modal already handles roster changes from elsewhere.
- Warp's profile editor has a "Base model" row (`ai/execution_profiles/editor/ui_helpers.rs:257`) that the local engine ignores. Its text says models may be switched automatically, which is no longer acceptable next to this. The model rows are hidden while Uncaged's engine is on.

### 9. Overlap with other work

| Work | Effect |
|---|---|
| #139 (token limits per model), PR #160 (warn before a message that won't fit) | The ring and warning use `context_for(choice)`. #160 should merge first, since section 5 shares its path. |
| #165 (small windows, hand-edited `engine.json`), PR #166 | Its handling of values changed by hand becomes step 6 of `resolve`. It has to be merged first. |
| #167 (footer shows the old model), PR #169 | Its listener stays. |
| #149 (compaction) | `specs/GH149` is updated in the same PR. Summaries use the turn's model. |
| #136 (OpenCode Go, session headers) | `SessionIds` are already per endpoint. Two models on one endpoint share a session ID, as they do today after a switch. |

## Failure modes

| Case | Result |
|---|---|
| Connection removed while a turn runs | The next request of the turn stops with `ConnectionRemoved`. It isn't retried or moved to another model. |
| Connection's address edited | Conversations follow it, since the user changed that connection on purpose. The editor says so (26). |
| `engine.json` or a variable points elsewhere | Conversations started with it ask for a model (49a). |
| `connections.json` can't be read | Nothing in it resolves, and the file isn't written, as today. Conversations keep their choice for when it's fixed. |
| `engine.json` or `connections.json` can't be written | The change doesn't happen, and the error is shown (section 2). |
| Conversation can't be saved | It works until it's closed. The failure is logged, as for its other data. |
| Two running copies of Uncaged | The roster's lock covers its changes, and `resolve` notices changed files. A copy may show an old default until then, and sends to the one it shows (2). |
| A script writes `engine.json` during a change | Scripts don't take the lock. The last one to write wins, as today. Conversations with a choice aren't affected. |
| Reasoning, with two accounts on one server | It's sent back if address and model are the same (`reasoning.rs:41`), as today. The history goes there anyway. |

## Testing and validation

Tests use fake servers and temporary `UNCAGED_CONNECTIONS` and `UNCAGED_CONFIG` files. None reads the developer's own. **Every test about a destination also checks that the other server received no request.**

| # | Test | Invariants |
|---|---|---|
| T1 | Two choices on two fake servers, run at the same time: each server gets only its own model's requests | 7, 12 |
| T2 | `resolve` for each error; none returns another connection's config, and none is retried | 1, 6, 40, 41, 44 |
| T3 | A value changed by hand in `engine.json` applies to the default, and not to another model or to a second connection with the same address and key. It survives discovery, and still applies to its model after another default is chosen | 3, 48, 50a |
| T4 | Every row of the table in section 2, and combinations: `UNCAGED_MODEL` alone, an unknown provider, `acp` without a command, an unreadable file that says `"enabled": false`, a variable plus a changed default. A server that needs no key works, also when it's no longer the default | 49, 50 |
| T5 | Every row of the table in 28a: nothing set, on the provider, on the model, removed again; checked in the request and in `engine.json`. A model's **Auto** against a provider's **Don't send**. A provider's context window doesn't replace a known size. Effort: conversation, then model, then connection; provider's default at each level, checked in the request and in `engine.json`; stepping down; **Don't send** wins | 28a, 28c, 29–31, 30a |
| T6 | A 0.3.x `connections.json` loads with the same model, effort and `engine.json` | 46 |
| T7 | Connecting, connecting again, saving a key, removing, and repairing duplicates: what the default is after each. A connection without a suggested model asks. First start with only an `engine.json`: the `uid` returned is the one saved | 4–6, 46 |
| T8 | Fake CLI agents, through the app's request path: A to B, with and without an effort change, and while A is working; A to HTTP to A; same command on two connections; rewinding to the start; an effort change that resumes. No session ID reaches another agent, and no process is left | 37, 38 |
| T9 | Save and restore: a choice; a change without a message after it; a damaged choice next to valid session IDs, which survive; damaged session IDs; cut-off JSON. Where the choice is lost, it asks and no server gets a request | 9, 41, 47 |
| T10 | Changing the model, and the saved effort, between a tool call and its result: the result goes out as the turn started, the next message with the change. Limits apply at once | 12, 32 |
| T11 | Each row of the table in section 5, after the footer was changed. A new message that takes finished tool results along goes to the new model. **A second turn starts before the first one's command, retry or automatic resume comes back:** nothing is sent for it | 12, 12a, 12b, 12c, 13 |
| T12 | A queued message: the model shown when it's sent; a removed connection; no default. The row and its attachments stay, and so does a draft in the input | 14, 40, 44 |
| T13 | A new conversation next to one with another model; changing the default with and without messages, and from a second process just before sending: the message goes where the footer says | 2, 3, 8 |
| T14 | Fork and split, then change one: the other keeps its model | 11 |
| T15 | Footer, ring and effort menu of two views follow their own conversation; a conversation moved to another pane; an open menu can't change another conversation | 7, 10, 16, 33 |
| T16 | Menu contents at 20 and 21 models, with an unlisted current model; search finds an unlisted one | 17, 18, 21 |
| T17 | Settings rows act on the right model after the list changes. Failed loading, **Try again** and a typed ID. Search. No HTTP-only fields for a CLI agent. Each preset and a custom endpoint are in the right group. An inherited value says so, "Use provider's setting" restores it, and a changed provider setting shows on its models. A model's editor has no address, key or command | 22, 22a, 23–27, 28b, 28e |
| T18 | Suggestions: none after a switch to the new model, an error, a cancelled turn, a `/compact` that had nothing to do, a restart, a fork, or for a CLI agent. Both kinds of request, and a new turn while files are collected. Counted at both servers | 15, 15a |
| T19 | `model_choice` contains no key, header or address, and isn't in the request's metadata. Session IDs and reasoning keep their addresses, as today | 52, 53 |
| T20 | After a switch, the new model gets the whole conversation without the earlier model's reasoning | 34, 35 |
| T21 | The "won't fit" warning uses the new model's window. An unknown size is shown as unknown | 33, 36 |
| T22 | An unlisted model is still sent, and its provider's error is shown | 42 |
| T23 | Remove and add again: the same preset, and another custom endpoint; after a restart, and during a turn. Old conversations ask. **The same with the previous version's code doing the removing and adding** | 43, 51 |
| T24 | With no connection, the current message is shown | 45 |
| T25 | Files from this version, read, changed and saved by a copy of the previous version's types and roster functions, then read again. Pinning a conversation there, without touching the roster, makes only that one ask | 47, 51 |
| T26 | The CLI note: on moving, coming back, forking and resuming; once; not in a new conversation. "Agent's own default" after an explicit model. A model that's refused, also after an earlier one worked; an agent that can't switch. Reported models | 37, 39, 39a |
| T27 | `/model` opens the menu, and "Use as default for new conversations" changes only the default | 19, 20 |
| T28 | Old conversations: nothing is sent before the answer, whatever the default is by then. The answer is kept | 47 |
| T29 | Someone else's file survives adding, editing and removing connections, and is replaced by choosing a default. Failed writes of either file, over the default's file, a hand-edited one, someone else's, and when removing: nothing changes. Killed between the two writes: the next start is valid | 48, 48a |
| T30 | A conversation started with an external setup: another server, **another path on the same host**, another model and another key in the file; a command whose arguments are split differently; the variable gone after a restart | 49a |
| T31 | The wasm build compiles. A conversation goes from native to wasm, is pinned there, and comes back with its choice, also an unknown later one | 9, 41 |
| T32 | Remove the connection after the first of several requests of a turn, with the server waiting: no further request | 12, 40 |
| T33 | Headers from the provider and the model: added up, the same name in different case, a reserved name, the OpenCode Go session header on a model, an unreadable one, a changed address. A change applies to the next request. Another model of the provider doesn't get them. An empty value on a model is an error, and doesn't remove the provider's header | 28d, 28f, 32 |

Manual checks, with screenshots in the PRs:

- Two panes with two providers, both working at once.
- Restart and continue both.
- Change the model while a command runs, then let it end, and hand one back.
- Remove a connection that a conversation uses, then choose another model in it.
- OpenRouter's full list in the menu and in Settings, with the keyboard only (27, 28).
- The app's text says "provider" throughout, also in onboarding (22b).
- The footer label, and the separate connection and model editors (16, 26).
- First use: onboarding with no connection.
- Claude Code: the note about earlier messages, and a switch to another CLI agent.
- Upgrade a copy of a real setup, then open it with the previous release and come back.

## Phases

Each phase is one PR and can be merged alone.

| Phase | Changes | User-visible | Tests |
|---|---|---|---|
| 1. Engine | `uid`, `ModelChoice`, `resolve`, setup states, settings that models inherit, all not used by the app yet. CLI sessions are tied to the command | Only the CLI fix | T1, T2, T4–T6, T20, T22, T33 |
| 2. Groundwork in the app | `Turn` and `TurnOrigin` on every request, saving `model_choice`, sending that reports whether it was accepted. All of it still runs on the active connection | Late results of an ended turn no longer continue it | T9, T11, T14, T31, with one model |
| 3. The switch | Requests use the choice. Footer label, menus and ring per conversation. When `engine.json` is written, **all rules for the default** (4–6), every caller that activates, no default (44), the question in 47, suggestions, onboarding, the rest of the CLI rules. **Use** becomes **Make default**, and "connection" becomes "provider" in the app's text, in the current layout | Yes | T3, T7, T8, T10, T12, T13, T15, T18, T19, T21, T23–T26, T28–T30, T32. T9 and T11 again, with two models |
| 4. Menu | Search, long lists with **Show in menu**, `/model`, "Use as default for new conversations" | Yes | T16, T27 |
| 5. Settings | Expandable cards, model rows and editor, default section, hidden profile rows | Yes | T17 |

- **Phase 3 changes the rules all at once on purpose.** If conversations kept their model while saving a key or removing a connection still changed the default, the app would contradict itself. Phases 1 and 2 take out what can be reviewed without that.
- In phase 3 the footer gets a plain "Choose a model" state, and the current menu can choose a model for the conversation. **Make default** in Settings uses the connection's own model until phase 5 has rows for each one. In the editor, the Model field of the default connection is the default model, and says so.
- Header rows in the editors come with #173, after phase 5. Until then, headers of a model can be set in the file, like a provider's.
- In phase 4, **Show in menu** is a setting in the current "Per model" part of the editor.
- **No feature flag.** Turning one off would send conversations that have their own model back to a shared one, which is what this change prevents. If phase 3 can't be merged complete, it waits.
- `UNCAGED.md`, `README.md` and `FAQ.md` change with phases 3 and 5.

## Risks

| Risk | Mitigation |
|---|---|
| **A request goes to the wrong provider.** The most serious one: history would reach a server the user didn't choose. | A required choice, one function that resolves it, no fallback, and tests that count requests at the other server. |
| A path still reads the global active connection | Phase 3 removes the functions that offer it (section 6). |
| Phase 3 is hard to review | It has no new layout, and its groundwork is merged before. The tables in sections 2, 4 and 5 can be checked against the tests row by row. |
| The question in old conversations is annoying | One click, once for each, with the default offered first. |
| People expect the footer to change every conversation, as now | "Use as default for new conversations" in the same menu, and a changelog entry. |
| People expect a newly added provider to be used at once, as now | The message after connecting says what the default is and offers **Make default**. |
| Many models make Settings slow | A snapshot in memory, and a list that draws only visible rows. |
| Conflicts with #160 and #166 | Start after both are merged. |

## Decisions for maintainers

| # | Decision | Recommended | Trade-off |
|---|---|---|---|
| D1 | A new conversation starts with | The default | Not the model of the pane next to it |
| D2 | A model change during a turn | Applies to the next message | To switch at once, the user stops the agent first |
| D3 | Where the default is stored | `active_id` and `model`, as now | Less clear names, but no migration and older versions keep working |
| D4 | Removing the default's connection | No default until the user picks one | One more step, but nothing is sent to an unchosen provider. An older version, and scripts, see no active model meanwhile |
| D5 | Long lists | List everything up to 20 models | The number is a starting value |
| D6 | Warp's agent profiles | Keep ignoring their model, and hide the rows | A profile can't set a model, which the editor suggests today |
| D7 | Feature flag | None | Phases can't be turned off separately |
| D8 | Conversations when a connection's address is edited | They follow, and the editor says so | History goes to the new address without asking in each conversation |
| D9 | Conversations from before the upgrade | Ask once, with the default offered first (47) | One click for each old conversation, against sending its history somewhere unnoticed |
| D10 | Someone else's `engine.json` | Left alone until the user chooses a default | Editing connections no longer takes over from a script's setup |
| D11 | Suggestions for CLI agents | None | People who use only CLI agents lose them. Each one is a message in the agent's session today |
| D12 | The name | "Provider" in the app, `Connection` in code and files | Two words for one thing, for those who read both |
| D13 | Where settings live | On the provider, with overrides per model (28a) | Editors have to show where a value comes from |

## Not verified

- No build, test or model request was run for this spec. Behavior was read from the source.
- The three bugs under "Bugs this has to fix" weren't reproduced.
- Real CLI agents weren't tried: how each reacts to an unknown model, and what it reports as `availableModels`, has to be checked before phase 3.
- The previous release wasn't run on files from this design. T25 uses a copy of its types.
- Which component can carry search in the footer menu is open until phase 4.
