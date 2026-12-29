# OpenCode Go and reusable connection headers

[Issue #136](https://github.com/getuncaged/uncaged/issues/136) lets people use their OpenCode Go subscription directly in Agent Mode. The first release ships the preset and reusable session headers. The second adds header editing and secret values in Settings.

## First release

1. **Connect.** Settings and `uncaged-setup` offer OpenCode Go. Enter a Go API key, choose a chat model and send a message without installing a CLI. A Custom connection using the official Go OpenAI base URL (`https://opencode.ai/inference/go/openai/v1`) gets the same automatic behavior. CLI connections are unchanged.

2. **Choose a model.** A successful refresh with a saved key shows chat models available to its workspace. Without a key, the public catalog is a preview. Exclude decision and embedding models. Show reported reasoning choices and respect manual token limits. Account for input caps in fit estimates. A provider's maximum output does not increase the requested reply size. Keep the last good list and limits for that connection and endpoint available offline. Identify cached results as such until a refresh succeeds, since a previous key may have had different access. Saving a new key during a refresh always triggers another check with the latest settings. A failed refresh shows a useful error and allows manual entry.

3. **Keep a session.** Generate a fresh random ID specifically for each conversation and API base URL. Neither Uncaged's conversation token nor its copied debugging ID determines this value. Keep it across turns, retries, tool replies, model changes, partial rewinds, and reopening a saved conversation. A fork, a new conversation or removing all exchanges starts fresh. Two accounts on the same normalized URL deliberately share the ID within one conversation. Different paths or origins have separate IDs. Independent read-only suggestion requests get temporary sessions.

4. **Send only where intended.** At the official Go destination, send one `x-opencode-session` header and identify the client as Uncaged. Changing the preset URL to a different destination removes its automatic headers. Model discovery never sends a session or custom header. A redirect cannot forward these headers. Other connections without rules behave as before.

5. **Use Agent Mode.** Streaming, reasoning, tool calls and follow-up turns work through Chat Completions. Keep useful error details such as reset times, unknown model names and context limits when the provider supplies them. Keys, session values and secret headers stay out of diagnostics, copied debug details and error messages, including when a gateway echoes them.

6. **Configure another gateway.** Any OpenAI-compatible connection can use the same UUID under a permitted header name. A repeated managed rule with the same source sends one header. Conflicts, duplicate user names, reserved names, unknown sources and invalid values block only the affected connection's request. The error identifies the field and reason without quoting the value. A validation failure sends no request and causes no automatic retry or resume. Other connections stay available. Editing unrelated settings or refreshing models preserves these rules.

### Configuration example

Add this fragment to the desired connection in `~/.uncaged/connections.json` with Uncaged closed. Reopen Settings and activate that connection to apply the edit. If it is already active, save it again. For a standalone setup without a roster, put the same fragment inside `provider` in `~/.uncaged/engine.json` before starting Uncaged. Subsequent Settings saves project the active roster entry into that file.

```json
{
  "headers": {
    "X-Conversation-ID": "${SESSION_UUID}"
  }
}
```

The placeholder fills the entire value. Two headers using it receive the same UUID. Go users need no configuration fragment.

## Follow-up in Settings

7. **Edit headers.** Add, change or remove a row using “Conversation session UUID” or “Secret value”. Show a generated source by name. Mask saved secrets like API keys. Leaving a saved secret blank keeps it, entering a replacement changes it and removing the row deletes it. Cancel discards edits. Changing the API base URL, including its path, requires re-entering secrets for that destination.

8. **Validate before saving.** Show managed rows as read-only. Use the same validation as the engine and focus the first invalid row. A literal secret equal to `${SESSION_UUID}` stays literal. A build that understands only generated headers preserves secret rows and reports an unsupported source when used.
