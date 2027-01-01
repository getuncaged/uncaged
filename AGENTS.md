# AGENTS.md

Uncaged is a terminal with a built-in coding agent, written in Rust. It is a fork of Warp without accounts or Warp's servers, so many names still say "warp" or "cloud". Check that code is still used before you build on it.

## Before a Code Change

Only when you're about to change code for a PR, such as a fix or a feature. Skip this for questions, reviews and exploring the code.

- Read [How a Change Gets In](CONTRIBUTING.md#how-a-change-gets-in) in `CONTRIBUTING.md` and follow it. It starts with an issue.
- If there is no issue yet, draft a short one and show the user its text before posting it.
- Never open a public issue or PR for a security vulnerability that isn't public yet. Follow [`SECURITY.md`](SECURITY.md) instead.

## Where Things Are

- `app/`: the main crate, `uncaged`. The desktop binary starts in `app/src/bin/oss.rs`. `app/src/uncaged.rs` connects the app to the engine, and `app/src/settings_view/` is the Settings UI.
- `crates/uncaged_engine/`: Agent Mode's engine, with the model providers, tools and saved connections. There is no hosted agent to fall back to.
- `crates/uncaged_ui/` and `crates/uncaged_ui_core/`: WarpUI, the UI framework. The app owns all views and models, and code refers to them through handles such as `ViewHandle<T>`.
- `crates/uncaged_features/`: feature flags.
- `crates/persistence/`: SQLite through Diesel, with `migrations/` and `src/schema.rs`.
- `crates/integration/`: tests that drive the whole app.
- `specs/`: designs for larger changes. `specs/README.md` lists their status.
- `.agents/skills/<name>/SKILL.md`: instructions for tests, feature flags, launch modals and button styling. Read the one that fits your task, even if your tool doesn't list it.

"Drive" and `cloud_objects` store data locally.

## Rules That Prevent Bugs

- **Terminal model locks:** locking the same `TerminalModel` twice in one call stack freezes the app. Before adding `model.lock()`, check that no caller already holds the lock. Prefer passing the locked reference down. Keep the lock short, and don't call anything that might lock again while you hold it.
- **Mouse state:** create each `MouseStateHandle` once, when the view is constructed, and clone it while rendering. An inline `MouseStateHandle::default()` in render code breaks mouse input.
- **Matching:** avoid `_` in `match` where you can, so that the compiler points out new variants.
- **Logging:** don't pass `Itertools::format` to logging macros. It works only once, and a logger may format a message twice. Use a `String`, such as `iter.join(", ")`.
- **Settings:** a new setting that can be turned on or off also needs its Command Palette entries and the context flags they depend on.
- **Feature flags:** check `FeatureFlag::X.is_enabled()` at runtime. Use `#[cfg(...)]` only where the code can't compile without it. Put the feature's UI and keybindings behind the same flag.

## Style

- Put imports at the top of the file instead of using long paths. Inside `#[cfg]` code, a local import or a full path is fine.
- Leave out type annotations that aren't needed, especially on closure parameters.
- Name context parameters (`AppContext`, `ViewContext`, `ModelContext`) `ctx` and put them last, or just before a closure parameter.
- Remove unused parameters and update the callers. Don't prefix them with `_`, unless a trait or callback fixes the signature.
- Use inline format arguments: `format!("{message}")`.
- Keep existing comments unless the logic they describe changes.
- Put unit tests in their own file, `<file>_tests.rs` or `mod_test.rs`, and include it at the end of the module:
  ```rust
  #[cfg(test)]
  #[path = "<file>_tests.rs"]
  mod tests;
  ```

## Commands

```bash
./script/run                                    # build and run the app
cargo nextest run -p uncaged_engine <name>      # engine tests whose name contains <name>
cargo nextest run -p uncaged --lib <name>       # app tests
./script/format                                 # format the code
cargo clippy --workspace --exclude uncaged_completer --all-targets --tests -- -D warnings
cargo clippy -p uncaged_completer --all-targets --tests -- -D warnings
./script/presubmit                              # check formatting, run Clippy and the tests
```

- Use `cargo nextest`, which runs each test in its own process. App tests share settings, so they can fail under plain `cargo test`.
- Name the package with `-p`. Without it or `--workspace`, Cargo skips the engine and the integration tests.
- A debug build has its own settings and history, but shares model connections with the installed app. See [Development Setup](CONTRIBUTING.md#development-setup).

## Before You Push

- `./script/format` and both Clippy commands must pass before you open a PR or push to one. Also run the tests for the code you changed.
- `./script/presubmit` is recommended on macOS and Linux. On Windows its integration tests fail. See [Checks](CONTRIBUTING.md#checks).
- If a check can't run on your machine, say so in the PR.
- Follow `.github/pull_request_template.md`. Say in one plain sentence what users will notice.
