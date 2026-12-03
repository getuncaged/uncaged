use super::ProfileModelSelector;
use crate::uncaged::{ConnectionView, EffortView};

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
        .filter(|(_, _, is_sent)| *is_sent)
        .map(|(value, label, _)| (value.as_deref(), label.as_str()))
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
    assert!(menu.iter().all(|(_, _, is_sent)| !is_sent));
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
    assert!(menu.iter().all(|(_, _, is_sent)| !is_sent));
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
