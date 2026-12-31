use std::sync::Arc;

use uncaged_ui::platform::WindowStyle;
use uncaged_ui::{App, AppContext};

use super::{MenuPositioning, ProfileModelSelector};
use crate::terminal::input::MenuPositioningProvider;
use crate::test_util::terminal::{add_window_with_terminal, initialize_app_for_terminal_view};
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
