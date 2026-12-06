use uncaged_ui::platform::WindowStyle;
use uncaged_ui::App;

use super::*;
use crate::terminal::input::tests::initialize_app;

#[test]
fn validate_url_accepts_https_with_any_host() {
    assert!(validate_url("https://api.example.com/v1").is_ok());
    assert!(validate_url("https://example.com").is_ok());
    assert!(validate_url("https://8.8.8.8/v1").is_ok());
    assert!(validate_url("https://localhost:8443/v1").is_ok());
    assert!(validate_url("https://192.168.0.1/v1").is_ok());
}

#[test]
fn validate_url_accepts_http_on_the_local_network() {
    for url in [
        "http://localhost:1234/v1",
        "http://127.0.0.1:11434/v1",
        "http://0.0.0.0:8000/v1",
        "http://10.0.0.5/v1",
        "http://172.16.0.1/v1",
        "http://192.168.1.50:8000/v1",
        "http://169.254.0.1/v1",
        "http://[::1]:8000/v1",
        "http://[fc00::1]/v1",
        "http://[fe80::1]/v1",
        "http://[::ffff:192.168.0.1]/v1",
        "http://gpu-box:8000/v1",
        "http://gpu-box.local:8000/v1",
        "http://nas.lan/v1",
        "http://box.home.arpa/v1",
        "http://llm.internal/v1",
        "http://ollama.localhost/v1",
    ] {
        assert!(validate_url(url).is_ok(), "{url}");
    }
}

#[test]
fn validate_url_rejects_http_to_the_internet() {
    let error = Err("Use https:// for a server outside your local network");
    assert_eq!(validate_url("http://api.example.com/v1"), error);
    assert_eq!(validate_url("http://example.com"), error);
    assert_eq!(validate_url("http://8.8.8.8/v1"), error);
    assert_eq!(validate_url("http://local.example.com/v1"), error);
}

#[test]
fn validate_url_rejects_other_schemes() {
    let error = Err("URL must start with https:// or http://");
    assert_eq!(validate_url("ftp://files.example.com"), error);
    assert_eq!(validate_url("ws://socket.example.com"), error);
}

#[test]
fn validate_url_rejects_malformed_strings() {
    assert_eq!(validate_url("not a url"), Err("Invalid URL"));
    assert_eq!(validate_url("https://"), Err("Invalid URL"));
    assert_eq!(
        validate_url("file:///etc/passwd"),
        Err("URL must include a host")
    );
}

#[test]
fn validate_url_rejects_empty_host() {
    assert_eq!(validate_url("https://?query=1"), Err("Invalid URL"));
}

#[test]
fn validate_url_allows_empty_string() {
    assert!(validate_url("").is_ok());
}

#[test]
fn validate_url_allows_whitespace_only() {
    assert!(validate_url("   ").is_ok());
}

#[test]
fn endpoint_form_valid_rejects_invalid_current_url() {
    assert!(!is_endpoint_form_valid(
        "Endpoint",
        "http://api.example.com/v1",
        true
    ));
}

#[test]
fn endpoint_form_valid_requires_non_empty_url() {
    assert!(!is_endpoint_form_valid("Endpoint", "", true));
    assert!(!is_endpoint_form_valid("Endpoint", "   ", true));
}

#[test]
fn endpoint_form_valid_accepts_a_form_without_a_key() {
    assert!(is_endpoint_form_valid(
        "Endpoint",
        "https://api.example.com/v1",
        true
    ));
    assert!(is_endpoint_form_valid(
        "LM Studio",
        "http://localhost:1234/v1",
        true
    ));
}

/// An editor with effort set, as the AI page opens it for a saved connection.
fn editor_with_effort(app: &mut App) -> uncaged_ui::ViewHandle<CustomEndpointModal> {
    let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        CustomEndpointModal::new(None, None, ctx)
    });
    editor.update(app, |editor, ctx| {
        editor.set_effort(
            EffortContext {
                preset: "openai".into(),
                wire: "openai_compatible".into(),
                connection_id: None,
            },
            Some("high".into()),
            &["low".into(), "high".into()],
            None,
            ctx,
        );
    });
    editor
}

/// Picking in the Effort dropdown: the dropdown dispatches the pick while it's
/// still handling the click. The editor must not update that dropdown from
/// inside it, which panicked with "Circular view update" (#98).
#[test]
fn picking_an_effort_level_does_not_update_the_dropdown_mid_click() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let editor = editor_with_effort(&mut app);
        let dropdown = editor.read(&app, |editor, _| editor.effort_dropdown.clone());

        dropdown.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SelectEffort(None));
        });
        editor.read(&app, |editor, _| assert_eq!(editor.effort_choice, None));

        dropdown.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SelectEffort(Some("low".into())));
        });
        editor.read(&app, |editor, _| {
            assert_eq!(editor.effort_choice.as_deref(), Some("low"))
        });
    });
}

/// The same for **Send effort as** (#98): its dropdown isn't rebuilt from its
/// own click, while the Effort dropdown, a separate view, still is.
#[test]
fn picking_a_send_style_does_not_update_its_dropdown_mid_click() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let editor = editor_with_effort(&mut app);
        let (dropdown, style) = editor.read(&app, |editor, _| {
            let style = editor
                .effort_styles
                .iter()
                .find(|option| !option.is_default)
                .or_else(|| editor.effort_styles.first())
                .map(|option| option.key.clone())
                .expect("an OpenAI-compatible connection offers send styles");
            (editor.effort_style_dropdown.clone(), style)
        });

        dropdown.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SelectEffortStyle(style.clone()));
        });
        editor.read(&app, |editor, _| {
            assert_eq!(editor.effort_style_choice.as_deref(), Some(style.as_str()))
        });
    });
}

/// Point the engine's files at a fresh directory, once per test process, so a
/// saved connection never touches the user's own `~/.uncaged`.
fn isolated_engine() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        // SAFETY: set once, before any test in this process reads these vars.
        unsafe {
            std::env::set_var("UNCAGED_CONNECTIONS", dir.join("connections.json"));
            std::env::set_var("UNCAGED_MODEL_CACHE", dir.join("model_cache.json"));
            std::env::set_var("UNCAGED_CONFIG", dir.join("engine.json"));
        }
    });
}

/// An editor open on a saved OpenAI connection running `gpt-5` at High, and the
/// connection's id.
fn editor_on_saved_connection(
    app: &mut App,
) -> (uncaged_ui::ViewHandle<CustomEndpointModal>, String) {
    isolated_engine();
    let (id, _) = crate::uncaged::add_configured(
        "openai",
        crate::uncaged::ConnectionEdit {
            label: "OpenAI".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-5".into(),
            api_key: Some("sk-test".into()),
            cli_command: Vec::new(),
            effort: Some("high".into()),
            effort_levels: Vec::new(),
            effort_style: None,
        },
    )
    .unwrap();
    let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        CustomEndpointModal::new(None, None, ctx)
    });
    let endpoint = CustomEndpoint {
        name: "OpenAI".into(),
        url: "https://api.openai.com/v1".into(),
        api_key: String::new(),
        models: vec![::ai::api_keys::CustomEndpointModel {
            name: "gpt-5".into(),
            ..Default::default()
        }],
    };
    editor.update(app, |editor, ctx| {
        editor.prefill(Some(&endpoint), Some(0), ctx);
        editor.set_effort(
            EffortContext {
                preset: "openai".into(),
                wire: "openai_compatible".into(),
                connection_id: Some(id.clone()),
            },
            Some("high".into()),
            &[],
            None,
            ctx,
        );
    });
    (editor, id)
}

/// GH100 invariant 15 and success 5s: inspecting another model, from inside the
/// model picker's own click, changes neither the effort choice, the levels the
/// Effort dropdown lists, nor the model requests use.
#[test]
fn inspecting_another_model_changes_nothing_but_the_inspector() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let (before, picker) = editor.read(&app, |editor, _| {
            assert_eq!(editor.inspected.model, "gpt-5", "the active model first");
            (editor.effort.clone(), editor.inspect_dropdown.clone())
        });
        let other = crate::uncaged::connections()
            .into_iter()
            .find(|conn| conn.id == id)
            .unwrap()
            .models
            .into_iter()
            .find(|model| model != "gpt-5")
            .expect("the preset lists other models");

        picker.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::InspectModel(other.clone()));
        });

        editor.read(&app, |editor, ctx| {
            assert_eq!(editor.inspected.model, other);
            assert_eq!(
                editor.effort, before,
                "the Effort dropdown's model is unchanged"
            );
            assert_eq!(editor.effort_choice.as_deref(), Some("high"));
            assert_eq!(
                editor.model_rows[0]
                    .name_editor
                    .as_ref(ctx)
                    .buffer_text(ctx),
                "gpt-5",
                "what Save would write"
            );
        });
        let conn = crate::uncaged::connections()
            .into_iter()
            .find(|conn| conn.id == id)
            .unwrap();
        assert_eq!(conn.model, "gpt-5");
    });
}

/// The per-model controls dispatch from inside their own dropdowns, which the
/// editor must not rebuild then (#98). The choice is saved for the inspected
/// model only.
#[test]
fn setting_a_model_control_saves_it_without_updating_its_dropdown_mid_click() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let (effort_control, reasoning_control) = editor.read(&app, |editor, _| {
            (
                editor.effort_control_dropdown.clone(),
                editor.reasoning_control_dropdown.clone(),
            )
        });

        effort_control.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SetModelControl {
                subject: EffortSubject::Effort,
                dont_send: true,
            });
        });
        reasoning_control.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SetModelControl {
                subject: EffortSubject::Reasoning,
                dont_send: true,
            });
        });

        editor.read(&app, |editor, _| {
            assert!(editor.inspected.dont_send_effort);
            assert!(editor.inspected.dont_send_reasoning);
            // The effort note says so too (GH100 #108 review).
            assert!(editor.effort.dont_send);
            assert!(
                editor
                    .effort_note()
                    .starts_with("Don't send an effort parameter is set for this model"),
                "{}",
                editor.effort_note()
            );
            assert!(
                editor
                    .inspected
                    .notes
                    .iter()
                    .any(|note| note.text.contains("not to send an effort parameter")),
                "{:?}",
                editor.inspected.notes
            );
        });
        let saved = crate::uncaged::model_effort(&id, "gpt-5");
        assert!(saved.dont_send_effort && saved.dont_send_reasoning);
        let view = crate::uncaged::connections()
            .into_iter()
            .find(|conn| conn.id == id)
            .unwrap();
        assert!(view.effort.dont_send);
        assert!(view.effort.offered(), "the picker's menu stays reachable");
        assert_eq!(
            view.effort.saved.as_deref(),
            Some("high"),
            "the level is kept"
        );

        // Back to Auto restores the saved level.
        effort_control.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::SetModelControl {
                subject: EffortSubject::Effort,
                dont_send: false,
            });
        });
        let view = crate::uncaged::connections()
            .into_iter()
            .find(|conn| conn.id == id)
            .unwrap();
        assert!(!view.effort.dont_send);
        assert_eq!(view.effort.effective.as_deref(), Some("high"));
        editor.read(&app, |editor, _| assert!(!editor.effort.dont_send));
    });
}

/// GH100 #108 review: the request takes a rejected value off before stepping
/// down, so the editor names the level it actually sends.
#[test]
fn a_rejected_value_steps_the_editor_down_as_the_request_does() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        let cache = std::env::var("UNCAGED_MODEL_CACHE").unwrap();
        let rejection = serde_json::json!({
            "endpoint": "https://api.openai.com/v1",
            "wire": "openai_compatible",
            "style": "reasoning_effort",
            "model": "gpt-5",
            "item": {"kind": "effort_value", "path": "reasoning_effort", "value": "high"},
            "at": 1,
        });
        std::fs::write(
            &cache,
            serde_json::json!({ "rejections": [rejection] }).to_string(),
        )
        .unwrap();
        editor.update(&mut app, |editor, ctx| editor.resolve_effort(true, ctx));
        editor.read(&app, |editor, _| {
            assert_eq!(editor.effort.effective.as_deref(), Some("medium"));
            assert!(editor.effort.adjusted);
            assert!(
                editor.effort_note().contains("Medium is sent instead"),
                "{}",
                editor.effort_note()
            );
        });
        // Leave nothing for the other tests sharing this cache.
        std::fs::write(&cache, "{}").unwrap();
    });
}

/// Save a rejection of each replayed field in `paths` for the saved OpenAI
/// connection's `gpt-5`, as the provider records them.
fn seed_rejections(paths: &[String]) {
    let rejections: Vec<_> = paths
        .iter()
        .map(|path| {
            serde_json::json!({
                "endpoint": "https://api.openai.com/v1",
                "wire": "openai_compatible",
                "model": "gpt-5",
                "item": {"kind": "replay_field", "path": path},
                "at": 1,
            })
        })
        .collect();
    let cache = std::env::var("UNCAGED_MODEL_CACHE").unwrap();
    std::fs::write(
        cache,
        serde_json::json!({ "rejections": rejections }).to_string(),
    )
    .unwrap();
}

/// GH100 #107 review: every rejection shown gets its own **Try again**, and a
/// click clears the one it was shown under, even after another window cleared
/// an earlier one.
#[test]
fn try_again_clears_the_rejection_it_was_shown_under() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let paths: Vec<String> = (0..9)
            .map(|n| format!("messages[].reasoning_{n}"))
            .collect();
        seed_rejections(&paths);
        editor.update(&mut app, |editor, ctx| {
            editor.resolve_inspector(false, false, ctx)
        });
        let keys: Vec<String> = editor.read(&app, |editor, _| {
            assert!(
                editor.try_again_mouse_states.len() >= 9,
                "a handle for each"
            );
            editor
                .inspected
                .notes
                .iter()
                .filter_map(|note| note.try_again.clone())
                .collect()
        });
        assert_eq!(keys.len(), 9, "the ninth gets a button too");

        // Another window clears the first, then the fifth's button is clicked
        // (dispatched from inside the editor, as a click is).
        crate::uncaged::try_again(&id, "gpt-5", &keys[0]).unwrap();
        let inside = editor.read(&app, |editor, _| editor.inspect_dropdown.clone());
        inside.update(&mut app, |_, ctx| {
            ctx.dispatch_typed_action(&CustomEndpointModalAction::TryAgain(keys[4].clone()));
        });

        let left: Vec<String> = crate::uncaged::model_effort(&id, "gpt-5")
            .notes
            .into_iter()
            .filter_map(|note| note.try_again)
            .collect();
        let expected: Vec<String> = keys
            .iter()
            .enumerate()
            .filter(|(index, _)| ![0, 4].contains(index))
            .map(|(_, key)| key.clone())
            .collect();
        assert_eq!(left, expected);

        // A key whose record is gone changes nothing.
        crate::uncaged::try_again(&id, "gpt-5", &keys[4]).unwrap();
        assert_eq!(crate::uncaged::model_effort(&id, "gpt-5").notes.len(), 7);
    });
}
