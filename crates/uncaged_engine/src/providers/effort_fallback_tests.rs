use reqwest::StatusCode;

use super::{known_unsupported, rejects_effort, remember_unsupported};

#[test]
fn a_400_naming_the_parameter_is_an_effort_rejection() {
    let openai = r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort","param":"reasoning_effort"}}"#;
    assert!(rejects_effort(StatusCode::BAD_REQUEST, openai));
    let anthropic = r#"{"type":"error","error":{"type":"invalid_request_error","message":"output_config.effort: This model does not support the effort parameter."}}"#;
    assert!(rejects_effort(StatusCode::BAD_REQUEST, anthropic));
}

#[test]
fn other_errors_are_not() {
    assert!(!rejects_effort(
        StatusCode::BAD_REQUEST,
        r#"{"error":{"message":"messages: at least one message is required"}}"#
    ));
    assert!(!rejects_effort(
        StatusCode::UNAUTHORIZED,
        r#"{"error":{"message":"invalid reasoning_effort key"}}"#
    ));
}

#[test]
fn a_rejecting_model_is_remembered_per_server() {
    assert!(!known_unsupported(
        "http://fallback-test:1234/v1",
        "plain-model"
    ));
    remember_unsupported("http://fallback-test:1234/v1/", "plain-model");
    assert!(known_unsupported(
        "http://fallback-test:1234/v1",
        "plain-model"
    ));
    assert!(!known_unsupported("http://other-server/v1", "plain-model"));
}
