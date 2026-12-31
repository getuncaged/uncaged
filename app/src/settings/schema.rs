//! Which settings the settings schema lists. `generate_settings_schema` writes the schema, and
//! the bundled `modify-settings` skill searches it.

use settings::schema::SettingSchemaEntry;

use crate::features::release_build_flags;

/// Returns the public settings that a release build has. A setting that depends on a feature
/// flag is left out when release builds don't turn that flag on.
pub fn release_settings() -> impl Iterator<Item = &'static SettingSchemaEntry> {
    let flags = release_build_flags();
    inventory::iter::<SettingSchemaEntry>
        .into_iter()
        .filter(move |entry| {
            !entry.is_private && entry.feature_flag.is_none_or(|flag| flags.contains(&flag))
        })
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
