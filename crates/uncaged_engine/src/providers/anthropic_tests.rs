use serde_json::json;

use super::build_messages;
use crate::model::{NeutralMsg, ToolResult, ToolUse};

#[test]
fn tool_ids_from_other_providers_are_made_valid_and_still_pair() {
    let messages = vec![
        NeutralMsg::User("list files".into()),
        NeutralMsg::Assistant {
            text: None,
            tool_uses: vec![ToolUse {
                id: "run_shell_command:1".into(),
                name: "run_shell_command".into(),
                input: json!({ "command": "ls" }),
            }],
        },
        NeutralMsg::ToolResults(vec![ToolResult {
            id: "run_shell_command:1".into(),
            content: "a.txt".into(),
            is_error: false,
        }]),
    ];

    let built = build_messages(&messages);

    assert_eq!(built[1]["content"][0]["id"], "run_shell_command_1");
    assert_eq!(built[2]["content"][0]["tool_use_id"], "run_shell_command_1");
}
