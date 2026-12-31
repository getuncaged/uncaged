//! Lower a `uncaged_agent_api::Request` into the neutral conversation.
//!
//! History lives in `task_context.tasks[].messages`; the latest user turn and
//! freshly-executed tool results arrive in `input`. The two can overlap (the
//! just-typed query may already be in the task, tool results may not be yet),
//! so we dedupe by content/id to present each turn to the model exactly once.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::model::{Conversation, NeutralMsg, ToolResult, answer_tool_calls};
use crate::proto::api;
use crate::reasoning::ReasoningReplay;
use crate::system_prompt;
use crate::tools::{
    ANSWERED_WAIT_ID_PREFIX, McpToolNames, SKIPPED_WAIT_ID_PREFIX, SkippedCall,
    cli_subagent_as_tool_call, decode_history_result, decode_input_result, decode_tool_call_named,
    followed_command_id, output_tail, running_command_brief,
};

pub struct ParsedHistory {
    pub messages: Vec<NeutralMsg>,
    /// The conversation's root task, if one already exists.
    pub target_task_id: Option<String>,
    /// CLI subagents still following a command (their subtasks came with the
    /// request), oldest first.
    pub cli_subtasks: Vec<CliSubtask>,
    /// The task each tool call in the history is in, by tool-call id.
    pub call_tasks: HashMap<String, String>,
    /// The command each history call follows up on, by tool-call id.
    pub call_commands: HashMap<String, String>,
    /// Who the user's message is for, if they sent one (rather than only tool
    /// results).
    pub user_query: Option<UserQueryTarget>,
    /// Round-tripped to the client in `StreamInit`.
    pub conversation_id: String,
    /// The terminal's working directory when the user sent this turn, if known.
    pub working_directory: Option<String>,
    /// Tool results that arrived in `input` and aren't in the task history
    /// yet. The engine adds them to the task, so later requests replay each
    /// tool call with its result.
    pub new_tool_results: Vec<api::request::input::ToolCallResult>,
    /// The shell the last of them came back to, when it moved to another host
    /// or back and the result says so. Saved with the result, so later
    /// requests say the same.
    pub moved_to_shell: Option<api::input_context::Shell>,
    /// The user gave a running command back to the agent: the client resumed
    /// the conversation with the command's block attached, still running.
    pub handed_back: bool,
    /// Commands a resume says ended while the user had them, with no call in
    /// the subagent to answer: (command id, how it ended).
    pub finished_commands: Vec<(String, String)>,
}

pub fn parse(request: &api::Request) -> ParsedHistory {
    // Reuse Conversation's coalescing logic as a message builder.
    let mut builder = Conversation::default();

    let mut seen_result_ids: HashSet<String> = HashSet::new();
    let mut new_tool_results = Vec::new();
    let mcp_names = McpToolNames::from_request(request);

    // --- history ---
    // The client sends the root task and each CLI subagent's subtask, ended
    // ones included (#122), in no particular order. Walk from the root; a
    // subtask's messages stand where its subagent call is.
    let tasks: &[api::Task] = request
        .task_context
        .as_ref()
        .map(|context| context.tasks.as_slice())
        .unwrap_or_default();
    let root = tasks
        .iter()
        .find(|task| parent_task_id(task).is_empty())
        .or(tasks.first());
    let mut walk = TaskWalk {
        tasks: tasks.iter().map(|task| (task.id.as_str(), task)).collect(),
        lowered: HashSet::new(),
        builder: &mut builder,
        seen_result_ids: &mut seen_result_ids,
        mcp_names: &mcp_names,
        cli_subtasks: Vec::new(),
        call_tasks: HashMap::new(),
        call_commands: HashMap::new(),
        environment: conversation_context(request).cloned(),
        dropped_reasoning: 0,
        skipped_results: Vec::new(),
    };
    if let Some(root) = root {
        walk.lower_task(root);
    }
    // Defensive: a task the walk didn't reach still counts as history.
    for task in tasks {
        if !walk.lowered.contains(task.id.as_str()) {
            walk.lower_task(task);
        }
    }
    if walk.dropped_reasoning > 0 {
        tracing::warn!(
            count = walk.dropped_reasoning,
            "Skipped reasoning messages without replay data"
        );
    }
    let TaskWalk {
        cli_subtasks,
        call_tasks,
        call_commands,
        mut environment,
        skipped_results,
        ..
    } = walk;
    let target_task_id = root.map(|task| task.id.clone()).filter(|id| !id.is_empty());

    // --- the new input turn ---
    let user_query = request.input.as_ref().and_then(user_query_target);
    // The client resumes the conversation with a command's block attached when
    // the user gives the command back, or when it exits while the user has it.
    // It doesn't answer the subagent's pending call then: answer it here from
    // the block. A resume without the block (after an error, or the Resume
    // button) says nothing about the command.
    let mut handed_back = false;
    let mut finished_commands = Vec::new();
    if let Some(input) = request.input.as_ref().filter(|input| {
        matches!(
            input.r#type,
            Some(api::request::input::Type::ResumeConversation(_))
        )
    }) {
        #[allow(deprecated)] // Still what the client attaches a block as.
        let blocks = input
            .context
            .as_ref()
            .map(|context| context.executed_shell_commands.as_slice())
            .unwrap_or_default();
        for subtask in &cli_subtasks {
            let Some(block) = blocks
                .iter()
                .find(|block| block.command_id == subtask.command_id)
            else {
                continue;
            };
            handed_back |= block.finished_ts.is_none();
            match tasks
                .iter()
                .find(|task| task.id == subtask.task_id)
                .and_then(|task| resumed_result(task, block))
            {
                Some(result) => push_input_result(
                    &mut builder,
                    &result,
                    &mut seen_result_ids,
                    &mut new_tool_results,
                ),
                // Nothing to answer, but the subagent still ends with its
                // command, and the model hears how.
                None => {
                    if let Some(finished) = finished(block) {
                        let how = ended_text(block, finished);
                        builder.push_user(how.clone());
                        finished_commands.push((block.command_id.clone(), how));
                    }
                }
            }
        }
    }
    let mut moved_to_shell = None;
    if let Some(input) = &request.input {
        // What the model is told about the command the user asks about. Later
        // requests send it before the user's message (at a new subagent's
        // call, or with the query the engine saves), so this one does too.
        let brief = match &user_query {
            Some(UserQueryTarget::NewCliSubagent { brief, .. }) => brief.as_str(),
            Some(UserQueryTarget::Agent | UserQueryTarget::CliSubagent) | None => "",
        };
        lower_input(
            input,
            brief,
            &mut builder,
            &mut seen_result_ids,
            &mut new_tool_results,
            &mut environment,
        );
        // Anything else that is new says it with its own context, which the
        // engine saves ([`push_environment_note`]).
        if echoed_inputs(input).is_empty()
            && let Some(result) = new_tool_results.last()
            && let Some(shell) = input.context.as_ref().and_then(|ctx| ctx.shell.as_ref())
            && push_host_note(
                &mut builder,
                &result.tool_call_id,
                environment.as_mut(),
                shell,
            )
        {
            moved_to_shell = Some(shell.clone());
        }
    }

    let conversation_id = request
        .metadata
        .as_ref()
        .map(|m| m.conversation_id.clone())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(new_id);

    let working_directory = request
        .input
        .as_ref()
        .and_then(|input| input.context.as_ref())
        .and_then(|context| context.directory.as_ref())
        .map(|directory| directory.pwd.clone())
        .filter(|pwd| !pwd.is_empty());

    ParsedHistory {
        messages: answer_tool_calls(builder.messages, &skipped_results),
        target_task_id,
        cli_subtasks,
        call_tasks,
        call_commands,
        user_query,
        conversation_id,
        working_directory,
        new_tool_results,
        moved_to_shell,
        handed_back,
        finished_commands,
    }
}

/// A CLI subagent the engine handed a running command to: tool calls that
/// follow up on the command go in its subtask, where the client shows them on
/// the command's block.
#[derive(Clone, Debug, PartialEq)]
pub struct CliSubtask {
    pub task_id: String,
    pub command_id: String,
    /// The subagent call in the parent task; its result ends the subagent.
    pub call_id: String,
    /// What the user and the agent said in it, one line each. The client
    /// stops sending a subtask once it ends, so this goes in how it ended.
    pub transcript: String,
    /// Whether the user's latest message in it has no reply yet: the agent
    /// may look at the command first and answer on a later step.
    pub awaiting_answer: bool,
    /// Whether its latest step was the engine's wait after a skipped call,
    /// with no message from the user since: another skip hands it over.
    pub waiting_after_skip: bool,
    /// The first context saved in it, kept in how it ended: the system
    /// prompt's environment may come from it ([`conversation_context`]).
    pub saved_context: Option<Box<api::InputContext>>,
}

/// Who the user's message is for.
#[derive(Clone, Debug, PartialEq)]
pub enum UserQueryTarget {
    /// The agent: it takes the conversation back from any subagent.
    Agent,
    /// The subagent following the command: the client sends the message there
    /// while the agent is following the command the user is looking at.
    CliSubagent,
    /// A new subagent for a command the agent isn't following: the user asked
    /// about it while it runs. The client has started the subtask and waits for
    /// the server's to replace it.
    NewCliSubagent {
        command_id: String,
        /// What the model is told about the command: kept in a new
        /// subagent's call, or with the query when a subagent already follows
        /// it ([`running_command_data`]).
        brief: String,
    },
}

/// The context the conversation's system prompt is built from: the one the
/// engine saved with its first user query ([`echoed_queries`]), so the prompt
/// is the same on every request. "First" is in the order the history is
/// lowered ([`TaskWalk`]): a subtask's messages stand at its subagent call. A
/// conversation's first request has none in its history yet, and neither does
/// one from before #121: the new input's stands in.
pub(crate) fn conversation_context(request: &api::Request) -> Option<&api::InputContext> {
    let tasks: &[api::Task] = request
        .task_context
        .as_ref()
        .map(|context| context.tasks.as_slice())
        .unwrap_or_default();
    let root = tasks
        .iter()
        .find(|task| parent_task_id(task).is_empty())
        .or(tasks.first());
    let by_id: HashMap<&str, &api::Task> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let mut visited = HashSet::new();
    root.into_iter()
        .chain(tasks)
        .find_map(|task| first_saved_context(task, &by_id, &mut visited))
        .or_else(|| {
            request
                .input
                .as_ref()
                .and_then(|input| input.context.as_ref())
        })
}

/// The first context saved with a user query in `task`, walking into each
/// subtask at its subagent call as [`TaskWalk::lower_task`] does, or reading
/// it from an ended subagent's result.
fn first_saved_context<'a>(
    task: &'a api::Task,
    tasks: &HashMap<&str, &'a api::Task>,
    visited: &mut HashSet<&'a str>,
) -> Option<&'a api::InputContext> {
    use api::message::Message as M;
    if !visited.insert(task.id.as_str()) {
        return None;
    }
    task.messages
        .iter()
        .find_map(|message| match &message.message {
            Some(M::UserQuery(query)) => query.context.as_ref(),
            // A Clone repository or `/create-new-project` request can start
            // a conversation (#122).
            Some(M::SystemQuery(query)) if saved_by_engine(query) => query.context.as_ref(),
            // So can a skill run with `/skill-name`.
            Some(M::InvokeSkill(invoked)) => skill_context(invoked),
            Some(M::ToolCall(call)) => cli_subagent(call)
                .and_then(|subagent| tasks.get(subagent.task_id).copied())
                .and_then(|subtask| first_saved_context(subtask, tasks, visited)),
            // A subagent that has ended keeps its subtask's in how it ended,
            // for a request that doesn't have the subtask.
            Some(M::ToolCallResult(api::message::ToolCallResult {
                result: Some(api::message::tool_call_result::Result::Subagent(_)),
                context,
                ..
            })) => context.as_ref(),
            _ => None,
        })
}

/// A message in `input` the engine echoes into the task, so the persisted task
/// carries the full exchange (see `wire::user_query_message`) and later
/// requests render the turn from it as this one does (#121, #122).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EchoedInput {
    /// Something the user wrote.
    Query(String),
    /// An input the client sends in place of a message: a Clone repository
    /// or `/create-new-project` request, a resume, a request for a summary.
    /// Saved as the system query Warp's server saved it as, which the client
    /// restores as it showed it (or not at all).
    System(api::message::system_query::Type),
    /// A skill the user ran with `/skill-name`, and what they typed after it.
    /// Saved as the message the client restores it from.
    Skill(Box<api::message::InvokeSkill>),
}

/// The inputs the engine echoes into the task. The first keeps the input's
/// context.
pub(crate) fn echoed_inputs(input: &api::request::Input) -> Vec<EchoedInput> {
    use api::message::system_query::Type as S;
    use api::request::input::Type;
    use api::request::input::user_inputs::user_input::Input;
    match &input.r#type {
        Some(Type::UserInputs(user_inputs)) => user_inputs
            .inputs
            .iter()
            .filter_map(|item| {
                match &item.input {
                    Some(Input::UserQuery(uq)) => Some(uq),
                    // A message about a command running in the terminal.
                    Some(Input::CliAgentUserQuery(cli)) => cli.user_query.as_ref(),
                    Some(
                        Input::ToolCallResult(_)
                        | Input::MessagesReceivedFromAgents(_)
                        | Input::EventsFromAgents(_)
                        | Input::PassiveSuggestionResult(_)
                        | Input::OrchestrationConfigUpdate(_)
                        | Input::ConversationHandoff(_),
                    )
                    | None => None,
                }
                .filter(|uq| !uq.query.is_empty())
                .map(|uq| EchoedInput::Query(uq.query.clone()))
            })
            .collect(),
        Some(Type::CreateNewProject(project)) => vec![EchoedInput::System(S::CreateNewProject(
            api::message::CreateNewProject {
                query: project.query.clone(),
            },
        ))],
        Some(Type::CloneRepository(clone)) => vec![EchoedInput::System(S::CloneRepository(
            api::message::CloneRepository {
                url: clone.url.clone(),
            },
        ))],
        Some(Type::SummarizeConversation(summary)) => vec![EchoedInput::System(
            S::SummarizeConversation(api::message::SummarizeConversation {
                prompt: summary.prompt.clone(),
            }),
        )],
        // A resume says nothing itself; only what it attaches (the block of a
        // command handed back) needs keeping.
        Some(Type::ResumeConversation(_)) if input.context.is_some() => vec![EchoedInput::System(
            S::ResumeConversation(api::message::ResumeConversation {}),
        )],
        Some(Type::InvokeSkill(invoked)) => {
            vec![EchoedInput::Skill(Box::new(api::message::InvokeSkill {
                skill: invoked.skill.clone(),
                user_query: invoked
                    .user_query
                    .as_ref()
                    .map(|query| api::message::UserQuery {
                        query: query.query.clone(),
                        referenced_attachments: query.referenced_attachments.clone(),
                        ..Default::default()
                    }),
            }))]
        }
        // The rest carry no message to keep: tool results are recorded on
        // their own, and a passive suggestion's request isn't part of the
        // conversation.
        _ => Vec::new(),
    }
}

/// The key the `server_message_data` of a query the engine saves keeps what
/// the model was told about the command the user asked about under, when a
/// subagent already follows it (a new subagent keeps it in its call instead).
const RUNNING_COMMAND_KEY: &str = "uncaged_running_command_v1";

/// The `server_message_data` of a query about a command: `brief`, what the
/// model is told about it ([`RUNNING_COMMAND_KEY`]).
pub(crate) fn running_command_data(brief: &str) -> String {
    serde_json::json!({ RUNNING_COMMAND_KEY: brief }).to_string()
}

/// The brief saved with the query `message` ([`running_command_data`]), if
/// one is.
fn saved_command_brief(message: &api::Message) -> Option<String> {
    saved_text(message, RUNNING_COMMAND_KEY)
}

/// The key the `server_message_data` of a subagent's result keeps what the
/// model was told after its subtask when it ended, if anything: how a command
/// that exited while the user had it ended, with no call to answer with it.
/// Later requests tell the model it in the same place (#122).
const ENDED_NOTE_KEY: &str = "uncaged_subagent_ended_note_v1";

/// The `server_message_data` of a subagent's result: `note`, what the model
/// was told after its subtask when it ended ([`ENDED_NOTE_KEY`]).
pub(crate) fn ended_note_data(note: &str) -> String {
    serde_json::json!({ ENDED_NOTE_KEY: note }).to_string()
}

/// The text `message` saved under `key` in its `server_message_data`, if it
/// saved one.
fn saved_text(message: &api::Message, key: &str) -> Option<String> {
    if message.server_message_data.is_empty() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(&message.server_message_data).ok()?;
    Some(data.get(key)?.as_str()?.to_string())
}

fn parent_task_id(task: &api::Task) -> &str {
    task.dependencies
        .as_ref()
        .map(|dependencies| dependencies.parent_task_id.as_str())
        .unwrap_or_default()
}

/// A CLI subagent call: its subtask, command, and what it starts from.
struct CliSubagentCall<'a> {
    task_id: &'a str,
    command_id: &'a str,
    payload: &'a str,
}

fn cli_subagent(call: &api::message::ToolCall) -> Option<CliSubagentCall<'_>> {
    use api::message::tool_call::Tool;
    use api::message::tool_call::subagent::Metadata;
    match &call.tool {
        Some(Tool::Subagent(subagent)) => match &subagent.metadata {
            Some(Metadata::Cli(cli)) if !subagent.task_id.is_empty() => Some(CliSubagentCall {
                task_id: &subagent.task_id,
                command_id: &cli.command_id,
                payload: &subagent.payload,
            }),
            // Only a CLI subagent follows a command; the engine starts no others.
            Some(
                Metadata::Cli(_)
                | Metadata::Research(_)
                | Metadata::Advice(_)
                | Metadata::ComputerUse(_)
                | Metadata::Summarization(_)
                | Metadata::ConversationSearch(_)
                | Metadata::WarpDocumentationSearch(_),
            )
            | None => None,
        },
        // Every other tool (`Tool` has dozens of variants).
        _ => None,
    }
}

/// What the user and the agent said in `task`, one line each, after what the
/// user attached (a command asked about, a block handed back, a selection).
/// It goes in how the subagent ended, which is what the model sees of the
/// subtask in a request that doesn't have it (#122).
fn transcript(task: &api::Task) -> String {
    use api::message::Message as M;
    let mut lines = Vec::new();
    for message in &task.messages {
        match &message.message {
            Some(M::UserQuery(query)) => {
                let mut attached = Conversation::default();
                if let Some(brief) = saved_command_brief(message) {
                    attached.push_user(brief);
                }
                if let Some(ctx) = &query.context {
                    lower_attached_context(ctx, &mut attached);
                }
                lines.extend(attached_lines(attached));
                if !query.query.is_empty() {
                    lines.push(format!("User: {}", query.query));
                }
            }
            Some(M::SystemQuery(query)) if saved_by_engine(query) => {
                if let Some(ctx) = &query.context {
                    let mut attached = Conversation::default();
                    lower_attached_context(ctx, &mut attached);
                    lines.extend(attached_lines(attached));
                }
            }
            Some(M::InvokeSkill(invoked)) => {
                if let Some(ctx) = skill_context(invoked) {
                    let mut attached = Conversation::default();
                    lower_attached_context(ctx, &mut attached);
                    lines.extend(attached_lines(attached));
                }
                // The command as typed: the instructions would drown the rest.
                let name = skill_name(invoked);
                let query = skill_query(invoked);
                lines.push(format!("User: /{name} {query}").trim_end().to_string());
            }
            Some(M::AgentOutput(output)) if !output.text.trim().is_empty() => {
                lines.push(format!("You: {}", output.text.trim()));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

/// What the user attached, as transcript lines.
fn attached_lines(attached: Conversation) -> Option<String> {
    attached
        .messages
        .into_iter()
        .find_map(|message| match message {
            NeutralMsg::User(text) => Some(format!("User attached:\n{text}")),
            NeutralMsg::Assistant(_) | NeutralMsg::ToolResults(_) => None,
        })
}

/// Whether the user's latest message in `task` has no answer yet. The engine
/// marks the wait it adds after a step that answered (text, no tool call, and
/// finished), so that wait is the proof: text that went with a tool call ("I'll
/// check"), or a step cut off by an error, isn't the answer.
fn awaiting_answer(task: &api::Task) -> bool {
    use api::message::Message as M;
    let Some(asked) = task.messages.iter().rposition(
        |message| matches!(&message.message, Some(M::UserQuery(query)) if !query.query.is_empty()),
    ) else {
        return false;
    };
    !task.messages[asked + 1..].iter().any(|message| {
        matches!(&message.message, Some(M::ToolCall(call))
            if call.tool_call_id.starts_with(ANSWERED_WAIT_ID_PREFIX))
    })
}

/// Whether the latest step in `task`, since the user's latest message, is the
/// wait the engine added after a skipped call.
fn waiting_after_skip(task: &api::Task) -> bool {
    use api::message::Message as M;
    let latest = task
        .messages
        .iter()
        .rev()
        .find_map(|message| match &message.message {
            Some(M::ToolCall(call)) => Some(call.tool_call_id.starts_with(SKIPPED_WAIT_ID_PREFIX)),
            Some(M::UserQuery(query)) if !query.query.is_empty() => Some(false),
            _ => None,
        });
    latest.unwrap_or(false)
}

/// Walks the tasks a request carries, lowering their messages in order.
struct TaskWalk<'a, 'b> {
    tasks: HashMap<&'a str, &'a api::Task>,
    lowered: HashSet<&'a str>,
    builder: &'b mut Conversation,
    seen_result_ids: &'b mut HashSet<String>,
    /// The names MCP tools are offered under, for replaying their calls.
    mcp_names: &'b McpToolNames,
    cli_subtasks: Vec<CliSubtask>,
    call_tasks: HashMap<String, String>,
    call_commands: HashMap<String, String>,
    /// The environment and project rules in effect so far: the system
    /// prompt's, then each user turn's that changed them.
    environment: Option<api::InputContext>,
    dropped_reasoning: usize,
    /// The results of calls the engine skipped ([`SkippedCall`]).
    skipped_results: Vec<ToolResult>,
}

impl<'a> TaskWalk<'a, '_> {
    fn lower_task(&mut self, task: &'a api::Task) {
        use api::message::Message as M;
        use api::message::tool_call_result::Result as R;
        if !self.lowered.insert(task.id.as_str()) {
            return;
        }
        // The subagent calls this task has an answer for.
        let answered: HashSet<&str> = task
            .messages
            .iter()
            .filter_map(|message| match &message.message {
                Some(M::ToolCallResult(result)) => Some(result.tool_call_id.as_str()),
                _ => None,
            })
            .collect();
        // CLI subagent calls, and the command of those whose subtask the
        // request doesn't have.
        let mut cli_calls: HashMap<&str, Option<&str>> = HashMap::new();

        for message in &task.messages {
            match &message.message {
                // Reasoning goes back with the assistant turn that produced it, when
                // the engine recorded how to replay it (see `reasoning.rs`). Without
                // that (an unfinished block, or one from Warp's server) it can't be
                // sent back, so it's left out.
                Some(M::AgentReasoning(ar)) => {
                    if let Some(replay) =
                        ReasoningReplay::from_server_data(&message.server_message_data)
                    {
                        self.builder.push_reasoning(ar.reasoning.clone(), replay);
                    } else {
                        self.dropped_reasoning += 1;
                    }
                    continue;
                }
                Some(M::ToolCall(call)) => {
                    if let Some(subagent) = cli_subagent(call) {
                        let call_id = call.tool_call_id.as_str();
                        // What the subagent started from (the command the user
                        // asked about), whether it's still open or not.
                        if !subagent.payload.is_empty() {
                            self.builder.push_user(subagent.payload);
                        }
                        match self.tasks.get(subagent.task_id).copied() {
                            Some(subtask) => {
                                cli_calls.insert(call_id, None);
                                self.lower_task(subtask);
                                if !answered.contains(call_id) {
                                    self.cli_subtasks.push(CliSubtask {
                                        task_id: subagent.task_id.to_string(),
                                        command_id: subagent.command_id.to_string(),
                                        call_id: call_id.to_string(),
                                        transcript: transcript(subtask),
                                        awaiting_answer: awaiting_answer(subtask),
                                        waiting_after_skip: waiting_after_skip(subtask),
                                        saved_context: first_saved_context(
                                            subtask,
                                            &self.tasks,
                                            &mut HashSet::new(),
                                        )
                                        .cloned()
                                        .map(Box::new),
                                    });
                                }
                            }
                            None => {
                                cli_calls.insert(call_id, Some(subagent.command_id));
                            }
                        }
                        continue;
                    }
                    self.call_tasks
                        .insert(call.tool_call_id.clone(), task.id.clone());
                    if let Some(command_id) = followed_command_id(call) {
                        self.call_commands
                            .insert(call.tool_call_id.clone(), command_id.to_string());
                    }
                }
                Some(M::ToolCallResult(result)) => {
                    if let (Some(R::Subagent(subagent)), Some(missing)) =
                        (&result.result, cli_calls.get(result.tool_call_id.as_str()))
                    {
                        match missing {
                            // A subtask that came with the request was lowered
                            // in place, as the turns after it were made with
                            // it: then comes what the model was told when it
                            // ended, if anything (#122).
                            None => {
                                if let Some(note) = saved_text(message, ENDED_NOTE_KEY) {
                                    self.builder.push_user(note);
                                }
                            }
                            // One the request doesn't have shows as how it
                            // ended.
                            Some(command_id) => {
                                let (call, result) = cli_subagent_as_tool_call(
                                    &result.tool_call_id,
                                    command_id,
                                    &subagent.payload,
                                );
                                self.builder.push_tool_use(call);
                                self.seen_result_ids.insert(result.id.clone());
                                self.builder.push_tool_result(result);
                            }
                        }
                        continue;
                    }
                }
                _ => {}
            }
            lower_history_message(
                message,
                self.builder,
                self.seen_result_ids,
                self.mcp_names,
                &mut self.environment,
                &mut self.skipped_results,
            );
        }
    }
}

/// Who the user's message in `input` is for, if it has one.
// The deprecated `UserQuery` direct input form is still handled.
#[allow(deprecated)]
fn user_query_target(input: &api::request::Input) -> Option<UserQueryTarget> {
    use api::request::input::Type;
    use api::request::input::user_inputs::user_input::Input as I;
    let mut queries: Vec<&api::request::input::UserQuery> = Vec::new();
    match &input.r#type {
        Some(Type::UserInputs(user_inputs)) => {
            for item in &user_inputs.inputs {
                match &item.input {
                    Some(I::UserQuery(query)) => queries.push(query),
                    // The user asked about a command running in their terminal.
                    Some(I::CliAgentUserQuery(cli)) => {
                        let new_subagent = cli.running_command.as_ref().and_then(|running| {
                            let (command_id, brief) = running_command_brief(running)?;
                            Some(UserQueryTarget::NewCliSubagent { command_id, brief })
                        });
                        if new_subagent.is_some() {
                            return new_subagent;
                        }
                        queries.extend(&cli.user_query);
                    }
                    // Not a message from the user.
                    Some(
                        I::ToolCallResult(_)
                        | I::MessagesReceivedFromAgents(_)
                        | I::EventsFromAgents(_)
                        | I::PassiveSuggestionResult(_)
                        | I::OrchestrationConfigUpdate(_)
                        | I::ConversationHandoff(_),
                    )
                    | None => {}
                }
            }
        }
        Some(Type::UserQuery(query)) => queries.push(query),
        // Running a skill is a message to the agent, with or without more text.
        Some(Type::InvokeSkill(_)) => return Some(UserQueryTarget::Agent),
        // The other input types (a resume, passive suggestions, onboarding…)
        // carry no message from the user.
        _ => {}
    }
    queries.retain(|query| !query.query.is_empty());
    if queries.is_empty() {
        None
    } else if queries
        .iter()
        .any(|query| query.intended_agent() == api::AgentType::Cli)
    {
        Some(UserQueryTarget::CliSubagent)
    } else {
        Some(UserQueryTarget::Agent)
    }
}

fn lower_history_message(
    message: &api::Message,
    builder: &mut Conversation,
    seen_result_ids: &mut HashSet<String>,
    mcp_names: &McpToolNames,
    environment: &mut Option<api::InputContext>,
    skipped_results: &mut Vec<ToolResult>,
) {
    use api::message::Message as M;
    match &message.message {
        Some(M::UserQuery(uq)) => {
            // The command asked about goes first, as it did when new.
            if let Some(brief) = saved_command_brief(message) {
                builder.push_user(brief);
            }
            // The context the engine saved with the query: the turn says what
            // it said when it was new ([`lower_input`]), word for word.
            if let Some(ctx) = &uq.context {
                push_environment_note(builder, environment, ctx);
                lower_attached_context(ctx, builder);
            }
            // Deduplicated as the input was ([`lower_input`]).
            push_user_deduped(builder, &uq.query);
        }
        // An input the engine saved in place of a message ([`EchoedInput`]),
        // rendered as it was when new ([`lower_input`]).
        Some(M::SystemQuery(sq)) if saved_by_engine(sq) => {
            if let Some(ctx) = &sq.context {
                push_environment_note(builder, environment, ctx);
                lower_attached_context(ctx, builder);
            }
            if let Some(kind) = &sq.r#type {
                lower_system_query(kind, builder);
            }
        }
        Some(M::InvokeSkill(invoked)) => {
            if let Some(ctx) = skill_context(invoked) {
                push_environment_note(builder, environment, ctx);
                lower_attached_context(ctx, builder);
            }
            lower_skill(invoked, builder);
        }
        Some(M::AgentOutput(ao)) => {
            // A call the engine skipped goes back as the model made it.
            if let Some(skipped) = SkippedCall::from_server_data(&message.server_message_data) {
                let (call, result) = skipped.as_tool_call();
                builder.push_tool_use(call);
                skipped_results.push(result);
            } else if !ao.text.is_empty() {
                builder.push_assistant_text(ao.text.clone());
            }
        }
        Some(M::ToolCall(tc)) => builder.push_tool_use(decode_tool_call_named(tc, mcp_names)),
        Some(M::ToolCallResult(tr)) => {
            let result = decode_history_result(tr);
            let id = result.id.clone();
            seen_result_ids.insert(id.clone());
            builder.push_tool_result(result);
            // A subagent's result keeps its first context instead
            // ([`CliSubtask::saved_context`]).
            if !matches!(
                tr.result,
                Some(api::message::tool_call_result::Result::Subagent(_))
            ) && let Some(shell) = tr.context.as_ref().and_then(|ctx| ctx.shell.as_ref())
            {
                push_host_note(builder, &id, environment.as_mut(), shell);
            }
        }
        // Summaries, todos, server events, etc. are not replayed to the
        // model — they aren't part of the user-visible turn contract.
        _ => {}
    }
}

/// Lowers the new input turn. `brief` is what a new subagent starts from
/// ([`UserQueryTarget::NewCliSubagent`]), or empty.
// The deprecated `UserQuery` / `ToolCallResult` direct input forms are still
// handled for robustness against older request shapes; allow their use here.
#[allow(deprecated)]
fn lower_input(
    input: &api::request::Input,
    brief: &str,
    builder: &mut Conversation,
    seen_result_ids: &mut HashSet<String>,
    new_tool_results: &mut Vec<api::request::input::ToolCallResult>,
    environment: &mut Option<api::InputContext>,
) {
    // Attached context — terminal blocks the user pinned via "Attach as agent
    // context", plus any selected text or files — rides on `input.context`
    // alongside the environment bits (cwd/git/os/rules, which the system prompt
    // already folds in). Surface the *attachments* here so the model can actually
    // see them. `push_user` coalesces, so these merge with the query below into a
    // single user turn (keeps the backends' strict user/assistant alternation intact).
    //
    // Tool results go first, though: they answer the tool calls that end the
    // history, and backends need each result right after its call. A query
    // that brings in finished results can also carry attachments.
    use api::request::input::Type;
    use api::request::input::user_inputs::user_input::Input as I;
    if let Some(Type::UserInputs(user_inputs)) = &input.r#type {
        for item in &user_inputs.inputs {
            if let Some(I::ToolCallResult(tr)) = &item.input {
                push_input_result(builder, tr, seen_result_ids, new_tool_results);
            }
        }
    } else if let Some(Type::ToolCallResult(tr)) = &input.r#type {
        // Deprecated direct form, still handled defensively.
        push_input_result(builder, tr, seen_result_ids, new_tool_results);
    }

    // A question about a running command starts with what the model is told
    // about the command, where later requests send it (at the subagent call).
    if !brief.is_empty() {
        builder.push_user(brief);
    }

    if let Some(ctx) = input_context(input) {
        // Only a turn the engine echoes into the task keeps its context there,
        // so only such a turn hears of a changed environment: later requests
        // say the same from the history.
        if !echoed_inputs(input).is_empty() {
            push_environment_note(builder, environment, &ctx);
        }
        lower_attached_context(&ctx, builder);
    }

    match &input.r#type {
        Some(Type::UserInputs(user_inputs)) => {
            for item in &user_inputs.inputs {
                match &item.input {
                    Some(I::UserQuery(uq)) => push_user_deduped(builder, &uq.query),
                    // A message about a command running in the terminal. What
                    // it's told about the command went first, above.
                    Some(I::CliAgentUserQuery(cli)) => {
                        if let Some(uq) = &cli.user_query {
                            push_user_deduped(builder, &uq.query);
                        }
                    }
                    // Results went first, above; the rest aren't messages from the user.
                    Some(
                        I::ToolCallResult(_)
                        | I::MessagesReceivedFromAgents(_)
                        | I::EventsFromAgents(_)
                        | I::PassiveSuggestionResult(_)
                        | I::OrchestrationConfigUpdate(_)
                        | I::ConversationHandoff(_),
                    )
                    | None => {}
                }
            }
        }
        // Deprecated direct forms, still handled defensively. Results were
        // lowered above.
        Some(Type::UserQuery(uq)) => push_user_deduped(builder, &uq.query),
        Some(Type::ToolCallResult(_)) => {}
        // Hardcoded-prompt inputs: surface their user-visible text if present,
        // as later requests do from the system query the engine saves.
        Some(
            Type::CreateNewProject(_) | Type::CloneRepository(_) | Type::SummarizeConversation(_),
        ) => {
            for echoed in echoed_inputs(input) {
                if let EchoedInput::System(kind) = echoed {
                    lower_system_query(&kind, builder);
                }
            }
        }
        // A skill run with `/skill-name`, as later requests render it from the
        // message the engine saves.
        Some(Type::InvokeSkill(_)) => {
            for echoed in echoed_inputs(input) {
                if let EchoedInput::Skill(invoked) = echoed {
                    lower_skill(&invoked, builder);
                }
            }
        }
        // Passive follow-up suggestions: the client fires this after a shell
        // command (or agent response) completes and expects a `suggest_prompt`
        // tool call it can render as a chip. Turn the trigger into a directive
        // user message so the model calls that tool.
        Some(Type::GeneratePassiveSuggestions(passive)) => {
            lower_passive_suggestion(passive, builder)
        }
        _ => {}
    }
}

/// Whether `query` is of a kind the engine saves ([`echoed_inputs`]). Others,
/// from Warp's server (a hand-off's instructions, say), aren't rendered.
fn saved_by_engine(query: &api::message::SystemQuery) -> bool {
    use api::message::system_query::Type as S;
    match &query.r#type {
        Some(
            S::CreateNewProject(_)
            | S::CloneRepository(_)
            | S::SummarizeConversation(_)
            | S::ResumeConversation(_),
        ) => true,
        Some(
            S::AutoCodeDiff(_)
            | S::GeneratePassiveSuggestions(_)
            | S::FetchReviewComments(_)
            | S::HandoffRehydration(_),
        )
        | None => false,
    }
}

/// What a saved system query says to the model ([`EchoedInput::System`]).
fn lower_system_query(kind: &api::message::system_query::Type, builder: &mut Conversation) {
    use api::message::system_query::Type as S;
    match kind {
        S::CreateNewProject(project) => push_user_deduped(builder, &project.query),
        S::CloneRepository(clone) => push_user_deduped(builder, &clone.url),
        S::SummarizeConversation(summary) => {
            push_user_deduped(builder, "Summarize the conversation so far.");
            if !summary.prompt.is_empty() {
                push_user_deduped(builder, &summary.prompt);
            }
        }
        // A resume says nothing itself. The engine saves no other kind.
        S::ResumeConversation(_)
        | S::AutoCodeDiff(_)
        | S::GeneratePassiveSuggestions(_)
        | S::FetchReviewComments(_)
        | S::HandoffRehydration(_) => {}
    }
}

/// What a skill the user ran says to the model ([`EchoedInput::Skill`]): its
/// instructions, and what the user typed after its name. The client sends the
/// whole `SKILL.md`, so the model doesn't have to read it first; its path is
/// there for the files the skill refers to.
fn lower_skill(invoked: &api::message::InvokeSkill, builder: &mut Conversation) {
    let name = skill_name(invoked);
    let content = invoked
        .skill
        .as_ref()
        .and_then(|skill| skill.content.as_ref());
    let instructions = content.map_or("", |file| file.content.trim());
    let path = content.map_or("", |file| file.file_path.as_str());
    let mut text = format!("[The user ran the skill /{name}. Follow its instructions.]");
    if !path.is_empty() {
        text.push_str(&format!("\nSkill file: {path}"));
    }
    if !instructions.is_empty() {
        text.push_str(&format!("\n<skill>\n{instructions}\n</skill>"));
    }
    push_user_deduped(builder, &text);
    if let Some(query) = &invoked.user_query {
        lower_references(&query.referenced_attachments, builder);
        push_user_deduped(builder, &query.query);
    }
}

/// Keep the reference next to its value so the model can resolve inline tokens
/// such as `<block:42>`. Pending files need not occur in the typed text at all.
fn lower_references(references: &HashMap<String, api::Attachment>, builder: &mut Conversation) {
    use api::attachment::Value;
    use api::drive_object::ObjectPayload;

    // The wire map has no order. Replay must reproduce the same prompt.
    let mut entries: Vec<_> = references.iter().collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    for (key, attachment) in entries {
        let Some(value) = &attachment.value else {
            continue;
        };
        #[allow(deprecated)]
        let text = match value {
            Value::FilePathReference(file) => format!("File: {}", file.file_path),
            Value::PlainText(text) => text.clone(),
            Value::DocumentContent(doc) => doc.content.clone(),
            Value::ExecutedShellCommand(cmd) => format!("$ {}\n{}", cmd.command, cmd.output),
            Value::RunningShellCommand(cmd) => {
                let output = cmd.snapshot.as_ref().map_or("", |s| s.output.as_str());
                format!("$ {}\n{output}", cmd.command)
            }
            Value::DiffHunk(hunk) => format!("{}\n{}", hunk.file_path, hunk.diff_content),
            Value::DiffSet(set) => set
                .hunks
                .iter()
                .map(|hunk| format!("{}\n{}", hunk.file_path, hunk.diff_content))
                .collect::<Vec<_>>()
                .join("\n"),
            Value::DriveObject(object) => match &object.object_payload {
                Some(ObjectPayload::Workflow(w)) => {
                    format!("{}\n{}\n{}", w.name, w.description, w.command)
                }
                Some(ObjectPayload::Notebook(n)) => format!("{}\n{}", n.title, n.content),
                Some(ObjectPayload::GenericStringObject(s)) => s.payload.clone(),
                None => object.uid.clone(),
            },
        };
        if !text.is_empty() {
            push_user_deduped(builder, &format!("[Attachment {key}]\n{text}"));
        }
    }
}

fn skill_name(invoked: &api::message::InvokeSkill) -> &str {
    invoked
        .skill
        .as_ref()
        .and_then(|skill| skill.descriptor.as_ref())
        .map_or("", |descriptor| descriptor.name.as_str())
}

/// What the user typed after the skill's name, or empty.
fn skill_query(invoked: &api::message::InvokeSkill) -> &str {
    invoked
        .user_query
        .as_ref()
        .map_or("", |query| query.query.as_str())
}

/// The context the engine saved with a skill the user ran
/// (`wire::invoke_skill_message`).
fn skill_context(invoked: &api::message::InvokeSkill) -> Option<&api::InputContext> {
    invoked.user_query.as_ref()?.context.as_ref()
}

/// Turn a passive-suggestion trigger into a directive user message. We push a
/// plain user turn (rather than anything tool-specific) because the tool itself
/// is already advertised via `ToolRegistry`; the model just needs the context
/// plus an instruction to respond *only* by calling `suggest_prompt`.
fn lower_passive_suggestion(
    passive: &api::request::input::GeneratePassiveSuggestions,
    builder: &mut Conversation,
) {
    use api::request::input::generate_passive_suggestions::Trigger;
    match &passive.trigger {
        Some(Trigger::ShellCommandCompleted(scc)) => {
            let Some(cmd) = &scc.executed_shell_command else {
                return;
            };
            let directive = format!(
                "The user just ran a shell command in their terminal:\n\n\
                 $ {command}\n\
                 (exit code: {exit_code})\n\
                 {output}\n\n\
                 Suggest ONE helpful follow-up command by calling the `suggest_prompt` tool. \
                 If the command failed, suggest the corrected command. Keep the `label` short \
                 (2-4 words). Do NOT reply with prose — only call the tool. If nothing useful \
                 applies, do not call the tool.",
                command = cmd.command,
                exit_code = cmd.exit_code,
                output = cmd.output,
            );
            push_user_deduped(builder, &directive);
        }
        Some(Trigger::AgentResponseCompleted(_)) => {
            push_user_deduped(
                builder,
                "The agent just finished responding. Suggest ONE helpful next step by calling \
                 the `suggest_prompt` tool. Keep the `label` short. Do NOT reply with prose — \
                 only call the tool. If nothing useful applies, do not call the tool.",
            );
        }
        // The `FilesChanged` / `CommandRun` triggers are deprecated placeholders
        // (empty payloads); nothing actionable to prompt on.
        _ => {}
    }
}

/// Says so in the user turn when `ctx`'s environment or project rules differ
/// from those in effect so far ([`system_prompt::environment_note`]), and
/// makes `ctx`'s the ones in effect.
fn push_environment_note(
    builder: &mut Conversation,
    environment: &mut Option<api::InputContext>,
    ctx: &api::InputContext,
) {
    if let Some(note) = environment
        .as_ref()
        .and_then(|before| system_prompt::environment_note(before, ctx))
    {
        push_user_deduped(builder, &note);
    }
    *environment = Some(system_prompt::for_history(ctx));
}

/// Says so in the result of call `call_id` when `shell` is on another host
/// than the one in effect ([`system_prompt::host_note`]), and makes it the
/// one in effect. Returns whether it did. It goes in the result, not a user
/// turn after it, as a CLI agent is only sent the last message.
fn push_host_note(
    builder: &mut Conversation,
    call_id: &str,
    environment: Option<&mut api::InputContext>,
    shell: &api::input_context::Shell,
) -> bool {
    let Some(environment) = environment else {
        return false;
    };
    let Some(note) = system_prompt::host_note(environment, shell) else {
        return false;
    };
    let result = builder.messages.iter_mut().rev().find_map(|message| {
        let NeutralMsg::ToolResults(results) = message else {
            return None;
        };
        results.iter_mut().rev().find(|result| result.id == call_id)
    });
    let Some(result) = result else {
        return false;
    };
    if !result.content.is_empty() {
        result.content.push_str("\n\n");
    }
    result.content.push_str(&note);
    environment.shell = Some(shell.clone());
    true
}

/// The context `input` is rendered with, and saved with when the engine
/// echoes it into the task. A resume attaches the block of the command the
/// user handed back, which may still be running and can be long: like a
/// running command's result, it shows only the end of its output
/// ([`output_tail`]), which every later request repeats (#122).
// `executed_shell_commands` is deprecated upstream but still what the client
// attaches blocks as (see `lower_attached_context`).
#[allow(deprecated)]
pub(crate) fn input_context(input: &api::request::Input) -> Option<Cow<'_, api::InputContext>> {
    use api::request::input::Type;
    let context = input.context.as_ref()?;
    if !matches!(input.r#type, Some(Type::ResumeConversation(_))) {
        return Some(Cow::Borrowed(context));
    }
    let mut context = context.clone();
    for block in &mut context.executed_shell_commands {
        if let (shown, Some(cut)) = output_tail(&block.output) {
            block.output = format!("({cut})\n{shown}");
        }
    }
    Some(Cow::Owned(context))
}

/// Fold user-attached context (pinned terminal blocks, selected text, files)
/// from a context into the current user turn. Environment context
/// (directory/git/OS/project rules) is intentionally skipped — that belongs in
/// the system prompt (see `system_prompt.rs`), or a note when it changes
/// ([`push_environment_note`]).
fn lower_attached_context(ctx: &api::InputContext, builder: &mut Conversation) {
    // Deprecated upstream in favour of block references, but it is still what the Warp client
    // sends for "attach these commands", so the engine keeps reading it.
    #[allow(deprecated)]
    let executed_shell_commands = &ctx.executed_shell_commands;
    for cmd in executed_shell_commands {
        if cmd.command.is_empty() && cmd.output.is_empty() {
            continue;
        }
        let mut block = format!("[Attached terminal block]\n$ {}", cmd.command);
        if !cmd.output.is_empty() {
            block.push('\n');
            block.push_str(&cmd.output);
        }
        push_user_deduped(builder, &block);
    }
    for selected in &ctx.selected_text {
        if !selected.text.is_empty() {
            push_user_deduped(builder, &format!("[Attached selection]\n{}", selected.text));
        }
    }
    for file in &ctx.files {
        if let Some(content) = &file.content
            && !content.content.is_empty()
        {
            push_user_deduped(
                builder,
                &format!(
                    "[Attached file: {}]\n{}",
                    content.file_path, content.content
                ),
            );
        }
    }
}

fn push_input_result(
    builder: &mut Conversation,
    tr: &api::request::input::ToolCallResult,
    seen_result_ids: &mut HashSet<String>,
    new_tool_results: &mut Vec<api::request::input::ToolCallResult>,
) {
    let result = decode_input_result(tr);
    if seen_result_ids.contains(&result.id) {
        return;
    }
    seen_result_ids.insert(result.id.clone());
    // Record only a result that answers a call in the history. An orphan is
    // dropped by the pairing pass anyway, and recording it would keep it in
    // the task for good.
    let answers_a_call = builder.messages.iter().any(|message| match message {
        NeutralMsg::Assistant(turn) => turn.tool_uses().any(|u| u.id == result.id),
        NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => false,
    });
    builder.push_tool_result(result);
    if answers_a_call {
        new_tool_results.push(tr.clone());
    }
}

/// The result for the subtask's latest call, if it has none, from the block a
/// resume attached: a hand-over the user gave back while the command runs, or
/// a hand-over, read or write whose command exited while the user had it.
fn resumed_result(
    task: &api::Task,
    block: &api::ExecutedShellCommand,
) -> Option<api::request::input::ToolCallResult> {
    use api::message::Message as M;
    use api::message::tool_call::Tool;
    use api::request::input::tool_call_result::Result as R;
    let call = task
        .messages
        .iter()
        .rev()
        .find_map(|message| match &message.message {
            Some(M::ToolCall(call)) => Some(call),
            _ => None,
        })?;
    let answered = task.messages.iter().any(|message| {
        matches!(&message.message, Some(M::ToolCallResult(result))
            if result.tool_call_id == call.tool_call_id)
    });
    if answered {
        return None;
    }
    // A read or write of another command isn't this block's to answer.
    let follows_block = followed_command_id(call) == Some(block.command_id.as_str());
    let result = match (&call.tool, finished(block)) {
        (Some(Tool::TransferShellCommandControlToUser(_)), finished) => {
            use api::transfer_shell_command_control_to_user_result::Result as T;
            R::TransferShellCommandControlToUser(api::TransferShellCommandControlToUserResult {
                result: Some(match finished {
                    Some(finished) => T::CommandFinished(finished),
                    None => T::LongRunningCommandSnapshot(api::LongRunningShellCommandSnapshot {
                        command_id: block.command_id.clone(),
                        ..Default::default()
                    }),
                }),
            })
        }
        (Some(Tool::ReadShellCommandOutput(_)), Some(finished)) if follows_block => {
            use api::read_shell_command_output_result::Result as S;
            R::ReadShellCommandOutput(api::ReadShellCommandOutputResult {
                command: block.command.clone(),
                result: Some(S::CommandFinished(finished)),
            })
        }
        (Some(Tool::WriteToLongRunningShellCommand(_)), Some(finished)) if follows_block => {
            use api::write_to_long_running_shell_command_result::Result as S;
            R::WriteToLongRunningShellCommand(api::WriteToLongRunningShellCommandResult {
                result: Some(S::CommandFinished(finished)),
            })
        }
        // Still running and not a hand-over (the call was cancelled when the
        // user took over, and the model sees the command in the attached
        // block), or a call that isn't about this command.
        (Some(_) | None, _) => return None,
    };
    Some(api::request::input::ToolCallResult {
        tool_call_id: call.tool_call_id.clone(),
        result: Some(result),
    })
}

/// How a block a resume attached ended, if it has.
fn finished(block: &api::ExecutedShellCommand) -> Option<api::ShellCommandFinished> {
    block
        .finished_ts
        .is_some()
        .then(|| api::ShellCommandFinished {
            output: block.output.clone(),
            exit_code: block.exit_code,
            command_id: block.command_id.clone(),
            ..Default::default()
        })
}

/// What a subagent ends with when its command exited while the user had it.
fn ended_text(block: &api::ExecutedShellCommand, finished: api::ShellCommandFinished) -> String {
    use api::read_shell_command_output_result::Result as S;
    use api::request::input::tool_call_result::Result as R;
    let read = api::request::input::ToolCallResult {
        tool_call_id: String::new(),
        result: Some(R::ReadShellCommandOutput(
            api::ReadShellCommandOutputResult {
                command: block.command.clone(),
                result: Some(S::CommandFinished(finished)),
            },
        )),
    };
    format!(
        "The command finished while the user had it.\n{}",
        decode_input_result(&read).content
    )
}

/// Push a user message unless it exactly duplicates the last user message
/// already present (the just-typed query can appear in both task and input).
fn push_user_deduped(builder: &mut Conversation, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(NeutralMsg::User(last)) = builder.messages.last()
        && last == text
    {
        return;
    }
    builder.push_user(text.to_string());
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
