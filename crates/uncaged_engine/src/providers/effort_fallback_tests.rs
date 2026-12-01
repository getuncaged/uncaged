use reqwest::StatusCode;
use serde_json::json;

use super::{known_unsupported, rejects_effort, remember_unsupported, strip_effort};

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

#[test]
fn a_400_naming_the_reasoning_object_is_an_effort_rejection() {
    let openrouter =
        r#"{"error":{"message":"reasoning is not supported for this model","code":400}}"#;
    assert!(rejects_effort(StatusCode::BAD_REQUEST, openrouter));
}

#[test]
fn the_retry_takes_off_effort_in_every_style() {
    let mut body = json!({
        "model": "m",
        "reasoning_effort": "high",
        "reasoning": { "effort": "high" },
        "stream": true,
    });
    strip_effort(&mut body);
    assert_eq!(body, json!({ "model": "m", "stream": true }));

    // Only the effort leaves `output_config`; it goes once it's empty.
    let mut body = json!({ "output_config": { "effort": "max", "format": "x" } });
    strip_effort(&mut body);
    assert_eq!(body, json!({ "output_config": { "format": "x" } }));
    let mut body = json!({ "model": "m", "output_config": { "effort": "max" } });
    strip_effort(&mut body);
    assert_eq!(body, json!({ "model": "m" }));
}
