use uncaged_ui::App;

use super::*;
use crate::ai::agent::redaction::redact_secrets;
use crate::terminal::CustomSecretRegexUpdater;
use crate::test_util::settings::initialize_settings_for_tests;

/// Registers the privacy models in the order `initialize_app` does.
fn start_privacy_settings(app: &mut App) {
    WarpDrivePrivacySettings::register(app);
    app.update(PrivacySettings::register_singleton);
    app.add_singleton_model(CustomSecretRegexUpdater::new);
}

/// Made up, and assembled here so that no scanner takes it for a real key.
fn example_key() -> String {
    format!("sk-{}", "a1B2".repeat(12))
}

fn redacted(text: &str) -> String {
    let mut text = text.to_owned();
    redact_secrets(&mut text);
    text
}

/// The patterns once had no caller left outside the integration tests, so redaction was on and hid
/// nothing.
#[test]
fn built_in_patterns_are_active_after_startup() {
    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);
        start_privacy_settings(&mut app);

        let key = example_key();
        let output = redacted(&format!("OPENAI_API_KEY={key}"));
        assert!(!output.contains(&key), "{output}");
    })
}

#[test]
fn built_in_patterns_are_added_once_to_a_saved_list() {
    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);
        let own_pattern = CustomSecretRegex {
            pattern: Regex::new("MYSECRET").unwrap(),
            name: None,
        };
        app.update(|ctx| {
            CustomSecretRegexList::write_to_preferences(
                &vec![own_pattern.clone()],
                CustomSecretRegexList::preferences_for_setting(ctx),
            )
            .unwrap();
        });
        start_privacy_settings(&mut app);

        let key = example_key();
        let output = redacted(&format!("{key} MYSECRET"));
        assert!(!output.contains(&key), "{output}");
        assert!(!output.contains("MYSECRET"), "{output}");

        // Patterns the user removes afterwards stay removed.
        PrivacySettings::handle(&app).update(&mut app, |settings, ctx| {
            settings
                .user_secret_regex_list
                .set_value(vec![own_pattern], ctx)
                .unwrap();
            settings.initialize_default_regexes_once(ctx);
        });
        assert_eq!(redacted(&key), key);
    })
}
