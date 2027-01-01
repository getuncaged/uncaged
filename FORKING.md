# Forking Uncaged — make it your own

Uncaged is built to be re-forked. It's already a fork of Warp with the identity
factored out, so standing up your own account-free, bring-your-own-model terminal
is a short, bounded edit — not a scavenger hunt. This is the whole point of the
project: **one file for identity, one file for providers, and the powerful Warp
engine underneath, untouched.**

If you just want to *use* or *modify behavior*, see [MODIFYING.md](MODIFYING.md).
This doc is specifically the **rebrand checklist**.

---

## The 10-minute rebrand

### 1. Identity — `crates/uncaged_app_theme/src/brand.rs` (the single source of truth)

Change these and the whole app follows:

- `NAME`, `NAME_LOWER` — your product name (display + machine forms).
- `TAGLINE` — the one-liner.
- **`repo_url!` macro** — the base repository URL for the app's links. `HOME_URL`, `README_URL`, `ISSUES_URL`, `NEW_ISSUE_URL`,
  `DISCUSSIONS_URL`, and `PRIVACY_URL` all derive from it, and the app's "docs / issues / source / learn-more" links read those constants, so changing the
  one literal repoints them. [Honest residuals](#honest-residuals) lists the few that don't.
- **The updater has its own copy.** Change `LATEST_RELEASE_API_URL` in `brand.rs` and the
  constants at the top of `script/uncaged-update` too. Otherwise your fork offers its users
  Uncaged's releases.
- **`DOMAIN`, `WEBSITE_URL`, `GITHUB_ORG` and `ABOUT_SOURCE`** — separate constants. Change
  them too, and the URLs in `packaging/`.
- **`themes_url!` macro + `THEMES_REPO_*` constants** — the *community themes*
  repo (a separate repo from the main one) that the theme gallery browses and the
  theme editor opens PRs against. The `owner/repo` slug lives in one macro;
  `THEMES_REPO_URL` / `THEMES_RAW_BASE` / `THEMES_API_BASE`, the gallery-ref env
  var name, and the HTTP `User-Agent` all derive from `brand.rs`. Point the slug at
  your own gallery and the whole theme-download/share flow follows.
- `ember` / `ground` color modules — your accent gradient and neutral palette.
  (The bundled `Uncaged` / `Midnight` themes in
  `crates/uncaged_app_theme/src/themes/default_themes.rs` are
  hand-tuned near these values but not bound to them, so change a default theme's
  look in that file, not here.)

### 2. The mark — `app/assets/bundled/svg/brand/`

- `uncaged-mark.svg` and `ai-caret.svg` — the in-app monochrome glyphs (drawn with the `rgb(255,0,0)`
  recolor sentinel; the app tints them to the theme).
- `uncaged-icon.svg` — the full-color app-icon master → `.icns` / PNGs.
- `app/assets/bundled/svg/uncaged-logo-{light,dark}-title.svg` — the horizontal
  "mark + wordmark" lockup shown on the About page (light/dark title variants).

Rename these to your product if you like. The paths are in
`crates/uncaged_core/src/ui/icons.rs` (glyphs), `brand.rs` (icon master) and
`about_page.rs` (lockups).

### 3. The models you offer — `crates/uncaged_engine/src/catalog.rs`

The `PRESETS` list is the "Connect a model" gallery. Add, remove, or reorder
providers here — CLI agents, local runtimes, and hosted APIs. Most new providers
are just one `Preset` entry (an OpenAI-compatible `base_url`); only a genuinely
new *protocol* needs engine code (see MODIFYING.md §3).

### 4. App identity (only if you want your own installable bundle)

These make the OS treat it as a distinct app (own prefs, own config dir, own URL
scheme) so it never collides with Warp or with Uncaged:

- `crates/uncaged_core/src/channel/state.rs` — `AppId::new("dev","uncaged","Uncaged")` (and `app/src/bin/oss.rs`).
- `app/src/identity_migration.rs` — moves the data of old Uncaged versions
  (`dev.uncaged.WarpOss`) to the current id, and lets the app read their stored secrets. Remove
  it, or point it at an old id of your own. Otherwise your fork can take over someone's
  Uncaged data.
- `crates/uncaged_core/src/paths.rs` — the `.uncaged` home-config dir name.
- `crates/uncaged_core/src/channel/mod.rs` — CLI command names.
- `crates/uncaged_core/src/channel/state.rs` — URL schemes (`url_scheme` and `url_schemes`).
- `crates/uncaged_engine/src/config.rs` and `connections.rs` — the `.uncaged` folder that
  holds the model connections. `script/uncaged-setup` has the same path in `CONFIG_PATH`.
- `app/Cargo.toml` `[package.metadata.bundle.bin.uncaged]` + `app/src/bin/oss.rs`
  embedded plist — bundle id, display name, scheme, copyright.
- `crates/uncaged_core/src/channel/config.rs` — `uncaged_sentinel()` (the fail-closed
  Warp URLs); no change needed unless you rename the constructors.

The installers have their own identities. If you leave these as they are, installing your
fork can replace someone's Uncaged:

- `script/macos/bundle`, `script/linux/bundle` and `script/windows/bundle.ps1` — app name,
  bundle id, binary name and URL schemes. A new binary name also goes in `[[bin]]` in
  `app/Cargo.toml`, and new app and binary names in `.github/workflows/uncaged-release.yml`.
- `script/windows/windows-installer.iss` — `AppId`, which Windows uses to find the app to
  upgrade, and `AppMutexName`.
- `app/src/app_services/windows/single_instance_manager.rs` — the same mutex name, and the
  name of the pipe for links. If they stay the same, your fork and Uncaged can't run side by
  side on Windows.
- `script/linux/bundle` — `PACKAGE_CHANNEL_SUFFIX`. The package name is `warp-terminal` plus
  this suffix.
- `app/channels/oss/dev.uncaged.Uncaged.desktop` — the Linux desktop file.
- `packaging/` — the Homebrew cask and the winget package id.
- `.github/workflows/uncaged-winget.yml` — `PACKAGE_ID` and the installer names. Remove this
  workflow if you don't use winget. With a `WINGET_TOKEN`, it would submit your builds as
  updates to Uncaged.

This list may not be complete. Before you publish, search for what's left with
`git grep -inE 'uncaged|warp-terminal'`, and install your fork next to Uncaged on a test
machine to see that both keep their own data.

### 5. Docs & legal

`README.md`, `NOTICE` (keep the upstream Warp attribution — AGPL requires it),
`SECURITY.md`, `CONTRIBUTING.md`, `FAQ.md`, `RELEASING.md`.

---

## What you get for free — do NOT rebrand these

- **Internal Rust identifiers** (`WarpDrive`, `WarpAction`, `warp_drive` modules,
  `FeatureFlag` names, setting TOML keys). The workspace crates themselves are
  already `uncaged_*` (`uncaged_core`, `uncaged_ui`, `uncaged_agent_api`, …), but
  the names inside them stay: they're numerous and some are persisted. The
  product layer and the code layer are intentionally separate.
- **The privacy gates** — the fail-closed egress sentinel, update checks that stay off
  until the user turns them on, no login, no telemetry, and the local-only agent seam all keep
  working for your fork automatically. See MODIFYING.md §6 to audit them after
  you port changes from Warp.
- **The agent seam + `uncaged_engine`** — your fork inherits the whole
  bring-your-own-model layer.

---

## Removing a feature — everything Uncaged added is deletable

Uncaged's additions on top of Warp are built to come out cleanly. Each is a set
of **self-contained files** plus a few references in shared files. You don't need
a map of the references: **delete the files and remove the one or two enum
variants, then run
`cargo check -p uncaged --all-targets` — the compiler points out nearly every remaining
site** (non-exhaustive `match`, unresolved name). It can't see names in strings, such as
keybinding names, or test files that nothing includes anymore, so search for those.

- **Theme gallery + "Explore themes" page** (browse/download/install community
  themes). Delete `theme_gallery.rs`, `theme_gallery_tests.rs` and
  `test_data/gallery_index.json` in `crates/uncaged_app_theme/src/themes/`,
  `theme_explorer_body.rs` and its tests in `app/src/themes/`, and
  `app/src/settings_view/theme_gallery_page.rs`; drop their lines from the `mod.rs`
  next to them; remove the `ThemeGallery`
  variant from `SettingsSection` (`settings_view/mod.rs`) and from
  `SettingsPageViewHandle` (`settings_view/settings_page.rs`). Build, fix what it
  names, then search for `show_theme_chooser`, the name of its keybinding.
- **In-app theme editor page** (colour wheel, gradients, image, share-as-PR).
  Delete `app/src/settings_view/theme_creator_page.rs` and
  `app/src/themes/theme_creator_body.rs` with its tests, and remove the `ThemeCreator` variant from the
  same two enums. First move `ThemeCreatorBody::write_theme` somewhere else: importing
  settings from another terminal uses it (`app/src/settings/import/config.rs`).
- **Background-image import** (`theme_background_image.rs`) and **theme provenance
  grouping** (`ThemeGroup` in `theme.rs`), both in `crates/uncaged_app_theme/src/themes/`.
  The gallery and the editor use them, so remove them only after those, and again let
  the compiler point at the call sites.
- **Agent-vs-command triggering** is a config toggle, not a hard-wire: it lives
  behind the default-on `prefer_shell_for_known_commands` setting and the
  `agent_trigger` setting (`app/src/settings/ai.rs`). Set the default off, or
  remove the two settings and the guard in `crates/input_classifier`, to disable
  it. No brand strings involved.
- **Skills viewer** — `app/src/workspace/view/skills_panel.rs` plus its rows in
  `left_panel.rs`.

## Honest residuals

A few places name the repository without using `brand.rs`:

- `TOS_URL` in `crates/onboarding/src/slides/theme_picker_slide.rs`, a link in the
  first-run setup.
- The agent's system prompt in `crates/uncaged_engine/src/system_prompt.rs`, which tells it
  where the documentation is.
- An error message in `crates/uncaged_ui/src/rendering/wgpu/resources.rs`.
- Comments in `resource_center/` and `user_config/mod.rs`, and test fixtures (`*_tests.rs`).

To find them all, run `git grep getuncaged/uncaged`.
