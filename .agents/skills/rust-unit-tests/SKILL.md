---
name: rust-unit-tests
description: Write, run or debug Rust unit tests in Uncaged, including tests of app views and the terminal model. For tests that drive the whole app, use warp-integration-test.
---

# Unit tests

## Run them

Use `cargo nextest`, and name the package:

```bash
cargo nextest run -p uncaged_engine <name>    # engine
cargo nextest run -p uncaged --lib <name>     # app
cargo nextest run -p <crate> <name>           # any other crate
cargo test -p <crate> --doc                   # doc tests, which nextest doesn't run
```

- `<name>` matches part of a test's name. Check that the number of tests run isn't 0.
- nextest runs each test in its own process. App tests share settings and environment variables, so they can fail together under plain `cargo test`. If you don't have nextest, install it with `./script/install_cargo_test_deps`, or run one test at a time: `cargo test -p uncaged --lib <full::test::path> -- --exact`.
- Without `-p` or `--workspace`, Cargo skips the engine.
- The tests in `crates/uncaged_engine/src/live_tests.rs` are ignored by default. `live_engine_...` needs a local model server. `live_acp_...` needs `claude-code-acp`, and uses the user's Claude Code login and quota. Run them only if the user asks.

## Where they go

Put tests in their own file, `<file>_tests.rs` or `mod_test.rs`, and include it at the end of the module. `./script/check_no_inline_test_modules` rejects `mod tests { ... }`.

```rust
#[cfg(test)]
#[path = "<file>_tests.rs"]
mod tests;
```

A bug fix needs a test that fails without the fix. Check that it does.

## Test a view or the terminal

These helpers exist only inside the app crate:

```rust
use uncaged_ui::App;

use crate::features::FeatureFlag;
use crate::test_util::add_window_with_terminal;
use crate::test_util::terminal::initialize_app_for_terminal_view;

#[test]
fn finished_command_adds_a_block() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app); // also sets up settings
        let _flag = FeatureFlag::AgentMode.override_enabled(true); // until dropped
        let terminal = add_window_with_terminal(&mut app, None);

        terminal.update(&mut app, |view, _ctx| {
            let mut model = view.model.lock();
            let before = model.block_list().blocks().len();
            model.simulate_block("ls", "out");
            assert_eq!(model.block_list().blocks().len(), before + 1);
        });
    })
}
```

- Drop the model lock before you call view code that might lock it again.
- Every feature flag is off in unit tests, even one that is on by default in the app. Turn it on with `override_enabled`, which only works on the thread that calls it.
- Use `assert_eventually!` from `crate::test_util` for something that happens a moment later, not a sleep.
- Use `#[tokio::test]` only if the code needs a Tokio runtime.

## More helpers

| For | Use |
|---|---|
| Terminal model without a view | `TerminalModel::mock`, `TestBlockListBuilder` and `TestBlockBuilder` in `app/src/terminal/model/test_utils.rs` |
| Commands and output | `simulate_block`, `simulate_long_running_block`, `simulate_cmd`, `finish_block` |
| Files | `VirtualFS::test("name", \|dirs, mut fs\| { ... })` from the `virtual_fs` crate |
| Heights in lines | `assert_lines_approx_eq!` |
