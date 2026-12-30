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
        r#"{"x":{"secret":"sentinel","destination":"https://example.org"}}"#,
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
