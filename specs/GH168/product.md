# A model and effort for each conversation, with a default

> Spec for #168. The implementation plan is in `tech.md` next to this file. Statements about current behavior were read from `main` @ `1320075b`.

## Summary

Uncaged has one active provider for the whole app, with one current model and one effort. Changing any of them in one conversation changes them in all.

This spec separates three things that **Use** mixes today.

- **A provider** is a service or program that runs models, and the access to it: an address with a key, or a command. It lists its models.
- **The default model** is one model on one provider. New conversations start with it.
- **A conversation's model** is what that conversation uses. Changing it affects nothing else.

**A provider's settings are the defaults for its models, and each model can override them (28a).**

**"Connections" become "providers" throughout the app (22b).** That's what people call them: OpenRouter is a provider with many models behind it. This document says "provider" everywhere, also for what today's app calls a connection.

## Problem

1. **A change in one pane affects every pane.** Pick another model in one conversation, and the others use it from their next request, without anyone choosing that.
2. **It can happen during a task.** The provider is looked up for every request, including those that return tool results. Switching in one pane can hand another pane's half-finished task to a different model.
3. **A conversation doesn't remember its model.** Reopening yesterday's conversation continues it with whatever is active today, possibly at another provider.
4. **Use is unclear.** It switches a provider, but people choose models. Which model you get depends on what was last picked there.
5. **Effort is saved per provider**, though the levels and the best choice depend on the model.
6. **Editing switches.** Saving any change to a provider, such as a new key, makes it the active one.

## Goals

- Each conversation has its own model and effort, and keeps them after a restart.
- One clear default for new conversations.
- Settings shows each provider's models. They use the provider's settings, and each can have its own.
- **A conversation's history only goes where the user sent it.** Every request has a known destination before it's made. If that destination is missing, unreadable or has changed, nothing is sent and the user is asked.
- Existing setups keep working without any action, including `engine.json`, `UNCAGED_*` variables and `script/uncaged-setup`. Conversations from before the upgrade ask once which model to continue with (47).

## Non-goals

- Choosing models automatically, or falling back to another when one fails.
- Different models for different kinds of work inside one conversation.
- A default model per agent profile or per project. See Open questions.
- Running child agents. The local engine doesn't offer them today.
- Signing in to a provider with a subscription, and moving keys to the system's keychain. Both are separate work, and nothing here stands in their way (see Follow-ups).

## Behavior

"The footer" is the row under the agent input, with the model button. "A turn" is one user message and everything the agent does until it finishes.

### The default model

1. At most one model on one provider is the default.
2. A new conversation starts with the default, whichever pane it's opened in and whatever other conversations use. Its first message goes to the model its footer shows, even if the default was just changed elsewhere, such as in a second copy of Uncaged.
3. Changing the default affects new conversations, and conversations with no messages whose model wasn't chosen by hand. It never affects a conversation that has messages: not its model, and not that model's settings.
4. Connecting a provider when there's no default makes that provider's suggested model the default. It doesn't replace an `engine.json` that's someone's own (48a). This covers first use and onboarding. If the provider has no suggested model, the user is asked to choose one.
5. Connecting another provider, or saving changes to a provider, doesn't change the default. The message after connecting says what the default is and offers **Make default**. Today both switch the whole app at once.
6. Removing the default's provider leaves no default. Uncaged doesn't pick another by itself, since that would send new conversations to a provider nobody chose. Removal says so first, and Settings then shows "Choose a default model".

### A conversation's model

7. Choosing a model or effort in the footer changes only that conversation. Every other conversation, the default and Settings stay as they were.
8. A conversation's model is fixed when its first message is sent.
9. The conversation keeps its model and effort after closing the tab and after a restart. A choice is saved when it's made, not when the next message is sent.
10. A conversation has one model wherever it's shown. When it moves to another pane, the footer there shows the same one.
11. A fork starts with the model and effort of the conversation it came from. After that they're independent. The same goes for any other conversation made from part of an existing one.
12. **A turn keeps its model and effort.** A change made while the agent is working applies to the next message. Everything the agent does by itself stays with the turn's model: returning tool results, automatic retries, and continuing after a command ends or is handed back to it. Settings that limit what can be sent, such as **Don't send**, still apply at once (32).
12a. **A turn ends when the user sends something new**: a message, a question about a running command, or an accepted suggestion. That starts a turn with the model in the footer at that moment, even if the message has to wait for something to finish first. Finished tool results that go along with a new message are part of the history, and go to the new turn's model.
12b. If Uncaged can't tell which model a turn was using, the agent doesn't continue by itself. The user can resume it.
12c. **Work from an ended turn doesn't continue.** If a command from an earlier turn finishes after the user has sent something new, the agent isn't started for it, and its result isn't sent to any model. The output stays in the terminal, and the user can attach it to a message.
13. When the user resumes or retries, such as after an error or a restart, it uses the model shown in the footer. Switching model is a common way to get past an error.
14. A queued message uses the model shown when it's sent, not when it was queued, and always goes to the conversation it was queued in, whatever the pane shows by then. If it can't be sent (40, 44), it stays in the queue with its attachments, and what's typed in the input isn't touched. The prompt of `/compact-and` is the exception: it belongs to the compaction's turn (#149, 23a).
15. Background suggestions about a conversation go only to a model that has just answered in it, and so already has the history. There are none after an error, a cancelled turn, a turn that sent nothing to a model, or a restart, until the next reply. If the user has chosen another model since, that one receives nothing until the next message.
15a. Suggestions without a conversation use the default. CLI agents get no background suggestions, since each would be a message in the agent's own session.

### Choosing in the footer

16. The model button shows the conversation's model and effort, as it does now. It says "Choose a model" when there is none (44).
17. Its menu lists models grouped by provider, for all usable providers, with the current one checked. The default is marked "Default".
18. The menu has a search field that matches model and provider names. It searches every model of every provider, including those not listed (21).
19. The menu has "Use as default for new conversations" for the current model, unless that comes from `engine.json` or a variable (49), and "Manage models", which opens Settings.
20. `/model` and its keyboard shortcut open this menu. Today they open Settings.
21. **Long lists.** A provider with 20 models or fewer lists them all. With more, such as OpenRouter, the menu lists the suggested models, the default, this conversation's model, and any the user has turned on with **Show in menu**. Search finds the rest.

### Settings → Models

22. Each provider is a card with its name, address or command, and status, and can be expanded to show its models. The name can be changed. Two accounts at the same service are two providers, such as "OpenRouter" and "OpenRouter (work)": for an API provider that's already there, the gallery offers **Add another account**. **Use** and the "Active" and "In use" badges are gone, here and in onboarding.
22a. Providers are grouped by how they're reached. The groups match those shown when adding one, and a group without providers isn't shown:

    | Group | Examples | Access |
    |---|---|---|
    | **API providers** | Anthropic, OpenRouter, a custom endpoint | An address, and usually a key |
    | **Local models** | Ollama, LM Studio | An address on this computer |
    | **Agents** | Claude Code, Codex | A command that's already signed in |

22b. The app says "provider" wherever it says "connection" for this today. Files, variables and script options keep their names, such as `connections.json`.
23. Adding a provider loads its models at once. While loading, and if it fails, the card says so and offers **Try again**. The suggested models, and a model ID typed by hand, can be used either way.
24. Each model shows its context window, maximum output and effort. The default has a "Default" badge. The others have **Make default**.
25. Per model, the user can override the provider's settings (28a), set the context window and, on long lists, turn on **Show in menu**. A CLI agent's models have only effort, **Effort levels** and **Show in menu**, because the others don't reach the agent.
26. The provider's editor has its name, access (address and key, or command) and the settings its models inherit (28a). Models and access are no longer edited in one form. Changing the address says that conversations using this provider will continue at the new one. The key has to be entered again, unless only a trailing slash changed: one server can host several providers under different paths. The same goes for an address changed in the file.
27. Long model lists have a search field.
28. Every control can be reached and used with the keyboard, and the state of a card or badge is also given as text.

```
Default model
  claude-sonnet-5-5 · Anthropic (Claude)                         [ Change ]

API providers
  v Anthropic (Claude)      api.anthropic.com      Ready         [ Edit ]
      claude-sonnet-5-5   1M window · 64K output · High  Default [ Edit ]
      claude-haiku-5-5    200K window · 64K output       [ Make default ] [ Edit ]
  > OpenRouter              openrouter.ai          Ready · 312 models [ Edit ]

Local models
  > Ollama                  localhost:11434        Couldn't load models [ Try again ]

Agents
  > Claude Code             claude                 Ready         [ Edit ]
```

The names and numbers are examples. The layout is a sketch, and the implementation uses the app's existing cards, badges and button themes.

### Provider settings, and overriding them per model

28a. **The first of these that has a value applies: the conversation, the model, the provider, what's known about the model, the built-in default.** This holds for every setting below, except the context window (28c). Only effort can be set in a conversation.

    | Setting | Provider | Model |
    |---|---|---|
    | Effort | Yes | Yes |
    | Maximum output | Yes | Yes |
    | **Send effort**, **Send reasoning back** | Yes, new | Yes |
    | **Effort levels**, **Send effort as** | Yes | Yes, new |
    | Headers | Yes | Yes, new (28d) |
    | Context window | Yes, new, only for unknown sizes (28c) | Yes |
    | Address, key, command | Yes | No (28e) |

28b. **Inherited values are visible.** A model's editor shows what applies and where it comes from, such as "High (from provider)". Changing it makes it the model's own, and "Use provider's setting" removes it again. If the provider has its own **Effort levels**, a model can also choose "Detect automatically". Changing a setting on the provider reaches every model without its own.
28c. **A provider's context window is only a fallback**, for models whose size isn't known, as with some local servers. It never replaces a size that the provider or Uncaged's list reports, because sizes differ a lot between models.
28d. **Headers add up.** A model's requests carry the provider's headers and its own. If both have the same name, the model's is used. Neither can replace the headers Uncaged controls, such as the key or the OpenCode Go session (#136). If a header is invalid, requests it applies to aren't sent, and the error names it. That includes a provider's invalid header that a model would replace. Only OpenAI-compatible providers have headers, as today. The editor for them is #173. Until then they're only set in the file, and secret values don't work yet.
28e. A model can't have its own address, key or command. That would be another provider, and a conversation's history could go somewhere its provider doesn't show.
28f. **Limit for now: a model can't leave out a provider's header.** It can only add headers or replace a value. If one model must not get a header, set that header on the models that need it instead of on the provider. The model's editor says so next to inherited headers. Every other inherited setting can be replaced for one model, such as effort with "No preference".

### Effort and limits

29. Effort follows 28a. A model without its own uses the provider's saved effort, so nothing changes on upgrade.
30. A conversation uses the effort saved for its model until the user picks another in the footer. That choice belongs to the conversation. The menu offers:
    - the model's levels,
    - "No preference", which sends no effort. It's called "Default" today, which could now also mean the provider's setting or the default model,
    - "Use saved setting", which removes the conversation's own choice.
30a. **Send effort** and **Send reasoning back** are changed in Settings only, because they apply to every conversation with that model. When effort isn't sent for a model, the footer says "Effort not sent" instead of showing a level, and its menu links to the setting. Today, picking a level in the footer turns sending on again for all conversations.
31. Choosing another model in a conversation drops its own effort choice, and the new model's saved effort applies. Levels differ between models, so carrying one over would be a guess. Choosing the same model again changes nothing.
32. Changes in Settings reach conversations as follows:

    | Setting | Applies to | From |
    |---|---|---|
    | Saved effort | Conversations without their own choice (30) | The next message |
    | Every other setting in 28a | Every conversation using a model it applies to | The next request |
    | Key, address, command | Every conversation using the provider | The next request |

33. The context ring, its details and the "won't fit" warning use the conversation's own model. When the size isn't known, such as after moving from a CLI agent, they say so.

### Switching during a conversation

34. The whole conversation goes to the new model with the next message, as it does today after a switch. If it was compacted (#149), that's the summary and what followed.
35. Reasoning from the previous model isn't sent to the new one. This is already the case.
36. If the conversation doesn't fit the new model's window, the "won't fit" warning (#139) says so before anything is sent. Once automatic compaction exists, it makes room instead where it can (#149, 41a). Switching back is always possible.
37. **CLI agents keep their own history.** An agent such as Claude Code receives only the new message, not the earlier conversation. When a conversation that has messages starts a new session with a CLI agent, the footer says so once: "Claude Code won't see the earlier messages." This happens when moving to the agent, coming back to it from another model, and forking. Resuming with a new session sends the last message again.
38. A CLI agent's session ends when the conversation moves to another provider, whether that's a CLI agent or not. Coming back starts a new one. Otherwise the agent would continue without the messages in between.

### CLI agents

39. A CLI agent is listed like any other provider. Its models are those it has reported, or the suggested ones before its first session, plus "Agent's own default".
39a. If a CLI agent refuses the chosen model, or it isn't clear whether it accepted it, the message isn't sent, and the error offers "Agent's own default". If the agent says it can't switch models at all, it runs with its own, and the footer says so. The same goes for effort: the footer shows a level only once the agent has accepted it.
39b. An agent isn't given the keys and settings of other providers, such as `UNCAGED_API_KEY`, when it's started.

### When a model can't be used

40. If a conversation's provider was removed or can't be used, the footer shows the model's name with a warning, and a message isn't sent. The text and attachments stay where they were, and nothing that's running is cancelled for it. The user is told why, such as a missing key or an invalid header (28d), and can choose another model or open Settings.
41. Uncaged never replaces a conversation's model with the default or any other. The history may contain things the user wouldn't send to another provider, and prices differ. When a conversation has messages but its model isn't known, it asks (47).
41a. **A server can't pass a conversation or a key on.** Uncaged never follows a redirect, neither for a conversation nor for loading the list of models. The error names the server it pointed to, so the user can change the provider's address if that's right.
41b. **A key only goes to its provider's own address**, and to what's below it. The exceptions are fixed addresses Uncaged knows for a named service, such as Ollama, LM Studio or OpenCode Go. Anything else asked while loading models is asked without the key. Some LiteLLM and llama.cpp servers with a key then report less, unless the address is entered without `/v1`.
42. A model the provider no longer lists is still sent, since lists can be incomplete. If the provider refuses it, its error is shown.
43. Adding a removed provider again doesn't reconnect old conversations, even with the same name and address. The user chooses a model once in each.
44. With providers but no default, a new conversation shows "Choose a model" and doesn't send until one is chosen.
45. With no provider at all, the current "No model is connected" message stays.

### Upgrading, `engine.json` and scripts

46. The active provider with its model becomes the default. The user does nothing, and new conversations behave as before.
46a. A setup in `engine.json` is added to the providers only on the first start, when there's no `connections.json` yet. Later it's used as described in 49, so a removed provider can't come back from that file.
47. **When a conversation has messages but no known model, Uncaged asks once before sending.** That's the case for conversations from before the upgrade, and when the saved choice was damaged, lost or written by a later version. The question offers the default first, so it's one click: "Continue with claude-sonnet-5-5 · Anthropic (Claude)" or "Choose another". The conversation keeps the answer.
48. `engine.json` keeps its format. When the default is a saved provider's model, the file describes it, and scripts that read it keep working. With no default there's no file, as today without an active provider.
48a. **Uncaged only changes an `engine.json` it wrote itself.** It marks the file, and notices any change made to it. A file that a person or script wrote or edited is theirs: Uncaged uses it (49), but doesn't overwrite or delete it. Only choosing a default replaces it, and that says so first. Uncaged's own file is updated with the default, and removed with it. A file from before this version is Uncaged's if it has the same effect as the one Uncaged would write.
49. If `engine.json` is someone's own (48a), or `UNCAGED_PROVIDER` is set, that setup is the default for new conversations, shown as "From engine.json" or "From UNCAGED_PROVIDER". The variable wins over the file, as today. While it's set, choosing a default is saved but doesn't apply yet, and Settings says so. `UNCAGED_MODEL`, `UNCAGED_BASE_URL`, `UNCAGED_API_KEY` and `UNCAGED_ACP_COMMAND` only matter together with it.
49a. Such a setup is one address or command with one model. A conversation started with it stays with exactly that. If the setup later has another address, command or model, or is gone, the conversation asks for a model (40). A changed key doesn't matter. Today it would silently follow.
50. `UNCAGED_ENABLED=0`, `"enabled": false` in `engine.json`, or deleting that file while a default is saved, turns the engine off for every conversation, as today. `UNCAGED_PROVIDER` or `UNCAGED_ENABLED=1` still overrides a disabled file. Choosing a default in Uncaged turns the engine on again, as **Use** does now. Nothing else turns the engine on again, such as an upgrade, saving a key or removing a provider. A file that can't be read turns the engine off too, as today, and the error says so.
50a. **Editing `engine.json` by hand** therefore makes it the setup for new conversations, exactly as written, with its output limit, effort and headers. The exception is a changed address with the same key: that isn't used until the user confirms that the key belongs there, by removing Uncaged's mark from the file. Conversations that use a saved provider keep that provider's settings. Settings shows that new conversations use the file. **Effort levels** are the exception: Uncaged updates them there itself, so a change to only those is overwritten. If a provider is removed while such a file still contains its key, the message says so.
51. An older version of Uncaged can open the same files. It sees the default as the active provider, and ignores the models saved in conversations. Without a default, it shows no active model until one is chosen there. **It follows its own rules for `engine.json`:** it can overwrite or delete a file that's someone's own, turn the engine on by that, and add a provider from it when there are none. Anything it saves again loses what it doesn't know: the new settings from 28a and **Show in menu** in `connections.json`, the service of a second account (22), which then shows as a custom endpoint, and the model of a conversation it continues. If it saves any change to the providers, all conversations ask once after coming back (47), because an older version can give a new provider the identity of a removed one.

### Privacy

52. The saved choice holds the provider's ID, the model ID and the effort. For a setup from `engine.json` or variables, it holds a fingerprint of the address or command. It never holds a key, header or address.
53. The choice isn't sent to the provider, apart from the model and effort fields every request already has.
54. Uncaged never puts a key or secret header into an error, a log, or what it saves about a request. This can't cover what a model writes in its answer, which is shown and saved as it is.

## Acceptance criteria

- [ ] No request reaches a server that the conversation's user didn't choose, in any of these cases: a removed or re-added provider, a changed default, a changed `engine.json`, a damaged saved choice, a restart (6, 12b, 12c, 15, 41, 43, 47, 49a).
- [ ] Two conversations in split panes use different models at the same time, and requests go to the right provider for each (7, 12).
- [ ] Switching one pane during another pane's task doesn't change that task (7, 12).
- [ ] After a restart, each conversation continues with its own model and effort (9). One from before the upgrade asks once (47).
- [ ] A new conversation uses the default, even next to one that uses another model (2).
- [ ] Changing the default leaves existing conversations alone (3).
- [ ] Saving a provider's key, or adding a provider, doesn't change the default (5).
- [ ] Removing a provider never sends a conversation somewhere else (6, 40, 41).
- [ ] A provider with hundreds of models can be used from the menu and Settings without scrolling through them all (18, 21, 27).
- [ ] A redirect from a provider's server doesn't send the conversation anywhere (41a).
- [ ] Changing a provider's setting reaches all its models except those with their own value (28a, 28b).
- [ ] **Use** is gone, and the default is always visible in Settings (22, 24).
- [ ] Switching between two CLI agents reaches the second one (38).
- [ ] An existing setup, a hand-written `engine.json` and `UNCAGED_*` variables work without changes, and Uncaged doesn't overwrite a setup it didn't write (46–51).
- [ ] A key never reaches another address, another agent, an error message or a saved conversation (39b, 41a, 41b, 54).

## Open questions

Each has a recommended answer, used in the rest of the spec.

1. **Should a new conversation take the default, or the model of the pane it's opened from?** Recommended: always the default (2). It's predictable, and changing it takes one click.
2. **Should a model change during a turn apply at once?** Recommended: no, with the next message (12). Mixing models inside one tool loop loses reasoning that some providers require.
3. **Where should the line for long lists be?** Recommended: 20 models (21). The alternative is to list only chosen models for every provider, which adds a step for small ones.
4. **What should happen when the default's provider is removed?** Recommended: leave it empty and ask (6). Today the first usable provider takes over silently.
5. **Should agent profiles set a model?** Recommended: not in this change. Warp's profiles have a "Base model" that the local engine ignores. A profile could later point at a provider and model.
6. **Should conversations follow a provider whose address is edited?** Recommended: yes, and the editor says so (26). Moving a local server to another port would otherwise interrupt every conversation. The key is already dropped when the server changes.
7. **Should old conversations ask once, or continue with the default?** Recommended: ask (47). It's one click per old conversation, and never sends history somewhere unnoticed. Recording what was active at the upgrade was considered, and can't be kept right when an older version is used in between.
8. **Should effort chosen in the footer be saved for the model?** Recommended: no, only for the conversation (30). Settings is the place for lasting choices.
9. **Should the app say "provider" instead of "connection"?** Recommended: yes, in everything people see (22b). Files and code keep their names, so older versions and scripts keep working.

## Follow-ups

- Let the user answer the question in 47 for all old conversations at once.
- A default model per agent profile or project.
- A separate model for summaries (#149) or background suggestions.
- Passing the earlier conversation to a CLI agent when switching to it.
- **Leaving out a provider's header for one model** (28f), if someone needs it.
- **Subscription providers.** A fourth group for services that let other apps use a subscription. They'd work like API providers, with a sign-in that's renewed instead of a key.
- **Keys in the system's secure storage**, with a file as the fallback. On macOS that first needs an Apple Developer ID, because the keychain otherwise asks again after every update.
- Child agents that inherit or choose a model, if the local engine offers them.
