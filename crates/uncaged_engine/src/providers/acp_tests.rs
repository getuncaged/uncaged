use serde_json::json;

use super::*;

#[test]
fn prefers_allow_always_then_allow_once() {
    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
            { "optionId": "once", "kind": "allow_once", "name": "Allow" },
            { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("always"));

    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "once", "kind": "allow_once" },
        ]
    });
    assert_eq!(allow_option(&params).as_deref(), Some("once"));

    let params = json!({ "options": [{ "optionId": "reject", "kind": "reject_once" }] });
    assert_eq!(allow_option(&params), None);
}

#[test]
fn reads_http_mcp_support_from_initialize() {
    let claude_code = json!({
        "protocolVersion": 1,
        "agentCapabilities": { "mcpCapabilities": { "http": true, "sse": true } },
    });
    assert!(supports_http_mcp(&claude_code));
    let stdio_only = json!({ "agentCapabilities": { "mcpCapabilities": { "http": false } } });
    assert!(!supports_http_mcp(&stdio_only));
    assert!(!supports_http_mcp(&json!({})));
}

#[test]
fn only_existing_absolute_folders_are_used() {
    let here = std::env::current_dir().unwrap();
    let here = here.to_str().unwrap();
    assert_eq!(usable_directory(Some(here)).as_deref(), Some(here));
    assert_eq!(usable_directory(Some("relative/path")), None);
    assert_eq!(
        usable_directory(Some("/definitely/not/a/real/folder")),
        None
    );
    assert_eq!(usable_directory(None), None);
}

#[test]
fn a_turn_from_tool_results_prompts_with_them() {
    use crate::model::ToolResult;
    let mut conversation = Conversation {
        system_prompt: String::new(),
        messages: vec![NeutralMsg::User("is the build done?".into())],
        tools: vec![],
    };
    assert_eq!(latest_prompt(&conversation), "is the build done?");

    // The engine waited on the command after the agent answered: the agent
    // hears how that went, not the old question again.
    conversation.messages.push(NeutralMsg::Assistant {
        text: Some("Not yet.".into()),
        tool_uses: vec![],
    });
    conversation
        .messages
        .push(NeutralMsg::ToolResults(vec![ToolResult {
            id: "wait-1".into(),
            content: "Command finished with exit code 0.".into(),
            is_error: false,
        }]));
    assert_eq!(
        latest_prompt(&conversation),
        "Command finished with exit code 0."
    );
}

#[test]
fn with_default_session_new_carries_no_meta() {
    let params = new_session_params("/work", Vec::new(), None, None);
    assert_eq!(params, json!({ "cwd": "/work", "mcpServers": [] }));
}

#[test]
fn a_level_reaches_claude_codes_agent_sdk_options_as_named() {
    let params = new_session_params("/work", Vec::new(), Some("max"), Some("abc"));
    assert_eq!(
        params["_meta"],
        json!({ "claudeCode": { "options": { "effort": "max", "resume": "abc" } } })
    );
}
