<div align="center">

# Uncaged  `[ ❯_ ]`

**The open terminal you own. Bring your own AI — free forever.**

Uncaged is a fork of the open-source [Warp](https://github.com/warpdotdev/warp) client, *freed*:
**no account, no subscription, no data collection.** Power its agentic terminal
with a model *you* control — a hosted API key, a local model (Ollama, LM Studio,
llama.cpp, vLLM), or a CLI agent you already pay for.

The VSCodium of Warp. Same terminal, same speed, same look — unlocked.

</div>

---

## Why Uncaged exists

Warp open-sourced its **client** under AGPL-3.0 and invites forks. But Warp's
*premium* agent runs on Warp's servers, behind a subscription and a login — and
none of that inference code is in the open repo. There was no "unlock"; the
functionality simply wasn't there.

Uncaged supplies the missing piece — a **local agent engine** ([`crates/uncaged_engine`](crates/uncaged_engine))
that re-implements the inference layer Warp keeps server-side, pointed at a
backend *you* choose — and removes the account/paywall gates so the whole thing
is free to use, forever, with nothing sent anywhere you didn't ask for.

## What Uncaged changes vs. Warp

- **No account required.** The agent works the moment you configure an engine —
  no sign-in, no Warp cloud in the loop.
- **No subscription.** Your model, your tokens (or your local GPU). Zero Warp credits.
- **No data collection.** No telemetry, no crash reporting, and no cloud
  conversation storage. [SECURITY.md](SECURITY.md#privacy--data-handling) lists what each
  feature contacts.
- **Your engine, your choice.** API key, local model, or a CLI agent — swap any time.
- **Rebranded** off the Warp trademark (name + logo), Warp's visual design kept.

## How it works

Warp's entire foreground Agent Mode funnels through one function,
[`generate_multi_agent_output`](app/src/ai/agent/api/impl.rs). Uncaged
hands the request to the **Uncaged engine** instead of Warp's servers; with no model
connected, the turn fails with a "connect a model" message. Everything else — request building,
response rendering, **native tool execution**, the permission UI — is unchanged.

The engine is deliberately small ("inference + tool-call protocol" only). Warp's
client already runs every agent tool locally — your shell commands in your PTY,
your file edits, your MCP servers — so only the model call moved onto your machine.

```
You type ──▶ Uncaged client ──▶ generate_multi_agent_output
                                   │
                        model connected?
                         │ yes            │ no
                         ▼                ▼
                 Uncaged engine        "No model is connected" error
                         │
              your backend (API / local model / CLI)
                         │
        ResponseEvents ◀─┘  (text + native tool calls)
                         │
        Uncaged executes tools locally (PTY, files, MCP) ──▶ next turn
```

A CLI agent is the exception: it runs its own tools (see below).

## Backends

| Type | `kind` | Covers | Native tools |
|---|---|---|---|
| Hosted API | `anthropic` | Claude (your key) | ✅ |
| OpenAI-compatible | `openai_compatible` | OpenAI, OpenRouter, OpenCode Go, **Ollama**, **LM Studio**, llama.cpp, vLLM | ✅ |
| CLI agent (ACP) | `acp` | Claude/Gemini/etc. ACP binaries | ⚠️ experimental, text-only* |

\* An ACP agent runs its own tool loop, so that path surfaces its text but
bypasses Uncaged's native tool execution. If the agent supports MCP over HTTP, it can
still use Uncaged's code search. For the full native experience (local
models included), use `anthropic` or `openai_compatible`.

## Configure in a few clicks

**In the app:** open **Settings → Agents → Models → Connect a model**. Pick a
platform from the grouped gallery — *Use a local agent* (Claude Code / Gemini /
Codex CLI, driven by your own login), *Run a model locally* (Ollama / LM Studio),
or *Connect with an API key* (Anthropic, OpenAI, OpenRouter, OpenCode Go, Google, Groq,
DeepSeek, Mistral, xAI, Together, or any OpenAI-compatible endpoint). Local and
CLI options connect in one click; API providers just need a key. Keep several
connected and switch the active one with **Use**; the active model powers Agent
Mode. Your saved connections live in `~/.uncaged/connections.json` and the active
one is projected into `engine.json` — everything stays on your machine.

**From a terminal**, for your first model:

```bash
./script/uncaged-setup          # menu: pick a backend, paste a key or choose a local model
```

The script writes `~/.uncaged/engine.json`. The app reads that file when it starts, so
restart Uncaged after you run the script or edit the file. If you have no saved
connections yet, the model also shows up in Settings. If you do, add it in Settings
instead. If a model in `engine.json`
or an env var answers instead of a saved connection, the model picker shows it and says where
it comes from. The next change to a saved connection, its model or its effort replaces the
file. You can also use env vars (`UNCAGED_ENABLED=1 UNCAGED_PROVIDER=ollama UNCAGED_MODEL=...`)
or edit the file directly:

```jsonc
{
  "enabled": true,
  "provider": { "kind": "openai_compatible", "base_url": "http://localhost:11434/v1", "model": "qwen3-coder:30b" }
}
```

**Recommended local model** (agentic coding + reliable tool calls, great on a
32GB+ Apple Silicon Mac): **Qwen3-Coder-30B-A3B** (MLX 4-bit). Devstral-Small-24B
and gpt-oss-20b are strong alternatives.

### OpenCode Go and session headers

Select **OpenCode Go** in Settings or option **9** in `uncaged-setup`.
Enter your Go API key and choose a chat model available to your workspace.
Uncaged sends `x-opencode-session` automatically at
`https://opencode.ai/inference/go/openai/v1`, including for Custom connections.
Model discovery uses the separate Go catalog and your saved key.

For another OpenAI-compatible gateway that requires a session ID, add this
field to its entry in `~/.uncaged/connections.json` while the app is closed.
Then reopen Settings and activate or save that connection. For a standalone
`engine.json`, put the field inside `provider` before launching the app.

```json
{
  "headers": {
    "X-Conversation-ID": "${SESSION_UUID}"
  }
}
```

Replace the header name with your gateway's name. The only supported value is
the exact placeholder above. Uncaged generates a random UUID for each
conversation and API base URL. Saved conversations reuse it when reopened.
Forks and new conversations get fresh IDs. These headers are sent only on
inference requests. Authorization and other client-managed headers are reserved.

## Build & run (macOS)

```bash
# one-time: full Xcode (App Store), then
sudo xcode-select -s /Applications/Xcode.app/Contents/Developer
sudo xcodebuild -license accept
xcodebuild -downloadComponent MetalToolchain     # Metal compiler for uncaged_ui

cargo run                                         # builds & launches Uncaged
./script/uncaged-setup                               # point it at your model
```

Requires the toolchain pinned in `rust-toolchain.toml` (1.92.0). You do **not**
need `./script/bootstrap` (it installs Docker/PowerShell you won't need).

## Licensing, trademark & attribution

- **AGPL-3.0.** Uncaged stays under the same license as the upstream client (see
  [`LICENSE-AGPL`](LICENSE-AGPL); `uncaged_ui`/`uncaged_ui_core` remain [MIT](LICENSE-MIT)).
  If you distribute Uncaged or run a modified version others use over a network,
  AGPL §13 requires you to offer them your complete corresponding source. Keep it open.
- **Trademark.** "Warp" and its logo are Warp's trademarks, which AGPL does not
  grant. Uncaged is renamed and re-marked accordingly; it keeps Warp's *visual design*
  (which is in the open code, not trademarked). Uncaged is **not** affiliated with or
  endorsed by Warp.
- **Attribution.** Uncaged is a derivative of Warp by Denver Technologies, Inc. See
  [`NOTICE`](NOTICE). Upstream: <https://github.com/warpdotdev/warp>.

## Status & honest limitations

Straight talk on what's solid vs. what's still rough:

- **Solid:** the local engine, Agent Mode without an account, and releases for macOS,
  Linux and Windows (see [RELEASING.md](RELEASING.md)).
- **Enforced in code:** an agent turn without a connected model fails instead of falling
  back to a server. There is no Warp login, and nothing that sends telemetry or crash
  reports. Update checks are off until you turn them on. Any Warp address left in the code points at an
  unroutable RFC 5737 sentinel (`192.0.2.0:9`), so a missed path fails to *connect*
  rather than reaching `app.warp.dev`.
- **Still rough:** the ACP backend is experimental (text-only, bypasses native
  tools); no Apple Developer ID yet, so a `.dmg` you download needs a one-time
  `xattr -dr com.apple.quarantine`.
