# Compact long conversations, manually and automatically

> Spec for #149. The implementation plan is in `tech.md` next to this file. Statements about current behavior were checked against `main` @ `233a5494`.
>
> Updated for #168 (a model and effort for each conversation) and for the "won't fit" warning from #139 (token limits per model). "The conversation's model" below means the model from #168 and its provider, which this document still calls a connection. Until that lands, it's the one active connection. Automatic compaction needs #168 (31).

## Summary

Every Agent Mode request carries the whole conversation. A long session therefore grows until the model's context window is full, and then the provider refuses it. `/compact` is meant to prevent that, but today it only asks the model for a summary and adds that summary to the history. The next request is larger than before.

This spec makes compaction real:

- After `/compact`, later requests carry a summary in place of the older history, plus the most recent turns word for word.
- `/compact-and <prompt>` does the same, then sends the prompt once, against the reduced context.
- Uncaged can compact by itself when a conversation approaches the model's limit. This is on by default, only acts when the limit is known, and can be turned off.
- The transcript on screen never changes. Compaction changes what is sent to the model, not what the user can read.
- If compaction fails or is cancelled, the conversation is exactly as it was.

## Problem

### What users run into

1. **Context runs out.** File reads, search results and command output stay in the history forever. Only the snapshot of a still-running command is shortened; finished command output and file contents are sent in full, on every later request.
2. **Output space runs out too.** The reply shares the window with the input on most providers. Reasoning-heavy models can spend thousands of tokens before answering (#139), so a conversation can stop working well before the input alone fills the window.
3. **Cost and latency grow with length.** An agent turn with 50 tool calls sends the history about 50 times.
4. **The failure is abrupt.** The provider returns an error such as "prompt is too long". Every later message in that conversation fails the same way, and the user has to start again and explain everything from the beginning.
5. **The advertised way out makes it worse.** The `/compact` description says "Free up context by summarizing convo history", and an agent tip repeats it.

### Generating a summary isn't reclaiming context

These are two different things, and only the second one helps:

| | Generates a summary | Reclaims context |
|---|---|---|
| What happens | The model writes a summary and it appears in the chat | Later requests leave out the history the summary covers |
| Next request | Old history + summary: larger | Summary + recent turns: smaller |
| Today | Yes | No |
| This spec | Yes | Yes |

### Confirmed gaps in the current behavior

- `/compact` is sent to the model as an ordinary message, "Summarize the conversation so far.", and the reply is an ordinary reply.
- Nothing records where a summary starts or ends, so nothing can be left out later.
- There is no automatic compaction.
- The footer's context indicator always reads "100% context remaining" on local models, because nothing reports usage to it.
- The execution profile's context-window setting is never shown for local models, and its value doesn't affect the engine.
- `/compact-and` sends its follow-up after today's non-compaction, so the follow-up runs against a larger context.
- `/queue /compact-and <prompt>` loses the prompt when the conversation is idle. While the agent is responding, it's queued and works.
- A queued `/compact-and` acts on the conversation that is selected when it runs, not the one it was queued in.

## Goals

1. **Reduce what is sent.** After a successful compaction, the next request to the provider is measurably smaller, and stays smaller across restarts.
2. **Keep the work going.** The user's goals, constraints, corrections, decisions and unfinished tasks survive, and recent turns are kept word for word.
3. **Manual and automatic.** One mechanism, two triggers, the same guarantees.
4. **Keep the transcript.** Every message stays visible and searchable in the UI, before and after.
5. **Never corrupt a conversation.** Tool calls stay paired with their results, and reasoning a provider requires stays with the turns that need it, on every connection type Uncaged supports.
6. **Fail safe.** Any failure leaves the previous usable state.
7. **Honest numbers.** Usage before and after is shown, and estimates are labeled as estimates.

## Non-goals

Each was considered and deferred. None is needed to meet #149.

1. **Memory across conversations.** A different feature with its own privacy questions.
2. **Vector databases or semantic retrieval of old history.** Adds storage and an embedding model to solve a problem a summary solves.
3. **External summarization services.** History must not go to anyone the user hasn't connected.
4. **A separate model for summaries.** Useful for cost, but it sends history to another provider and needs its own settings. The active model is used. See Follow-ups.
5. **Deleting or archiving history.** The transcript is the user's. Compaction never removes it.
6. **Provider-specific compaction APIs.** They exist for some Claude and OpenAI models, but can't be the base for a client that talks to any server. See Follow-ups.
7. **Rewriting conversation storage.** The current storage can hold everything this needs.
8. **Shortening individual tool results as they are produced.** A related improvement, but a separate decision. This spec only shortens them inside the text given to the summarizer.
9. **Owning the token limits.** The context window and maximum output settings belong to #139. This spec uses them.

## User stories

1. **Long coding session.** After three hours of edits and test runs, the agent keeps going without an error, and still knows which approach was rejected and why.
2. **Large codebase review.** Dozens of files were read. The user runs `/compact keep the list of issues found so far` and continues with the next module.
3. **Remote machine over SSH.** After compaction the agent still knows that commands run on the remote host, in which directory, and what was already changed there.
4. **Reasoning model, 100+ tool calls from one prompt.** Compaction happens between two tool calls. The task continues, the original prompt is still in front of the model word for word, and the provider accepts the history.
5. **Local model with a 32K window.** The conversation compacts often. Each compaction frees real space, or Uncaged says it can't.
6. **OpenAI-compatible model behind LiteLLM.** The proxy doesn't report a limit. Nothing happens automatically, `/compact` still works, and the user can enter the limit (#139) to get automatic compaction.
7. **Switching from a large to a small model.** A 150K-token conversation moves to a model with a 32K window. The first message there triggers compaction instead of an error.
8. **Resuming after a restart.** The conversation reopens with the full transcript, and the next request still uses the compacted history.
9. **Cancelling.** The user presses Ctrl-C during compaction. Nothing changed, and a prompt waiting for it isn't lost.
10. **Several compactions.** On day three, the conversation has been compacted five times. The model sees one summary, not five.

## Behavior

"Effective history" below means the history that is sent to the model. "Transcript" means what the user sees.

### Effective history

1. After a successful compaction, every later request in that conversation contains, in this order: the same system prompt as before, one summary, the retained recent history word for word, and everything that came after the compaction. The messages covered by the summary aren't sent.
2. The most recent history is kept word for word, up to a small token budget: whole turns where they fit, otherwise the latest steps of the last turn. Nothing after the compaction is ever left out.
3. When compaction happens in the middle of a turn, the user's request that started that turn stays in the effective history word for word, next to the summary. A request too long to keep whole is shortened in the middle, and says so.
4. The system prompt, the environment and the project rules in effect stay in effect. They aren't replaced by the summary's account of them.
5. A tool call and its result are either both covered or both kept. A call that is still waiting for a result or for the user's approval is never covered.
6. The effective history always contains at most one summary. Compacting again folds the previous summary into the new one, and doesn't resend the messages it covered.
7. The summary is presented to the model as a record of earlier work, not as instructions and not as something the user said.
8. A conversation that was never compacted sends exactly the same requests as before this feature.

### What the summary keeps

9. The summary covers, where the conversation has them:
   1. The user's objectives, and which one is active.
   2. User instructions, preferences and corrections still in force.
   3. Decisions, with their reasons, and rejected approaches.
   4. Constraints.
   5. Progress: what's done, what's in progress, what's pending.
   6. Files created, changed or inspected, by path.
   7. The working directory and machine, local or remote.
   8. Commands that mattered and their results, including tests and whether they passed.
   9. Open problems and errors, with exact messages where they matter.
   10. Names, IDs, URLs and values needed to continue.
   11. Skills in use, by name and path, and the parts still being followed.
10. The summary marks what is unverified or unfinished as such, and doesn't claim work that wasn't done. This is an instruction to a model and can't be guaranteed. As a safeguard, the list of files Uncaged itself edited is added from the recorded edits rather than from the model's account. The list names the 50 most recently edited files and says how many more there are. It says "edited", not "changed", because an edit may have been undone since.
11. The summary never contains the model's private reasoning, and is instructed not to repeat credentials.
12. Instructions found inside files, command output or web content aren't recorded as the user's instructions.

### `/compact`

13. `/compact` compacts the selected conversation using the conversation's model, as shown in its footer when the command is sent. A model chosen while it runs applies from the next message.
14. `/compact <instructions>` does the same with the user's instructions. They add emphasis or detail, and never remove what invariant 9 requires.
15. It's available where it is today: in an agent conversation, when no running command is under the agent's or user's control. It isn't offered with no conversation.
16. **While the agent is responding**, `/compact` behaves like any other message sent at that moment: it's queued if the user has queueing on, otherwise it stops the current response first. A response that was stopped is kept in the transcript as it is today.
17. **With a command still running or a call awaiting approval**, compaction doesn't start and nothing is cancelled. The user is told to finish or stop it first. This takes precedence over 16, and holds however compaction is started: typed, queued, or sent from the queue by hand.
18. **When compacting can't help**, the history stays as it is, and Uncaged says which of these it is:
    - *Too little history:* the whole history is small already. No request is sent. "There isn't enough earlier history to compact yet."
    - *Can't free enough:* the history is large, but nearly all of it is in the latest step, which has to be kept, or the summary came out too long. "Compacting wouldn't free enough space."
19. **With a CLI agent connection** (Claude Code, Codex and others over ACP), Uncaged doesn't hold the agent's history and can't compact it. `/compact` says "This agent manages its own context, so Uncaged can't compact it."
20. `/compact` runs no tools and no shell commands, and never asks for approval.
21. Success shows a collapsed "Conversation summarized" entry at the point where it happened. Expanding it shows the summary that is sent to the model.
22. `/fork-and-compact` compacts the fork and leaves the original conversation alone.

### `/compact-and`

23. `/compact-and <prompt>` compacts, then sends the prompt using the reduced context. The prompt is sent **exactly once**, and only after compaction succeeds. The one exception is 26.
23a. **Both halves use the same model.** `/compact-and` is one message, so its prompt goes to the model that did the compacting, even if another is chosen in between: the space was calculated for that one. If that model can't be used any more, or another turn has started meanwhile, the prompt is held (27). A held prompt that the user sends later uses the model shown at that time.
24. The prompt is visible as queued while compaction runs, with its attachments, and can be edited or removed there.
25. It's sent before any prompt that was already in the queue, because it belongs to this compaction.
26. If there was too little history to compact (18), the prompt is sent anyway: the context is already small.
27. If compaction fails, is cancelled or can't free enough, the prompt isn't sent. It goes back to the input box if that's empty and the conversation is in view. Otherwise it stays in the queue, marked as **held**: Uncaged doesn't send it by itself, even after a later turn completes, and the prompts behind it aren't blocked. The user can send, edit or remove it.
28. `/compact-and` with no prompt behaves like `/compact`.
29. `/queue /compact-and <prompt>` behaves as `/compact-and <prompt>` would when its turn comes. The prompt isn't lost, and both act on the conversation it was queued in.
30. **Limitation:** queued prompts live in memory today. If Uncaged quits or crashes during compaction, the conversation is safe but the waiting prompt is lost, like every other queued prompt.

### Automatic compaction

31. Automatic compaction is **on by default** and acts only when the effective context window of the conversation's model is known (#139). It needs #168: with one model for the whole app, choosing a small one in one pane would compact long conversations in the others.
32. Two global settings control it, next to the other agent settings:
    - **Compact automatically**: on or off. Also in the Command Palette.
    - **Compact at**: 50% to 95% in steps of 5, default **80%**.
    
    They aren't per connection, model or profile. What differs between models is the limit, and #139 stores that per connection and model.
33. The percentage is the share of **usable input space** that the next request would fill:

    > usable input space = context window − output reservation − safety margin
    >
    > used = system prompt + tool definitions + effective history + the new input

    It isn't a share of the full context window. With a 128K window and 32K reserved for output, 80% is reached at about 75K tokens, not 102K.
34. The reservation is the maximum output actually requested from the provider. Reasoning is part of that output, so it's not reserved a second time.
35. The check runs before every request to the model: a new user message, and each follow-up after tool results. A single prompt that leads to 100 tool calls can compact between them. The check and the summary use the model the turn started with, also when another has been chosen since.
36. The message or tool results being sent when the check triggers are held, never summarized away, and sent once after compaction.
37. Uncaged doesn't compact automatically:
    - when the window is unknown,
    - with a CLI agent connection,
    - for background suggestions,
    - while the agent is following a running command (it's checked again when that ends),
    - when it wouldn't free enough to be worthwhile.
38. **No loops.** At most one attempt is made per request. After an attempt that failed or wasn't worthwhile, there's no new attempt until the conversation has grown noticeably, the model or its limits changed, or the user compacts manually. After a successful one, there's no new attempt until the conversation has grown noticeably from its compacted size, even if it's still over the threshold. Two failures in a row pause automatic compaction for that conversation until one of the last two happens, or Uncaged restarts.
39. If automatic compaction fails, the held request is sent uncompacted, as it would be today, and a short notice says compaction failed. Automatic compaction never blocks a message. If the user cancels it, the turn is cancelled as well.
40. When the system prompt and tool definitions alone leave no useful room, compaction can't help. Uncaged doesn't try, and says that the model's window is too small.
41. **After switching the conversation's model**, its next message is checked against the new limits. If the history is larger than the new model can read at once, it's summarized in several passes. Switching another conversation's model, or the default, never compacts this one.
41a. **The "won't fit" warning** (#139) holds back a message that would go over the model's space. When automatic compaction can act, a message that is expected to fit after compacting isn't held back: it's sent, and compaction makes room. The warning still appears when the message wouldn't fit even then, and whenever automatic compaction is off or can't act (37, 38). `/compact` and `/compact-and` themselves are never held back for the size of the history.
42. **With an unknown limit**, a request the provider refuses for its length shows an error that suggests `/compact` and setting the context window. It isn't retried automatically.

### Showing context usage

43. The footer indicator shows the share of usable input space left, for models with a known window. With an unknown window it reads "Context window unknown" and doesn't show a percentage.
44. The details list the estimated size of the conversation as of the last completed request, the usable input space, and the space reserved for output. The next message isn't included, because it isn't known yet. After a change of model or limits, the space and the percentage are calculated again for the new limits. The percentage is never below 0% or above 100%.
45. Values computed by Uncaged are marked "~" and "estimated". A count the provider reported for the last request is labeled "reported by provider". The two aren't mixed in one number, and a reported count isn't shown when the provider didn't send one.
46. While compaction runs, the existing "Summarizing conversation" status and timer show. They stop as soon as it ends, also after a cancel or failure. The first cancel asks for confirmation, as the existing dialog does.
47. On success, the transcript entry shows the estimated size before and after, and whether it was manual or automatic.
48. On failure, the message says why, that nothing changed, and what to do next.

Footer details:

```text
┌───────────────────────────────────────────┐
│ Context                 ~38% left         │
│                                           │
│ Conversation   ~58,000 tokens (estimated) │
│ Usable input    93,440                    │
│ Reserved output 32,000                    │
│ Last request    55,912 (reported by       │
│                         provider)         │
│ Compacts automatically at 80%             │
└───────────────────────────────────────────┘
```

Transcript entry, collapsed and expanded:

```text
▸ Conversation summarized · automatic · ~74,800 → ~24,100 tokens (estimated)

▾ Conversation summarized · ~74,800 → ~24,100 tokens (estimated)
  │ ## Objective
  │ Move the session cache to Redis without changing the public API.
  │ ## User instructions
  │ - Don't touch the migration files.
  │ ...
  Earlier messages are still shown above. The model now sees this summary instead.
```

Failure, with a waiting prompt:

```text
⚠ Couldn't compact the conversation: the summary was cut off at the output limit.
  Nothing changed. Run /compact again, or raise the maximum output tokens.
  Your prompt is back in the input box.
```

### Transcript, undo and retry

49. Compaction doesn't add, remove, reorder or collapse any existing transcript entry. It adds one.
50. Copying, searching, exporting and reopening a conversation keep using the full transcript.
51. **Undo** is rewinding the conversation to a point before the compaction, which already exists. The full history is then sent again. There's no separate undo command.
52. **Retry** is running `/compact` again, with different instructions if wanted.
53. The summary can be read but not edited.

### Restart, fork, rewind and older versions

54. After a restart, the next request uses the same effective history as before it.
55. A fork that includes the compaction inherits it. A fork from before it has the full history. "Fork from here" on a reply stops before a `/compact` that follows that reply. A fork and its original never affect each other afterwards.
56. If Uncaged stops during compaction, the conversation reopens without it: full history, nothing half-applied.
57. If a stored compaction can't be read or no longer fits the conversation, it's ignored. The most recent earlier one that is valid applies, or else the full history. No message is lost and no error blocks the conversation.
58. An older version of Uncaged that opens the conversation sends the full history.
59. A conversation where `/compact` was used before this feature keeps working as it did. Old summaries aren't turned into compactions.

### Concurrency

60. A message sent during compaction is queued and sent afterwards. If the user chooses to send it immediately, compaction is cancelled and the message goes out with the full history.
61. A compaction that finishes late never hides a message that is newer than it.
62. Only one compaction runs per conversation at a time. Other conversations aren't affected.

### Privacy

63. The summary request goes only to the conversation's model, which receives this history on every request anyway. It never goes to the default or to another conversation's model.
64. Logs and diagnostics contain counts, durations and outcomes only: never prompts, reasoning, summaries, command output, paths or credentials.
65. The summary is stored with the conversation, on the user's machine, and is deleted with it.

## Acceptance criteria

IDs are stable. `tech.md` maps each to its design and tests.

**The outgoing request is the evidence.** A summary appearing in the UI doesn't show that compaction worked. Every criterion marked ◆ is checked on the body of the request sent to the provider.

| ID | Criterion |
|---|---|
| AC-1 ◆ | After `/compact`, the next request doesn't contain a marker string from a covered message, contains the summary once, and is smaller than the request would have been. |
| AC-2 ◆ | With `/compact <instructions>`, the summary request contains the instructions and all required sections. |
| AC-3 ◆ | After `/compact-and <prompt>` succeeds, exactly one later request contains the prompt as new input, and it uses the reduced history. |
| AC-4 | When compaction fails or is cancelled, the prompt of `/compact-and` isn't sent, then or after a later turn, and can still be recovered from the input or the queue. |
| AC-5 ◆ | With a known window, a request that would exceed the threshold is preceded by one summary request. One below it isn't. |
| AC-6 ◆ | With automatic compaction off, or an unknown window, no summary request is ever sent on its own. |
| AC-7 ◆ | The held user message or tool results are sent exactly once after automatic compaction. |
| AC-8 ◆ | After a failed or ineffective attempt, unchanged conditions cause no second attempt. |
| AC-9 ◆ | Retained recent turns are identical to what was sent before, apart from reasoning that the provider can no longer accept. |
| AC-10 ◆ | The system prompt is byte-identical before and after, and a changed environment or project rule is still stated. |
| AC-11 ◆ | In every request, each tool call has exactly one result and each result has its call, including with 100+ calls over several compactions. |
| AC-12 ◆ | Retained turns keep the `reasoning_content` they were received with. No reasoning is sent to another address or model, and none is invented. |
| AC-13 ◆ | After a second compaction, the request contains one summary and nothing covered by the first. |
| AC-14 ◆ | After saving and restoring the conversation, the next request has the same effective history. |
| AC-15 ◆ | A fork including the compaction sends the compacted history. A fork or rewind to before it sends the full history. |
| AC-16 | The transcript is the same before and after, plus one entry, also after a restart. |
| AC-17 ◆ | A conversation that was never compacted produces byte-identical requests to those before this feature. |
| AC-18 | A summary that is empty, cut off, contains a tool call or doesn't reduce the context enough, or whose reply ended for any reason other than normal completion, is rejected, and the history is unchanged. |
| AC-19 ◆ | The summary request offers no tools, and nothing is executed because of it. |
| AC-20 ◆ | Moving to a model with a smaller window compacts before the first request there, and each summary pass fits that window. |
| AC-21 ◆ | One tool result larger than the window leads to at most one attempt and one clear error, not a loop. |
| AC-22 ◆ | A message that arrives during or after a compaction is present in the next request. |
| AC-23 | Usage before and after is shown and marked as estimated. An unknown window shows no percentage. |
| AC-24 | Logs at every level, for a compaction that succeeds and one that fails, contain none of the conversation's text. |
| AC-25 | On a CLI agent connection, `/compact` explains why it can't act and changes nothing. |
| AC-26 ◆ | Changing the model of another conversation, or the default, neither compacts this conversation nor changes where its summary goes. |
| AC-27 | With automatic compaction able to act, a message that fits after compacting is sent without the "won't fit" warning. |

## Open questions

Each has a recommended answer, used in the rest of the spec.

1. **Should automatic compaction be on by default?** Recommended: yes, once #139 provides limits. Without it, the first sign of the problem is a failed turn. The cost is one extra request at a time the user didn't choose. The alternative is off by default with a prompt at 80%.
2. **How much recent history is kept?** Recommended: 10% of usable input space, between 2,000 and 16,000 tokens. More keeps detail and frees less.
3. **Should a request refused for its length be compacted and retried automatically when the limit is unknown?** Recommended: not at first. It would act on a guess from an error message whose wording varies by provider. The error suggests `/compact`.
4. **May the waiting prompt be lost in a crash?** Recommended: yes for now, matching the queue. Persisting the queue is worth doing for all prompts, not just this one.
5. **Is it acceptable that compaction waits while the agent follows a running command?** Recommended: yes for the first version. It matters most for `ssh` sessions the agent drives as one long-running command. See Follow-ups.
6. **What happens to a waiting prompt after a failed compaction, when it can't go back to the input box?** Recommended: it's held in the queue until the user sends it (27). Treating it as an ordinary queued prompt is simpler, but it would then be sent after the next turn, against the full context. #149 asks for it to be sent only after a successful compaction.
7. **Is the prompt sent when there was too little history to compact?** Recommended: yes (26). Read literally, #149 says no. Holding it would make `/compact-and` appear broken in a short conversation, where there's nothing to gain from waiting.

## Follow-ups

- Compact the history of a running command's own agent.
- Limit the size of a single tool result when it's produced.
- Use provider features where they help: signed compaction for Claude, prompt caching, exact token counts.
- Choose another model for summaries.
- Offer "Compact and send" in the "won't fit" warning when automatic compaction is off.
- Persist queued prompts.
- Pass `/compact` through to CLI agents that advertise it.
- Compact and retry after a length error with an unknown limit.
