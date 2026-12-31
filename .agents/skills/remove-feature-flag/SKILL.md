---
name: remove-feature-flag
description: Delete an Uncaged feature flag, and the code for its "off" case, once the feature has been on for everyone and is stable. Not for turning a feature off.
---

# Remove a feature flag

Check first that the Cargo feature is in `default` in `app/Cargo.toml`, that it has been in a release or two, and that nobody needs to turn it off. If you're not sure, ask the user.

## Steps

1. Find every use of both names. Docs and scripts can mention them too:

   ```bash
   git grep -nE 'YourFeature|your_feature'
   ```

2. Keep the "on" code and delete the "off" code:
   - `if FeatureFlag::YourFeature.is_enabled() { a } else { b }` becomes `a`.
   - In a longer condition, replace the flag with `true` and simplify. `FLAG && x` becomes `x`, but `FLAG || x` becomes `true`, and `!FLAG` becomes `false`. Deleting the flag from an `||` would turn the feature off for some users. Treat `any(...)`, `all(...)` and `not(...)` in `#[cfg]` the same way.
   - For a keybinding, drop `.with_enabled(...)` only if the flag was its only condition.
   - Remove `#[cfg(feature = "your_feature")]` and keep the code under it. Delete code under `#[cfg(not(feature = "your_feature"))]`.

3. Remove the wiring:
   - `app/Cargo.toml`: the feature, and its name in `default` and in other features' lists
   - `app/src/features.rs`: the entry in `enabled_features()`
   - the `feature_flag:` line of any setting that names it. Not all settings are in `app/src/settings/`
   - `crates/uncaged_features/src/lib.rs`: the variant, its entry in any `*_FLAGS` list, and its text in `flag_description()`
   - build scripts and workflows that name the feature

4. Delete what is now unused, such as functions, settings and tests of the "off" case. Remove `override_enabled` calls for the flag.

5. Search again. Only records of past decisions, such as `specs/`, may still have the names. Don't rewrite those. Then run the checks in `AGENTS.md` and try the feature in the app.

Do this in its own PR, so that it's easy to review.
