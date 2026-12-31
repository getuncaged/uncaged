---
name: add-feature-flag
description: Add a new feature flag to Uncaged and put a feature, its UI and its keybindings behind it. To turn an existing flag on for users, use promote-feature.
---

# Add a feature flag

A flag is a `FeatureFlag` variant that code checks at runtime. A Cargo feature with a matching name decides whether a build turns it on.

## Steps

1. Add the variant, with a comment that says what it does, to `FeatureFlag` in `crates/uncaged_features/src/lib.rs`:

   ```rust
   /// Shows the example panel.
   YourFeature,
   ```

2. Add the Cargo feature to `[features]` in `app/Cargo.toml`. Leave it out of `default`, so that it starts off:

   ```toml
   your_feature = []
   ```

3. Connect the two in `enabled_features()` in `app/src/features.rs`:

   ```rust
   #[cfg(feature = "your_feature")]
   FeatureFlag::YourFeature,
   ```

4. Check the flag where the feature starts, including its UI:

   ```rust
   if FeatureFlag::YourFeature.is_enabled() {
       // new behavior
   }
   ```

5. Put its keybindings behind the flag too. Otherwise they show up in the keyboard settings while the feature is off. Pick a shortcut that isn't taken on any platform (`cmdorctrl` is Cmd on macOS and Ctrl elsewhere). An invalid one crashes the app at startup:

   ```rust
   EditableBinding::new("action:name", "Description", YourAction::Variant)
       .with_enabled(|| FeatureFlag::YourFeature.is_enabled())
       .with_key_binding("cmdorctrl-shift-f8")
   ```

6. Test it both on and off. In a unit test, `let _flag = FeatureFlag::YourFeature.override_enabled(true);` sets it for the current thread until `_flag` is dropped. Outside the app crate, this needs the `test-util` feature of `uncaged_features` or `uncaged_core` as a dev-dependency.

To run the app with it on: `./script/run --features your_feature`.

## Good to know

- `DOGFOOD_FLAGS`, `PREVIEW_FLAGS` and `LOCAL_FLAGS` are left over from Warp. Adding a flag there doesn't turn it on in the app.
- The settings schema still uses those lists. A public setting with a `feature_flag` is missing from it unless the flag is in `DOGFOOD_FLAGS`, `PREVIEW_FLAGS`, `RELEASE_FLAGS` or `DEBUG_FLAGS`, even if the app turns the flag on another way (issue #197). `promote-feature` says what to do.
- Debug builds also turn on `DEBUG_FLAGS`. Builds with the Cargo feature `release_bundle`, which `script/*/bundle` adds, turn on `RELEASE_FLAGS`.
- Only flags in `RUNTIME_FEATURE_FLAGS` can be switched from the menu of a debug build.
- Use one flag for the whole feature, not one per place in the code.
- Use `#[cfg(feature = "...")]` around code only if it can't compile without the feature.
