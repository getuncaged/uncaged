use reqwest::StatusCode;

use super::*;

const BINDING_ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.5.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\"."}}"#;

#[test]
fn anthropic_binding_and_signature_errors_reject_replay() {
    assert!(anthropic_rejects_replay(
        StatusCode::BAD_REQUEST,
        BINDING_ERROR
    ));
    assert!(anthropic_rejects_replay(
        StatusCode::BAD_REQUEST,
        "messages.1.content.0: Invalid signature in thinking block"
    ));
    assert!(anthropic_rejects_replay(
        StatusCode::BAD_REQUEST,
        "messages.1.content.1: `redacted_thinking` block is bound to a different conversation"
    ));
}

#[test]
fn other_anthropic_errors_do_not() {
    for (status, body) in [
        (
            StatusCode::BAD_REQUEST,
            "max_tokens: must be at most 128000",
        ),
        (
            StatusCode::BAD_REQUEST,
            "thinking.type.enabled is not supported for this model",
        ),
        (
            StatusCode::BAD_REQUEST,
            "output_config.effort: invalid value",
        ),
        (StatusCode::INTERNAL_SERVER_ERROR, BINDING_ERROR),
    ] {
        assert!(!anthropic_rejects_replay(status, body), "{status} {body}");
    }
}

#[test]
fn a_chat_server_may_reject_replay_with_a_400_or_422_only() {
    assert!(chat_may_reject_replay(StatusCode::BAD_REQUEST));
    assert!(chat_may_reject_replay(StatusCode::UNPROCESSABLE_ENTITY));
    assert!(!chat_may_reject_replay(StatusCode::UNAUTHORIZED));
    assert!(!chat_may_reject_replay(StatusCode::TOO_MANY_REQUESTS));
}

#[test]
fn a_rejection_is_remembered_per_server_and_model() {
    let base = "https://replay-fallback.test/v1/";
    assert!(!known_rejected(base, "model-a"));
    remember_rejected(base, "model-a");
    assert!(known_rejected("https://replay-fallback.test/v1", "model-a"));
    assert!(!known_rejected(base, "model-b"));
}
