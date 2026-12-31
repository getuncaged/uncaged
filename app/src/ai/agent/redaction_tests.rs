use std::sync::Arc;

use regex::Regex;
use uncaged_core::command::ExitCode;

use super::*;
use crate::ai::agent::task::TaskId;
use crate::ai::agent::{AIAgentActionResult, ReadShellCommandOutputResult, RunningCommand};
use crate::terminal::model::block::BlockId;
use crate::terminal::model::secrets::set_user_secret_regexes;

#[test]
fn redacts_secrets_next_to_non_ascii_text() {
    set_user_secret_regexes([&Regex::new(r"\bTOKEN123\b").unwrap()]);

    for (text, expected) in [
        ("echo TOKEN123", "echo ********"),
        ("echo éTOKEN123", "echo é********"),
        ("echo 密钥TOKEN123。", "echo 密钥********。"),
        ("echo myTOKEN123", "echo myTOKEN123"),
    ] {
        let mut text = text.to_owned();
        redact_secrets(&mut text);
        assert_eq!(text, expected);
    }
}

#[test]
fn redacts_secrets_containing_non_ascii_text() {
    set_user_secret_regexes([
        &Regex::new(r"\b密钥\d+\b").unwrap(),
        &Regex::new(r"\bpassword=\w+\b").unwrap(),
        &Regex::new(r"\b\d{3}-\d{4}\b").unwrap(),
    ]);

    for (text, expected) in [
        ("echo 密钥123 ok", "echo ********* ok"),
        ("password=秘密の鍵", "*********************"),
        ("call ٥٥٥-٠١٢٣", "call ***************"),
        // Both scans match here, and the longer match wins.
        ("password=abcé ok", "************** ok"),
        ("ends 555-0123é", "ends ********é"),
    ] {
        let mut text = text.to_owned();
        redact_secrets(&mut text);
        assert_eq!(text, expected);
    }
}

#[test]
fn redacts_running_command_in_user_queries() {
    set_user_secret_regexes([&Regex::new("ABCD").unwrap()]);
    let mut inputs = [AIAgentInput::UserQuery {
        query: "what is this doing?".to_owned(),
        context: Arc::new([]),
        static_query_type: None,
        referenced_attachments: Default::default(),
        user_query_mode: Default::default(),
        running_command: Some(RunningCommand {
            command: "TOKEN=ABCD sleep 60".to_owned(),
            block_id: BlockId::new(),
            grid_contents: "using ABCD".to_owned(),
            cursor: String::new(),
            requested_command_id: None,
            is_alt_screen_active: false,
        }),
        intended_agent: None,
    }];
    redact_inputs(&mut inputs);

    let AIAgentInput::UserQuery {
        running_command: Some(running_command),
        ..
    } = &inputs[0]
    else {
        unreachable!();
    };
    assert_eq!(running_command.command, "TOKEN=**** sleep 60");
    assert_eq!(running_command.grid_contents, "using ****");
}

#[test]
fn redacts_commands_in_shell_results() {
    set_user_secret_regexes([&Regex::new("ABCD").unwrap()]);
    let command = || "deploy ABCD".to_owned();

    let results = [
        AIAgentActionResultType::RequestCommandOutput(RequestCommandOutputResult::Completed {
            block_id: BlockId::new(),
            command: command(),
            output: "ABCD".to_owned(),
            exit_code: ExitCode::from(0),
            start_ts: None,
            completed_ts: None,
        }),
        AIAgentActionResultType::RequestCommandOutput(
            RequestCommandOutputResult::LongRunningCommandSnapshot {
                block_id: BlockId::new(),
                command: command(),
                grid_contents: "ABCD".to_owned(),
                cursor: String::new(),
                is_alt_screen_active: false,
            },
        ),
        AIAgentActionResultType::RequestCommandOutput(RequestCommandOutputResult::Denylisted {
            command: command(),
        }),
        AIAgentActionResultType::ReadShellCommandOutput(
            ReadShellCommandOutputResult::CommandFinished {
                command: command(),
                block_id: BlockId::new(),
                output: "ABCD".to_owned(),
                exit_code: ExitCode::from(0),
                start_ts: None,
                completed_ts: None,
            },
        ),
        AIAgentActionResultType::ReadShellCommandOutput(
            ReadShellCommandOutputResult::LongRunningCommandSnapshot {
                command: command(),
                block_id: BlockId::new(),
                grid_contents: "ABCD".to_owned(),
                cursor: String::new(),
                is_alt_screen_active: false,
                is_preempted: false,
            },
        ),
    ];

    for result in results {
        let mut inputs = [AIAgentInput::ActionResult {
            result: AIAgentActionResult {
                id: String::from("action").into(),
                task_id: TaskId::new("task".to_owned()),
                result,
            },
            context: Arc::new([]),
        }];
        redact_inputs(&mut inputs);
        let AIAgentInput::ActionResult { result, .. } = &inputs[0] else {
            unreachable!();
        };
        let debug = format!("{:?}", result.result);
        assert!(debug.contains("deploy ****"), "{debug}");
        assert!(!debug.contains("ABCD"), "{debug}");
    }
}
