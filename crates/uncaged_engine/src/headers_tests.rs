use super::*;

#[test]
fn sessions_are_per_conversation_and_canonical_endpoint() {
    let ids = SessionIds::default();
    let rules: StoredHeaders =
        serde_json::from_str(r#"{"X-Test":"${SESSION_UUID}","X-Other":"${SESSION_UUID}"}"#)
            .unwrap();
    let session = |base, ids: &SessionIds| {
        let headers = rules.resolve(base, None, ids).unwrap();
        assert_eq!(headers["x-test"], headers["x-other"]);
        assert!(headers["x-test"].is_sensitive());
        Uuid::parse_str(headers["x-test"].to_str().unwrap()).unwrap()
    };
    let base = "https://example.org/v1";
    let first = session(base, &ids);
    assert_eq!(first.get_version_num(), 4);
    assert_eq!(first, session("https://EXAMPLE.org:443/v1/", &ids.clone()));
    assert_ne!(first, session("https://example.org/V1", &ids));
    assert_ne!(first, session("https://example.org:8443/v1", &ids));
    assert_ne!(first, session(base, &SessionIds::default()));
    assert_eq!(first, session(base, &SessionIds::restore(&ids.snapshot())));
    assert!(!format!("{ids:?}").contains(&first.to_string()));
}

#[test]
fn concurrent_initialization_shares_one_uuid() {
    let ids = SessionIds::default();
    std::thread::scope(|scope| {
        let tasks: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| ids.get(GO_BASE.into())))
            .collect();
        for task in tasks {
            assert_eq!(task.join().unwrap(), ids.get(GO_BASE.into()));
        }
    });
}

#[test]
fn only_the_official_go_base_enables_managed_headers() {
    let base = "https://OPENCODE.ai:443/inference/go/openai/v1/";
    assert!(profile(base).is_some());
    assert_eq!(
        crate::connections::match_openai_preset(base).id,
        "opencode-go"
    );
    for other in [
        "https://opencode.ai/inference",
        "https://opencode.ai/inference/openai/v1",
        "https://opencode.ai/inference/go/openai/v10",
        "https://opencode.ai.example/inference/go/openai/v1",
        "https://user@opencode.ai/inference/go/openai/v1",
        "https://opencode.ai/inference/go/openai/v1?x",
        "http://opencode.ai/inference/go/openai/v1",
        "https://opencode.ai/inference/go/openai/v1#anchor",
    ] {
        assert!(profile(other).is_none());
        assert_ne!(
            crate::connections::match_openai_preset(other).id,
            "opencode-go"
        );
    }
}

#[test]
fn invalid_header_data_survives_a_tagged_config_round_trip_without_becoming_sendable() {
    for raw in [
        r#"{"x":"${SESSION_UUID}","x":"${SESSION_UUID}"}"#,
        r#"{"X":"${SESSION_UUID}","x":"${SESSION_UUID}"}"#,
        r#"{"AUTHORIZATION":"${SESSION_UUID}"}"#,
        r#"{"Content-Type":"${SESSION_UUID}"}"#,
        r#"{"x":"bad\r\nvalue"}"#,
        r#"{"x":"${UNKNOWN}"}"#,
        r#"{"x":{"secret":"sentinel","destination":"https://example.com"}}"#,
        r#"{"x":{"secret":"sentinel","destination":"https://example.org/v1"}}"#,
        r#"{"x":{"secret":"sentinel"}}"#,
        r#"{"x":{"secret":"sentinel","destination":"https://example.org","new":1}}"#,
        r#"{"x":{"secret":["sentinel"],"destination":"https://example.org"}}"#,
        r#"{"x":{"secret":"sentinel\r\nx-y: z","destination":"https://example.org"}}"#,
        r#"{"x":{"secret":"","destination":"https://example.org"}}"#,
        r#"{"x":{"secret":" sentinel","destination":"https://example.org"}}"#,
        r#"{"x":{"secret":"sentinelé","destination":"https://example.org"}}"#,
        r#"{"host":{"secret":"sentinel","destination":"https://example.org"}}"#,
        r#"{"x":{"future":[null,true,1]}}"#,
        r#"["sentinel"]"#,
        "null",
    ] {
        let json = format!(
            r#"{{"kind":"openai_compatible","base_url":"https://example.org","model":"test","headers":{raw}}}"#
        );
        let provider: crate::ProviderConfig = serde_json::from_str(&json).unwrap();
        let encoded = serde_json::to_string(&provider).unwrap();
        assert!(encoded.contains(raw), "{encoded}");
        let crate::ProviderConfig::OpenAiCompatible {
            headers, base_url, ..
        } = provider
        else {
            panic!()
        };
        let error = headers.validate(&base_url).unwrap_err();
        assert!(error.contains("headers"));
        assert!(!format!("{headers:?} {error}").contains("sentinel"));
    }
}

#[test]
fn headerless_connections_do_not_allocate_session_state() {
    let ids = SessionIds::default();
    assert!(
        StoredHeaders::default()
            .resolve("https://example.org", None, &ids)
            .unwrap()
            .is_empty()
    );
    assert!(ids.snapshot().is_empty());
}

#[test]
fn redirect_guidance_shows_only_an_http_origin() {
    let url = Url::parse("https://example.org/private?query").unwrap();
    for (location, origin) in [
        (
            "https://user:pass@other.example:8443/path?token#fragment",
            Some("https://other.example:8443"),
        ),
        ("//other.example/path", Some("https://other.example")),
        ("/next", Some("https://example.org")),
        ("data:text/plain,hidden", None),
        ("http://[invalid", None),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::LOCATION, location.parse().unwrap());
        let message = redirect_message(&url, &headers);
        let target = origin.map(|o| format!(" to {o}")).unwrap_or_default();
        assert_eq!(
            message,
            format!(
                "The server redirected the request{target}. Check the final API base URL and path in Settings."
            )
        );
    }
    assert!(redirect_message(&url, &HeaderMap::new()).contains("Settings"));
}

#[test]
fn diagnostic_scrubs_json_escapes_before_truncating() {
    let message = scrub(
        r#"{"error":"unknown model, key private\u002dvalue"}"#,
        ["private-value"],
    );
    assert_eq!(message, r#"{"error":"unknown model, key [redacted]"}"#);
}

#[test]
fn session_debug_contains_only_the_count() {
    let ids = SessionIds::default();
    for (count, base) in ["https://example.org", GO_BASE].iter().enumerate() {
        assert_eq!(
            format!("{ids:?}"),
            format!("SessionIds {{ count: {count} }}")
        );
        ids.get(base.to_string());
    }
    assert_eq!(format!("{ids:?}"), "SessionIds { count: 2 }");
}

#[test]
fn scrub_covers_overlaps_and_escaped_fragments_without_replacing_its_markers() {
    assert_eq!(scrub("e", ["e"]), "[redacted]");
    assert_eq!(scrub("abcde", ["abc", "cde"]), "[redacted]");
    assert_eq!(
        scrub(
            r#"Gateway: {"key":"private\u002dvalue"} retry later"#,
            ["private-value"]
        ),
        r#"Gateway: {"key":"[redacted]"} retry later"#
    );
    assert_eq!(scrub(r#"Bearer a\"b"#, ["a\"b"]), "Bearer [redacted]");
    for key in ["ollama", "none", "EMPTY"] {
        assert_eq!(credential("http://localhost:1234/v1", Some(key)), None);
        assert_eq!(credential("https://example.org", Some(key)), Some(key));
    }
    assert_eq!(credential("http://localhost", Some("sk-1")), Some("sk-1"));
}

const BASE: &str = "https://example.org/v1";

fn stored(json: &str) -> StoredHeaders {
    serde_json::from_str(json).unwrap()
}

fn json(headers: &StoredHeaders) -> String {
    serde_json::to_string(headers).unwrap()
}

/// A session header, a secret for [`BASE`] and a value only a later version knows.
fn mixed() -> StoredHeaders {
    stored(
        r#"{"X-Session":"${SESSION_UUID}","X-Team":{"secret":"team-sentinel","destination":"https://example.org/v1"},"X-Later":{"env":"later-sentinel"}}"#,
    )
}

fn secret_for(base: &str) -> HeaderKind {
    HeaderKind::Secret {
        destination: base.into(),
    }
}

fn row(name: &str, value: HeaderEditValue) -> HeaderEdit {
    HeaderEdit {
        name: name.into(),
        value,
    }
}

fn secret(value: &str) -> HeaderEditValue {
    HeaderEditValue::Secret(value.into())
}

/// `saved` after the editor submits `rows` for `new_base`.
fn edit(
    saved: &StoredHeaders,
    rows: Vec<HeaderEdit>,
    new_base: &str,
) -> Result<StoredHeaders, HeaderError> {
    let edits = HeaderEdits {
        before: saved.rows().unwrap(),
        rows,
    };
    saved.edited(Some(&edits), BASE, new_base)
}

#[test]
fn a_secret_is_sent_only_to_the_url_it_was_entered_for() {
    let headers =
        stored(r#"{"X-Team":{"destination":"https://example.org/v1","secret":"${SESSION_UUID}"}}"#);
    let ids = SessionIds::default();
    for base in [BASE, "https://EXAMPLE.org:443/v1/"] {
        let sent = headers.resolve(base, None, &ids).unwrap();
        // A secret that looks like the placeholder is still a secret.
        assert_eq!(sent["x-team"], "${SESSION_UUID}");
        assert!(sent["x-team"].is_sensitive());
    }
    assert!(ids.snapshot().is_empty(), "a secret needs no session");
    for base in [
        "https://example.org/v2",
        "https://example.org",
        "http://example.org/v1",
        "https://example.org:8443/v1",
        "https://example.org.example/v1",
        "https://user@example.org/v1",
        "https://example.org/v1?a=b",
    ] {
        assert!(headers.resolve(base, None, &ids).is_err(), "{base}");
    }
}

#[test]
fn a_secret_never_replaces_a_managed_header() {
    let headers = stored(&format!(
        r#"{{"X-OpenCode-Session":{{"secret":"sentinel","destination":"{GO_BASE}"}}}}"#
    ));
    let error = headers
        .resolve(GO_BASE, profile(GO_BASE), &SessionIds::default())
        .unwrap_err();
    assert!(error.contains("managed") && !error.contains("sentinel"));
    assert_eq!(managed_headers(GO_BASE), ["x-opencode-session"]);
    assert!(managed_headers(BASE).is_empty());

    let typed = |value| {
        edit(
            &stored("{}"),
            vec![row("X-OpenCode-Session", value)],
            GO_BASE,
        )
    };
    let error = typed(secret("sentinel")).unwrap_err();
    assert_eq!((error.row, error.field), (Some(0), HeaderField::Name));
    // The same rule as the managed one is harmless.
    assert!(typed(HeaderEditValue::SessionUuid).is_ok());
}

#[test]
fn rows_show_names_and_kinds_but_never_a_value() {
    let rows = mixed().rows().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| (row.name.as_str(), row.kind.clone()))
            .collect::<Vec<_>>(),
        [
            ("X-Session", HeaderKind::SessionUuid),
            ("X-Team", secret_for(BASE)),
            ("X-Later", HeaderKind::Unsupported),
        ]
    );
    assert!(!format!("{rows:?}").contains("sentinel"));
    assert!(secret_is_for(BASE, "https://EXAMPLE.org:443/v1/"));
    assert!(!secret_is_for(BASE, "https://example.org/v2"));
    assert!(stored("[1]").rows().is_none());
    // A damaged secret isn't shown as one that can be kept.
    for (secret, destination) in [
        ("", BASE),
        (" sentinel", BASE),
        ("sentinel\r\n", BASE),
        ("sentinelé", BASE),
        ("sentinel", "https://example.org/v1/"),
        ("sentinel", "https://sentinel@example.org"),
    ] {
        let headers: StoredHeaders = serde_json::from_value(
            serde_json::json!({"X-Team":{"secret":secret,"destination":destination}}),
        )
        .unwrap();
        let rows = headers.rows().unwrap();
        assert_eq!(rows[0].kind, HeaderKind::Unsupported);
        // It doesn't stop an unrelated change, and stays as it is.
        let edits = HeaderEdits {
            rows: vec![row("X-Team", HeaderEditValue::Keep(0))],
            before: rows,
        };
        let same = headers.edited(Some(&edits), BASE, BASE).unwrap();
        assert_eq!(json(&same), json(&headers));
    }
}

#[test]
fn edits_keep_replace_add_and_delete_rows() {
    use HeaderEditValue::{Keep, SessionUuid};
    let saved = mixed();
    let result = edit(
        &saved,
        vec![
            row("X-Later", Keep(2)),
            row("x-team", Keep(1)),
            row(" X-New ", secret(" new-value ")),
            row("X-Id", SessionUuid),
        ],
        BASE,
    )
    .unwrap();
    assert_eq!(
        json(&result),
        r#"{"X-Later":{"env":"later-sentinel"},"x-team":{"secret":"team-sentinel","destination":"https://example.org/v1"},"X-New":{"secret":"new-value","destination":"https://example.org/v1"},"X-Id":"${SESSION_UUID}"}"#
    );
    // Replacing, renaming with a new value, and repairing a row nobody understands.
    let result = edit(
        &saved,
        vec![
            row("X-Team", secret("replaced")),
            row("X-Later", secret("repaired")),
        ],
        BASE,
    )
    .unwrap();
    assert!(!json(&result).contains("sentinel"));
    let sent = result.resolve(BASE, None, &SessionIds::default()).unwrap();
    assert_eq!(
        (&sent["x-team"], &sent["x-later"]),
        (&"replaced".parse().unwrap(), &"repaired".parse().unwrap())
    );
    assert!(edit(&saved, vec![], BASE).unwrap().is_empty());
}

#[test]
fn an_error_names_the_row_and_field_and_no_value() {
    use HeaderEditValue::{Keep, SessionUuid};
    use HeaderField::{Name, Value};
    for (rows, at, field) in [
        (vec![row(" ", secret("sentinel"))], 0, Name),
        (vec![row("sentinel name", secret("sentinel"))], 0, Name),
        (vec![row("Authorization", secret("sentinel"))], 0, Name),
        (vec![row("X-New", secret("  "))], 0, Value),
        (
            vec![row("X-New", secret("sentinel\r\nX-Evil: 1"))],
            0,
            Value,
        ),
        (vec![row("X-New", secret("sentinel\u{e9}"))], 0, Value),
        // A new name for a saved secret, or for a value nobody understands.
        (vec![row("X-Renamed", Keep(1))], 0, Value),
        (vec![row("X-Renamed", Keep(2))], 0, Value),
        // Duplicates are reported on the row that was typed, wherever it is.
        (
            vec![row("X-Team", Keep(1)), row("x-team", SessionUuid)],
            1,
            Name,
        ),
        (
            vec![row("x-team", SessionUuid), row("X-Team", Keep(1))],
            0,
            Name,
        ),
        (
            vec![row("X-A", SessionUuid), row("x-a", SessionUuid)],
            1,
            Name,
        ),
        // The second row gave its name up, so only its own rename is wrong.
        (
            vec![row("X-Team", SessionUuid), row("X-Renamed", Keep(1))],
            1,
            Value,
        ),
    ] {
        let error = edit(&mixed(), rows, BASE).unwrap_err();
        assert_eq!((error.row, error.field), (Some(at), field), "{error}");
        assert!(!format!("{error} {error:?}").contains("sentinel"));
    }
}

#[test]
fn moving_a_connection_needs_its_secrets_again() {
    use HeaderEditValue::Keep;
    let saved = mixed();
    for new in [
        "https://example.org/v2",
        "https://example.com/v1",
        "http://example.org/v1",
        "https://example.org:8443/v1",
    ] {
        // Also when the headers weren't touched.
        let error = saved.edited(None, BASE, new).unwrap_err();
        assert_eq!((error.row, error.field), (Some(1), HeaderField::Value));
        for name in ["X-Team", "x-team"] {
            let error = edit(&saved, vec![row(name, Keep(1))], new).unwrap_err();
            assert_eq!((error.row, error.field), (Some(0), HeaderField::Value));
        }

        let moved = edit(&saved, vec![row("X-Team", secret("again"))], new).unwrap();
        assert!(moved.resolve(new, None, &SessionIds::default()).is_ok());
        assert!(moved.resolve(BASE, None, &SessionIds::default()).is_err());
        assert!(edit(&saved, vec![row("X-Session", Keep(0))], new).is_ok());
    }
    // The same address, written differently.
    let same = saved
        .edited(None, BASE, "https://EXAMPLE.org:443/v1/")
        .unwrap();
    assert_eq!(json(&same), json(&saved));
    let error = saved.edited(None, BASE, "https://user@example.org/v1");
    assert_eq!(error.unwrap_err().row, None);
}

#[test]
fn a_url_changed_in_the_file_blocks_the_secret_but_not_other_edits() {
    let saved = mixed();
    let elsewhere = "https://example.com/v1";
    assert!(saved.validate(elsewhere).is_err());
    let unchanged = saved.edited(None, elsewhere, elsewhere).unwrap();
    assert_eq!(json(&unchanged), json(&saved));
    // Moving it back makes the secret usable again.
    assert!(saved.edited(None, elsewhere, BASE).is_ok());
}

#[test]
fn unreadable_and_duplicate_headers_survive_unrelated_edits() {
    for raw in [
        r#"["sentinel"]"#,
        "null",
        r#"{"x":"${SESSION_UUID}","X":"${SESSION_UUID}"}"#,
        r#"{"authorization":{"future":true}}"#,
    ] {
        let saved = stored(raw);
        let same = saved.edited(None, BASE, BASE).unwrap();
        assert_eq!(json(&same), raw);
        // The editor lists every row it has, also at a URL headers can't be used with.
        for base in [BASE, "https://example.org/v1?key=1"] {
            let Some(before) = saved.rows() else {
                continue;
            };
            let rows = before
                .iter()
                .enumerate()
                .map(|(i, saved)| row(&saved.name, HeaderEditValue::Keep(i)))
                .collect();
            let edits = HeaderEdits { before, rows };
            let same = saved.edited(Some(&edits), base, base).unwrap();
            assert_eq!(json(&same), raw);
            let edits = HeaderEdits {
                rows: vec![row("X-New", HeaderEditValue::SessionUuid)],
                ..edits
            };
            let added = saved.edited(Some(&edits), base, base);
            assert_eq!(added.is_ok(), base == BASE);
        }
    }
    // One of two rows with the same name can be removed.
    let saved = stored(r#"{"x":"${SESSION_UUID}","X":{"future":1}}"#);
    let fixed = edit(&saved, vec![row("x", HeaderEditValue::Keep(0))], BASE).unwrap();
    assert_eq!(json(&fixed), r#"{"x":"${SESSION_UUID}"}"#);
}

#[test]
fn headers_changed_elsewhere_are_not_overwritten() {
    let edits = HeaderEdits {
        before: mixed().rows().unwrap(),
        rows: Vec::new(),
    };
    let now = stored(r#"{"X-Session":"${SESSION_UUID}"}"#);
    let error = now.edited(Some(&edits), BASE, BASE).unwrap_err();
    assert_eq!(error.row, None);
    assert!(error.to_string().contains("changed elsewhere"));
}
