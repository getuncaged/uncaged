use serde_json::json;

use super::*;

/// A Chat Completions request that sent `reasoning_effort: high` and
/// `reasoning_content` back.
fn chat_sent() -> SentRequest {
    SentRequest {
        effort: Some(SentEffort {
            level: Some(("reasoning_effort", "high".into())),
            shape: None,
            thinking_type: None,
            paths: vec!["reasoning_effort"],
        }),
        replay_fields: vec!["messages[].reasoning_content".into()],
        replayed_blocks: Vec::new(),
    }
}

/// OpenRouter's `reasoning: {effort: high}` object, with `replay` sent back.
fn object_sent(replay: &[&str]) -> SentRequest {
    SentRequest {
        effort: Some(SentEffort {
            level: Some(("reasoning.effort", "high".into())),
            shape: None,
            thinking_type: None,
            paths: vec!["reasoning", "reasoning.effort"],
        }),
        replay_fields: replay.iter().map(|path| path.to_string()).collect(),
        replayed_blocks: Vec::new(),
    }
}

fn block(message: usize, content: usize, id: BlockId) -> ReplayedBlock {
    ReplayedBlock {
        message,
        content,
        id,
    }
}

/// An Anthropic request that sent `effort` and replayed three blocks.
fn anthropic_sent(effort: ClaudeEffortFor) -> SentRequest {
    let effort = match effort {
        ClaudeEffortFor::Adaptive => crate::claude_thinking::ClaudeEffort::Adaptive("high".into()),
        ClaudeEffortFor::Budget => crate::claude_thinking::ClaudeEffort::Budget(4096),
        ClaudeEffortFor::OutputConfig => {
            crate::claude_thinking::ClaudeEffort::OutputConfig("high".into())
        }
        ClaudeEffortFor::Disabled => crate::claude_thinking::ClaudeEffort::Disabled,
    };
    SentRequest {
        effort: Some(SentEffort {
            level: effort
                .level()
                .map(|(path, level)| (path, level.to_string())),
            shape: Some(effort.shape()),
            thinking_type: effort.thinking_type(),
            paths: effort.fields().to_vec(),
        }),
        replay_fields: Vec::new(),
        replayed_blocks: vec![block(1, 0, 11), block(3, 0, 22), block(5, 1, 33)],
    }
}

enum ClaudeEffortFor {
    Adaptive,
    Budget,
    OutputConfig,
    Disabled,
}

fn chat(body: &str) -> Classified {
    classify(Wire::ChatCompletions, body, &chat_sent(), "qwq-32b")
}

fn anthropic(effort: ClaudeEffortFor, body: &str) -> Classified {
    classify(Wire::Anthropic, body, &anthropic_sent(effort), "claude-x")
}

fn openai_error(message: &str) -> String {
    json!({"error": {"message": message, "type": "invalid_request_error"}}).to_string()
}

fn anthropic_error(message: &str) -> String {
    json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
        .to_string()
}

fn field(path: &str) -> Classified {
    Classified::UnsupportedField { path: path.into() }
}

#[test]
fn only_validation_failures_are_eligible() {
    assert!(eligible(Some(400), None));
    assert!(eligible(Some(422), None));
    assert!(eligible(None, Some("invalid_request_error")));
    assert!(!eligible(Some(429), None));
    assert!(!eligible(Some(500), Some("api_error")));
    assert!(!eligible(None, Some("overloaded_error")));
    assert!(!eligible(None, None));
    // A status wins over the type, from HTTP or inside the stream.
    assert!(!eligible(Some(429), Some("invalid_request_error")));
    assert!(!eligible(Some(503), Some("invalid_request_error")));
    assert!(eligible(Some(400), Some("rate_limit_error")));
}

#[test]
fn a_signature_error_is_binding_whatever_field_it_names() {
    let signature = "messages.3.content.0: Invalid `signature` in `thinking` block";
    assert_eq!(
        anthropic(ClaudeEffortFor::Adaptive, &anthropic_error(signature)),
        Classified::Binding {
            blocks: vec![22, 33]
        },
        "the first invalid block and every later one"
    );
    // GH100 success 5u: a proxy adding `error.param: "thinking"`.
    let with_param = json!({"error": {
        "type": "invalid_request_error",
        "message": "Invalid `signature` in `thinking` block",
        "param": "thinking",
    }})
    .to_string();
    assert_eq!(
        anthropic(ClaudeEffortFor::Adaptive, &with_param),
        Classified::Binding {
            blocks: vec![11, 22, 33]
        },
        "no block named: all of them"
    );
    let bound = "The thinking block is bound to a different conversation";
    assert!(matches!(
        anthropic(ClaudeEffortFor::OutputConfig, &anthropic_error(bound)),
        Classified::Binding { .. }
    ));
    // Without replayed blocks there's nothing to bind.
    let mut sent = anthropic_sent(ClaudeEffortFor::Adaptive);
    sent.replayed_blocks.clear();
    assert_ne!(
        classify(
            Wire::Anthropic,
            &anthropic_error(signature),
            &sent,
            "claude-x"
        ),
        Classified::Binding { blocks: vec![] }
    );
}

#[test]
fn errors_about_the_whole_request_are_shown() {
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("prompt is too long: 210000 tokens > 200000 maximum")
        ),
        Classified::Unrelated
    );
    let too_long = json!({"error": {
        "message": "This model's maximum context length is 128000 tokens",
        "code": "context_length_exceeded",
        "param": "messages",
    }})
    .to_string();
    assert_eq!(chat(&too_long), Classified::Unrelated);
    assert_eq!(
        chat(&openai_error("The response was filtered: content_filter")),
        Classified::Unrelated
    );
}

#[test]
fn a_missing_field_is_never_blamed_on_what_was_sent() {
    let deepseek = "litellm.BadRequestError: OpenAIException - The `reasoning_content` in the thinking mode must be passed back to the API. (request_id: example)";
    assert_eq!(
        chat(&openai_error(deepseek)),
        Classified::MissingRequired { reasoning: true }
    );
    let kimi = "thinking is enabled but reasoning_content is missing in assistant tool call message at index 2";
    assert_eq!(
        chat(&openai_error(kimi)),
        Classified::MissingRequired { reasoning: true }
    );
    assert_eq!(
        chat(&openai_error("messages: at least one message is required")),
        Classified::MissingRequired { reasoning: false }
    );
    let pydantic = json!({"detail": [{
        "loc": ["body", "messages", 2, "reasoning_content"],
        "msg": "Field required",
        "type": "missing",
    }]})
    .to_string();
    assert_eq!(
        chat(&pydantic),
        Classified::MissingRequired { reasoning: true }
    );
}

#[test]
fn a_constraint_between_values_is_unnamed() {
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Budget,
            &anthropic_error("`max_tokens` must be greater than `thinking.budget_tokens`")
        ),
        Classified::Unnamed
    );
}

#[test]
fn a_refused_level_value_is_that_value_never_the_field() {
    let openai = "Unsupported value: 'reasoning_effort' does not support 'high' with this model. Supported values are: 'low' and 'medium'.";
    let value = Classified::InvalidValue {
        path: "reasoning_effort".into(),
        value: "high".into(),
    };
    assert_eq!(chat(&openai_error(openai)), value);
    let coded = json!({"error": {
        "message": "Invalid value for reasoning_effort",
        "code": "unsupported_value",
        "param": "reasoning_effort",
    }})
    .to_string();
    assert_eq!(chat(&coded), value);
    let pydantic = json!({"detail": [{
        "loc": ["body", "reasoning_effort"],
        "msg": "Input should be 'low' or 'medium'",
        "type": "literal_error",
        "input": "high",
    }]})
    .to_string();
    assert_eq!(chat(&pydantic), value);
    // On OpenRouter's object, at `reasoning.effort`.
    assert_eq!(
        classify(
            Wire::ChatCompletions,
            &openai_error("Invalid value 'high' for reasoning.effort"),
            &object_sent(&[]),
            "m",
        ),
        Classified::InvalidValue {
            path: "reasoning.effort".into(),
            value: "high".into(),
        }
    );
}

#[test]
fn a_value_refused_on_another_field_is_not_the_levels() {
    // High is sent; the error is about `temperature`.
    let structured = json!({"detail": [{
        "loc": ["body", "temperature"],
        "msg": "invalid value 'high'",
        "type": "value_error",
        "input": "high",
    }]})
    .to_string();
    assert_eq!(chat(&structured), Classified::Unrelated);
    let coded = json!({"error": {
        "message": "Invalid value 'high'",
        "code": "invalid_value",
        "param": "temperature",
    }})
    .to_string();
    assert_eq!(chat(&coded), Classified::Unrelated);
    // Nor a value named without any field.
    assert_eq!(
        chat(&openai_error("invalid value 'high'")),
        Classified::Unnamed
    );
}

#[test]
fn a_refused_thinking_type_rejects_that_shape() {
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("thinking.type: adaptive thinking is not supported on this model")
        ),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Disabled,
            &anthropic_error("thinking.type: disabled is not supported for this model")
        ),
        Classified::ShapeRejected(EffortShape::DisabledThinking)
    );
    let pydantic = json!({"detail": [{
        "loc": ["body", "thinking", "type"],
        "msg": "Input should be 'enabled' or 'disabled'",
        "type": "literal_error",
    }]})
    .to_string();
    assert_eq!(
        anthropic(ClaudeEffortFor::Adaptive, &pydantic),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("thinking.type: Input should be 'enabled' or 'disabled'")
        ),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
}

#[test]
fn an_unknown_field_that_was_sent_is_rejected_by_its_path() {
    assert_eq!(
        chat(&openai_error(
            "Unrecognized request argument supplied: reasoning_content"
        )),
        field("messages[].reasoning_content")
    );
    assert_eq!(
        chat(&openai_error(
            "reasoning_effort is not supported with this model"
        )),
        field("reasoning_effort")
    );
    let openrouter =
        r#"{"error":{"message":"Unrecognized request argument supplied: reasoning","code":400}}"#;
    assert_eq!(
        classify(Wire::ChatCompletions, openrouter, &object_sent(&[]), "m"),
        field("reasoning"),
        "the object's name rejects the whole object"
    );
    assert_eq!(
        anthropic(
            ClaudeEffortFor::OutputConfig,
            &anthropic_error(
                "output_config.effort: This model does not support the effort parameter."
            )
        ),
        field("output_config.effort")
    );
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("thinking: Extra inputs are not permitted")
        ),
        field("thinking"),
        "an extra `thinking` is a field, not a refused shape"
    );
    let pydantic = json!({"detail": [{
        "loc": ["body", "messages", 2, "reasoning_content"],
        "msg": "Extra inputs are not permitted",
        "type": "extra_forbidden",
    }]})
    .to_string();
    assert_eq!(chat(&pydantic), field("messages[].reasoning_content"));
    let coded = json!({"error": {
        "message": "Unknown parameter: 'reasoning_effort'.",
        "code": "unknown_parameter",
        "param": "reasoning_effort",
    }})
    .to_string();
    assert_eq!(chat(&coded), field("reasoning_effort"));
}

#[test]
fn a_field_named_in_camel_case_is_the_field_sent() {
    // xAI, checked live (#118 review): the parameter in camelCase, after the
    // model's dotted ID.
    let model = "grok-4.20-0309-non-reasoning";
    let xai = json!({
        "code": "invalid-argument",
        "error": format!("Model {model} does not support parameter reasoningEffort."),
    })
    .to_string();
    assert_eq!(
        classify(Wire::ChatCompletions, &xai, &chat_sent(), model),
        field("reasoning_effort")
    );
}

#[test]
fn a_camel_case_name_counts_only_as_the_errors_one_name() {
    // #120 review: next to another name or a structured path, it could be
    // what the other field conflicts with. These classify as before.
    let with_param = json!({"error": {
        "message": "`tool_choice` is not supported with `reasoningEffort`",
        "type": "invalid_request_error",
        "param": "tool_choice",
        "code": "unsupported_parameter",
    }})
    .to_string();
    assert_eq!(chat(&with_param), Classified::Unrelated);
    assert_eq!(
        chat(&openai_error(
            "Parameter 'tools' is not supported with 'reasoningEffort'."
        )),
        Classified::Unnamed
    );
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Budget,
            &anthropic_error("Unsupported configuration: `maxTokens` must exceed `budgetTokens`"),
        ),
        Classified::Unnamed
    );
}

#[test]
fn only_identifiers_name_fields_and_ambiguous_names_are_unnamed() {
    // `reasoning` is both the object and `messages[].reasoning`.
    let both = object_sent(&["messages[].reasoning"]);
    assert_eq!(
        classify(
            Wire::ChatCompletions,
            &openai_error("Unrecognized request argument supplied: reasoning"),
            &both,
            "m",
        ),
        Classified::Unnamed
    );
    // Prose names no field.
    assert_eq!(
        chat(&openai_error(
            "This model does not support reasoning effort"
        )),
        Classified::Unnamed
    );
    // The field named, but no reason next to it.
    assert_eq!(
        chat(&openai_error(
            "reasoning_effort is only supported on reasoning models"
        )),
        Classified::Unnamed
    );
    assert_eq!(chat(&openai_error("Bad request")), Classified::Unnamed);
    // Ollama names the model, not a field.
    assert_eq!(
        classify(
            Wire::ChatCompletions,
            &openai_error("\"llama3.2\" does not support thinking"),
            &chat_sent(),
            "llama3.2",
        ),
        Classified::Unnamed
    );
}

#[test]
fn an_error_about_something_not_sent_changes_nothing() {
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("max_tokens: must be at most 128000")
        ),
        Classified::Unrelated
    );
    let elsewhere = json!({"detail": [{
        "loc": ["body", "messages", 0, "content"],
        "msg": "Input should be a valid string",
        "type": "string_type",
    }]})
    .to_string();
    assert_eq!(chat(&elsewhere), Classified::Unrelated);
    assert_eq!(
        chat(&openai_error(
            "Unrecognized request argument supplied: top_k"
        )),
        Classified::Unrelated
    );
}

#[test]
fn an_error_names_its_upstream_only_with_a_provider_name() {
    assert!(names_upstream(
        r#"{"error":{"message":"x","metadata":{"provider_name":"DeepInfra"}}}"#
    ));
    assert!(!names_upstream(
        r#"{"error":{"message":"x","metadata":{}}}"#
    ));
    assert!(!names_upstream("not json"));
}

fn fresh() -> Retrier {
    let mut retrier = Retrier::new(Omissions::default());
    retrier.sending(json!(0));
    retrier
}

#[test]
fn a_rejected_value_steps_down_and_the_last_retry_leaves_effort_out() {
    let mut retrier = fresh();
    let sent = chat_sent();
    let xhigh = Classified::InvalidValue {
        path: "reasoning_effort".into(),
        value: "xhigh".into(),
    };
    assert_eq!(
        retrier.on_failure(xhigh, false, &sent),
        Next::Retry(vec![Trial::None])
    );
    retrier.sending(json!(1));
    assert_eq!(retrier.omissions().values, ["xhigh"]);
    assert!(!retrier.omissions().omit_effort);

    let high = Classified::InvalidValue {
        path: "reasoning_effort".into(),
        value: "high".into(),
    };
    assert_eq!(
        retrier.on_failure(high, false, &sent),
        Next::Retry(vec![Trial::LastAfterValue])
    );
    retrier.set_trial(Trial::LastAfterValue);
    retrier.sending(json!(2));
    let omissions = retrier.omissions();
    assert_eq!(omissions.values, ["xhigh", "high"]);
    assert!(omissions.omit_effort);
    assert!(!omissions.omit_replay, "the reasoning stays");
    assert_eq!(
        retrier.on_failure(Classified::Unnamed, false, &sent),
        Next::Stop { note: None },
        "two retries at most"
    );
}

#[test]
fn a_trial_is_never_carried_into_the_next_retry() {
    // GH100 success 5v: an unnamed error's trial, then a classified error.
    let mut retrier = fresh();
    let sent = chat_sent();
    assert_eq!(
        retrier.on_failure(Classified::Unnamed, false, &sent),
        Next::Retry(vec![Trial::Effort, Trial::Replay])
    );
    retrier.set_trial(Trial::Effort);
    retrier.sending(json!(1));
    assert!(retrier.omissions().omit_effort);
    assert_eq!(
        retrier.on_failure(field("messages[].reasoning_content"), false, &sent),
        Next::Retry(vec![Trial::None])
    );
    retrier.set_trial(Trial::None);
    let omissions = retrier.omissions();
    assert!(!omissions.omit_effort, "the trial is gone");
    assert_eq!(omissions.replay_fields, ["messages[].reasoning_content"]);
    retrier.sending(json!(2));
    // The cap holds after a justified change.
    assert_eq!(
        retrier.on_failure(Classified::Unnamed, false, &sent),
        Next::Stop { note: None }
    );
}

#[test]
fn a_second_unnamed_error_leaves_out_both() {
    let mut retrier = fresh();
    let sent = chat_sent();
    retrier.on_failure(Classified::Unnamed, false, &sent);
    retrier.set_trial(Trial::Effort);
    retrier.sending(json!(1));
    assert_eq!(
        retrier.on_failure(Classified::Unnamed, false, &sent),
        Next::Retry(vec![Trial::Both])
    );
    retrier.set_trial(Trial::Both);
    let omissions = retrier.omissions();
    assert!(omissions.omit_effort && omissions.omit_replay);
}

#[test]
fn any_failure_of_the_missing_reasoning_trial_ends_the_retries() {
    for failure in [
        Classified::Unnamed,
        Classified::Unrelated,
        Classified::UnsupportedField {
            path: "reasoning_content".into(),
        },
    ] {
        let mut retrier = fresh();
        retrier.sending(json!(0));
        assert_eq!(
            retrier.on_failure(
                Classified::MissingRequired { reasoning: true },
                false,
                &chat_sent()
            ),
            Next::Retry(vec![Trial::MissingReasoning])
        );
        retrier.set_trial(Trial::MissingReasoning);
        retrier.sending(json!(1));
        assert_eq!(
            retrier.on_failure(failure.clone(), false, &chat_sent()),
            Next::Stop {
                note: Some(MISSING_REASONING_NOTE)
            },
            "{failure:?}"
        );
    }
}

#[test]
fn missing_reasoning_tries_once_without_effort_then_shows_the_note() {
    let missing = Classified::MissingRequired { reasoning: true };
    let mut retrier = fresh();
    assert_eq!(
        retrier.on_failure(missing.clone(), false, &chat_sent()),
        Next::Retry(vec![Trial::MissingReasoning])
    );
    retrier.sending(json!(1));
    assert_eq!(
        retrier.on_failure(missing.clone(), false, &chat_sent()),
        Next::Stop {
            note: Some(MISSING_REASONING_NOTE)
        }
    );
    // Without effort sent there's nothing to try.
    let mut sent = chat_sent();
    sent.effort = None;
    assert_eq!(
        fresh().on_failure(missing, false, &sent),
        Next::Stop {
            note: Some(MISSING_REASONING_NOTE)
        }
    );
    assert_eq!(
        fresh().on_failure(
            Classified::MissingRequired { reasoning: false },
            false,
            &sent
        ),
        Next::Stop { note: None }
    );
}

#[test]
fn a_field_is_recorded_as_effort_or_reasoning_by_what_was_sent() {
    let mut retrier = fresh();
    let sent = chat_sent();
    retrier.on_failure(field("reasoning_effort"), false, &sent);
    retrier.sending(json!(1));
    retrier.on_failure(field("messages[].reasoning_content"), true, &sent);
    let omissions = retrier.omissions();
    assert_eq!(omissions.fields, ["reasoning_effort"]);
    assert_eq!(omissions.replay_fields, ["messages[].reasoning_content"]);
    assert!(omissions.rejects_any(&["reasoning_effort"]));
    assert!(omissions.replay_field_out("messages[].reasoning_content"));
    assert!(!omissions.replay_field_out("messages[].reasoning_details"));
}

#[test]
fn saved_records_and_dropped_blocks_start_the_request() {
    let endpoint = "http://x.test/v1";
    let target = Target {
        endpoint,
        wire: "openai_compatible",
        style: Some("reasoning_effort"),
        model: "m",
    };
    let records = [
        Rejection::new(
            target,
            RejectedItem::EffortValue {
                path: "reasoning_effort".into(),
                value: "xhigh".into(),
            },
        ),
        Rejection::new(
            target,
            RejectedItem::ReplayField {
                path: "messages[].reasoning".into(),
            },
        ),
    ];
    let omissions = Omissions::saved(&records, HashSet::from([7]));
    assert_eq!(omissions.values, ["xhigh"]);
    assert_eq!(omissions.replay_fields, ["messages[].reasoning"]);
    assert!(omissions.dropped_blocks.contains(&7));
    assert!(!omissions.omit_effort);
}

#[test]
fn paths_are_named_the_same_whatever_the_error_calls_them() {
    // GH100 #106 review: OpenAI's `messages.[N]` form, and the union tags
    // Anthropic's validation puts after `thinking`.
    for (name, path) in [
        (
            "messages.[2].reasoning_content",
            "messages[].reasoning_content",
        ),
        (
            "messages.2.reasoning_content",
            "messages[].reasoning_content",
        ),
        (
            "messages[2].reasoning_content",
            "messages[].reasoning_content",
        ),
        (
            "body.messages.[0].reasoning_details",
            "messages[].reasoning_details",
        ),
        ("thinking.adaptive.display", "thinking.display"),
        ("thinking.enabled.budget_tokens", "thinking.budget_tokens"),
        ("thinking.type", "thinking.type"),
    ] {
        assert_eq!(normalize_path(name), path, "{name}");
    }

    let coded = json!({"error": {
        "message": "Unrecognized request argument supplied: messages.[2].reasoning_content",
        "code": "unsupported_parameter",
        "param": "messages.[2].reasoning_content",
    }})
    .to_string();
    assert_eq!(chat(&coded), field("messages[].reasoning_content"));

    let tagged = json!({"detail": [{
        "loc": ["body", "thinking", "adaptive", "display"],
        "msg": "Extra inputs are not permitted",
        "type": "extra_forbidden",
    }]})
    .to_string();
    assert_eq!(
        anthropic(ClaudeEffortFor::Adaptive, &tagged),
        field("thinking.display"),
        "the field named, not the whole `thinking` object"
    );
}

#[test]
fn a_refused_thinking_type_is_read_from_the_error_never_the_model_id() {
    // GH100 #109 review: "must be 'enabled' or 'disabled'" refuses the type…
    assert_eq!(
        anthropic(
            ClaudeEffortFor::Adaptive,
            &anthropic_error("thinking.type must be 'enabled' or 'disabled'")
        ),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
    // …but a model ID with "adaptive" in it doesn't name the type.
    let coded = json!({"error": {
        "message": "output_config is not supported by acme-adaptive",
        "code": "unsupported_parameter",
        "param": "output_config",
    }})
    .to_string();
    assert_eq!(
        classify(
            Wire::Anthropic,
            &coded,
            &anthropic_sent(ClaudeEffortFor::Adaptive),
            "acme-adaptive"
        ),
        field("output_config")
    );
}

#[test]
fn only_the_whole_model_id_is_left_out_of_the_error_text() {
    assert_eq!(
        without_model(
            "adaptive is not supported by acme-adaptive.",
            "acme-adaptive"
        ),
        "adaptive is not supported by  ."
    );
    // Not inside a word or a longer ID.
    assert_eq!(
        without_model("unrecognized argument: m-2 for model m", "m"),
        "unrecognized argument: m-2 for model  "
    );
    assert_eq!(
        without_model("acme-adaptive-2 refuses adaptive", "acme-adaptive"),
        "acme-adaptive-2 refuses adaptive"
    );
    assert_eq!(without_model("anything", ""), "anything");
}

#[test]
fn the_model_id_is_left_out_only_when_reading_a_thinking_type() {
    // GH100 #109 re-review: a model named like a word in the error doesn't
    // hide what the error is about.
    let mut sent = anthropic_sent(ClaudeEffortFor::Adaptive);
    sent.replayed_blocks = vec![block(1, 0, 0)];
    let binding = anthropic_error("messages.1.content.0: Invalid `signature` in `thinking` block");
    assert!(matches!(
        classify(Wire::Anthropic, &binding, &sent, "thinking"),
        Classified::Binding { .. }
    ));
    // "must be either" about another field isn't a refused thinking type.
    let other = json!({"detail": [{
        "loc": ["body", "tool_choice", "type"],
        "msg": "must be either 'auto' or 'none' when thinking.type is 'adaptive'",
        "type": "value_error",
    }]})
    .to_string();
    assert_ne!(
        classify(
            Wire::Anthropic,
            &other,
            &anthropic_sent(ClaudeEffortFor::Adaptive),
            "claude-x"
        ),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
}

#[test]
fn a_field_under_the_adaptive_tag_is_that_field_not_a_refused_type() {
    // #110 review: with the shapes on, a server that says `display` under its
    // union tag is unsupported has rejected `display`, not adaptive thinking.
    for message in [
        "thinking.adaptive.display: Extra inputs are not permitted",
        "thinking.adaptive.display: unsupported field",
        "thinking.adaptive.display is not supported",
    ] {
        assert_eq!(
            anthropic(ClaudeEffortFor::Adaptive, &anthropic_error(message)),
            field("thinking.display"),
            "{message}"
        );
    }
    // The tag on its own or on the type field, or the type as a word, still
    // names the type.
    for message in [
        "thinking.adaptive: not supported for this model",
        "thinking.adaptive.type: unsupported value for this model",
        "thinking type adaptive is not supported for this model.",
    ] {
        assert_eq!(
            anthropic(ClaudeEffortFor::Adaptive, &anthropic_error(message)),
            Classified::ShapeRejected(EffortShape::AdaptiveThinking),
            "{message}"
        );
    }
    // Elsewhere in a path, the word is a name, such as a tool's property.
    let tool = "tools.0.input_schema.properties.adaptive.type: unsupported value 'integer64'";
    assert_ne!(
        anthropic(ClaudeEffortFor::Adaptive, &anthropic_error(tool)),
        Classified::ShapeRejected(EffortShape::AdaptiveThinking)
    );
}
