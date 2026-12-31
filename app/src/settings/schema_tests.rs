use std::collections::HashSet;

use settings::schema::SettingSchemaEntry;

use super::release_settings;
use crate::features::enabled_features;

fn path(entry: &SettingSchemaEntry) -> String {
    match entry.hierarchy {
        Some(hierarchy) => format!("{hierarchy}.{}", entry.storage_key),
        None => entry.storage_key.to_owned(),
    }
}

/// The schema must have every public setting that people have in the app (#197).
#[test]
fn schema_has_every_public_setting_the_app_turns_on() {
    let listed: HashSet<_> = release_settings().map(path).collect();
    let app_flags = enabled_features();

    let missing: Vec<_> = inventory::iter::<SettingSchemaEntry>
        .into_iter()
        .filter(|entry| !entry.is_private)
        .filter(|entry| {
            entry
                .feature_flag
                .is_none_or(|flag| app_flags.contains(&flag))
        })
        .map(path)
        .filter(|path| !listed.contains(path))
        .collect();

    assert!(missing.is_empty(), "missing from the schema: {missing:?}");
}

/// These four depend on flags that only the default Cargo features turn on (#197).
#[test]
fn schema_has_settings_behind_default_cargo_features() {
    let listed: HashSet<_> = release_settings().map(path).collect();

    for path in [
        "agents.warp_agent.active_ai.rule_suggestions_enabled",
        "agents.warp_agent.other.default_prompt_submission_mode",
        "agents.warp_agent.other.long_running_command_submission_mode",
        "appearance.tabs.directory_tab_colors",
    ] {
        assert!(listed.contains(path), "{path} is missing from the schema");
    }
}

#[test]
fn schema_has_no_private_settings() {
    assert!(release_settings().all(|entry| !entry.is_private));
}
