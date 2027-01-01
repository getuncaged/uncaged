use std::sync::Arc;

use pathfinder_color::ColorU;
use uncaged_ui::platform::WindowStyle;
use uncaged_ui::{App, AppContext};

use super::{MenuPositioning, ProfileModelSelector, ProfileModelSelectorAction};
use crate::menu::MenuItem;
use crate::terminal::input::MenuPositioningProvider;
use crate::test_util::terminal::{add_window_with_terminal, initialize_app_for_terminal_view};
use crate::ui_components::icons::Icon;
use crate::uncaged::{ConnectionView, EffortView, Unsent};

fn levels() -> Vec<(String, String)> {
    ["low", "high", "xhigh"]
        .into_iter()
        .map(|level| (level.to_string(), uncaged_engine::effort_label(level)))
        .collect()
}

/// GH100 #107 review: XHigh is saved, the server rejected it and High
/// succeeded, so High is what goes out.
fn after_xhigh_was_rejected() -> EffortView {
    EffortView {
        levels: levels(),
        saved: Some("xhigh".into()),
        saved_label: "XHigh".into(),
        effective: Some("high".into()),
        effective_label: "High".into(),
        adjusted: true,
        ..Default::default()
    }
}

#[test]
fn after_a_rejected_level_the_menu_checks_and_names_the_level_sent() {
    let menu = ProfileModelSelector::effort_menu_levels(&after_xhigh_was_rejected());
    let checked: Vec<_> = menu
        .iter()
        .filter(|(_, _, is_sent, _)| *is_sent)
        .map(|(value, label, _, _)| (value.as_deref(), label.as_str()))
        .collect();
    assert_eq!(checked, [(Some("high"), "High (for XHigh)")]);
    assert_eq!(menu.last().unwrap().1, "XHigh", "not checked, no note");

    let conn = ConnectionView {
        effort: after_xhigh_was_rejected(),
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "High effort · adjusted"
    );
}

#[test]
fn dont_send_unchecks_every_level() {
    let effort = EffortView {
        dont_send: true,
        ..after_xhigh_was_rejected()
    };
    let menu = ProfileModelSelector::effort_menu_levels(&effort);
    assert!(menu.iter().all(|(_, _, is_sent, _)| !is_sent));
    let conn = ConnectionView {
        effort,
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "No effort sent"
    );
}

#[test]
fn a_model_that_rejected_every_way_of_sending_effort_names_no_level() {
    // GH100 invariant 20: the label shows the level in effect, and none is.
    let effort = EffortView {
        levels: levels(),
        saved: Some("high".into()),
        saved_label: "High".into(),
        effective: Some("high".into()),
        effective_label: "High".into(),
        rejected: true,
        ..Default::default()
    };
    let menu = ProfileModelSelector::effort_menu_levels(&effort);
    assert!(menu.iter().all(|(_, _, is_sent, _)| !is_sent));
    let conn = ConnectionView {
        effort,
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "No effort sent"
    );
}

#[test]
fn send_effort_auto_names_the_level_it_restores() {
    let effort = EffortView {
        dont_send: true,
        ..after_xhigh_was_rejected()
    };
    assert_eq!(effort.sent_label(), "High (for XHigh)");
}

/// GH100 #108 review: Haiku 4.5 at High, with the thinking shapes off, is sent
/// nothing for it.
fn held_by_the_thinking_switch() -> EffortView {
    EffortView {
        levels: levels(),
        saved: Some("high".into()),
        saved_label: "High".into(),
        effective: Some("high".into()),
        effective_label: "High".into(),
        unsent: Some(Unsent::HeldBySwitch("high".into())),
        ..Default::default()
    }
}

#[test]
fn a_level_held_by_the_thinking_switch_is_highlighted_not_checked() {
    let menu = ProfileModelSelector::effort_menu_levels(&held_by_the_thinking_switch());
    assert!(menu.iter().all(|(_, _, is_sent, _)| !is_sent));
    let selected: Vec<_> = menu
        .iter()
        .filter(|(_, _, _, is_selected)| *is_selected)
        .map(|(value, label, _, _)| (value.as_deref(), label.as_str()))
        .collect();
    // Not Default: activating the highlighted row keeps the choice.
    assert_eq!(selected, [(Some("high"), "High (not sent yet)")]);
    let conn = ConnectionView {
        effort: held_by_the_thinking_switch(),
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "No effort sent"
    );
}

#[test]
fn send_effort_auto_says_when_the_thinking_switch_still_sends_nothing() {
    // Don't send and the switch both apply: going back to Auto sends nothing yet.
    let effort = EffortView {
        dont_send: true,
        ..held_by_the_thinking_switch()
    };
    assert_eq!(effort.sent_label(), "No effort yet (for High)");
    let menu = ProfileModelSelector::effort_menu_levels(&effort);
    assert!(
        menu.iter()
            .all(|(_, _, is_sent, is_selected)| !is_sent && !is_selected),
        "Don't send is the selected row"
    );
}

#[test]
fn a_level_whose_every_shape_was_refused_names_no_level_sent() {
    // GH100 #108 review: the server refused `thinking.type: disabled`, so Off
    // goes out as nothing while High still could.
    let effort = EffortView {
        levels: vec![("off".into(), "Off".into()), ("high".into(), "High".into())],
        saved: Some("off".into()),
        saved_label: "Off".into(),
        effective: Some("off".into()),
        effective_label: "Off".into(),
        unsent: Some(Unsent::Rejected("off".into())),
        ..Default::default()
    };
    let menu = ProfileModelSelector::effort_menu_levels(&effort);
    assert!(menu.iter().all(|(_, _, is_sent, _)| !is_sent));
    let selected: Vec<_> = menu
        .iter()
        .filter(|(_, _, _, is_selected)| *is_selected)
        .map(|(_, label, _, _)| label.as_str())
        .collect();
    assert_eq!(selected, ["Off (not sent)"]);
    assert_eq!(effort.sent_label(), "No effort (for Off)");
    let conn = ConnectionView {
        effort,
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "No effort sent"
    );
}

#[test]
fn auto_names_no_level_when_the_server_rejected_every_one() {
    // GH100 #108 review: with `reasoning_effort` rejected, Auto sends nothing
    // either, so its item mustn't promise High.
    let effort = EffortView {
        levels: vec![("high".into(), "High".into())],
        saved: Some("high".into()),
        saved_label: "High".into(),
        effective: Some("high".into()),
        effective_label: "High".into(),
        rejected: true,
        dont_send: true,
        ..Default::default()
    };
    assert_eq!(effort.sent_label(), "No effort (for High)");
}

#[test]
fn a_level_the_model_cant_take_names_no_level_sent() {
    // GH100 #108 review: a hand-added Off for a model that can't disable
    // thinking goes out as nothing while High still could.
    let effort = EffortView {
        levels: vec![("off".into(), "Off".into()), ("high".into(), "High".into())],
        saved: Some("off".into()),
        saved_label: "Off".into(),
        effective: Some("off".into()),
        effective_label: "Off".into(),
        unsent: Some(Unsent::NotTaken("off".into())),
        ..Default::default()
    };
    let menu = ProfileModelSelector::effort_menu_levels(&effort);
    assert!(menu.iter().all(|(_, _, is_sent, _)| !is_sent));
    let selected: Vec<_> = menu
        .iter()
        .filter(|(_, _, _, is_selected)| *is_selected)
        .map(|(_, label, _, _)| label.as_str())
        .collect();
    assert_eq!(selected, ["Off (not sent)"]);
    assert_eq!(effort.sent_label(), "No effort (for Off)");
    let conn = ConnectionView {
        effort,
        ..Default::default()
    };
    assert_eq!(
        ProfileModelSelector::uncaged_effort_label(&conn),
        "No effort sent"
    );
}

struct AboveInputBox;

impl MenuPositioningProvider for AboveInputBox {
    fn menu_position(&self, _: &AppContext) -> MenuPositioning {
        MenuPositioning::AboveInputBox
    }
}

/// #167 review: its choices are saved to the connection it was opened for.
#[test]
fn an_effort_menu_closes_when_its_connection_or_model_is_no_longer_the_active_one() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        let (input_model, model, terminal_id) = terminal.read(&app, |view, _| {
            (view.ai_input_model().clone(), view.model.clone(), view.id())
        });
        let (_, selector) = app.add_window(WindowStyle::NotStealFocus, |ctx| {
            ProfileModelSelector::new(
                Arc::new(AboveInputBox),
                terminal_id,
                input_model,
                model,
                None,
                ctx,
            )
        });
        // No connection is saved, so none is active.
        let stays_open = |app: &mut App, target: Option<(String, String)>| {
            selector.update(app, |selector, ctx| {
                selector.set_effort_menu_visibility(true, ctx);
                selector.effort_menu_target = target;
                selector.show_changed_connection(ctx);
                selector.is_effort_menu_open
            })
        };
        assert!(stays_open(&mut app, None), "nothing changed");
        let other = ("openai".to_string(), "gpt-5".to_string());
        assert!(!stays_open(&mut app, Some(other)));
    });
}

/// Two saved connections, the first one active, in files of this test's own. Nothing here
/// asks a server.
fn save_two_connections() -> std::path::PathBuf {
    let dir = tempfile::tempdir().unwrap().keep();
    // SAFETY: set before anything in this test's process reads these vars.
    unsafe {
        std::env::set_var("UNCAGED_CONNECTIONS", dir.join("connections.json"));
        std::env::set_var("UNCAGED_MODEL_CACHE", dir.join("model_cache.json"));
        std::env::set_var("UNCAGED_CONFIG", dir.join("engine.json"));
        for name in ["UNCAGED_PROVIDER", "UNCAGED_ENABLED", "UNCAGED_BASE_URL"] {
            std::env::remove_var(name);
        }
    }
    for (label, model) in [("Second", "second-model"), ("First", "first-model")] {
        let added = uncaged_engine::add_configured_connection(
            "custom",
            uncaged_engine::ConnectionFields {
                label: label.into(),
                base_url: "http://127.0.0.1:9/v1".into(),
                model: model.into(),
                effort: Some("high".into()),
                effort_levels: vec!["low".into(), "high".into()],
                ..Default::default()
            },
        )
        .unwrap();
        uncaged_engine::set_active_connection(&added.id).unwrap();
    }
    dir
}

/// Set up another model in `engine.json`, as `script/uncaged-setup` does, and start again.
fn set_up_by_script(dir: &std::path::Path) {
    let config = r#"{"enabled":true,"provider":{"kind":"openai_compatible","base_url":"http://localhost:11434/v1","model":"script-model"}}"#;
    std::fs::write(dir.join("engine.json"), config).unwrap();
    uncaged_engine::reload();
}

/// #202: the picker named the saved connection, whatever answered.
#[test]
fn the_picker_names_the_model_that_answers() {
    let dir = save_two_connections();
    let label = ProfileModelSelector::uncaged_model_label;
    assert_eq!(label().as_deref(), Some("first-model"));
    assert!(ProfileModelSelector::uncaged_effort_connection().is_some());

    set_up_by_script(&dir);
    assert_eq!(
        crate::uncaged::active_profile_model().as_deref(),
        Some("script-model")
    );
    assert_eq!(label().as_deref(), Some("script-model · from engine.json"));
    // Saving an effort would switch to the saved connection.
    assert!(ProfileModelSelector::uncaged_effort_connection().is_none());
}

fn model_menu_items() -> (Vec<MenuItem<ProfileModelSelectorAction>>, usize) {
    let (connections, outside) = crate::uncaged::connections_and_outside_model();
    ProfileModelSelector::uncaged_model_menu_items(&connections, outside.as_ref(), ColorU::white())
}

/// The model menu's rows as shown, those with a check mark marked.
fn model_menu() -> (Vec<String>, usize) {
    let (items, selected) = model_menu_items();
    let rows = items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Item(fields) => Some(fields),
            _ => None,
        })
        .map(|fields| {
            let is_checked = matches!(fields.right_side_icon(), Some(Icon::Check));
            let check = if is_checked { "✓ " } else { "" };
            format!("{check}{}", fields.label().trim())
        })
        .collect();
    (rows, selected)
}

#[test]
fn the_model_menu_checks_only_what_answers_and_can_switch_back() {
    let dir = save_two_connections();
    let saved = (
        vec![
            "Second · second-model".to_string(),
            "✓ First · first-model".to_string(),
        ],
        1,
    );
    assert_eq!(model_menu(), saved);

    set_up_by_script(&dir);
    let (rows, selected) = model_menu();
    assert_eq!(
        rows,
        [
            "✓ script-model · from engine.json",
            "Second · second-model",
            "First · first-model",
        ]
    );
    assert_eq!(selected, 0);

    // The connection that was active all along can be chosen again.
    let first = crate::uncaged::connections()
        .into_iter()
        .find(|conn| conn.is_active)
        .unwrap();
    assert!(!first.answers);
    let actions: Vec<_> = model_menu_items()
        .0
        .iter()
        .map(|item| match item {
            MenuItem::Item(fields) => fields.on_select_action().cloned(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(actions[0], None);
    let choose_first = ProfileModelSelectorAction::SelectUncagedConnection(first.id.clone());
    assert_eq!(actions[2], Some(choose_first));
    // What that action does, without asking the server for its models.
    uncaged_engine::set_active_connection(&first.id).unwrap();
    assert_eq!(model_menu(), saved);
    assert_eq!(
        crate::uncaged::switch_message(&first.id, "Switched".into()),
        "Switched"
    );
}

#[test]
fn a_switch_says_when_a_variable_keeps_it_from_being_used() {
    save_two_connections();
    // SAFETY: this test's process has no other thread that reads the environment.
    unsafe {
        std::env::set_var("UNCAGED_PROVIDER", "ollama");
        std::env::set_var("UNCAGED_MODEL", "env-model");
    }
    uncaged_engine::reload();
    assert_eq!(
        ProfileModelSelector::uncaged_model_label().as_deref(),
        Some("env-model · from UNCAGED_PROVIDER")
    );
    let second = crate::uncaged::connections().remove(0);
    uncaged_engine::set_active_connection(&second.id).unwrap();
    assert_eq!(
        crate::uncaged::switch_message(&second.id, "Switched".into()),
        "Saved, but it isn't used while UNCAGED_PROVIDER is set."
    );
}

/// The variable's provider is sent no effort, also when a saved connection has its server
/// and model.
#[test]
fn a_variable_that_matches_a_saved_connection_offers_no_effort() {
    save_two_connections();
    // SAFETY: this test's process has no other thread that reads the environment.
    unsafe {
        std::env::set_var("UNCAGED_PROVIDER", "openai_compatible");
        std::env::set_var("UNCAGED_MODEL", "first-model");
        std::env::set_var("UNCAGED_BASE_URL", "http://127.0.0.1:9/v1");
    }
    uncaged_engine::reload();
    assert_eq!(
        ProfileModelSelector::uncaged_model_label().as_deref(),
        Some("first-model · from UNCAGED_PROVIDER")
    );
    assert!(ProfileModelSelector::uncaged_effort_connection().is_none());
}
