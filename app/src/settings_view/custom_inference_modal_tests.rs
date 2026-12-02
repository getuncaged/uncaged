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
