---
name: create-launch-modal
description: Add a one-time announcement modal to Uncaged, shown once per profile, such as for a new feature. Not for ordinary dialogs or for first-run onboarding.
---

# Add a one-time launch modal

Nothing in Uncaged opens a modal like this at startup today. Warp's launch modals and the code that opened them were removed. Before you start, agree with the user on:

- **when it opens**, for example at the first start after an update
- **who sees it.** New users already go through onboarding, so usually only people who used Uncaged before
- **what it links to.** Uncaged's links are in `crates/uncaged_app_theme/src/brand.rs`

## Pieces to copy

- **View:** `app/src/workspace/view/codex_modal.rs` has the layout, a "New" badge, a close button and Escape to close. Don't copy its `WhiteButtonTheme`. Use a shared theme, see `warp-ui-guidelines`.
- **Opening and closing:** search for `codex_modal` in `app/src/workspace/view.rs`, `app/src/workspace/mod.rs` and `app/src/workspace/util.rs`. You need:
  - `init` for its keybindings
  - the view handle and the handler for its events
  - an `is_..._open` field in `WorkspaceState`, also in `is_any_non_palette_modal_open` and `close_all_modals`
  - the child view in `render`
  - focus on the modal when it opens, and on the active tab when it closes
- **Shown once:** a private setting like `did_show_auto_handoff_sleep_modal` in `app/src/settings/ai.rs`. Set it when the modal opens, not when it closes, so that a crash or a quit doesn't show it again.
- **Not for new users:** set the same setting for a new profile when onboarding ends. Do it for both `OnboardingCompleted` and `OnboardingSkipped` in `app/src/root_view.rs`. Without this, new users see the modal the second time they start the app.
- **Opening at startup:** you have to write this part. The Codex modal opens only from explicit actions. Check the flag and the setting once a terminal workspace exists (`AuthOnboardingState::Terminal` in `app/src/root_view.rs`), then open the modal in that one workspace.
- **Feature flag:** see `add-feature-flag`.

Keep the open state in `WorkspaceState`, as above, not in `OneTimeModalModel`. That model is shared by all windows, nothing opens its only modal any more, and its window changes whenever another window gets focus.

## Rules

- Don't open it during onboarding, over another modal, or when `ChannelState::channel()` is `Channel::Integration`.
- Open it in one window only.
- Take colors from `appearance.theme()`, not hex values.
- Put an image in `Clipped` if its shape differs from its box, or `cover()` draws outside the box.
- Use `https://` links.

## Check in the app

- It opens once, and not again after a restart.
- It opens in one window when several are open.
- A new profile doesn't show it on the first or the second start.
- Escape and the close button both return focus to the terminal.
- It is readable in a light and a dark theme.
