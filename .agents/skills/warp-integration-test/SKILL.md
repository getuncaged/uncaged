---
name: warp-integration-test
description: Write, register, run or debug Uncaged integration tests, which start the whole app and drive it with the Builder and TestStep framework in crates/integration. Not for ordinary unit tests.
---

# Integration tests

Each test starts the real app with its own empty home folder, sends it input, and checks the result until it is right or time runs out. They run on **macOS and Linux only**. CI doesn't run them, so run yours locally and say so in the PR.

## Run them

```bash
# One test, directly. The fastest way while you write it.
WARP_INTEGRATION=1 cargo run -p integration --bin integration -- test_name

# The same test through nextest, as presubmit does
cargo nextest run -p integration test_name

# With a chosen shell
WARP_SHELL_PATH=/bin/bash cargo nextest run -p integration test_name
```

A run uses one shell. To cover several, run it once for each.

A direct run keeps your environment variables. First unset every variable that `env | grep '^UNCAGED_'` lists. Some point to your real model connections, and others, such as `UNCAGED_PROVIDER`, choose a model directly. `WARP_INTEGRATION=1` turns on the app's test mode. nextest does both for you.

## Add a test

1. Write `pub fn test_name() -> Builder` in a module in `crates/integration/src/test/`. Use an existing module if one fits.
2. For a new module, add it to `crates/integration/src/test.rs`, with a `pub use`.
3. Add `register_test!(test_name);` in `crates/integration/src/bin/integration.rs`.
4. Add the name to `integration_tests!` in `crates/integration/tests/integration/`: `shell_integration_tests.rs` if it depends on the shell, or else `ui_tests.rs`. Without this, nextest doesn't run it.
5. Run it both ways. Check that it fails when the feature is broken.

```rust
use uncaged::integration_testing::step::new_step_with_default_assertions;
use uncaged::integration_testing::terminal::util::ExpectedExitStatus;
use uncaged::integration_testing::terminal::{
    clear_blocklist_to_remove_bootstrapped_blocks, execute_command_for_single_terminal_in_tab,
    wait_until_bootstrapped_single_pane_for_tab,
};
use uncaged::integration_testing::view_getters::terminal_view;
use uncaged_ui_core::async_assert;

use crate::Builder;

pub fn test_example() -> Builder {
    Builder::new()
        .with_step(wait_until_bootstrapped_single_pane_for_tab(0))
        .with_step(clear_blocklist_to_remove_bootstrapped_blocks())
        .with_step(execute_command_for_single_terminal_in_tab(
            0,
            "echo hello".to_string(),
            ExpectedExitStatus::Success,
            "hello".to_string(),
        ))
        .with_step(
            new_step_with_default_assertions("Check the result").add_named_assertion(
                "the command has a block",
                |app, window_id| {
                    let terminal = terminal_view(app, window_id, 0, 0);
                    terminal.read(app, |view, _ctx| {
                        let model = view.model.lock();
                        async_assert!(!model.is_block_list_empty(), "no blocks")
                    })
                },
            ),
        )
}
```

## Write it well

- For a test in the terminal, wait for the shell first, as above. Clear its blocks if you use positions such as `block_index:0`.
- Look for a helper in `app/src/integration_testing/` before you send raw events. It has helpers for the terminal, tabs, settings, the command palette and more.
- Start your own steps from `new_step_with_default_assertions`. It also checks that the first terminal has no running command and no waiting events. For another tab or pane, use `new_step_with_default_assertions_for_pane`. If there is no terminal, such as in onboarding, or a command should still be running, use `TestStep::new`.
- Don't sleep. Return `async_assert!` or `async_assert_eq!`, and the check is repeated until it passes. A plain `assert!` fails at once. All assertions in a step share one time limit, 10 seconds unless you call `set_timeout`.
- Check what the user would see, and test one behavior at a time.
- To use a value from an earlier step, use `add_named_assertion_with_data_from_prior_step`.
- If the environment isn't usable, return `AssertionOutcome::PreconditionFailed("reason".into())`, and the test starts over (through nextest, up to 10 times). Don't use this or `set_retries` to hide a real bug.

## Setup

- `with_setup` creates files in `utils.test_dir()` and sets variables with `utils.set_env`. It can be called only once per test.
- `with_user_defaults` sets stored preferences. Tests start as a returning user. To test onboarding, set `HAS_COMPLETED_ONBOARDING_KEY` to `"false"`.
- `set_should_run_test` skips a test where it can't work, such as with another shell.
- Under nextest, the test wrapper passes on only `PATH`, display variables, and names that start with `RUST_`, `WARP_`, `WARPUI_` or `WGPU_`.
- `utils.set_env` doesn't affect `option_env!`, which is read when the app is built.
- nextest stops a test after 60 seconds. The framework's own limit is 2 minutes.

## Debug

Put these in front of the `cargo run` command:

| Variable | Effect |
|---|---|
| `RUST_BACKTRACE=1` | Shows where it failed |
| `WARPUI_PAUSE_INTEGRATION_TEST_ON_FAILURE=1` | Pauses when a step fails, so you can look at the app |
| `WARPUI_PAUSE_INTEGRATION_TEST_AT_EVERY_STEP=1` | Pauses for 3 seconds after each step |
| `WARPUI_USE_REAL_DISPLAY_IN_INTEGRATION_TESTS=1` | Shows a real window, needed for screenshots and video |

For screenshots and recordings, read `.warp/skills/integration-test-video/SKILL.md`.
