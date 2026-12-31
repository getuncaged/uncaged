---
name: promote-feature
description: Turn an existing Uncaged feature flag on for all users, in a way that is easy to undo. To delete a flag that has been on for a while, use remove-feature-flag.
---

# Turn a feature on for everyone

Uncaged has one channel, so a feature is either off by default or on for everyone. Warp's Dogfood and Preview stages don't exist here.

## Steps

1. Find how the flag is wired today:

   ```bash
   rg -n "YourFeature|your_feature" app crates script .github
   ```

   It needs a Cargo feature in `app/Cargo.toml` and an entry in `enabled_features()` in `app/src/features.rs`. `add-feature-flag` shows both. Add only what's missing. A duplicate entry does nothing.

2. Add the Cargo feature to `default` in `app/Cargo.toml`. Prefer this to `RELEASE_FLAGS`, which only applies to builds made with the `release_bundle` Cargo feature, so `./script/run` wouldn't have the feature.

3. Check whether a public setting depends on the flag:

   ```bash
   git grep -nE 'feature_flag:.*YourFeature' -- app crates
   ```

   - If one does, the settings schema only includes it when the flag is in one of the lists in `crates/uncaged_features/src/lib.rs`: `DOGFOOD_FLAGS`, `PREVIEW_FLAGS`, `RELEASE_FLAGS` or `DEBUG_FLAGS`. If it's in none, add it to `DOGFOOD_FLAGS`. This is a workaround until issue #197 is fixed.
   - If none does, remove the flag from `DOGFOOD_FLAGS` and `PREVIEW_FLAGS`.

4. Try the feature in the app without extra options. Unit tests start with every flag off, so check that the feature's tests turn it on with `override_enabled(true)`.

Keep the flag for a release or two. Until then, removing the name from `default` turns the feature off again, unless something else turns it on too, such as `RELEASE_FLAGS` or a build script.

Afterwards, offer to draft a GitHub issue for removing the flag. Show the user the text before posting it.
