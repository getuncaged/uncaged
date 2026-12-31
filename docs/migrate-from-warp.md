# Moving from Warp to Uncaged

Uncaged is a fork of the open-source Warp client, so the two feel similar, but each
has its own settings and data. Installing Uncaged changes nothing about an existing
Warp install, and Uncaged never reads Warp's account, history, or credentials. This
guide shows what you can carry over.

The paths are for macOS. For Linux and Windows, see
[Where is my configuration stored?](../FAQ.md#where-is-my-configuration-stored)

## What each app uses

Uncaged runs as its own macOS app (`dev.uncaged.Uncaged`; `dev.uncaged.WarpOss` up to v0.3.4) on its own release
channel, so it uses its own directories:

| | Warp (Stable) | Uncaged |
|---|---|---|
| User config (themes, workflows, keybindings, MCP) | `~/.warp/` | `~/.uncaged/` |
| App state (history DB, caches) | `~/Library/Application Support/dev.warp.Warp-Stable/` | `~/Library/Application Support/dev.uncaged.Uncaged/` |
| Model / engine config | *(server-side, in your Warp account)* | `~/.uncaged/engine.json`, `~/.uncaged/connections.json` |

So you can keep both installed. One thing is shared: both read the settings a project
keeps in its own `.warp/` folder, such as `.warp/workflows/` and `.warp/.mcp.json`.

## What you can carry over (optional)

These are plain, user-editable files in the same format, so you can copy them from
`~/.warp/` to `~/.uncaged/`:

| Item | From | To |
|---|---|---|
| Custom themes | `~/.warp/themes/` | `~/.uncaged/themes/` |
| Workflows | `~/.warp/workflows/` | `~/.uncaged/workflows/` |
| Keybindings | `~/.warp/keybindings.yaml` | `~/.uncaged/keybindings.yaml` |
| Launch configurations | `~/.warp/launch_configurations/` | `~/.uncaged/launch_configurations/` |
| MCP servers | `~/.warp/.mcp.json` | `~/.uncaged/.mcp.json` |

```bash
# -n keeps a file that Uncaged already has. Items you don't have in Warp are skipped.
mkdir -p ~/.uncaged
for item in themes workflows launch_configurations keybindings.yaml; do
  if [ -e ~/.warp/"$item" ]; then cp -Rn ~/.warp/"$item" ~/.uncaged/; fi
done
```

**MCP servers:** look through `~/.warp/.mcp.json` before you copy it. Uncaged starts the
servers in `~/.uncaged/.mcp.json` by itself, and the file can contain passwords or tokens.
If you already have servers in Uncaged, add the entries you want by hand. Otherwise:

```bash
cp -n ~/.warp/.mcp.json ~/.uncaged/
```

## What does NOT carry over — and why

- **Your Warp account / login.** Uncaged has no accounts and no login. There is
  nothing to sign into and nothing to import.
- **Warp Drive / cloud objects, shared sessions, team data.** These live on Warp's
  servers, which Uncaged never contacts. They stay in Warp.
- **AI / agent history from Warp's cloud agent.** Uncaged drives Agent Mode from
  *your* model (see below); it does not import cloud conversation history.
- **Stored credentials / API keys from Warp's keychain entries.** Uncaged manages
  its own model connection and does not read Warp's secrets.
- **Command history DB.** Kept per-app under Application Support; not migrated, so
  your Uncaged history starts clean.

## The one thing you must set up: a model

Warp's agent ran on Warp's servers behind your subscription. Uncaged runs on a
model **you** provide. Pick any one:

- **A hosted API key** — OpenAI, Anthropic, OpenRouter, OpenCode Go, Google, Groq, DeepSeek,
  Mistral, xAI, Together, or any OpenAI-compatible endpoint.
- **A local model** — Ollama, LM Studio, llama.cpp, vLLM.
- **A CLI agent you already run** — Claude Code, Gemini CLI, Codex (over ACP).

Set it up in **Settings → Agents → Models**. From a source checkout, you can also use the
setup script, and then restart Uncaged:

```bash
./script/uncaged-setup     # menu: choose a backend, paste a key or pick a local model
```

From then on, Agent Mode runs your commands, file edits and MCP servers on your machine,
with the model you chose. A CLI agent uses its own tools instead. **Nothing is ever sent
to Warp**.
