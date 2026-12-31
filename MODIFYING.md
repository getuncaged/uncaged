# Modifying Uncaged

The practical manual for changing Uncaged: how it's wired, and the exact, direct
way to **add any AI provider**, **rebrand**, **reskin**, **audit the privacy
gates**, and **build/run/ship**. Read the first two sections once; after that this
is a task-indexed cookbook — jump to the recipe you need.

For the strategic picture (why the fork exists, what we deliberately do
differently from upstream and from the sibling project Zap) see
[DIRECTION.md](DIRECTION.md). For the build/sign/DMG mechanics see
[RELEASING.md](RELEASING.md). For the fork design rationale see
[UNCAGED.md](UNCAGED.md).

---

## 1. The one idea that makes Uncaged tractable

Uncaged started from Warp, a huge Rust monorepo. We did **not** rewrite it. Uncaged is
Warp's open client with **one inference seam re-pointed at your machine** and a
handful of **egress paths cut off**. Almost everything you'll ever want to change
lives in a small number of files. Changes from Warp are no longer merged. Useful ones are
ported by hand (see [docs/carve-out.md](docs/carve-out.md#decided-defaults)).

Every Agent Mode turn in Warp funnels through a single function:

```
app/src/ai/agent/api/impl.rs → generate_multi_agent_output()
```

Once the request is built, it goes to the local engine:

```
user types ──▶ generate_multi_agent_output()
                     │
     uncaged_engine::run_if_active()  (is a model connected?)
             │ yes                         │ no
             ▼                             ▼
     the reply is streamed          HARD-FAIL with a "connect a model"
             │                      error — there is no server path
     your backend (API / local /
     CLI), as the ResponseEvents
     the UI already renders
```

That's the whole trick. The request builder, response renderer, **native tool
execution** (your shell, your files, your MCP servers), and the permission UI are
all stock Warp. Only the model call moved onto your machine. A CLI agent (ACP) is the
exception: it runs its own tools.

---

## 2. Where everything lives

| You want to touch… | File / dir |
|---|---|
| **The inference seam** (Warp → local engine) | `app/src/ai/agent/api/impl.rs` |
| **The engine** (the whole BYO-model backend) | `crates/uncaged_engine/src/` |
| ↳ config + provider enum + `~/.uncaged/engine.json` | `crates/uncaged_engine/src/config.rs` |
| ↳ the "Connect a model" gallery presets | `crates/uncaged_engine/src/catalog.rs` |
| ↳ saved connections roster (`connections.json`) | `crates/uncaged_engine/src/connections.rs` |
| ↳ provider implementations | `crates/uncaged_engine/src/providers/{anthropic,openai,acp,sse}.rs` |
| ↳ turn orchestration / provider dispatch | `crates/uncaged_engine/src/engine.rs`, `providers/mod.rs` |
| ↳ system prompt + tool schemas | `crates/uncaged_engine/src/system_prompt.rs`, `tools.rs` |
| **Brand: name, URL, palette, logo paths** | `crates/uncaged_app_theme/src/brand.rs` (single source of truth) |
| **Logo art** | `app/assets/bundled/svg/brand/uncaged-mark.svg` (in-app mono), `uncaged-icon.svg` (color app-icon master) |
| **App identity** (channel, bundle id, binary, scheme) | `crates/uncaged_core/src/channel/state.rs` + `mod.rs` |
| **The fail-closed server config** (sentinel URLs) | `crates/uncaged_core/src/channel/config.rs` |
| **The "Connect a model" Settings UI** | `app/src/settings_view/ai_page.rs` |
| **Terminal setup helper** | `script/uncaged-setup` |
| **Bundle / DMG pipeline** | `script/macos/bundle`, `script/bundle` |
| **User config at runtime** | see [section 8](#8-config-files) |

---

## 3. Recipe: add or change an AI provider  ← the core goal

**The mental model:** the engine has exactly three provider *shapes* in
`config.rs`'s `ProviderConfig` enum, and one of them (`OpenAiCompatible`) already
covers the entire universe of "any OpenAI Chat-Completions endpoint." So most
"new providers" are **not code at all** — they're a base URL.

### 3a. The common case — a new hosted API or local runtime that speaks OpenAI

If the provider exposes an OpenAI-compatible `/v1/chat/completions` endpoint
(OpenAI, OpenRouter, Groq, DeepSeek, Mistral, xAI, Together, Ollama, LM Studio,
llama.cpp, vLLM, and almost everything else), you add **zero engine code**. You
only add a **gallery preset** so it shows up in Settings → Agents → Models:

1. Open `crates/uncaged_engine/src/catalog.rs`.
2. Copy a `Preset` in the `PRESETS` list that also has `wire: Wire::OpenAiCompatible`, and
   change its id, label, blurb, `base_url`, models and `key_url`. Set `needs_key` and
   `local`. The gallery section (*Connect with an API key* / *Run a model locally*)
   follows from `wire` and `local`.
3. (Optional) add a brand icon: drop an SVG in `app/assets/bundled/svg/` and add
   an `Icon` enum entry in `crates/uncaged_core/src/ui/icons.rs`, then map the preset's
   id to it in `provider_logo` in `app/src/uncaged.rs`.

That's it — the user picks it in the gallery, pastes a key (or not, for local),
and it writes `~/.uncaged/engine.json` with `kind: "openai_compatible"`. No
rebuild of the engine's request path is needed.

### 3b. A provider with its own protocol (like Anthropic's Messages API)

If the API is *not* OpenAI-shaped, you add a real backend:

1. **Add a variant** to `ProviderConfig` in `config.rs` (copy the `Anthropic`
   variant as a template — note the `#[serde(rename = "…")]` tag becomes the
   `"kind"` in `engine.json`).
2. **Implement the `Provider` trait** in a new `providers/yourprovider.rs`. Look
   at `providers/anthropic.rs` for the pattern: build the HTTP request, stream
   the response, and emit `ProviderEvent`s (`TextDelta`, `ToolCall`, `Done`, …). The
   SSE helper in `providers/sse.rs` handles server-sent-event framing.
3. **Wire the dispatch** in `providers/mod.rs`'s `build()` — add your `match` arm
   mapping the new `ProviderConfig` variant to your provider struct.
4. **Add env parsing** in `config.rs`'s `read_env_config()` so
   `UNCAGED_PROVIDER=yourprovider` works for quick testing.
5. **Add a `Wire` variant** in `catalog.rs`, and handle it in `connections.rs`, which
   turns a saved connection into a `ProviderConfig`. The compiler points out the other
   places that match on either type, in `config.rs` and `app/src/uncaged.rs`.
6. **Load its model list** in `discover_for` and `fetcher` in `models.rs`. The compiler
   doesn't point these out: an unknown protocol is treated as OpenAI-compatible there.
7. **Add a catalog preset** (3a step 2) so it appears in the gallery.

The engine owns only *inference + tool-call events*. Warp's client still executes
every tool locally, so you never implement shell/file/MCP execution here.

### 3c. Delegate to a CLI agent you already run (ACP)

`ProviderConfig::Acp` shells out to any
[Agent Client Protocol](https://agentclientprotocol.com) binary over stdio
(Claude Code, Gemini CLI, Codex, etc.). To add one, usually just a catalog preset
with the right `cli_command` argv. (This is a place Uncaged is broader than most
forks — keep it.)

### Test a provider without the UI

```bash
UNCAGED_ENABLED=1 UNCAGED_PROVIDER=ollama UNCAGED_MODEL=qwen2.5-coder:32b cargo run
# or edit ~/.uncaged/engine.json directly, or run ./script/uncaged-setup
```

Engine tests are next to the code in `crates/uncaged_engine/src/`, in `*_tests.rs` files.
`live_tests.rs` calls real providers.

---

## 4. Recipe: rebrand (name, URL, colors, logo)

Everything textual/visual about the brand is centralized so a rebrand is a small,
known edit — **do not scatter literals**, always reach for these:

1. **`crates/uncaged_app_theme/src/brand.rs`** — the single source of truth. Change `NAME`,
   `NAME_LOWER`, `TAGLINE`, `HOME_URL`, and the `ember` / `ground` color modules.
   [FORKING.md](FORKING.md#honest-residuals) lists the few places that don't use it.
2. **`app/assets/bundled/svg/brand/uncaged-mark.svg`** — the in-app monochrome
   glyph. It's drawn with an `rgb(255,0,0)` **recolor sentinel**: the framework
   swaps that red for the current theme ink, so keep shapes red.
3. **`app/assets/bundled/svg/brand/uncaged-icon.svg`** — the full-color app-icon
   master. After editing, regenerate the `.icns` (see
   [BRANDING.md](BRANDING.md#regenerating-the-platform-app-icons)) — macOS caches icons aggressively, so a dock
   refresh may need `killall Dock Finder`.
4. **App identity** (only when you also want a new bundle): `channel/state.rs`
   `AppId::new("dev","uncaged","Uncaged")` (plus a data migration like
   `app/src/identity_migration.rs`), `channel/mod.rs` cli command names,
   `channel/state.rs` url scheme, and the `[package.metadata.bundle.bin.uncaged]`
   block + `app/src/bin/oss.rs` plist in `app/Cargo.toml`.

The workspace crates are named `uncaged_*` (the app package and binary are
`uncaged`, bundle id `dev.uncaged.Uncaged`); the identifiers inside the crates (`WarpDrive`,
`FeatureFlag` names, setting keys) are unchanged, since some of them are persisted.
The product/identity layer and the code layer are intentionally separate.

---

## 5. Recipe: reskin / themes

The default look is the **Uncaged ember** theme (`ThemeKind::Uncaged`), applied to
fresh profiles. The palette originates in `brand.rs` (`ember` gold→orange→red +
`ground` warm-black neutrals). An existing profile keeps whatever theme is saved
in `settings.toml`, so to *see* a theme change on a profile you've already used, set:

```toml
[appearance.themes]
theme = "uncaged"
system_theme = false
```

A debug build has its own `settings.toml`, on macOS in `~/.uncaged-dev/`.

To ship more themes, add them to the theme set the app registers (grep for
`ThemeKind::Uncaged` to find the registration point) and, if you want them in the
picker, the appearance settings page (`app/src/settings_view/appearance_page.rs`).

---

## 6. Recipe: the privacy gates (audit + extend)

Uncaged's promise is that nothing leaves your machine except for the features you use.
[SECURITY.md](SECURITY.md#privacy--data-handling) lists those. What enforces it:

| Egress | Where it's cut |
|---|---|
| Agent Mode → Warp servers | `app/src/ai/agent/api/impl.rs` — the local engine is the only inference path; no model connected is a hard failure |
| **All Warp URLs (defense-in-depth)** | `crates/uncaged_core/src/channel/config.rs` — `uncaged_sentinel()` points every endpoint at the unroutable `192.0.2.0:9`; wired in `state.rs` and `app/src/bin/oss.rs` |
| Update checks | `start_polling` in `app/src/autoupdate/mod.rs` — nothing is requested until the user turns them on (`app/src/settings/updates.rs`) |
| Accounts, telemetry, crash reporting (Sentry) | the code that sent anything is removed; a few settings are left over and do nothing |

**How to audit a change**, such as one ported from Warp: search the diff for new
`server_root_url`, `reqwest`, `http_client`, `url_source(`, `.post(`, `warp.dev`, and any new
`autoupdate`/`fetch_*` call. For each one, find what starts it. A request that a user didn't
ask for should be removed or put behind a setting that is off by default. A new feature that
contacts a service belongs in the list in `SECURITY.md`.

---

## 7. Recipe: build, run, deploy, ship

```bash
# --- dev loop (debug) ---
source "$HOME/.cargo/env"
cargo run                                   # build + launch Uncaged
CARGO_INCREMENTAL=0 cargo build --bin uncaged    # compile-check only

# --- point it at a model ---
./script/uncaged-setup                      # first model; or Settings → Agents → Models

# --- release artifact (ad-hoc signed .app + .dmg) ---
./script/bundle --channel oss --selfsign --arch aarch64
# → target/release-lto/bundle/osx/Uncaged.{app,dmg}
```

- Release profile is `release-lto` (LTO, `debug_assertions` OFF → debug menus
  compile out).
- No Apple Developer ID → ad-hoc signed → users run
  `xattr -dr com.apple.quarantine /Applications/Uncaged.app` once. Full details,
  including the builds for other systems, are in RELEASING.md.
- To try a debug build, use `./script/run`. It has its own settings and history.

---

## 8. Config files

The two connection files are in `~/.uncaged/` on every system, and debug builds use the same
ones. `settings.toml` is there on macOS only. The
[FAQ](FAQ.md#where-is-my-configuration-stored) has the folders for Linux and Windows.

| File | Written by | Holds |
|---|---|---|
| `engine.json` | Settings UI, `uncaged-setup`, or hand | the **active** backend (`UncagedConfig` → `enabled` + `ProviderConfig`) |
| `connections.json` | the roster (`connections.rs`) | all saved connections; the active one is projected into `engine.json` |
| `settings.toml` | the app | theme, terminal prefs, etc. Keybindings are in `keybindings.yaml` |

The app reads `engine.json` when it starts, so restart it after editing the file. The next
change to a saved connection, its model or its effort replaces it.

Env overrides beat the files for quick experiments:
`UNCAGED_ENABLED`, `UNCAGED_PROVIDER`, `UNCAGED_API_KEY`, `UNCAGED_MODEL`,
`UNCAGED_BASE_URL`, `UNCAGED_ACP_COMMAND`, or `$UNCAGED_CONFIG` to relocate the file.

> Security note: API keys currently live in `connections.json` in plaintext.
> Moving them to the OS keychain is a tracked follow-up (DIRECTION.md → backlog);
> the infra (`uncaged_ui_extras` `secure_storage` / `security-framework`) is already
> in the tree.

---

## 9. Gotchas (things that will waste an hour if you don't know them)

- **Release-only behavior.** `release_bundle` force-enables the `Autoupdate` flag
  and compiles out `#[cfg(debug_assertions)]` blocks, so the release build differs
  from `cargo run`. Verify with `./script/bundle --channel oss --selfsign --arch aarch64 --check-only`.
- **Icon cache is stubborn.** After changing the app icon, macOS may show the old
  one until `killall Dock Finder` (sometimes a full icon-services cache wipe).
- **Disk.** A `release-lto` build wants >10 GB free on top of an existing
  `target/`. `cargo clean` if tight.
- **Keep changes small.** Porting a fix from Warp by hand is easier where the code still
  looks like Warp's.
