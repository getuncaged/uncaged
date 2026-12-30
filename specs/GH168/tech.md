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
    /// command's arguments. Its one model is in `model`.
    External { destination: String },
}

/// `NoPreference` sends no effort. That differs from having picked none.
pub enum EffortChoice { NoPreference, Level(String) }

pub enum ChoiceError {
    EngineOff,
    NoConnections,
    NoDefault,
    ConnectionRemoved,
    ConnectionNotReady { label: String, missing: Missing }, // key, address, command, valid headers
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
2. `External`: the current external setup, if its fingerprint matches. The path counts, since one host can lead to several providers (`/team-a/v1`, `/team-b/v1`). A trailing slash doesn't. Its model has to be the conversation's too. The file holds the final headers, limits and controls of one model, and nothing says which would be right for another. Otherwise `SetupChanged` (49a). The conversation's effort is put into it.
3. `Connection`: the connection with that `uid`, or an error. It never tries another (41).
4. Check that its access is complete. This is a new check of the key, address and command, without `model`: `usable()` also wants the connection's own `model` set (`connections.rs:164`), which says nothing about the one chosen here. Headers are validated here too, not only when a provider runs, so an invalid one is found before anything is cancelled or taken from the queue (28d, 40).
5. Build the config with `to_provider` on a copy of the connection, with `model` and `effort` replaced by the resolved ones.

`resolve` reads the files when they've changed, not the copy in memory, so a second copy of Uncaged or a script is noticed at the next request.

**Room for sign-ins.** A subscription provider would be a connection whose key is a token that's renewed. The `uid` stays the same, keys are read for every request, and a choice never holds one (52), so conversations wouldn't notice a renewal. An expired sign-in would be one more `Missing` value.

**Two functions work out the settings**, and nothing else does:

- `settings_for(connection, model)` returns the configured values with where each came from. The editors and `engine.json` use it.
- `request_settings(settings, effort, facts)` returns what a request really uses. `effort` is the conversation's, or the turn's while one runs, and `facts` are discovery and learned rejections. It steps levels down (`effort::effective`), applies **Don't send**, which wins (30a), and works out the output that's reserved. Requests, the footer, the ring, the "won't fit" warning and compaction use it. Two conversations with the same model can differ: High may raise the reserved output on a thinking model (`claude_thinking.rs:178`), and no effort doesn't.

For `NoPreference`, both `effort_choice` and `effort` have to be empty, because `RequestEffort::from_config` uses the second when the first is missing (`effort.rs:172`).

**Where a key and a conversation can go (39b, 41a, 41b, 54):**

- **No redirects**, for model requests and for discovery. A redirect is an error that isn't retried. It names scheme, host and port only, because the rest can hold a secret.
- **A provider's address includes its path.** A key is kept on an edit only if the whole address stays the same apart from a trailing slash, as for secret headers (#136). The check at `connections.rs:726` changes to that. `Connection` gets `key_address`, the address the key was entered for, so an address changed in the file is noticed too: the key isn't used until it's entered again. Without the field, as after an older version, the current address is taken. In a file that isn't Uncaged's, and in `UNCAGED_*` variables, address and key are a pair that the user gave, except as described in section 2.
- **Discovery** sends the key only to:
  - the list of models below the provider's address, and further pages of that same address, where only the query may differ,
  - other addresses below the provider's, such as `/model_group/info`,
  - the fixed addresses of the Ollama and LM Studio presets, and those in `headers::profile`.

  The llama.cpp and LiteLLM checks that leave the address by removing `/v1` (`models.rs:618`) are made without the key. If the connection's address or key changes in between, no further page or check is asked.
- **One function makes error texts**, for every provider, discovery and connection failures. It removes the known key and header values before a text is shortened, shown or logged. Names and values from a server or a settings file aren't logged at all, only which field was ignored (`effort.rs:353`, `limits.rs:59`, `engine.rs:692`). A skipped tool call whose arguments contain a known key is saved without them.
- **Addresses with a user name, password, query or fragment** can't be saved on a connection any more. For existing ones, errors leave those parts out, and the origin saved with reasoning holds a hash of the whole address instead (`reasoning.rs:41`). Two addresses that differ only there stay different. An earlier origin is converted when it's read. A secret inside the path can't be recognized.
- **CLI agents** are started without any `UNCAGED_*` variable, and so is the shell that looks up `PATH`. The program has to be a name or a full path. A relative one, such as `./agent`, would be another program in another folder (`providers/acp.rs:115`), and is an error.

**Checked before every attempt.** A provider can send a second request by itself, such as without a field the server refused. Before each one, the choice is resolved again. If that fails, or the address, command, key, headers or what may be sent have changed since the attempt before, the turn stops and says that settings changed (12, 32, 40). What the refusal itself taught doesn't count as a change.

**Errors aren't retried.** `AIApiError::Other` counts as recoverable (`ai/api_error.rs:103`), so a removed connection would be tried again. `ChoiceError` gets its own variant that isn't.

`RunOptions` gains `choice`. From phase 3 it isn't optional, so no caller can leave it out and get the default. Until then `run_if_active` stays as it is.

### 2. The default and `engine.json` (`connections.rs`, `config.rs`)

`config::active()` returns `None` for a missing, disabled and unreadable file alike. It's replaced by a state that tells them apart:

| Setup | New conversations | Conversations with a choice |
|---|---|---|
| `"enabled": false`, no `UNCAGED_PROVIDER`, no `UNCAGED_ENABLED=1` | Engine off | Engine off |
| Valid `UNCAGED_PROVIDER` | That setup, `External`, even if a saved connection has the same address | Their own |
| Unknown `UNCAGED_PROVIDER`, or `acp` with a missing or blank command | Ignored, as today. The rows for the file apply | The same |
| `UNCAGED_ENABLED` set | Applied last, as today: `1`, `true`, `yes` and `on` turn the setup on, anything else turns the engine off | The same |
| The file is Uncaged's (see below) | The default | Their own |
| The file is someone else's | That setup, `External` | Their own |
| No file, but a default is saved | Engine off, as today. Settings says so, and choosing a default turns it on | Engine off |
| No file and no default | `NoDefault` | Their own |
| An unreadable file, no valid `UNCAGED_PROVIDER` | `SetupUnreadable`, as it might say `"enabled": false` | `SetupUnreadable` |
| `connections.json` unreadable | `External` if the file or variables give one, else `RosterUnreadable` | `External` works, others `RosterUnreadable` |

The rows for a disabled or unreadable file come before those about whose it is.

**Whose file it is (48a, 50a).** Uncaged adds one entry to the file, which older versions and scripts ignore:

```json
"written_by_uncaged": { "content": "<hash>", "key": "<hash>", "address": "<hash>" }
```

`content` covers everything else in the file, without what discovery fills in for an HTTP provider (`effort_levels` and the resolved `effort`).

| Entry | Whose file |
|---|---|
| Present, and `content` is right | Uncaged's. Requests never use such a file, only `connections.json`. So it can't bring back a removed provider, also not for a second copy of Uncaged with its own `UNCAGED_CONFIG` |
| Present, but `content` is wrong | The user's. If the address differs from the entry's and the key doesn't, it isn't used until the entry is removed (50a) |
| Missing | The user's, with one exception for files from before this version: it's Uncaged's if both, once read, have the same values as what this version or an older one would write for the default. A missing field counts as its default value, and what discovery fills in isn't compared. Taking over such a file loses nothing |

The contents alone never make a file with an entry Uncaged's. "What an older one would write" is `to_provider` without the fields added here.

**Writing it**, under the roster's lock:

| Change | Order | Interrupted, or the second step fails |
|---|---|---|
| Another default, or its connection's settings, with a file that's Uncaged's | Roster, then file | The next start writes the file again. Requests don't depend on it |
| The same with a missing file, or someone else's | Only the roster | – |
| Choosing a default over a missing file or someone else's, after the user agreed to replace it | File, then roster | The earlier default is still saved, and the next start writes the file for it. The user chooses again |
| Removing the default's connection, with a file that's Uncaged's | File is deleted, then roster | A default without a file: the engine is off until a default is chosen. The connection is still listed. The other order could leave a file from which an older version adds it again |

If the first step fails, nothing has changed, and the error is shown. Nothing is tried again for someone else's file.

**What this doesn't promise.** Uncaged reads the file again right before replacing it, but a script that writes at that moment can still lose its change, since scripts don't take the lock. Two copies with different rosters on one file overwrite each other's, which affects only scripts and older versions that read it. An older version follows its own rules (51).

**Roster changes**

- **A connection gets a `uid` (43)**, a random value that's never reused. `id` stays as it is. Conversations refer to the `uid` only. Older versions don't know the field and drop it when they save, so a connection they changed or added can't pass for an earlier one: the next start gives every connection without a `uid` a new one, and conversations ask (47, 51). Two connections with the same `uid`, as after copying entries by hand, both get new ones.
- **Seeding only happens when there's no `connections.json` (46a).** Today it happens whenever the roster is empty (`connections.rs:500`), which would bring a removed provider back as the default from someone else's file. The output limit and controls go to the one model in the file (`model_limits`, `model_controls`), not to the whole connection as today (`connections.rs:1002`). Headers do too, if the file has Uncaged's entry, because it then holds those of one model. The file then gets a new entry, as it was taken over. Otherwise they stay on the connection.
- Seeding, repairing and assigning a `uid` happen in one step under the lock, and the saved roster is returned. `load_or_seed` seeds twice today (`connections.rs:531`), which would give two different values.
- **Servers without a key.** A connection made from a working `engine.json` without a key gets `needs_key: false`. The Anthropic preset sets it to true today (`connections.rs:1032`), so such a connection only works while it's the active one.
- **Settings that models inherit (28a).** New fields on `Connection`: `model_settings: BTreeMap<String, ModelSettings>`, `controls: ModelControls`, `context_window: Option<u32>` and `service: Option<String>`.

  ```rust
  /// What a model has instead of its connection's settings. `None` inherits.
  pub struct ModelSettings {
      pub effort: Option<EffortChoice>,     // `NoPreference` sends none
      pub effort_levels: Option<Levels>,    // `Detect`, or a list typed by hand
      pub effort_style: Option<EffortStyle>,
      pub auto_effort: bool,                // an explicit Auto, see below
      pub auto_reasoning: bool,
      pub headers: StoredHeaders,           // added to the connection's
      pub shown: Option<bool>,              // Show in menu (21), not inherited
  }
  ```

  **Each value has one place.** A model's limits stay in `model_limits`. Its **Don't send** stays in `model_controls`, where older versions read it too. There, **Auto** and no entry are the same, so an explicit **Auto**, which differs from the provider's **Don't send**, goes into `model_settings`. "Use provider's setting" clears both. An inherited value is never written to either. If both are set, by hand, **Don't send** wins. Effort and reasoning are separate throughout.

- **The order for each setting (28a)**, in `settings_for`:

  | Setting | Order |
  |---|---|
  | Effort | Model, connection, none requested |
  | Effort levels | Model's list, connection's list, discovery, built-in. `Detect` on the model skips the connection's list. "No levels" from discovery stays different from "unknown" |
  | Send effort as | Model, connection, the preset's. One that the wire can't send is skipped. A model's style is kept even if it's the preset's, which `own_style` (`connections.rs:1102`) would drop |
  | Send effort, Send reasoning back | Model, connection, **Auto**. **Auto** still follows learned rejections |
  | Context window | Model, known size, connection, unknown (28c) |
  | Maximum output | Model, connection. A connection always has one (`connections.rs:68`) |

- **Headers (28d)**, in this order, so that no bad one goes unnoticed:
  1. Read the connection's and the model's as `StoredHeaders`, with duplicates and unsupported values, as #136 does.
  2. Validate each set by itself. An error in either blocks the request.
  3. Put the model's over the connection's, by normalized name.
  4. Check against the headers Uncaged controls, and fill in the session ID.

  This is for the OpenAI-compatible wire only, the one that has headers. Secrets on a model are bound to the connection's whole address, like its own. Discovery checks only the connection's, and sends none of them. `engine.json` gets the merged ones, since it holds one model.
- **Reading the new fields.** One bad value can't make the file unreadable, as with `model_limits`. But `deserialize_model_limits` reads through a `Value` and logs what it ignores (`limits.rs:59`), which would lose duplicate headers and could log a secret. `model_settings` is read directly, and only names of fields are logged.
- **A second account (22).** Repairing the roster keeps one connection per named preset (`connections.rs:411`), also in older versions. So another account is saved with the preset `custom`, its own wire and address, and `service` naming the catalog entry for the icon, models and defaults. It's built from the service's own preset first, and the way it sends effort is saved explicitly, because older versions would use that of a custom endpoint (`effort_style.rs:126`). They keep the account and can run it, but drop `service` when they save (51). Only API providers get this: a CLI agent has one login on the computer.
- `set_default(uid, model)` replaces `set_active` and `set_model`, in one change.
- `add_configured` and `connect_or_focus` make a connection the default only when there's none (4, 5). `Added.active` becomes two values, `ready` and `is_default`: the app reads it today as "can run", and would tell people that a working connection can't.
- `remove` clears `active_id` (6), and so does repairing duplicates if it drops the active one.

**`is_active()`** decides whether AI features are on at all (`settings/ai.rs:1189`). From phase 3 it's: the engine isn't off, and there's an external setup or a connection with complete access. Otherwise the menu for choosing a model would disappear exactly when it's needed (44).

### 3. CLI agents (`providers/acp.rs`, `acp_config.rs`)

- **Session identity.** `AcpSession` records the choice's `source`, the command and how effort is sent. A different one ends the session. This is checked before the effort check that resumes a session, so an ID never reaches another agent (38). `providers::build` gets the `source` from `RunOptions`, because Claude Code's config carries no connection today (`connections.rs:340`).
- **Leaving.** `acp.rs` never hears about a turn on an HTTP model, so the engine's entry point ends the session of a conversation whose turn goes elsewhere. Suggestions never end one.
- **Key.** Sessions are kept by the app's conversation ID, passed in `RunOptions`. Today's key is the server token, or a new ID without one (`request_parse.rs:199`). Rewinding to the start clears the token, and the session would be lost but still running. Rewinding ends it.
- **Agent's own default.** Returning to it after an explicit model can't be sent to a live session. Today it's skipped, and noted as done (`:206`). The session is reopened instead: Claude Code resumes it, others start a new one, with the note from invariant 37.
- **A refused model (39a).** `select_model` returns one of three results: accepted, refused, or not supported by the agent. After a refusal the prompt isn't sent. Neither is it after a timeout, a lost connection or any other unclear error. If the agent has no `model` option, `session/set_model` is tried, as now: Claude Code uses it. "Not supported" is only the answer that the method doesn't exist (JSON-RPC error -32601), so `read_result` has to keep the error's code (`:596`). The agent then runs with its own model, and the footer shows "Agent's own default". Today all three look the same (`:486`).
- **Reported models.** The agent's `model` option and `availableModels` are remembered with the model cache, so they're also known after a restart (39). Discovery skips CLI agents today (`models.rs:187`).
- **Levels per model.** What an agent advertises is kept by connection only (`acp_config.rs:194`), so two conversations with different models would overwrite each other's. It's kept by connection and model. The level to go back to is read after the model is selected, not before.
- **Effort is what the agent accepted.** Levels typed by hand are only offered if the agent has an option for effort with the selected model, as now (`acp_config.rs:217`). Claude Code is the exception, since its effort is set when a session starts. A refused level isn't noted as set (`acp.rs:381`). If an earlier level can't be taken back, the session is reopened.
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
    choice: ModelChoice, // with the effort asked for always set, also an inherited one
    answered: bool,      // a model's reply finished normally
}
```

- The turn keeps the effort that was asked for. Changed levels, **Send effort as** and **Don't send** can still lower or drop it at the next request (12, 32).
- **Saving.** `model_choice` is saved when it changes, with the same explicit write that pinning uses, and when a turn starts (8, 9). If saving isn't possible, as in shared sessions or with session restore turned off, the choice lasts as long as the conversation is open.
- **Copies.** Both forks (`history_model.rs:1360`, `:1459`) copy `model_choice`. So does `handle_conversation_split` (`:1270`), though the local engine doesn't ask for splits today. The turn isn't copied. The other places that build this data get an explicit `None`.
- **Wasm.** The engine isn't built there. `persistence` has its own type, which `AIConversation` keeps on every platform, so a wasm build saves what it read. `provider_sessions` isn't a model for this: wasm replaces it with an empty value (`ai/agent/conversation.rs:3226`). Only the conversion to the engine's type is left out.
- **Redrawing.** A new history event, `ConversationModelChanged { conversation_id }`, tells the footers.

### 5. Sending (`ai/blocklist/controller.rs`)

Every request says why it's sent. `is_auto_resume_after_error` can't decide this: it's false when a command ends after the user took over (`terminal/view.rs:8599`), and when a command is handed back (`block/cli_controller.rs:463`), though the agent continues by itself in both.

```rust
enum TurnOrigin {
    /// The user asked for this. Starts a turn with the conversation's `model_choice`,
    /// at the moment they asked.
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
| The same function with `FollowUpTrigger::UserRequested` (`:1251`), such as going on with an accepted code suggestion | The turn starts when the user accepts, and is kept in `pending_passive_follow_ups` instead of only the conversation (`:282`). The accepted actions belong to it, so their results count as its own. When the actions are done, it's a `Continuation` of that turn |
| Automatic resume after an error (`:1505`) | `Continuation` |
| A command ended after a takeover, or was handed back | `Continuation` |
| Automatic retry in `ResponseStream` | Resends the same `RequestParams`, with the choice in them |
| Suggestions about a conversation (`:1585`) | `Suggestion` with the turn, checked again after files were collected (15) |
| Suggestions without a conversation, also `AutoCodeDiffQuery`, which starts its own (`:1519`) | `Suggestion` without a turn. A conversation made for it keeps the default it used |

The parameter has no default value, so a new caller has to decide.

**Why a turn has an ID (12c).** The agent starts a command on model A. The user takes over, switches to B and sends a new message, which ends the agent's hold on the command but not the command (`engine.rs:254`). When it finishes, the callback knows only the conversation (`terminal/view.rs:8557`), and would continue it on B. So the turn's ID is stored with each action and running command, and in the pending automatic resume, and is compared when they come back. A question about the command starts a new turn, which takes the command over.

**Results have the ID too (12c).** Finished results are kept by conversation, and all of them go out with the next request (`action_model.rs:1137`). A request takes only those of the turn it continues or ends. Later ones are dropped. A model couldn't use them anyway: the earlier call has a placeholder as its result by then (`model.rs:195`).

**One queue (14).** The older queue, for builds without `QueuedPromptsV2`, keeps only text for the pane, and sends it to the conversation shown there later (`terminal/input.rs:11120`). The flag is on by default (`app/Cargo.toml:541`). Phase 3 removes it and the older queue.

**After a restart** there's no turn, so nothing continues by itself. Commands that were running are restored as cancelled (`ai/blocklist/action_model.rs:639`).

**A message during a turn** cancels the rest of that turn and takes finished tool results along (`:604`). They're part of the history by then, and go to the new turn's model (12a).

**Check first, then change anything (40).** Several callers cancel work, take tool results, or remove a queued row before the send can fail. A queued prompt is removed even if it was never sent (`terminal/view.rs:4313`). The choice is resolved before any of that, and sending returns whether it was accepted. Only then is the row removed. **During a turn** the choice is resolved again for every request, and compaction does so between its passes (#149). A connection that was removed, or an engine that was turned off, stops the turn. That includes further attempts inside one provider call (section 1).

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
- `ChooseModel { uid, model }` replaces `SelectUncagedConnection` and `SelectUncagedModel`. It clears the effort only if the model really changes (31). `SelectUncagedEffort` updates the conversation. Neither writes to the roster (7).
- `SetUncagedEffortControl` moves to Settings (30a), where the model editor already has it.
- **Every action carries the `uid` of the row that was shown**, here and in Settings, and does nothing if that connection is gone. The `id` could belong to another one by then, for example after a change in a second copy of Uncaged.
- An action names the conversation it was opened for. If another is shown by then, it does nothing. The #167 fix already closes an effort menu in that case.
- Opening the menu discovers models for every connection that was never asked, not only one.
- "Set context window" passes the conversation's connection and model.
- `/model` opens this menu (20), and the inline selector no longer refers to Settings.
- Search: the app has `FilterableDropdown`, used in Settings. Whether it fits in the footer, or the inline menu used by `/model` is the better base, is decided in phase 4.

### 8. Settings and onboarding (`settings_view/ai_page.rs`, `custom_inference_modal.rs`, `crates/onboarding`)

- `connection_row` becomes an expandable card (22). The fixed pools of 16 row buttons, indexed by position, are replaced by child views keyed by `uid` and model ID. With model rows, an index could point at another model after a list refresh.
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
| #165 (small windows, hand-edited `engine.json`), PR #166 | It keeps values changed by hand in the file and applies them from there. With section 2, such a file is the user's own and is used as it is, so that part goes away in phase 3. It has to be merged first. |
| #136, header rules | It skips rewriting `engine.json` when headers differ. With section 2, a file with other headers is someone else's, and is left alone with them. |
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
| `connections.json` can't be written | The change doesn't happen, and the error is shown (section 2). |
| `engine.json` can't be written | See the table in section 2. |
| A server redirects | The request fails with the address it pointed to (41a). |
| Conversation can't be saved | It works until it's closed. The failure is logged, as for its other data. |
| Two running copies of Uncaged | The roster's lock covers its changes, and `resolve` notices changed files. A copy may show an old default until then, and sends to the one it shows (2). |
| A script writes `engine.json` during a change | Scripts don't take the lock. The last one to write wins, as today (section 2). Conversations with a choice aren't affected. |
| Reasoning, with two accounts on one server | It's sent back if address and model are the same (`reasoning.rs:41`), as today. The history goes there anyway. |

## Testing and validation

Tests use fake servers and temporary `UNCAGED_CONNECTIONS` and `UNCAGED_CONFIG` files. None reads the developer's own. **Every test about a destination also checks that the other server received no request.**

| # | Test | Invariants |
|---|---|---|
| T1 | Two choices on two fake servers, run at the same time: each server gets only its own model's requests | 7, 12 |
| T2 | `resolve` for each error; none returns another connection's config, and none is retried | 1, 6, 40, 41, 44 |
| T3 | `engine.json` edited by hand, one field at a time, changed and removed, also with an invalid header: it's left alone, new conversations use it exactly, and those of the saved provider don't. **Not taken for an edit:** a changed provider setting, discovery, and a file written by the previous version's own save, seeding and discovery functions, also with a provider's **Don't send** that it doesn't know, and one from `script/uncaged-setup` that was taken over. An address changed with the key left in place: no request, until the entry is removed | 3, 48, 48a, 50a |
| T4 | Every row of the table in section 2, and combinations: `UNCAGED_MODEL` alone, an unknown provider, `acp` without a command, an unreadable file that says `"enabled": false`, a variable plus a changed default. A server that needs no key works, also when it's no longer the default. **With a disabled file:** saving a key, a provider's setting or a restart leaves it off, removing the default leaves the file alone and says that it still has the key, and choosing a default turns it on. **With a deleted file and a saved default:** off after an upgrade, a restart and saving a key | 49, 50 |
| T5 | Every row of the order table in section 2: nothing set, on the provider, on the model, removed again. After each: save, load, change the provider, and check the request, the saved fields and the source returned, each by itself. **Auto** on a model against **Don't send** on the provider; back to the provider's setting from an old **Don't send**; `Detect`; a style equal to the preset's. A conversation's effort never reaches `engine.json`, and the file has the configured output, not the raised one. Two conversations with different effort reserve different output. Effort: no preference at each level; stepping down | 28a, 28c, 29–31, 30a |
| T6 | A 0.3.x `connections.json` loads with the same model, effort and `engine.json` | 46 |
| T7 | Connecting, connecting again, saving a key, removing, and repairing duplicates: what the default is after each. A connection without a suggested model asks. First start with only an `engine.json`: the `uid` returned is the one saved, and the file's limit, controls and marked headers belong to its one model | 4–6, 46 |
| T8 | Fake CLI agents, through the app's request path: A to B, with and without an effort change, and while A is working; A to HTTP to A; same command on two connections; rewinding to the start; an effort change that resumes. Neither the agent nor the shell that looks up `PATH` sees an `UNCAGED_*` variable. A relative program path is refused. No session ID reaches another agent, and no process is left | 37, 38, 39b |
| T9 | Save and restore: a choice; a change without a message after it; a damaged choice next to valid session IDs, which survive; damaged session IDs; cut-off JSON. Where the choice is lost, it asks and no server gets a request. A choice, then a message in a build of phase 2, then back: it asks | 9, 41, 47 |
| T10 | Between a tool call and its result: changing the model and the saved effort, where the result goes out as the turn started and the next message with the change; and changing limits, levels, the style and **Don't send**, which apply at once | 12, 32 |
| T11 | Each row of the table in section 5, after the footer was changed. A new message that takes finished tool results along goes to the new model. **A second turn starts before the first one's command, retry or automatic resume comes back:** nothing is sent for it. Then the second turn's own tool call finishes: neither its request nor the user's next message contains the late result, checked in the body the server receives. **A suggestion is accepted while an action is pending, and the model changed before it ends:** the request goes to the model shown when accepting | 12, 12a, 12b, 12c, 13 |
| T12 | A queued message: the model shown when it's sent; a removed connection; no default; an invalid header; the pane showing another conversation by then. The row and its attachments stay, and so does a draft in the input | 14, 40, 44 |
| T13 | A new conversation next to one with another model; changing the default with and without messages, and from a second process just before sending: the message goes where the footer says | 2, 3, 8 |
| T14 | Fork and split, then change one: the other keeps its model | 11 |
| T15 | Footer, ring and effort menu of two views follow their own conversation; a conversation moved to another pane; an open menu can't change another conversation. **A provider removed and added again by a second process while the menu is open:** choosing its old row does nothing | 7, 10, 16, 33, 43 |
| T16 | Menu contents at 20 and 21 models, with an unlisted current model; search finds an unlisted one | 17, 18, 21 |
| T17 | Settings rows act on the right model after the list changes. Failed loading, **Try again** and a typed ID. Search. No HTTP-only fields for a CLI agent. Each preset and a custom endpoint are in the right group. An inherited value says so, "Use provider's setting" restores it, and a changed provider setting shows on its models. A model's editor has no address, key or command. The same after closing and opening the editor. A provider replaced by another while its editor is open isn't changed. Two accounts at one service: added, renamed, and after a restart and a save by the previous version still there with the same sign-in and request format, on both wires | 22, 22a, 23–27, 28b, 28e |
| T18 | Suggestions: none after a switch to the new model, an error, a cancelled turn, a turn that sent nothing, a restart, a fork, or for a CLI agent. Both kinds of request, and a new turn while files are collected. Counted at both servers | 15, 15a |
| T19 | `model_choice` contains no key, header or address, and isn't in the request's metadata. Session IDs and reasoning keep their addresses, as today | 52, 53 |
| T20 | After a switch, the new model gets the whole conversation without the earlier model's reasoning | 34, 35 |
| T21 | The "won't fit" warning uses the new model's window. An unknown size is shown as unknown | 33, 36 |
| T22 | An unlisted model is still sent, and its provider's error is shown | 42 |
| T23 | Remove and add again: the same preset, and another custom endpoint; after a restart, and during a turn. Old conversations ask. **The same with the previous version's code doing the removing and adding** | 43, 51 |
| T24 | With no connection, the current message is shown | 45 |
| T25 | Files from this version, read, changed and saved by a copy of the previous version's types and roster functions, then read again. Pinning a conversation there, without touching the roster, makes only that one ask. Settings on the provider and **Don't send** on a model, before and after, with no old entry coming back | 47, 51 |
| T26 | The CLI note: on moving, coming back, forking and resuming; once; not in a new conversation. "Agent's own default" after an explicit model. A model that's refused, also after an earlier one worked; an agent that can't switch, one without a `model` option that can; a timeout or lost connection while selecting. A model without effort, a refused level, and one that can't be taken back. Reported models | 37, 39, 39a |
| T27 | `/model` opens the menu, and "Use as default for new conversations" changes only the default | 19, 20 |
| T28 | Old conversations: nothing is sent before the answer, whatever the default is by then. The answer is kept. The same for one that was used with two providers in a build with only phases 1 and 2 | 47 |
| T29 | Someone else's file, also disabled or unreadable, survives adding, editing and removing connections, and is replaced by choosing a default. **Stopped between the two steps of each row in section 2, and with each step failing**, then edited by hand or not, then started again: check the default, the connections, the file, whether the engine is on, and which server the next message goes to. With this version, a removed connection never comes back, also not the last one, and not from a second copy's file. Started with the previous version: only that conversations don't go to another server after coming back | 4, 6, 46a, 48, 48a, 50, 50a, 51 |
| T30 | A conversation started with an external setup: another server, **another path on the same host**, another model on the same address with other headers and controls, and another key; a command whose arguments are split differently; the variable gone after a restart | 49a |
| T31 | The wasm build compiles. A conversation goes from native to wasm, is pinned there, and comes back with its choice, also an unknown later one | 9, 41 |
| T32 | Remove the connection after the first of several requests of a turn, with the server waiting: no further request. The same when the first answer is a refusal that Uncaged would repair and send again, and when the key, a header or **Don't send** is changed instead. While loading models, a changed key stops further pages | 12, 40 |
| T33 | From JSON files: headers from the provider and the model added up; the same name in different case; **the same name twice in one set**; a reserved name; an invalid provider header that a model replaces; an unsupported secret, which is still there after an unrelated save and never logged; the OpenCode Go session header on a model; a changed address. Every invalid case sends no request. Discovery isn't stopped by a model's bad header. **Headers changed only in `connections.json`**, then a restart: new and old conversations use them. Another model of the provider doesn't get a model's headers. An empty value is an error, and doesn't remove the provider's header | 28d, 28f, 32, 50a |
| T34 | Redirects to another server, and to another path on the same one, for every HTTP provider and for discovery, with and without custom headers: the second address gets nothing, and the error isn't retried. **Two providers on one host**, at `/v1` and `/other`, and at `/team-a/v1` and `/team-a2/v1`: a next page that leads to the other, an address changed to the other in Settings or in either file, and the checks for llama.cpp and LiteLLM don't take the key there. Ollama, LM Studio, OpenCode Go and OpenRouter's pages still work | 26, 41a, 41b |
| T35 | A server that repeats the key and headers in its error, in a stream, in a skipped tool call and in a redirect's address, for every HTTP provider and discovery; and a key in the wrong field of a settings file: they're in no error, log or saved data, apart from the model's own answer. The next provider doesn't get them in a skipped call. An address with a user name, password or query isn't saved with reasoning, and two that differ only there stay different | 54 |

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
| 1. Engine | `uid`, `ModelChoice`, `resolve`, setup states, settings that models inherit, all not used by the app yet. CLI sessions are tied to the command. The rules for keys in section 1 | The CLI fix, an error for redirects, and asking for the key after a changed path | T1, T2, T4–T6, T20, T22, T33–T35. T4 and T33 only as far as `resolve` and discovery go |
| 2. Groundwork in the app | `Turn` and `TurnOrigin` on every request, sending that reports whether it was accepted. All of it still runs on the active connection | Late results of an ended turn no longer continue it | T11, with one model |
| 3. The switch | Requests use the choice, and conversations save it. Footer label, menus and ring per conversation. When `engine.json` is written, **all rules for the default** (4–6), every caller that activates, no default (44), the question in 47, suggestions, onboarding, the rest of the CLI rules. **Use** becomes **Make default**, and "connection" becomes "provider" in the app's text, in the current layout | Yes | T3, T7–T10, T12–T15, T18, T19, T21, T23–T26, T28–T32. T4, T11 and T33 again, through the app and with two models |
| 4. Menu | Search, long lists with **Show in menu**, `/model`, "Use as default for new conversations" | Yes | T16, T27 |
| 5. Settings | Expandable cards, model rows and editor, default section, hidden profile rows | Yes | T17 |

- **Phase 2 saves nothing new.** Requests still follow the active connection there, so a choice saved or kept then could be out of date by phase 3. A conversation continued in such a build loses its choice, as with any older version, and asks once (47, 51).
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
| D10 | Someone else's `engine.json`, also one edited by hand | Used as it is, and left alone by this version until the user chooses a default (48a) | An edit no longer changes the saved provider, only new conversations |
| D11 | Suggestions for CLI agents | None | People who use only CLI agents lose them. Each one is a message in the agent's session today |
| D12 | The name | "Provider" in the app, `Connection` in code and files | Two words for one thing, for those who read both |
| D13 | Where settings live | On the provider, with overrides per model (28a) | Editors have to show where a value comes from |
| D14 | Redirects | Never followed, also when loading models (41a) | A server that has moved needs its new address entered |
| D15 | A key after an address changes | Entered again, also for another path on the same server (26) | One more step after correcting a typo in the path |

## Not verified

- No build, test or model request was run for this spec. Behavior was read from the source.
- The three bugs under "Bugs this has to fix" weren't reproduced.
- Real CLI agents weren't tried: how each reacts to an unknown model, and what it reports as `availableModels`, has to be checked before phase 3.
- The previous release wasn't run on files from this design. T25 uses a copy of its types.
- Which component can carry search in the footer menu is open until phase 4.
