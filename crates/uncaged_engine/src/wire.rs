//! Build the `ResponseEvent`s Warp's client consumes.
//!
//! The client renders Agent Mode by applying a stream of events: one
//! `StreamInit`, then `ClientActions` that create a task / add messages /
//! append streaming text / emit tool calls, then one `StreamFinished`. These
//! helpers construct those events; the engine sequences them.

use crate::proto::api;
use crate::proto::api::response_event::stream_finished::ConversationUsageMetadata;

/// The agent-output field path used by `AppendToMessageContent` to stream text
/// deltas into an existing message.
const AGENT_OUTPUT_TEXT_PATH: &str = "agent_output.text";
/// The agent-reasoning field path reasoning deltas stream into.
const AGENT_REASONING_TEXT_PATH: &str = "agent_reasoning.reasoning";
/// The field paths set when a reasoning block ends.
const AGENT_REASONING_DURATION_PATH: &str = "agent_reasoning.finished_duration";
const SERVER_MESSAGE_DATA_PATH: &str = "server_message_data";

pub fn init_event(conversation_id: &str, request_id: &str, run_id: &str) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(api::response_event::Type::Init(
            api::response_event::StreamInit {
                conversation_id: conversation_id.to_string(),
                request_id: request_id.to_string(),
                run_id: run_id.to_string(),
            },
        )),
    }
}

/// Wrap one or more client actions into a single event.
pub fn client_actions(actions: Vec<api::ClientAction>) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(api::response_event::Type::ClientActions(
            api::response_event::ClientActions { actions },
        )),
    }
}

/// The turn ended normally. `usage` is `None` when no request says how large the
/// conversation is now: the client then keeps what it had.
pub fn finished_done(usage: Option<ConversationUsageMetadata>) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(api::response_event::Type::Finished(
            api::response_event::StreamFinished {
                reason: Some(api::response_event::stream_finished::Reason::Done(
                    api::response_event::stream_finished::Done {},
                )),
                conversation_usage_metadata: usage,
                ..Default::default()
            },
        )),
    }
}

/// The turn failed. `usage` as for [`finished_done`].
pub fn finished_error(
    message: impl Into<String>,
    usage: Option<ConversationUsageMetadata>,
) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(api::response_event::Type::Finished(
            api::response_event::StreamFinished {
                reason: Some(api::response_event::stream_finished::Reason::InternalError(
                    api::response_event::stream_finished::InternalError {
                        message: message.into(),
                    },
                )),
                conversation_usage_metadata: usage,
                ..Default::default()
            },
        )),
    }
}

/// `CreateTask` for conversations that don't have a task yet.
pub fn create_task(task_id: &str) -> api::ClientAction {
    api::ClientAction {
        action: Some(api::client_action::Action::CreateTask(
            api::client_action::CreateTask {
                task: Some(api::Task {
                    id: task_id.to_string(),
                    ..Default::default()
                }),
            },
        )),
    }
}

/// `CreateTask` for a subtask of `parent_task_id`. The client ties it to the
/// subagent tool call in the parent that names it, so add that call first.
pub fn create_subtask(task_id: &str, parent_task_id: &str) -> api::ClientAction {
    api::ClientAction {
        action: Some(api::client_action::Action::CreateTask(
            api::client_action::CreateTask {
                task: Some(api::Task {
                    id: task_id.to_string(),
                    dependencies: Some(api::task::Dependencies {
                        parent_task_id: parent_task_id.to_string(),
                    }),
                    ..Default::default()
                }),
            },
        )),
    }
}

/// The tool call that hands a running command to a CLI subagent (subtask
/// `task_id`). The client shows that subtask's tool calls on the command's
/// block, where the user can approve them or take over. `payload` is what the
/// subagent starts from (the client doesn't show it).
pub fn cli_subagent_call_message(
    message_id: &str,
    tool_call_id: &str,
    task_id: &str,
    command_id: &str,
    payload: &str,
    request_id: &str,
) -> api::Message {
    use api::message::tool_call::subagent;
    tool_call_message(
        message_id,
        tool_call_id,
        api::message::tool_call::Tool::Subagent(api::message::tool_call::Subagent {
            task_id: task_id.to_string(),
            payload: payload.to_string(),
            metadata: Some(subagent::Metadata::Cli(subagent::CliSubagent {
                command_id: command_id.to_string(),
            })),
        }),
        request_id,
    )
}

/// The result that ends a subagent call. Once it's in the parent task, the
/// client stops sending the subtask.
///
/// `context` is the first context saved in the subtask: the client stops
/// sending the subtask, and the system prompt's environment may come from it.
pub fn subagent_result_message(
    message_id: &str,
    tool_call_id: &str,
    payload: &str,
    context: Option<api::InputContext>,
    request_id: &str,
) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::ToolCallResult(
            api::message::ToolCallResult {
                tool_call_id: tool_call_id.to_string(),
                result: Some(api::message::tool_call_result::Result::Subagent(
                    api::message::tool_call_result::SubagentResult {
                        payload: payload.to_string(),
                    },
                )),
                context,
            },
        )),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// `AddMessagesToTask` — seed a new message in the task.
pub fn add_message(task_id: &str, message: api::Message) -> api::ClientAction {
    api::ClientAction {
        action: Some(api::client_action::Action::AddMessagesToTask(
            api::client_action::AddMessagesToTask {
                task_id: task_id.to_string(),
                messages: vec![message],
            },
        )),
    }
}

/// `AppendToMessageContent` — stream a text delta into an existing agent message.
pub fn append_text(task_id: &str, message_id: &str, delta: &str) -> api::ClientAction {
    api::ClientAction {
        action: Some(api::client_action::Action::AppendToMessageContent(
            api::client_action::AppendToMessageContent {
                task_id: task_id.to_string(),
                // The field mask only merges the text path, so the identity
                // metadata here is inert; the initial add_message carries it.
                message: Some(agent_text_message(message_id, delta, "")),
                mask: Some(prost_types::FieldMask {
                    paths: vec![AGENT_OUTPUT_TEXT_PATH.to_string()],
                }),
            },
        )),
    }
}

/// `AppendToMessageContent` — stream a reasoning delta into an existing
/// agent-reasoning message.
pub fn append_reasoning(task_id: &str, message_id: &str, delta: &str) -> api::ClientAction {
    api::ClientAction {
        action: Some(api::client_action::Action::AppendToMessageContent(
            api::client_action::AppendToMessageContent {
                task_id: task_id.to_string(),
                // As with text, only the masked path is taken from this message.
                message: Some(agent_reasoning_message(message_id, delta, "")),
                mask: Some(prost_types::FieldMask {
                    paths: vec![AGENT_REASONING_TEXT_PATH.to_string()],
                }),
            },
        )),
    }
}

/// `UpdateTaskMessage` — mark a streamed reasoning block finished after
/// `duration`, storing `server_data` (what's needed to replay it; empty when
/// it can't be replayed) on the message.
pub fn finish_reasoning(
    task_id: &str,
    message_id: &str,
    duration: std::time::Duration,
    server_data: String,
) -> api::ClientAction {
    let mut message = agent_reasoning_message(message_id, "", "");
    if let Some(api::message::Message::AgentReasoning(reasoning)) = &mut message.message {
        reasoning.finished_duration = Some(proto_duration(duration));
    }
    let mut paths = vec![AGENT_REASONING_DURATION_PATH.to_string()];
    if !server_data.is_empty() {
        message.server_message_data = server_data;
        paths.push(SERVER_MESSAGE_DATA_PATH.to_string());
    }
    api::ClientAction {
        action: Some(api::client_action::Action::UpdateTaskMessage(
            api::client_action::UpdateTaskMessage {
                task_id: task_id.to_string(),
                message: Some(message),
                mask: Some(prost_types::FieldMask { paths }),
            },
        )),
    }
}

fn proto_duration(duration: std::time::Duration) -> prost_types::Duration {
    prost_types::Duration {
        seconds: duration.as_secs() as i64,
        nanos: duration.subsec_nanos() as i32,
    }
}

/// The current wall clock as a proto timestamp.
///
/// Uncaged one-history: emitted messages carry identity metadata -- request_id
/// and timestamp -- so restored tasks keep their per-request exchange
/// boundaries. Warp's server stamped these; as the local "server", so do we.
fn now_timestamp() -> prost_types::Timestamp {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    prost_types::Timestamp {
        seconds: now.as_secs() as i64,
        nanos: now.subsec_nanos() as i32,
    }
}

/// A user-query message echoed into the task.
///
/// Uncaged one-history: Warp's server echoed the user's input into the task
/// stream; the local engine now does the same so persisted tasks contain the
/// full turn -- restored conversations get their inputs and per-request
/// exchange boundaries back. Context/attachments are restored from ai_queries;
/// the query text is the durable part.
///
/// `context` is what the engine rendered the turn with
/// (`system_prompt::for_history`), in the field Warp's server filled: later
/// requests render the turn from it word for word, so the history the model
/// sees never changes under it (#121).
///
/// `running_command` is what the model was told about the command the user
/// asked about, saved when a subagent already follows it
/// (`request_parse::running_command_data`).
pub fn user_query_message(
    message_id: &str,
    query: &str,
    context: Option<api::InputContext>,
    running_command: Option<&str>,
    request_id: &str,
) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::UserQuery(api::message::UserQuery {
            query: query.to_string(),
            context,
            ..Default::default()
        })),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        server_message_data: running_command
            .map(crate::request_parse::running_command_data)
            .unwrap_or_default(),
        ..Default::default()
    }
}

/// A system query echoed into the task: an input the client sent in place of
/// a message (a Clone repository or `/create-new-project` request, a resume,
/// a request for a summary), as Warp's server saved it. The client restores
/// the first two as the inputs it showed, and the others not at all.
/// `context` is what the engine rendered the turn with, as in
/// [`user_query_message`].
pub fn system_query_message(
    message_id: &str,
    kind: api::message::system_query::Type,
    context: Option<api::InputContext>,
    request_id: &str,
) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::SystemQuery(
            api::message::SystemQuery {
                r#type: Some(kind),
                context,
            },
        )),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// A skill the user ran, echoed into the task as the message the client
/// restores it from. The message has no context of its own, so `context` (as
/// in [`user_query_message`]) goes with what the user typed after the skill's
/// name, which is added empty when they typed nothing.
pub fn invoke_skill_message(
    message_id: &str,
    mut invoked: api::message::InvokeSkill,
    context: Option<api::InputContext>,
    request_id: &str,
) -> api::Message {
    if context.is_some() {
        invoked.user_query.get_or_insert_default().context = context;
    }
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::InvokeSkill(invoked)),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// An agent-output (prose) message.
pub fn agent_text_message(message_id: &str, text: &str, request_id: &str) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::AgentOutput(
            api::message::AgentOutput {
                text: text.to_string(),
            },
        )),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// An agent-reasoning message: the model's reasoning, which the client shows
/// in a collapsible "Thinking" block (an empty one isn't shown).
pub fn agent_reasoning_message(message_id: &str, text: &str, request_id: &str) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::AgentReasoning(
            api::message::AgentReasoning {
                reasoning: text.to_string(),
                finished_duration: None,
            },
        )),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// A tool-call message the client will execute natively.
pub fn tool_call_message(
    message_id: &str,
    tool_call_id: &str,
    tool: api::message::tool_call::Tool,
    request_id: &str,
) -> api::Message {
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::ToolCall(api::message::ToolCall {
            tool_call_id: tool_call_id.to_string(),
            tool: Some(tool),
        })),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// A tool-call result, as a task message. The client keeps a tool call's
/// result in its history only when the server adds it to the task (as Warp's
/// own server does); without it, later requests replay the call with no
/// result, which OpenAI-compatible and Anthropic backends reject.
///
/// It carries this request's id and a timestamp like every other message the
/// engine adds: a restored conversation splits exchanges on the request id.
/// And the terminal's working directory when the result came back, if known:
/// with the directories saved with user turns, the client knows every
/// directory the conversation has been in, and keeps offering their MCP
/// servers (#122). `shell` is the one it came back to, when the result says it
/// moved to another host (`request_parse::ParsedHistory::moved_to_shell`).
pub fn tool_call_result_message(
    message_id: &str,
    result: &api::request::input::ToolCallResult,
    directory: Option<&str>,
    shell: Option<api::input_context::Shell>,
    request_id: &str,
) -> api::Message {
    let context = (directory.is_some() || shell.is_some()).then(|| api::InputContext {
        directory: directory.map(|pwd| api::input_context::Directory {
            pwd: pwd.to_string(),
            ..Default::default()
        }),
        shell,
        ..Default::default()
    });
    api::Message {
        id: message_id.to_string(),
        message: Some(api::message::Message::ToolCallResult(
            api::message::ToolCallResult {
                tool_call_id: result.tool_call_id.clone(),
                result: result.result.as_ref().map(history_result),
                context,
            },
        )),
        request_id: request_id.to_string(),
        timestamp: Some(now_timestamp()),
        ..Default::default()
    }
}

/// The same result in the history message's type: both oneofs wrap the same
/// result messages, under (almost) the same variant names.
// `FileGlob` is deprecated in favour of `FileGlobV2`, but is still carried over.
#[allow(deprecated)]
fn history_result(
    result: &api::request::input::tool_call_result::Result,
) -> api::message::tool_call_result::Result {
    use api::message::tool_call_result::Result as Out;
    use api::request::input::tool_call_result::Result as In;
    match result {
        In::RunShellCommand(r) => Out::RunShellCommand(r.clone()),
        In::ReadFiles(r) => Out::ReadFiles(r.clone()),
        In::SearchCodebase(r) => Out::SearchCodebase(r.clone()),
        In::ApplyFileDiffs(r) => Out::ApplyFileDiffs(r.clone()),
        In::SuggestPlan(r) => Out::SuggestPlan(r.clone()),
        In::SuggestCreatePlan(r) => Out::SuggestCreatePlan(*r),
        In::Grep(r) => Out::Grep(r.clone()),
        In::FileGlob(r) => Out::FileGlob(r.clone()),
        In::ReadMcpResource(r) => Out::ReadMcpResource(r.clone()),
        In::CallMcpTool(r) => Out::CallMcpTool(r.clone()),
        In::WriteToLongRunningShellCommand(r) => Out::WriteToLongRunningShellCommand(r.clone()),
        In::SuggestNewConversation(r) => Out::SuggestNewConversation(r.clone()),
        In::FileGlobV2(r) => Out::FileGlobV2(r.clone()),
        In::SuggestPrompt(r) => Out::SuggestPrompt(*r),
        In::OpenCodeReview(r) => Out::OpenCodeReview(*r),
        In::InitProject(r) => Out::InitProject(*r),
        In::ReadDocuments(r) => Out::ReadDocuments(r.clone()),
        In::EditDocuments(r) => Out::EditDocuments(r.clone()),
        In::CreateDocuments(r) => Out::CreateDocuments(r.clone()),
        In::ReadShellCommandOutput(r) => Out::ReadShellCommandOutput(r.clone()),
        In::UseComputer(r) => Out::UseComputer(r.clone()),
        In::InsertReviewComments(r) => Out::InsertReviewComments(r.clone()),
        In::RequestComputerUse(r) => Out::RequestComputerUseResult(r.clone()),
        In::ReadSkill(r) => Out::ReadSkill(r.clone()),
        In::FetchConversation(r) => Out::FetchConversation(r.clone()),
        In::StartAgent(r) => Out::StartAgent(r.clone()),
        In::SendMessageToAgent(r) => Out::SendMessageToAgent(r.clone()),
        In::TransferShellCommandControlToUser(r) => {
            Out::TransferShellCommandControlToUser(r.clone())
        }
        In::AskUserQuestion(r) => Out::AskUserQuestion(r.clone()),
        In::StartAgentV2(r) => Out::StartAgentV2(r.clone()),
        In::UploadFileArtifact(r) => Out::UploadFileArtifact(r.clone()),
        In::RunAgentsResult(r) => Out::RunAgentsResult(r.clone()),
        In::WaitForEvents(r) => Out::WaitForEvents(*r),
    }
}
