use pathfinder_geometry::rect::RectF;
use pathfinder_geometry::vector::vec2f;
use uncaged_ui::elements::{
    ChildAnchor, OffsetPositioning, ParentAnchor, ParentOffsetBounds, Stack,
};
use uncaged_ui::platform::WindowStyle;
use uncaged_ui::{App, Event, Presenter, WindowId, WindowInvalidation};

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
    isolated_engine();
    let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        CustomEndpointModal::new(None, None, ctx)
    });
    editor.update(app, |editor, ctx| {
        editor.set_effort(
            EffortContext {
                preset: "openai".into(),
                wire: "openai_compatible".into(),
                connection_id: None,
                ..Default::default()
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

/// Save an OpenAI connection running `gpt-5` at High, and return its id.
fn save_openai_connection() -> String {
    isolated_engine();
    // Added through the engine: the app's own call also asks the provider for its
    // models, over the network.
    uncaged_engine::add_configured_connection(
        "openai",
        uncaged_engine::ConnectionFields {
            label: "OpenAI".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-5".into(),
            api_key: Some("sk-test".into()),
            effort: Some("high".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// An editor open on a saved OpenAI connection running `gpt-5` at High, and the
/// connection's id.
fn editor_on_saved_connection(
    app: &mut App,
) -> (uncaged_ui::ViewHandle<CustomEndpointModal>, String) {
    let id = save_openai_connection();
    let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        CustomEndpointModal::new(None, None, ctx)
    });
    open_on_saved_connection(app, &editor, &id);
    (editor, id)
}

/// Fill `editor` in as the AI page does for the connection [`save_openai_connection`]
/// added.
fn open_on_saved_connection(
    app: &mut App,
    editor: &uncaged_ui::ViewHandle<CustomEndpointModal>,
    id: &str,
) {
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
                connection_id: Some(id.to_string()),
                ..Default::default()
            },
            Some("high".into()),
            &[],
            None,
            ctx,
        );
    });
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

fn type_limits(
    app: &mut App,
    editor: &uncaged_ui::ViewHandle<CustomEndpointModal>,
    window: &str,
    output: &str,
) {
    let (window_editor, output_editor) = editor.read(app, |editor, _| {
        (
            editor.context_window_editor.clone(),
            editor.max_output_editor.clone(),
        )
    });
    window_editor.update(app, |field, ctx| field.set_buffer_text(window, ctx));
    output_editor.update(app, |field, ctx| field.set_buffer_text(output, ctx));
}

fn shown_limits(
    app: &App,
    editor: &uncaged_ui::ViewHandle<CustomEndpointModal>,
) -> (String, String) {
    editor.read(app, |editor, ctx| {
        (
            editor.context_window_editor.as_ref(ctx).buffer_text(ctx),
            editor.max_output_editor.as_ref(ctx).buffer_text(ctx),
        )
    })
}

fn inspect_model(app: &mut App, editor: &uncaged_ui::ViewHandle<CustomEndpointModal>, model: &str) {
    editor.update(app, |editor, ctx| {
        editor.handle_action(
            &CustomEndpointModalAction::InspectModel(model.to_string()),
            ctx,
        )
    });
}

/// Every event the editor emits from here on.
fn saved_events(
    app: &mut App,
    editor: &uncaged_ui::ViewHandle<CustomEndpointModal>,
) -> std::rc::Rc<std::cell::RefCell<Vec<CustomEndpointModalEvent>>> {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = events.clone();
    app.update(|ctx| {
        ctx.subscribe_to_view(editor, move |_, event, _| {
            seen.borrow_mut().push(event.clone())
        });
    });
    events
}

fn emitted_limits(events: &[CustomEndpointModalEvent]) -> Vec<(String, ModelLimits)> {
    match events {
        [CustomEndpointModalEvent::SaveEndpoint { limits, .. }
        | CustomEndpointModalEvent::AddEndpoint { limits, .. }] => {
            limits.clone().into_iter().collect()
        }
        other => panic!("expected one save, got {other:?}"),
    }
}

/// Another model the inspector lists beside `gpt-5`.
fn other_model(app: &App, editor: &uncaged_ui::ViewHandle<CustomEndpointModal>) -> String {
    editor.read(app, |editor, _| {
        editor
            .inspectable_models
            .iter()
            .find(|model| *model != "gpt-5")
            .expect("the preset lists other models")
            .clone()
    })
}

/// #139: limits typed for several models are kept while switching between them, and
/// Save sends them all, and only them.
#[test]
fn limits_are_drafts_per_model_that_save_sends_together() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let other = other_model(&app, &editor);
        type_limits(&mut app, &editor, "400,000", "16384");
        inspect_model(&mut app, &editor, &other);
        assert_eq!(
            shown_limits(&app, &editor),
            Default::default(),
            "each model has its own"
        );
        type_limits(&mut app, &editor, "", "2048");
        inspect_model(&mut app, &editor, "gpt-5");
        assert_eq!(
            shown_limits(&app, &editor),
            ("400,000".to_string(), "16384".to_string())
        );
        let saved = crate::uncaged::connections()
            .into_iter()
            .find(|conn| conn.id == id)
            .unwrap();
        assert!(saved.model_limits.is_empty(), "nothing is written yet");

        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        let mut expected = vec![
            (
                "gpt-5".to_string(),
                ModelLimits {
                    context_window: Some(400_000),
                    max_output: Some(16_384),
                },
            ),
            (
                other,
                ModelLimits {
                    context_window: None,
                    max_output: Some(2048),
                },
            ),
        ];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(emitted_limits(&events.borrow()), expected);
    });
}

/// #139: saved limits show again, each resets on its own, and an untouched editor
/// changes none.
#[test]
fn a_saved_limit_resets_on_its_own() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let saved = ModelLimits {
            context_window: Some(400_000),
            max_output: Some(16_384),
        };
        editor.update(&mut app, |editor, ctx| {
            editor.set_effort(
                EffortContext {
                    preset: "openai".into(),
                    wire: "openai_compatible".into(),
                    connection_id: Some(id.clone()),
                    default_max_output: 8192,
                    model_limits: BTreeMap::from([("gpt-5".to_string(), saved)]),
                },
                None,
                &[],
                None,
                ctx,
            );
        });
        assert_eq!(
            shown_limits(&app, &editor),
            ("400,000".to_string(), "16,384".to_string())
        );
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert_eq!(emitted_limits(&events.borrow()), []);
        events.borrow_mut().clear();

        editor.update(&mut app, |editor, ctx| {
            editor.handle_action(
                &CustomEndpointModalAction::ResetLimit(LimitField::MaxOutput),
                ctx,
            )
        });
        assert_eq!(
            shown_limits(&app, &editor),
            ("400,000".to_string(), String::new())
        );
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert_eq!(
            emitted_limits(&events.borrow()),
            [(
                "gpt-5".to_string(),
                ModelLimits {
                    max_output: None,
                    ..saved
                }
            )]
        );
    });
}

/// #139: limits that can't work keep Save off, also while another model is shown.
#[test]
fn unusable_limits_keep_save_off_until_fixed() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        let other = other_model(&app, &editor);
        let valid = |app: &App| editor.read(app, |editor, ctx| editor.is_valid(ctx));
        assert!(valid(&app));
        type_limits(&mut app, &editor, "8000", "8000");
        assert!(!valid(&app), "no room for the conversation");
        let error = |app: &App| editor.read(app, |editor, ctx| editor.limits_error(ctx));
        assert!(error(&app).unwrap().contains("leaves no room"));
        type_limits(&mut app, &editor, "lots", "");
        assert!(!valid(&app), "not a number");
        assert!(error(&app).unwrap().contains("under Per model"));
        inspect_model(&mut app, &editor, &other);
        assert!(!valid(&app), "still typed for gpt-5");
        assert!(error(&app).unwrap().contains("gpt-5"));
        editor.read(&app, |editor, _| {
            assert_eq!(editor.invalid_limits_model.as_deref(), Some("gpt-5"));
        });
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert!(events.borrow().is_empty());

        inspect_model(&mut app, &editor, "gpt-5");
        type_limits(&mut app, &editor, "400000", "");
        assert!(valid(&app));
        assert_eq!(error(&app), None);
    });
}

/// #139: a connection that isn't saved yet has limits too, and ones typed for a model
/// name that was then corrected are neither saved nor in the way.
#[test]
fn a_new_connection_has_limits_for_the_model_it_ends_up_with() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        isolated_engine();
        let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
            CustomEndpointModal::new(None, None, ctx)
        });
        editor.update(&mut app, |editor, ctx| {
            editor.set_effort(
                EffortContext {
                    preset: "custom".into(),
                    wire: "openai_compatible".into(),
                    default_max_output: 8192,
                    ..Default::default()
                },
                None,
                &[],
                None,
                ctx,
            );
        });
        let name = editor.read(&app, |editor, _| {
            assert!(editor.limit_fields.is_none(), "no model yet");
            editor.model_rows[0].name_editor.clone()
        });
        for (editor_of, text) in [
            (
                editor.read(&app, |editor, _| editor.endpoint_name_editor.clone()),
                "GPU",
            ),
            (
                editor.read(&app, |editor, _| editor.endpoint_url_editor.clone()),
                "http://gpu:8000/v1",
            ),
            (name.clone(), "qwne"),
        ] {
            editor_of.update(&mut app, |field, ctx| field.set_buffer_text(text, ctx));
        }
        type_limits(&mut app, &editor, "100", "200");
        name.update(&mut app, |field, ctx| field.set_buffer_text("qwen", ctx));
        assert_eq!(shown_limits(&app, &editor), Default::default());
        assert!(editor.read(&app, |editor, ctx| editor.is_valid(ctx)));
        type_limits(&mut app, &editor, "32768", "4096");

        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert_eq!(
            emitted_limits(&events.borrow()),
            [(
                "qwen".to_string(),
                ModelLimits {
                    context_window: Some(32_768),
                    max_output: Some(4096),
                }
            )]
        );
    });
}

/// #139: a CLI agent sends its own requests, so it shows no limits, and closing the
/// editor drops what was typed.
#[test]
fn a_cli_agent_has_no_limits_and_closing_drops_drafts() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        type_limits(&mut app, &editor, "lots", "");
        editor.update(&mut app, |editor, ctx| editor.on_close(ctx));
        editor.read(&app, |editor, _| {
            assert!(editor.limit_drafts.is_empty());
            assert!(editor.limit_fields.is_none());
            assert!(editor.invalid_limits_model.is_none());
        });
        assert_eq!(shown_limits(&app, &editor), Default::default());

        editor.update(&mut app, |editor, ctx| {
            editor.set_kind(EndpointKind::Cli, ctx);
            editor.set_effort(
                EffortContext {
                    preset: "codex".into(),
                    wire: "cli".into(),
                    ..Default::default()
                },
                None,
                &[],
                None,
                ctx,
            );
        });
        editor.read(&app, |editor, _| assert!(editor.limit_fields.is_none()));
    });
}

/// #139: the limits lay out in every state, with the bar only while the window is known
/// and leaves room for both parts.
#[test]
fn the_limits_lay_out_in_every_state() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        let window_id = app.read(|ctx| editor.window_id(ctx));
        for (window, output, bar) in [
            ("", "", None),
            ("", "4096", None),
            ("32768", "4096", Some(4096. / 32_768.)),
            ("4000000000", "1", Some(0.)),
            ("4096", "4095", Some(1.)),
            ("4096", "4096", None),
            ("lots", "0", None),
        ] {
            type_limits(&mut app, &editor, window, output);
            let widths: Vec<f32> = app.update(|ctx| {
                let mut updated: std::collections::HashSet<_> = editor
                    .as_ref(ctx)
                    .editors(ctx)
                    .into_iter()
                    .map(|field| field.id())
                    .collect();
                updated.insert(editor.id());
                let mut presenter = Presenter::new(window_id);
                presenter.invalidate(
                    WindowInvalidation {
                        updated,
                        ..Default::default()
                    },
                    ctx,
                );
                presenter
                    .build_scene(vec2f(INPUT_WIDTH, 2000.), 1., None, ctx)
                    .layers()
                    .flat_map(|layer| &layer.rects)
                    // Another element is as high, but as wide as the editor.
                    .filter(|rect| {
                        rect.bounds.height() == BUDGET_BAR_HEIGHT
                            && rect.bounds.width() < INPUT_WIDTH
                    })
                    .map(|rect| rect.bounds.width())
                    .collect()
            });
            let context = format!("window {window:?}, output {output:?}: {widths:?}");
            match (bar, &widths[..]) {
                (None, []) => {}
                (Some(share), [conversation, reply]) => {
                    let total = INPUT_WIDTH - BUDGET_BAR_GAP;
                    assert!((conversation + reply - total).abs() < 0.01, "{context}");
                    let expected =
                        (total * share).clamp(BUDGET_BAR_MIN_PART, total - BUDGET_BAR_MIN_PART);
                    assert!((reply - expected).abs() < 0.01, "{context}");
                }
                _ => panic!("{context}"),
            }
        }
    });
}

/// #139 review: Undo in a field nobody typed in keeps the saved limit, and after typing
/// it goes back to that limit, not to an empty field.
#[test]
fn undo_never_clears_a_limit_the_editor_filled_in() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        let other = other_model(&app, &editor);
        editor.update(&mut app, |editor, ctx| {
            let saved = ModelLimits {
                context_window: Some(400_000),
                max_output: Some(16_384),
            };
            editor.set_effort(
                EffortContext {
                    preset: "openai".into(),
                    wire: "openai_compatible".into(),
                    connection_id: Some(id),
                    default_max_output: 8192,
                    model_limits: BTreeMap::from([("gpt-5".to_string(), saved)]),
                },
                None,
                &[],
                None,
                ctx,
            );
        });
        let saved = ("400,000".to_string(), "16,384".to_string());
        let fields = editor.read(&app, |editor, _| {
            [
                editor.context_window_editor.clone(),
                editor.max_output_editor.clone(),
            ]
        });
        let undo = |app: &mut App| {
            for field in &fields {
                field.update(app, |field, ctx| field.undo(ctx));
            }
        };
        undo(&mut app);
        assert_eq!(shown_limits(&app, &editor), saved, "just opened");

        inspect_model(&mut app, &editor, &other);
        undo(&mut app);
        assert_eq!(shown_limits(&app, &editor), Default::default());
        inspect_model(&mut app, &editor, "gpt-5");
        undo(&mut app);
        assert_eq!(shown_limits(&app, &editor), saved, "after switching models");

        type_limits(&mut app, &editor, "1", "2");
        undo(&mut app);
        assert_eq!(shown_limits(&app, &editor), saved, "after typing");
        for field in [LimitField::ContextWindow, LimitField::MaxOutput] {
            editor.update(&mut app, |editor, ctx| {
                editor.handle_action(&CustomEndpointModalAction::ResetLimit(field), ctx)
            });
        }
        assert_eq!(shown_limits(&app, &editor), Default::default());
        undo(&mut app);
        assert_eq!(shown_limits(&app, &editor), saved, "after Reset");

        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert_eq!(emitted_limits(&events.borrow()), []);
    });
}

const CLAUDE: &str = "claude-opus-5-5";

/// An editor open on a saved Anthropic connection running [`CLAUDE`] at Default, with
/// `limits` saved for it, and the connection's id.
fn editor_on_claude(
    app: &mut App,
    limits: ModelLimits,
) -> (uncaged_ui::ViewHandle<CustomEndpointModal>, String) {
    isolated_engine();
    let url = uncaged_engine::ANTHROPIC_DEFAULT_BASE_URL;
    let id = uncaged_engine::add_configured_connection(
        "anthropic",
        uncaged_engine::ConnectionFields {
            label: "Claude".into(),
            base_url: url.into(),
            model: CLAUDE.into(),
            api_key: Some("sk-test".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let (_, editor) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        CustomEndpointModal::new(None, None, ctx)
    });
    let endpoint = CustomEndpoint {
        name: "Claude".into(),
        url: url.into(),
        api_key: String::new(),
        models: vec![::ai::api_keys::CustomEndpointModel {
            name: CLAUDE.into(),
            ..Default::default()
        }],
    };
    editor.update(app, |editor, ctx| {
        editor.prefill(Some(&endpoint), Some(0), ctx);
        editor.set_effort(
            EffortContext {
                preset: "anthropic".into(),
                wire: "anthropic".into(),
                connection_id: Some(id.clone()),
                default_max_output: 8192,
                model_limits: BTreeMap::from([(CLAUDE.to_string(), limits)]),
            },
            None,
            &[],
            None,
            ctx,
        );
    });
    (editor, id)
}

/// Discovery on connection `id` found `models`.
fn write_model_cache(id: &str, models: serde_json::Value) {
    let mut cache = uncaged_engine::ModelCache::default();
    let discovery = serde_json::json!({
        "server": "https://api.anthropic.com",
        "fetched_at": 1,
        "models": models,
    });
    cache
        .connections
        .insert(id.to_string(), serde_json::from_value(discovery).unwrap());
    std::fs::write(
        std::env::var("UNCAGED_MODEL_CACHE").unwrap(),
        serde_json::to_string(&cache).unwrap(),
    )
    .unwrap();
}

/// Discovery on connection `id` reports [`CLAUDE`] as adaptive, which raises its output
/// limit to 32,000 while it thinks.
fn report_claude_adaptive(id: &str) {
    write_model_cache(
        id,
        serde_json::json!([{
            "id": CLAUDE,
            "effort": {
                "levels": ["low", "medium", "high"],
                "thinking": { "types": ["adaptive"], "takes_effort": true },
            },
        }]),
    );
}

/// #139 review: an effort change alone can leave a saved window no room. Save is off
/// then too, also while another model is shown, and Reset turns it back on.
#[test]
fn an_effort_change_that_leaves_no_room_keeps_save_off() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let window = ModelLimits {
            context_window: Some(20_000),
            max_output: None,
        };
        let (editor, id) = editor_on_claude(&mut app, window);
        report_claude_adaptive(&id);
        let valid = |app: &App| editor.read(app, |editor, ctx| editor.is_valid(ctx));
        let select_effort = |app: &mut App, effort: Option<&str>| {
            let action = CustomEndpointModalAction::SelectEffort(effort.map(str::to_string));
            editor.update(app, |editor, ctx| editor.handle_action(&action, ctx));
        };
        select_effort(&mut app, None);
        assert!(valid(&app));
        select_effort(&mut app, Some("high"));
        assert!(!valid(&app), "32,000 doesn't fit in 20,000");
        let other = editor.read(&app, |editor, _| {
            let mut models = editor.inspectable_models.iter();
            models.find(|model| *model != CLAUDE).unwrap().clone()
        });
        inspect_model(&mut app, &editor, &other);
        editor.read(&app, |editor, _| {
            assert_eq!(editor.invalid_limits_model.as_deref(), Some(CLAUDE));
        });
        select_effort(&mut app, None);
        assert!(valid(&app));

        select_effort(&mut app, Some("high"));
        inspect_model(&mut app, &editor, CLAUDE);
        editor.update(&mut app, |editor, ctx| {
            editor.handle_action(
                &CustomEndpointModalAction::ResetLimit(LimitField::ContextWindow),
                ctx,
            )
        });
        assert!(valid(&app));
    });
}

/// #139 review: discovery can finish between typing and Save. Limits that no longer fit
/// stop the save, instead of being left out of it.
#[test]
fn save_checks_limits_against_what_discovery_just_found() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_claude(&mut app, ModelLimits::default());
        editor.update(&mut app, |editor, ctx| {
            editor.handle_action(
                &CustomEndpointModalAction::SelectEffort(Some("high".into())),
                ctx,
            )
        });
        type_limits(&mut app, &editor, "30000", "4096");
        assert!(editor.read(&app, |editor, ctx| editor.is_valid(ctx)));
        report_claude_adaptive(&id);
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert!(events.borrow().is_empty());
        editor.read(&app, |editor, _| {
            assert_eq!(editor.invalid_limits_model.as_deref(), Some(CLAUDE));
        });
    });
}

/// #155 review: the same for a saved window nobody has touched, which only the check at
/// the start of Save can catch.
#[test]
fn save_checks_saved_limits_against_what_discovery_just_found() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let window = ModelLimits {
            context_window: Some(20_000),
            max_output: None,
        };
        let (editor, id) = editor_on_claude(&mut app, window);
        editor.update(&mut app, |editor, ctx| {
            editor.handle_action(
                &CustomEndpointModalAction::SelectEffort(Some("high".into())),
                ctx,
            )
        });
        assert!(editor.read(&app, |editor, ctx| editor.is_valid(ctx)));
        report_claude_adaptive(&id);
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert!(events.borrow().is_empty());
        let error = editor.read(&app, |editor, ctx| editor.limits_error(ctx));
        assert!(error.unwrap().contains("leaves no room"));
    });
}

/// #155 review: the picker lists the models as they were when it was filled. One that
/// discovery has dropped since can still be picked, and the fields are for it.
#[test]
fn picking_a_model_that_discovery_just_dropped_shows_that_model() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_claude(&mut app, ModelLimits::default());
        write_model_cache(&id, serde_json::json!([{ "id": "claude-gone" }]));
        editor.update(&mut app, |editor, ctx| {
            editor.refresh_effort(ctx);
            assert!(editor.inspectable_models.contains(&"claude-gone".into()));
        });
        write_model_cache(&id, serde_json::json!([]));
        inspect_model(&mut app, &editor, "claude-gone");
        type_limits(&mut app, &editor, "65536", "");
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        let limits = ModelLimits {
            context_window: Some(65_536),
            max_output: None,
        };
        assert_eq!(
            emitted_limits(&events.borrow()),
            [("claude-gone".to_string(), limits)]
        );
    });
}

/// #155 review: with two models' limits wrong, the message is about the one shown.
#[test]
fn the_shown_models_conflict_is_explained_before_anothers() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        let other = other_model(&app, &editor);
        let error = |app: &App| editor.read(app, |editor, ctx| editor.limits_error(ctx).unwrap());
        type_limits(&mut app, &editor, "lots", "");
        inspect_model(&mut app, &editor, &other);
        assert!(error(&app).contains("gpt-5"));
        type_limits(&mut app, &editor, "8000", "8000");
        assert!(error(&app).contains("leaves no room"), "{}", error(&app));
        type_limits(&mut app, &editor, "", "");
        assert!(error(&app).contains("gpt-5"));
    });
}

/// #155 review: a CLI agent has no API key field, so Tab doesn't stop at it.
#[test]
fn a_cli_agents_tab_order_has_no_key_field() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        editor.update(&mut app, |editor, ctx| {
            assert!(editor.editors(ctx).contains(&&editor.api_key_editor));
            editor.set_kind(EndpointKind::Cli, ctx);
            assert!(!editor.editors(ctx).contains(&&editor.api_key_editor));
        });
    });
}

/// #139 review: limits typed for a model name that was then corrected are dropped even
/// when that model has saved limits, which stay as they are.
#[test]
fn a_corrected_model_name_leaves_its_saved_limits_alone() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_saved_connection(&mut app);
        editor.update(&mut app, |editor, ctx| {
            let saved = ModelLimits {
                context_window: Some(32_768),
                max_output: None,
            };
            editor.set_effort(
                EffortContext {
                    preset: "openai".into(),
                    wire: "openai_compatible".into(),
                    connection_id: Some(id),
                    default_max_output: 8192,
                    model_limits: BTreeMap::from([("old-model".to_string(), saved)]),
                },
                None,
                &[],
                None,
                ctx,
            );
            editor.add_model(ctx);
        });
        let name = editor.read(&app, |editor, _| editor.model_rows[1].name_editor.clone());
        for typed in ["lots", "65536"] {
            name.update(&mut app, |field, ctx| {
                field.set_buffer_text("old-model", ctx)
            });
            inspect_model(&mut app, &editor, "old-model");
            type_limits(&mut app, &editor, typed, "");
            name.update(&mut app, |field, ctx| {
                field.set_buffer_text("new-model", ctx)
            });
            assert!(
                editor.read(&app, |editor, ctx| editor.is_valid(ctx)),
                "{typed}"
            );
            let events = saved_events(&mut app, &editor);
            editor.update(&mut app, |editor, ctx| editor.save(ctx));
            assert_eq!(emitted_limits(&events.borrow()), [], "{typed}");
        }
    });
}

/// The editor's window as Settings shows it: in an overlay, which changes what covers
/// what.
struct InOverlay(uncaged_ui::ViewHandle<Modal<CustomEndpointModal>>);

impl Entity for InOverlay {
    type Event = ();
}

impl TypedActionView for InOverlay {
    type Action = ();
}

impl View for InOverlay {
    fn ui_name() -> &'static str {
        "InOverlay"
    }

    fn render(&self, _: &AppContext) -> Box<dyn Element> {
        let mut stack = Stack::new();
        stack.add_positioned_overlay_child(
            ChildView::new(&self.0).finish(),
            OffsetPositioning::offset_from_parent(
                vec2f(0., 0.),
                ParentOffsetBounds::WindowByPosition,
                ParentAnchor::Center,
                ChildAnchor::Center,
            ),
        );
        stack.finish()
    }
}

/// The test platform's windows are 1024 by 768, too short for the editor.
const WINDOW_HEIGHT: f32 = 768.;

/// The editor open on a saved connection in a window too short for it.
fn editor_in_short_window(
    app: &mut App,
) -> (WindowId, uncaged_ui::ViewHandle<CustomEndpointModal>) {
    let id = save_openai_connection();
    let (window_id, host) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
        InOverlay(ctx.add_typed_action_view(|ctx| {
            let body = ctx.add_typed_action_view(|ctx| CustomEndpointModal::new(None, None, ctx));
            Modal::new(Some("Edit".to_string()), body, ctx)
                .with_modal_style(UiComponentStyles {
                    width: Some(560.),
                    ..Default::default()
                })
                .with_body_style(UiComponentStyles {
                    padding: Some(Coords::uniform(24.).top(0.).right(0.)),
                    ..Default::default()
                })
                .with_body_fit_to_window()
        }))
    });
    let editor = host.read(app, |host, ctx| host.0.as_ref(ctx).body().clone());
    open_on_saved_connection(app, &editor, &id);
    editor.update(app, |editor, ctx| editor.on_open(ctx));
    (window_id, editor)
}

/// Where the app painted `field`.
fn painted_field(app: &App, window_id: WindowId, field: &ViewHandle<EditorView>) -> RectF {
    app.read(|ctx| {
        let presenter = ctx.presenter(window_id).unwrap();
        let presenter = presenter.borrow();
        presenter
            .position_cache()
            .get_position(field_position_id(field))
            .unwrap()
    })
}

/// Where the app painted what's above the fixed part under the fields: the scrolling
/// area.
fn painted_viewport(app: &App, window_id: WindowId) -> RectF {
    app.read(|ctx| {
        let presenter = ctx.presenter(window_id).unwrap();
        let presenter = presenter.borrow();
        presenter
            .position_cache()
            .get_position(FIELDS_POSITION_ID)
            .unwrap()
    })
}

/// Checks that `field` was painted whole in the scrolling area, give or take rounding.
fn is_in_view(app: &App, window_id: WindowId, field: &ViewHandle<EditorView>) -> bool {
    painted_viewport(app, window_id)
        .dilate(0.5)
        .contains_rect(painted_field(app, window_id, field))
}

fn send(app: &mut App, window_id: WindowId, event: Event) {
    app.update(|ctx| {
        let presenter = ctx.presenter(window_id).unwrap();
        ctx.simulate_window_event(event, window_id, presenter);
    });
}

/// #139 review: in a window too short for the editor, the fields scroll while Save stays
/// in view, and Tab brings the next field into view.
#[test]
fn a_short_window_scrolls_the_fields_and_keeps_save_in_view() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let (name, window, output) = editor.read(&app, |editor, _| {
            (
                editor.endpoint_name_editor.clone(),
                editor.context_window_editor.clone(),
                editor.max_output_editor.clone(),
            )
        });
        let save = |app: &App| {
            app.read(|ctx| {
                let presenter = ctx.presenter(window_id).unwrap();
                let presenter = presenter.borrow();
                let accent: ElementFill = Appearance::as_ref(ctx).theme().accent().into();
                let save: Vec<_> = presenter
                    .scene()
                    .unwrap()
                    .layers()
                    .flat_map(|layer| &layer.rects)
                    .filter(|rect| rect.background == accent && rect.bounds.width() > 20.)
                    .map(|rect| rect.bounds)
                    .collect();
                let [save] = save[..] else {
                    panic!("expected one Save button, got {save:?}");
                };
                save
            })
        };
        let in_view = |app: &App, field| is_in_view(app, window_id, field);
        let save_at_top = save(&app);
        let viewport = painted_viewport(&app, window_id);
        assert!(save_at_top.max_y() < WINDOW_HEIGHT, "{save_at_top:?}");
        assert!(viewport.max_y() < save_at_top.min_y(), "{viewport:?}");
        assert!(in_view(&app, &name));
        assert!(!in_view(&app, &output), "too tall to fit");

        // Shift-Tab from the first field goes to the last, Shift-Tab again to the one
        // before it, and Tab twice back to the first.
        for (from, key, to) in [
            (&name, NavigationKey::ShiftTab, &output),
            (&output, NavigationKey::ShiftTab, &window),
            (&window, NavigationKey::Tab, &output),
            (&output, NavigationKey::Tab, &name),
        ] {
            from.update(&mut app, |_, ctx| ctx.emit(EditorEvent::Navigate(key)));
            assert!(to.read(&app, |field, _| field.is_focused()));
            assert!(in_view(&app, to));
            assert_eq!(save(&app), save_at_top, "the buttons don't scroll");
        }
        // Enter moves on like Tab.
        name.update(&mut app, |_, ctx| {
            ctx.emit(EditorEvent::Navigate(NavigationKey::ShiftTab))
        });
        assert!(!in_view(&app, &name));
        output.update(&mut app, |_, ctx| ctx.emit(EditorEvent::Enter));
        assert!(name.read(&app, |field, _| field.is_focused()));
        assert!(in_view(&app, &name));

        name.update(&mut app, |_, ctx| {
            ctx.emit(EditorEvent::Navigate(NavigationKey::ShiftTab))
        });
        assert!(!in_view(&app, &name));
        editor.update(&mut app, |editor, ctx| editor.on_open(ctx));
        assert!(in_view(&app, &name), "opens at the top");
    });
}

/// #155 review: the error that typing brings up takes room from the fields. The one
/// being typed in stays in view, so the rest of the number still reaches it.
#[test]
fn typing_a_window_in_a_short_window_keeps_the_field_in_view() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let (name, output, window) = editor.read(&app, |editor, _| {
            (
                editor.endpoint_name_editor.clone(),
                editor.max_output_editor.clone(),
                editor.context_window_editor.clone(),
            )
        });
        type_limits(&mut app, &editor, "", "8192");
        // Down to the last row of fields, so the field is at the end of the view.
        name.update(&mut app, |_, ctx| {
            ctx.emit(EditorEvent::Navigate(NavigationKey::ShiftTab))
        });
        output.update(&mut app, |_, ctx| {
            ctx.emit(EditorEvent::Navigate(NavigationKey::ShiftTab))
        });
        let without_error = painted_viewport(&app, window_id);
        for (typed, digit) in [
            ("3", '3'),
            ("32", '2'),
            ("327", '7'),
            ("3276", '6'),
            ("32768", '8'),
        ] {
            send(
                &mut app,
                window_id,
                Event::TypedCharacters {
                    chars: digit.to_string(),
                },
            );
            assert_eq!(shown_limits(&app, &editor).0, typed);
            let viewport = painted_viewport(&app, window_id);
            assert!(is_in_view(&app, window_id, &window), "{typed}");
            if typed == "3" {
                assert!(
                    viewport.max_y() < without_error.max_y(),
                    "the error is shown"
                );
            }
        }
        assert_eq!(painted_viewport(&app, window_id), without_error);
    });
}

/// #139 review: the same for the connection's own default.
#[test]
fn typing_a_wrong_default_output_in_a_short_window_keeps_the_field_in_view() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let default_output = editor.update(&mut app, |editor, ctx| {
            // Enough rows to put the field at the end of the view.
            for _ in 0..12 {
                editor.add_model(ctx);
            }
            let default_output = editor.default_output_editor.clone();
            editor.focus_field(&default_output, ctx);
            default_output
        });
        let without_error = painted_viewport(&app, window_id);
        assert!(is_in_view(&app, window_id, &default_output));
        for letter in ["l", "o", "t", "s"] {
            let chars = letter.to_string();
            send(&mut app, window_id, Event::TypedCharacters { chars });
            let viewport = painted_viewport(&app, window_id);
            assert!(viewport.max_y() < without_error.max_y(), "the error shows");
            assert!(is_in_view(&app, window_id, &default_output));
        }
        default_output.read(&app, |field, ctx| {
            assert_eq!(field.buffer_text(ctx), "lots");
        });
    });
}

/// #139 review: an error that a refresh in the background brings up doesn't scroll away
/// from what's being read, until the next edit.
#[test]
fn an_error_from_the_background_does_not_scroll_the_fields() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let (name, output) = editor.update(&mut app, |editor, ctx| {
            editor.scroll_to_field(&editor.max_output_editor);
            ctx.notify();
            (
                editor.endpoint_name_editor.clone(),
                editor.max_output_editor.clone(),
            )
        });
        assert!(name.read(&app, |field, _| field.is_focused()));
        assert!(is_in_view(&app, window_id, &output));

        editor.update(&mut app, |editor, ctx| {
            let model = editor.inspected.model.clone();
            let limits = ModelLimits {
                context_window: Some(100),
                max_output: Some(200),
            };
            let context = editor.effort_context.as_mut().unwrap();
            context.model_limits.insert(model, limits);
            editor.update_limits(ctx);
            assert!(editor.limits_error(ctx).is_some());
        });
        assert!(!is_in_view(&app, window_id, &name));

        editor.update(&mut app, |editor, ctx| editor.refresh_limits(ctx));
        assert!(is_in_view(&app, window_id, &name));
    });
}

/// The same for an error that another field brings up: here the name of a model whose
/// saved limits don't work.
#[test]
fn typing_a_model_name_in_a_short_window_keeps_the_field_in_view() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let name = editor.update(&mut app, |editor, ctx| {
            let limits = ModelLimits {
                context_window: Some(100),
                max_output: Some(200),
            };
            let context = editor.effort_context.as_mut().unwrap();
            context.model_limits.insert("qwen".into(), limits);
            // Enough rows to put the last one at the end of the view.
            for _ in 0..12 {
                editor.add_model(ctx);
            }
            let name = editor.model_rows.last().unwrap().name_editor.clone();
            editor.focus_field(&name, ctx);
            name
        });
        for letter in ["q", "w", "e", "n"] {
            let chars = letter.to_string();
            send(&mut app, window_id, Event::TypedCharacters { chars });
        }
        editor.read(&app, |editor, ctx| {
            assert_eq!(name.as_ref(ctx).buffer_text(ctx), "qwen");
            assert!(editor.limits_error(ctx).is_some());
        });
        assert!(is_in_view(&app, window_id, &name));
    });
}

/// #155 review: closed from a limit field, the editor still opens at the top, where the
/// name has the focus.
#[test]
fn reopening_after_a_limit_field_shows_the_name() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let (name, window, output) = editor.read(&app, |editor, _| {
            (
                editor.endpoint_name_editor.clone(),
                editor.context_window_editor.clone(),
                editor.max_output_editor.clone(),
            )
        });
        let context = editor.read(&app, |editor, _| editor.effort_context.clone().unwrap());
        // Limits that fit only together, and ones that don't fit.
        for max_output in [Some(4096), None] {
            for field in [&window, &output] {
                editor.update(&mut app, |editor, ctx| editor.focus_field(field, ctx));
                editor.update(&mut app, |editor, ctx| editor.on_close(ctx));
                // As the AI page does it, in one go.
                app.update(|ctx| {
                    let limits = ModelLimits {
                        context_window: Some(8000),
                        max_output,
                    };
                    let context = EffortContext {
                        default_max_output: 8192,
                        model_limits: BTreeMap::from([("gpt-5".to_string(), limits)]),
                        ..context.clone()
                    };
                    editor.update(ctx, |editor, ctx| {
                        editor.set_effort(context, None, &[], None, ctx)
                    });
                    editor.update(ctx, |editor, ctx| editor.on_open(ctx));
                });
                assert!(name.read(&app, |field, _| field.is_focused()));
                assert!(is_in_view(&app, window_id, &name), "{max_output:?}");
            }
        }
    });
}

/// #155 review: a refresh can drop the model being edited. What's typed or picked next
/// was meant for it, not for the model shown in its place.
#[test]
fn a_refresh_that_drops_the_shown_model_ends_the_edit() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_claude(&mut app, ModelLimits::default());
        let (output, control) = editor.read(&app, |editor, _| {
            (
                editor.max_output_editor.clone(),
                editor.effort_control_dropdown.clone(),
            )
        });
        let refresh = |app: &mut App, models| {
            write_model_cache(&id, models);
            editor.update(app, |editor, ctx| editor.models_refreshed(ctx));
        };
        let both = serde_json::json!([{ "id": CLAUDE }, { "id": "claude-gone" }]);
        let one = serde_json::json!([{ "id": CLAUDE }]);

        refresh(&mut app, both.clone());
        inspect_model(&mut app, &editor, "claude-gone");
        editor.update(&mut app, |editor, ctx| editor.focus_field(&output, ctx));
        refresh(&mut app, both.clone());
        assert!(output.read(&app, |field, _| field.is_focused()), "kept");
        refresh(&mut app, one.clone());
        assert!(!output.read(&app, |field, _| field.is_focused()));

        refresh(&mut app, both);
        inspect_model(&mut app, &editor, "claude-gone");
        control.update(&mut app, |control, ctx| control.toggle_expanded(ctx));
        refresh(&mut app, one);
        assert!(!control.read(&app, |control, _| control.is_expanded()));
    });
}

/// #155 review: the wheel scrolls an open menu, not the fields behind it, which would
/// move the menu from under the pointer.
#[test]
fn the_wheel_scrolls_an_open_menu_and_not_the_fields() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        // A menu too long to show whole.
        editor.update(&mut app, |editor, ctx| {
            for n in 0..40 {
                editor.add_model(ctx);
                let row = editor.model_rows.last().unwrap();
                row.name_editor.update(ctx, |field, ctx| {
                    field.set_buffer_text(&format!("model-{n}"), ctx)
                });
            }
        });
        let picker = editor.read(&app, |editor, _| editor.inspect_dropdown.clone());
        let scrolled = |app: &App| editor.read(app, |editor, _| editor.scroll_state.scroll_start());
        // Each menu item's position is saved under its label.
        let item = |app: &App| {
            app.read(|ctx| {
                let presenter = ctx.presenter(window_id).unwrap();
                let presenter = presenter.borrow();
                presenter.position_cache().get_position("model-1").unwrap()
            })
        };
        let wheel = |app: &mut App, position| {
            send(
                app,
                window_id,
                Event::ScrollWheel {
                    position,
                    delta: vec2f(0., -20.),
                    precise: true,
                    modifiers: Default::default(),
                },
            );
        };
        // Bring the picker into view.
        let levels = editor.read(&app, |editor, _| editor.effort_levels_editor.clone());
        editor.update(&mut app, |editor, ctx| editor.focus_field(&levels, ctx));
        let start = scrolled(&app);
        let beside = painted_viewport(&app, window_id).center();
        wheel(&mut app, beside);
        assert_eq!(scrolled(&app), start + Pixels::new(20.));

        picker.update(&mut app, |picker, ctx| picker.toggle_expanded(ctx));
        let before = item(&app);
        wheel(&mut app, before.center());
        assert_eq!(item(&app).min_y(), before.min_y() - 20., "the menu scrolls");
        wheel(&mut app, beside);
        assert_eq!(scrolled(&app), start + Pixels::new(20.), "the fields don't");

        // A click outside closes it.
        send(
            &mut app,
            window_id,
            Event::LeftMouseDown {
                position: vec2f(5., 5.),
                modifiers: Default::default(),
                click_count: 1,
                is_first_mouse: false,
            },
        );
        assert!(!picker.read(&app, |picker, _| picker.is_expanded()));
        wheel(&mut app, beside);
        assert_eq!(scrolled(&app), start + Pixels::new(40.));
    });
}

fn placeholders(
    app: &App,
    editor: &uncaged_ui::ViewHandle<CustomEndpointModal>,
) -> (String, String) {
    editor.read(app, |editor, ctx| {
        let text = |field: &ViewHandle<EditorView>| {
            field
                .as_ref(ctx)
                .placeholder_text("")
                .unwrap_or_default()
                .to_string()
        };
        (
            text(&editor.context_window_editor),
            text(&editor.max_output_editor),
        )
    })
}

/// #139: the empty field shows the window the provider reported, also when that arrives
/// while the editor is open, and never saves it as the user's.
#[test]
fn a_detected_window_shows_in_the_empty_field_as_soon_as_its_known() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, id) = editor_on_claude(&mut app, Default::default());
        assert_eq!(placeholders(&app, &editor).0, "Unknown");
        write_model_cache(
            &id,
            serde_json::json!([{"id": CLAUDE, "context_window": 200_000, "max_output": 4096}]),
        );
        editor.update(&mut app, |editor, ctx| editor.refresh_limits(ctx));
        assert_eq!(placeholders(&app, &editor).0, "200,000");
        editor.read(&app, |editor, ctx| {
            let fields = editor.limit_fields.unwrap();
            assert_eq!(fields.window_note().text, "Detected.");
            assert!(fields.output_note().text.contains("allows 4,096"));
            assert!(fields.budget().is_some() && editor.is_valid(ctx));
        });
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert_eq!(emitted_limits(&events.borrow()), []);
    });
}

/// #139 review: the connection's own output limit, used by every model without one.
#[test]
fn the_default_output_applies_as_its_typed_and_is_saved() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (editor, _) = editor_on_saved_connection(&mut app);
        let field = editor.read(&app, |editor, _| editor.default_output_editor.clone());
        let type_default = |app: &mut App, text: &str| {
            field.update(app, |field, ctx| field.set_buffer_text(text, ctx));
            editor.read(app, |editor, ctx| editor.is_valid(ctx))
        };
        assert_eq!(placeholders(&app, &editor).1, "8,192");
        assert!(type_default(&mut app, "20,000"));
        assert_eq!(placeholders(&app, &editor).1, "20,000");

        // It counts against a window like the model's own does.
        type_limits(&mut app, &editor, "16000", "");
        assert!(!editor.read(&app, |editor, ctx| editor.is_valid(ctx)));
        assert!(type_default(&mut app, "8000"));

        assert!(!type_default(&mut app, "lots"));
        editor.read(&app, |editor, ctx| {
            let error = editor.limits_error(ctx).unwrap();
            assert!(error.contains("default maximum output"), "{error}");
        });
        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        assert!(events.borrow().is_empty());

        editor.update(&mut app, |editor, ctx| {
            editor.handle_action(
                &CustomEndpointModalAction::ResetLimit(LimitField::DefaultOutput),
                ctx,
            );
            editor.save(ctx);
        });
        assert!(matches!(
            &events.borrow()[..],
            [CustomEndpointModalEvent::SaveEndpoint {
                default_max_output: Some(8192),
                ..
            }]
        ));
    });
}

/// The footer's **Set context window** lands on the field, wherever it is.
#[test]
fn the_context_window_can_be_focused_from_outside() {
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (_, editor) = editor_in_short_window(&mut app);
        editor.update(&mut app, |editor, ctx| {
            editor.on_open(ctx);
            editor.focus_context_window(ctx);
        });
        editor.read(&app, |editor, ctx| {
            assert!(editor.context_window_editor.is_focused(ctx))
        });
    });
}

/// #173: the header rows are part of the form: in its Tab order after the key, in what
/// Save sends, and gone after closing.
#[test]
fn headers_are_saved_with_the_form_and_a_failure_scrolls_to_its_row() {
    use crate::uncaged::{HeaderEdit, HeaderKind, HeaderRowView, HeaderValueEdit};
    App::test((), |mut app| async move {
        initialize_app(&mut app);
        let (window_id, editor) = editor_in_short_window(&mut app);
        let saved = SavedHeaders {
            rows: (0..8)
                .map(|n| HeaderRowView {
                    name: format!("X-Team-{n}"),
                    kind: HeaderKind::Secret {
                        destination: "https://api.openai.com/v1".into(),
                    },
                })
                .collect(),
            unreadable: false,
        };
        editor.update(&mut app, |editor, ctx| {
            editor.set_headers(Some(saved.clone()), ctx)
        });
        let fields = editor.read(&app, |editor, ctx| {
            let fields = editor.editors(ctx);
            let key = fields
                .iter()
                .position(|field| **field == editor.api_key_editor);
            assert_eq!(*fields[key.unwrap() + 17], editor.model_rows[0].name_editor);
            fields[key.unwrap() + 1..key.unwrap() + 17]
                .iter()
                .map(|field| (*field).clone())
                .collect::<Vec<_>>()
        });

        let events = saved_events(&mut app, &editor);
        editor.update(&mut app, |editor, ctx| editor.save(ctx));
        match events.borrow().as_slice() {
            [CustomEndpointModalEvent::SaveEndpoint { headers, .. }] => {
                let headers = headers.as_ref().unwrap();
                assert_eq!(headers.before, saved.rows);
                assert_eq!(
                    headers.rows[7],
                    HeaderEdit {
                        name: "X-Team-7".into(),
                        value: HeaderValueEdit::Keep(7),
                    }
                );
            }
            other => panic!("expected one save, got {other:?}"),
        }

        // The last row's value.
        assert!(!is_in_view(&app, window_id, &fields[15]));
        let failure = HeaderFailure {
            row: Some(7),
            in_value: true,
            reason: "No good.".into(),
        };
        assert!(editor.update(&mut app, |editor, ctx| {
            editor.show_header_failure(&failure, ctx)
        }));
        assert!(is_in_view(&app, window_id, &fields[15]));
        // The explanation is right under the field.
        let field = painted_field(&app, window_id, &fields[15]);
        let row = app.read(|ctx| {
            let presenter = ctx.presenter(window_id).unwrap();
            let presenter = presenter.borrow();
            let id = format!("connection_header_row_{}", fields[14].id());
            presenter.position_cache().get_position(&id).unwrap()
        });
        assert!(row.max_y() > field.max_y() + LABEL_FONT_SIZE);
        assert!(painted_viewport(&app, window_id)
            .dilate(0.5)
            .contains_rect(row));
        assert!(fields[15].read(&app, |field, _| field.is_focused()));

        editor.update(&mut app, |editor, ctx| {
            editor.focus_next_editor(&fields[15], ctx);
        });
        let model = editor.read(&app, |editor, _| editor.model_rows[0].name_editor.clone());
        assert!(model.read(&app, |field, _| field.is_focused()));

        editor.update(&mut app, |editor, ctx| {
            editor.on_close(ctx);
            assert_eq!(editor.headers.as_ref(ctx).edits(ctx), None);
        });
    });
}

/// #173: the engine's refusal reaches the editor as a row and a field, not only as text.
#[test]
fn a_refused_header_is_reported_by_row() {
    use crate::uncaged::{ConnectionEdit, HeaderEdit, HeaderValueEdit};
    let id = save_openai_connection();
    let save = |rows: Vec<(&str, &str)>, url: &str| {
        let edit = ConnectionEdit {
            label: "OpenAI".into(),
            base_url: url.into(),
            model: "gpt-5".into(),
            api_key: Some(String::new()),
            headers: Some(HeaderEdits {
                before: Vec::new(),
                rows: rows
                    .into_iter()
                    .map(|(name, value)| HeaderEdit {
                        name: name.into(),
                        value: HeaderValueEdit::Secret(value.into()),
                    })
                    .collect(),
            }),
            ..Default::default()
        };
        crate::uncaged::update(&id, edit).unwrap_err()
    };
    let url = "https://api.openai.com/v1";
    let failure = |error: crate::uncaged::SaveError| {
        assert!(!format!("{error:?}").contains("sentinel"));
        error.header.map(|header| (header.row, header.in_value))
    };
    let host = save(vec![("X-Team", "sentinel"), ("Host", "sentinel")], url);
    assert_eq!(failure(host), Some((Some(1), false)));
    let lines = save(vec![("X-Team", "sentinel\ntwo")], url);
    assert_eq!(failure(lines), Some((Some(0), true)));
    let query = save(vec![("X-Team", "sentinel")], "https://api.openai.com/v1?a");
    assert_eq!(failure(query), Some((None, false)));
    // Not about a header: the key is for another server.
    let moved = save(vec![("X-Team", "sentinel")], "https://example.org/v1");
    assert_eq!(failure(moved), None);
}
