use uncaged_ui::platform::WindowStyle;
use uncaged_ui::App;

use super::*;
use crate::terminal::input::tests::initialize_app;

const URL: &str = "https://example.org/v1";

fn secret_for(url: &str) -> HeaderKind {
    HeaderKind::Secret {
        destination: url.into(),
    }
}

fn saved() -> SavedHeaders {
    let row = |name: &str, kind| HeaderRowView {
        name: name.into(),
        kind,
    };
    SavedHeaders {
        rows: vec![
            row("X-Session", HeaderKind::SessionUuid),
            row("X-Team", secret_for(URL)),
            row("X-Later", HeaderKind::Unsupported),
        ],
        unreadable: false,
    }
}

fn open(app: &mut App, saved: Option<SavedHeaders>) -> ViewHandle<ConnectionHeaders> {
    initialize_app(app);
    let (_, headers) = app.add_window(WindowStyle::NotStealFocus, ConnectionHeaders::new);
    headers.update(app, |headers, ctx| headers.load(saved, URL, ctx));
    headers
}

fn act(app: &mut App, headers: &ViewHandle<ConnectionHeaders>, action: ConnectionHeadersAction) {
    headers.update(app, |headers, ctx| headers.handle_action(&action, ctx));
}

fn type_in(
    app: &mut App,
    headers: &ViewHandle<ConnectionHeaders>,
    row: usize,
    name: Option<&str>,
    value: Option<&str>,
) {
    let (name_editor, value_editor) = headers.read(app, |headers, _| {
        let row = &headers.rows[row];
        (row.name_editor.clone(), row.value_editor.clone())
    });
    for (editor, text) in [(name_editor, name), (value_editor, value)] {
        if let Some(text) = text {
            editor.update(app, |editor, ctx| editor.set_buffer_text(text, ctx));
        }
    }
}

fn edits(app: &App, headers: &ViewHandle<ConnectionHeaders>) -> Vec<(String, HeaderValueEdit)> {
    headers.read(app, |headers, ctx| {
        let edits = headers.edits(ctx).unwrap();
        assert_eq!(edits.before, saved().rows);
        edits
            .rows
            .into_iter()
            .map(|row| (row.name, row.value))
            .collect()
    })
}

fn failure(row: usize, in_value: bool) -> HeaderFailure {
    HeaderFailure {
        row: Some(row),
        in_value,
        reason: "No good.".into(),
    }
}

#[test]
fn a_saved_secret_is_kept_replaced_or_deleted_and_never_shown() {
    App::test((), |mut app| async move {
        let headers = open(&mut app, Some(saved()));
        let session = ("X-Session".to_string(), HeaderValueEdit::Keep(0));
        let later = ("X-Later".to_string(), HeaderValueEdit::Keep(2));
        assert_eq!(
            edits(&app, &headers),
            [
                session.clone(),
                ("X-Team".into(), HeaderValueEdit::Keep(1)),
                later.clone()
            ]
        );
        headers.read(&app, |headers, ctx| {
            assert_eq!(headers.rows[1].value(ctx), "");
            let placeholder = headers.rows[1].value_editor.as_ref(ctx);
            assert_eq!(
                placeholder.placeholder_text("").unwrap_or_default(),
                "Saved. Leave blank to keep it."
            );
        });

        // Renaming a session header needs nothing else.
        type_in(&mut app, &headers, 0, Some("X-Renamed"), None);
        assert_eq!(
            edits(&app, &headers)[0],
            ("X-Renamed".into(), HeaderValueEdit::SessionUuid)
        );
        type_in(&mut app, &headers, 0, Some("X-Session"), None);

        type_in(&mut app, &headers, 1, None, Some("sentinel"));
        let changed = edits(&app, &headers);
        assert_eq!(changed[1].1, HeaderValueEdit::Secret("sentinel".into()));
        assert!(!format!("{changed:?}").contains("sentinel"));

        let id = headers.read(&app, |headers, _| headers.rows[1].id);
        act(&mut app, &headers, ConnectionHeadersAction::Remove(id));
        assert_eq!(edits(&app, &headers), [session, later]);
    });
}

/// The dropdown that dispatches the pick is still handling its click (#98).
#[test]
fn picking_a_source_changes_the_row_without_updating_its_dropdown_mid_click() {
    App::test((), |mut app| async move {
        let headers = open(&mut app, Some(saved()));
        let pick = |app: &mut App, row: usize, source| {
            let (id, dropdown) = headers.read(app, |headers, _| {
                (
                    headers.rows[row].id,
                    headers.rows[row].source_dropdown.clone(),
                )
            });
            dropdown.update(app, |_, ctx| {
                ctx.dispatch_typed_action(&ConnectionHeadersAction::SelectSource(id, source));
            });
        };
        pick(&mut app, 1, HeaderSource::SessionUuid);
        assert_eq!(edits(&app, &headers)[1].1, HeaderValueEdit::SessionUuid);
        // Back again: the saved secret is still there to keep.
        pick(&mut app, 1, HeaderSource::Secret);
        assert_eq!(edits(&app, &headers)[1].1, HeaderValueEdit::Keep(1));
        // A session row turned into a secret needs a value, and so does one this version
        // can't use.
        for row in [0, 2] {
            pick(&mut app, row, HeaderSource::Secret);
            assert_eq!(
                edits(&app, &headers)[row].1,
                HeaderValueEdit::Secret(String::new())
            );
        }
        pick(&mut app, 2, HeaderSource::Unsupported);
        assert_eq!(edits(&app, &headers)[2].1, HeaderValueEdit::Keep(2));
    });
}

#[test]
fn a_failure_shows_at_the_visible_row_until_something_changes() {
    App::test((), |mut app| async move {
        let headers = open(&mut app, Some(saved()));
        // An untouched row isn't saved, so the rows after it have a lower index.
        act(&mut app, &headers, ConnectionHeadersAction::Add);
        act(&mut app, &headers, ConnectionHeadersAction::Add);
        type_in(&mut app, &headers, 4, Some("X-New"), Some("typed"));
        assert_eq!(edits(&app, &headers).len(), 4);

        let shown = |app: &App| {
            headers.read(app, |headers, ctx| {
                let shown = headers
                    .rows
                    .iter()
                    .filter(|row| headers.note(row, ctx) == Some(("No good.".to_string(), true)))
                    .map(|row| row.name(ctx))
                    .collect::<Vec<_>>();
                shown
            })
        };
        let focused = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = focused.clone();
        app.update(|ctx| {
            ctx.subscribe_to_view(&headers, move |_, event, _| {
                if let ConnectionHeadersEvent::FocusInRow { editor, .. } = event {
                    seen.borrow_mut().push(editor.clone());
                }
            });
        });
        assert!(headers.update(&mut app, |headers, ctx| {
            headers.show_failure(&failure(3, true), ctx)
        }));
        assert_eq!(shown(&app), ["X-New"]);
        headers.read(&app, |headers, ctx| {
            assert_eq!(*focused.borrow(), [headers.rows[4].value_editor.clone()]);
            assert_eq!(headers.rows[4].value(ctx), "typed", "nothing is lost");
        });
        type_in(&mut app, &headers, 4, None, Some("typed again"));
        assert!(shown(&app).is_empty());

        // A session row has no value field, so the name gets the focus.
        assert!(headers.update(&mut app, |headers, ctx| {
            headers.show_failure(&failure(0, true), ctx)
        }));
        headers.read(&app, |headers, _| {
            assert_eq!(
                focused.borrow().last(),
                Some(&headers.rows[0].name_editor.clone())
            );
        });
        // It may have been about the URL.
        headers.update(&mut app, |headers, ctx| {
            headers.set_base_url("https://example.com", ctx)
        });
        assert!(shown(&app).is_empty());

        let general = HeaderFailure {
            row: None,
            ..failure(0, false)
        };
        assert!(!headers.update(&mut app, |headers, ctx| headers.show_failure(&general, ctx)));
        assert!(!headers.update(&mut app, |headers, ctx| {
            headers.show_failure(&failure(9, false), ctx)
        }));
    });
}

#[test]
fn unusable_values_say_so_and_unreadable_headers_are_left_alone() {
    App::test((), |mut app| async move {
        let mut stale = saved();
        stale.rows[1].kind = secret_for("https://example.org/v2");
        let headers = open(&mut app, Some(stale));
        let notes = |app: &App| {
            headers.read(app, |headers, ctx| {
                headers
                    .rows
                    .iter()
                    .map(|row| headers.note(row, ctx).map(|(text, _)| text))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            notes(&app),
            [None, Some(OTHER_URL.into()), Some(UNSUPPORTED.into())]
        );
        // The note and the hint in the field follow the URL as it's edited.
        let set_url = |app: &mut App, url: &str| {
            headers.update(app, |headers, ctx| headers.set_base_url(url, ctx));
            headers.read(app, |headers, ctx| {
                let field = headers.rows[1].value_editor.as_ref(ctx);
                field.placeholder_text("").unwrap_or_default().to_string()
            })
        };
        let hint = set_url(&mut app, "https://example.org/v2/");
        assert_eq!(hint, "Saved. Leave blank to keep it.");
        assert_eq!(notes(&app)[1], None);
        assert_eq!(set_url(&mut app, URL), "Enter the value again");
        assert_eq!(notes(&app)[1], Some(OTHER_URL.into()));
        type_in(&mut app, &headers, 1, None, Some("again"));
        assert_eq!(notes(&app)[1], None);

        for (saved, visible) in [
            (
                Some(SavedHeaders {
                    unreadable: true,
                    ..Default::default()
                }),
                true,
            ),
            (None, false),
        ] {
            headers.update(&mut app, |headers, ctx| headers.load(saved, URL, ctx));
            headers.read(&app, |headers, ctx| {
                assert_eq!(headers.edits(ctx), None);
                assert_eq!(headers.saved.is_some(), visible);
                assert!(headers.editors().is_empty());
            });
        }
    });
}

#[test]
fn the_managed_header_follows_the_url() {
    App::test((), |mut app| async move {
        let headers = open(&mut app, Some(saved()));
        let managed = |app: &App| headers.read(app, |headers, _| headers.managed.clone());
        assert!(managed(&app).is_empty());
        let set = |app: &mut App, url: &str| {
            headers.update(app, |headers, ctx| headers.set_base_url(url, ctx));
        };
        set(&mut app, "https://opencode.ai/inference/go/openai/v1");
        assert_eq!(managed(&app), ["x-opencode-session"]);
        assert_eq!(edits(&app, &headers).len(), 3, "it isn't one of the user's");
        set(&mut app, URL);
        assert!(managed(&app).is_empty());
    });
}

/// #173 review: the field is masked, so a pasted value must never change unseen.
#[test]
fn a_pasted_line_break_is_dropped_at_the_end_and_kept_inside() {
    App::test((), |mut app| async move {
        let headers = open(&mut app, Some(SavedHeaders::default()));
        act(&mut app, &headers, ConnectionHeadersAction::Add);
        let editor = headers.read(&app, |headers, _| headers.rows[0].value_editor.clone());
        for (pasted, value) in [("one\n", "one"), ("one\ntwo", "one\ntwo")] {
            editor.update(&mut app, |editor, ctx| {
                editor.set_buffer_text("", ctx);
                ctx.clipboard()
                    .write(uncaged_ui::clipboard::ClipboardContent::plain_text(
                        pasted.into(),
                    ));
                editor.paste(ctx);
            });
            headers.read(&app, |headers, ctx| {
                let edits = headers.edits(ctx).unwrap();
                assert_eq!(edits.rows[0].value, HeaderValueEdit::Secret(value.into()));
            });
        }
    });
}
