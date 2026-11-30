use super::*;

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
