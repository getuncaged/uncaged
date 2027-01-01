//! Turn orchestration: parse the request, run the configured provider, and
//! sequence the `ResponseEvent`s Warp's Agent Mode expects.
//!
//! The engine is per-turn and stateless: Warp's client owns the cross-turn tool
//! loop, so each call here is "take a request, stream one assistant turn (text
//! plus tool calls), finish". When the client executes the tool calls it issues
//! a fresh request, which is just another call into here.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::{self, BoxStream};

use crate::config::UncagedConfig;
use crate::estimate::ContextEstimate;
use crate::model::{Conversation, NeutralMsg};
use crate::proto::api;
use crate::providers::ProviderEvent;
use crate::reasoning::Reasoning;
use crate::tools::{
    ANSWERED_WAIT_ID_PREFIX, BUILTIN_TRANSFER_TO_USER, CommandState, SKIPPED_WAIT_ID_PREFIX,
    SkippedCall, ToolRegistry, called_name_data, command_state, decode_input_result,
    is_passive_suggestion, transfer_to_user, wait_for,
};
use crate::{providers, request_parse, system_prompt, wire};

/// Output type matching the seam's expectation, minus the crate-specific error
/// (the seam maps `anyhow::Error` into its own `Error`).
pub type EngineStream = BoxStream<'static, Result<api::ResponseEvent, anyhow::Error>>;

/// Run a single Agent Mode turn against the configured local backend.
pub fn run_turn(
    config: &UncagedConfig,
    request: &api::Request,
    options: &crate::RunOptions,
) -> EngineStream {
    run_turn_with(request, |conversation_id, working_directory| {
        providers::build(
            config,
            conversation_id,
            working_directory,
            &options.sessions,
        )
    })
}

/// [`run_turn`] against the provider `build_provider` returns for the
/// conversation's id and working directory (so tests can supply their own).
pub(crate) fn run_turn_with(
    request: &api::Request,
    build_provider: impl FnOnce(&str, Option<&str>) -> Box<dyn providers::Provider>,
) -> EngineStream {
    let parsed = request_parse::parse(request);
    // A passive suggestion is a background request: it neither ends nor
    // joins a subagent following a command. Its reply would go to the root,
    // but the client reads only its calls and keeps none of it in the
    // conversation (`passive_suggestions/maa.rs`), so nothing it says stands
    // between a subagent's messages on later requests.
    let passive_suggestion = is_passive_suggestion(request);
    let subagents = if passive_suggestion {
        SubagentPlan::default()
    } else {
        plan_subagents(&parsed)
    };
    let registry = ToolRegistry::build(request, subagents.target.is_some());
    // Its calls are all a passive suggestion is for. Offered none (the client
    // sends one when only passive code diffs are on and no file can be read),
    // it can't make one, so the model isn't run.
    if passive_suggestion && registry.specs.is_empty() {
        let run_id = request_parse::new_id();
        let request_id = request_parse::new_id();
        return stream::iter([
            Ok(wire::init_event(
                &parsed.conversation_id,
                &request_id,
                &run_id,
            )),
            Ok(wire::finished_done(None)),
        ])
        .boxed();
    }
    let system = system_prompt::build(request, &registry);

    // Uncaged one-history: the user inputs of THIS turn, to echo into the task
    // so persisted tasks carry the full exchange (see wire::user_query_message).
    // The first keeps the context the turn was rendered with, so later
    // requests render it the same way (#121).
    let echo_queries: Vec<(request_parse::EchoedInput, Option<api::InputContext>)> = request
        .input
        .as_ref()
        .map(|input| {
            let context =
                request_parse::input_context(input).map(|ctx| system_prompt::for_history(&ctx));
            request_parse::echoed_inputs(input)
                .into_iter()
                .enumerate()
                .map(|(at, echoed)| (echoed, context.clone().filter(|_| at == 0)))
                .collect()
        })
        .unwrap_or_default();
    // A question about a command a subagent already follows keeps what the
    // model is told about the command with it, where later requests read it.
    let asked_command = match (&parsed.user_query, &subagents.target) {
        (
            Some(request_parse::UserQueryTarget::NewCliSubagent { brief, .. }),
            Some(SubagentTarget::Existing(_)),
        ) => Some(brief.clone()),
        _ => None,
    };

    let conversation = Conversation {
        system_prompt: system,
        messages: parsed.messages,
        tools: registry.specs.clone(),
        passive_suggestion,
    };

    let provider = build_provider(&parsed.conversation_id, parsed.working_directory.as_deref());
    let (tx, rx) = mpsc::unbounded();

    let target_task_id = parsed.target_task_id.clone();
    let conversation_id = parsed.conversation_id.clone();
    let call_tasks = parsed.call_tasks;
    let new_tool_results = parsed.new_tool_results;
    let moved_to_shell = parsed.moved_to_shell;
    let directory = parsed.working_directory.clone();

    tokio::spawn(async move {
        drive(
            provider,
            registry,
            conversation,
            conversation_id,
            target_task_id,
            TurnTasks {
                new_tool_results,
                moved_to_shell,
                directory,
                call_tasks,
                echo_queries,
                asked_command,
                subagents,
            },
            tx,
        )
        .await;
    });

    rx.boxed()
}

/// Which tasks a turn's messages go to.
struct TurnTasks {
    new_tool_results: Vec<api::request::input::ToolCallResult>,
    /// The shell saved with the last of them, if that result says it moved to
    /// another host or back.
    moved_to_shell: Option<api::input_context::Shell>,
    /// The terminal's working directory, saved with the results.
    directory: Option<String>,
    /// The task each tool call is in, by tool-call id.
    call_tasks: HashMap<String, String>,
    /// This turn's user inputs, echoed into the task the reply goes to, the
    /// first with the turn's context.
    echo_queries: Vec<(request_parse::EchoedInput, Option<api::InputContext>)>,
    /// The command the user asked about, saved with the first echoed query.
    asked_command: Option<String>,
    subagents: SubagentPlan,
}

/// What a turn does with CLI subagents. A command still running after the
/// client stops waiting is handed to a subagent, the way Warp's own server
/// does: the follow-up tool calls go in the subagent's subtask, and the client
/// shows them on the command's block, with the approval prompt for typing into
/// it.
#[derive(Debug, Default, PartialEq)]
struct SubagentPlan {
    /// Subagents to end, each with how its command ended, and what the model
    /// is told after its subtask, if anything: how a command that exited
    /// while the user had it ended, when no call is answered with it.
    close: Vec<(request_parse::CliSubtask, String, Option<String>)>,
    /// The subagent the reply goes to, if any.
    target: Option<SubagentTarget>,
    /// Whether the reply answers the user's message to that subagent (or the
    /// user just handed the command back), so text alone keeps following it.
    answers_user: bool,
    /// Whether this request only brings back the engine's wait after an
    /// answer, with the command still running: the command is handed over
    /// without running the model.
    answered_wait_returned: bool,
}

#[derive(Debug, PartialEq)]
enum SubagentTarget {
    Existing(request_parse::CliSubtask),
    /// A new subagent for a command, starting from `payload`.
    New {
        command_id: String,
        payload: String,
    },
}

fn plan_subagents(parsed: &request_parse::ParsedHistory) -> SubagentPlan {
    use request_parse::UserQueryTarget;

    // What this request's results say about the commands they're for.
    let mut running: Vec<String> = Vec::new();
    let mut ended: HashSet<String> = HashSet::new();
    let mut latest: HashMap<String, String> = HashMap::new();
    for result in &parsed.new_tool_results {
        let (command_id, is_running) = match command_state(result) {
            Some(CommandState::Running(id)) => (id, true),
            Some(CommandState::Ended(Some(id))) => (id, false),
            // The result doesn't say which command (it's gone): the call does
            // (a read or write names one, maybe not the one being followed),
            // or else the subagent it's in.
            Some(CommandState::Ended(None)) => {
                let call_id = &result.tool_call_id;
                let subagent_command = || {
                    let task_id = parsed.call_tasks.get(call_id)?;
                    parsed
                        .cli_subtasks
                        .iter()
                        .find(|subtask| subtask.task_id == *task_id)
                        .map(|subtask| &subtask.command_id)
                };
                match parsed.call_commands.get(call_id).or_else(subagent_command) {
                    Some(id) => (id.clone(), false),
                    None => continue,
                }
            }
            None => continue,
        };
        if command_id.is_empty() {
            continue;
        }
        running.retain(|id| *id != command_id);
        if is_running {
            ended.remove(&command_id);
            running.push(command_id.clone());
        } else {
            ended.insert(command_id.clone());
        }
        latest.insert(command_id, decode_input_result(result).content);
    }
    // Commands that exited while the user had them, with no call to answer.
    for (command_id, how) in &parsed.finished_commands {
        running.retain(|id| id != command_id);
        ended.insert(command_id.clone());
        latest.insert(command_id.clone(), how.clone());
    }

    // A message from the user to the agent takes the conversation back from
    // any subagent; otherwise a subagent lasts until its command ends.
    let to_agent = parsed.user_query == Some(UserQueryTarget::Agent);
    let mut plan = SubagentPlan::default();
    let mut kept = Vec::new();
    for subtask in &parsed.cli_subtasks {
        if ended.contains(&subtask.command_id) {
            let how = latest
                .get(&subtask.command_id)
                .map(String::as_str)
                .unwrap_or("The command finished.");
            let told = parsed
                .finished_commands
                .iter()
                .find(|(command_id, _)| *command_id == subtask.command_id)
                .map(|(_, how)| how.clone());
            plan.close
                .push((subtask.clone(), ended_subagent(subtask, how), told));
        } else if to_agent {
            // A short record: the command_id is enough to pick it up again.
            let how = format!(
                "Stopped following command {id} (it may still be running) when the user sent \
                 a new message.",
                id = subtask.command_id,
            );
            plan.close
                .push((subtask.clone(), ended_subagent(subtask, &how), None));
        } else {
            kept.push(subtask);
        }
    }
    let existing = |command_id: &str| {
        kept.iter()
            .rev()
            .find(|subtask| subtask.command_id == command_id)
            .map(|subtask| SubagentTarget::Existing((*subtask).clone()))
    };

    plan.target = match &parsed.user_query {
        Some(UserQueryTarget::Agent) => None,
        // The user asked about a command the agent isn't following yet.
        Some(UserQueryTarget::NewCliSubagent { command_id, brief }) => {
            Some(existing(command_id).unwrap_or_else(|| SubagentTarget::New {
                command_id: command_id.clone(),
                payload: brief.clone(),
            }))
        }
        // The user wrote to the subagent, or a command reported back.
        Some(UserQueryTarget::CliSubagent) | None => match running.last() {
            Some(command_id) => Some(existing(command_id).unwrap_or_else(|| SubagentTarget::New {
                command_id: command_id.clone(),
                payload: String::new(),
            })),
            // Nothing new about the command (the subagent used another tool):
            // keep going where the last subagent left off.
            None => kept
                .last()
                .map(|subtask| SubagentTarget::Existing((*subtask).clone())),
        },
    };
    // The user's message came with this request, or the subagent hasn't
    // answered it yet (it looked at the command first).
    // The user gave the command back while it runs (the client resumes the
    // conversation): a reply with nothing more to do keeps following it,
    // rather than handing it straight back.
    let handed_back = parsed.handed_back
        || parsed.new_tool_results.iter().any(|result| {
            use api::request::input::tool_call_result::Result as R;
            use api::transfer_shell_command_control_to_user_result::Result as T;
            matches!(&result.result, Some(R::TransferShellCommandControlToUser(transfer))
            if matches!(transfer.result, Some(T::LongRunningCommandSnapshot(_))))
        });
    plan.answers_user = match &plan.target {
        None => false,
        Some(SubagentTarget::Existing(subtask)) if subtask.awaiting_answer || handed_back => true,
        Some(SubagentTarget::Existing(_) | SubagentTarget::New { .. }) => matches!(
            parsed.user_query,
            Some(UserQueryTarget::CliSubagent | UserQueryTarget::NewCliSubagent { .. })
        ),
    };
    // A message from the user, or the command given back, starts the count of
    // skipped calls again: neither is in the subtask yet.
    let fresh_input = handed_back
        || matches!(
            parsed.user_query,
            Some(UserQueryTarget::CliSubagent | UserQueryTarget::NewCliSubagent { .. })
        );
    if let Some(SubagentTarget::Existing(subtask)) = &mut plan.target
        && fresh_input
    {
        subtask.waiting_after_skip = false;
    }
    // The wait the engine added after the subagent answered the user came
    // back, and the command is still running: there's nothing new for the
    // model, so the command is handed over without asking it. The client caps
    // that wait at two minutes, so asking would run the model again every
    // couple of minutes (and an ACP agent would get the output as a prompt).
    // The snapshot is marked preempted, but only the cap can end this wait
    // early: the client shows `Check now` only beside a countdown, and an
    // on-completion wait (`wait_for`) has none.
    plan.answered_wait_returned = !fresh_input
        && parsed.user_query.is_none()
        && match (&plan.target, parsed.new_tool_results.as_slice()) {
            (Some(SubagentTarget::Existing(subtask)), [result]) => {
                result.tool_call_id.starts_with(ANSWERED_WAIT_ID_PREFIX)
                    && matches!(command_state(result),
                        Some(CommandState::Running(id)) if id == subtask.command_id)
            }
            _ => false,
        };
    plan
}

/// How a subagent ended, after what was said in it: the client stops sending
/// its subtask, so this is all later requests have of it.
fn ended_subagent(subtask: &request_parse::CliSubtask, how: &str) -> String {
    if subtask.transcript.is_empty() {
        how.to_string()
    } else {
        format!(
            "While following command {id}:\n{transcript}\n\n{how}",
            id = subtask.command_id,
            transcript = subtask.transcript,
        )
    }
}

async fn drive(
    provider: Box<dyn providers::Provider>,
    registry: ToolRegistry,
    conversation: Conversation,
    conversation_id: String,
    root_task_id: Option<String>,
    turn: TurnTasks,
    tx: mpsc::UnboundedSender<Result<api::ResponseEvent, anyhow::Error>>,
) {
    let request_id = request_parse::new_id();
    let run_id = request_parse::new_id();
    let TurnTasks {
        new_tool_results,
        moved_to_shell,
        directory,
        call_tasks,
        echo_queries,
        mut asked_command,
        subagents,
    } = turn;

    // 1. Stream init.
    let _ = tx.unbounded_send(Ok(wire::init_event(&conversation_id, &request_id, &run_id)));

    // 2. Resolve the root task, creating one if needed.
    let root_task_id = match root_task_id {
        Some(id) => id,
        None => {
            let id = request_parse::new_id();
            let _ = tx.unbounded_send(Ok(wire::client_actions(vec![wire::create_task(&id)])));
            id
        }
    };

    // 2b. Record the tool results this request brought in the task, right after
    //     their tool calls, so later requests replay each call with its result.
    //     Sent in one batch with step 3, so a subagent whose command ended
    //     can't be left open by a stream cut off in between.
    let mut actions: Vec<_> = new_tool_results
        .iter()
        .enumerate()
        .map(|(at, result)| {
            let message_id = request_parse::new_id();
            let shell = moved_to_shell
                .clone()
                .filter(|_| at + 1 == new_tool_results.len());
            let task_id = call_tasks
                .get(&result.tool_call_id)
                .unwrap_or(&root_task_id);
            wire::add_message(
                task_id,
                wire::tool_call_result_message(
                    &message_id,
                    result,
                    directory.as_deref(),
                    shell,
                    &request_id,
                ),
            )
        })
        .collect();

    // 3. End subagents whose command is done (or that the user's message
    //    takes over from). Then hand a still-running command to a subagent.
    //    The reply goes to that subagent, or to the root, after the user's
    //    message.
    for (subtask, payload, told) in &subagents.close {
        let message_id = request_parse::new_id();
        let mut message = wire::subagent_result_message(
            &message_id,
            &subtask.call_id,
            payload,
            subtask.saved_context.as_deref().cloned(),
            &request_id,
        );
        // The model reads the subtask in place later, so what it was told
        // after it is kept to tell it there again (#122).
        if let Some(told) = told {
            message.server_message_data = request_parse::ended_note_data(told);
        }
        actions.push(wire::add_message(&root_task_id, message));
    }
    // The reply's task, and if it's a subagent's, the subagent call and the
    // command it follows.
    let answers_user = subagents.answers_user;
    let answered_wait_returned = subagents.answered_wait_returned;
    let (task_id, subagent) = match subagents.target {
        Some(SubagentTarget::Existing(subtask)) => (subtask.task_id.clone(), Some(subtask)),
        Some(SubagentTarget::New {
            command_id,
            payload,
        }) => {
            let subtask_id = request_parse::new_id();
            let message_id = request_parse::new_id();
            let call_id = request_parse::new_id();
            actions.push(wire::add_message(
                &root_task_id,
                wire::cli_subagent_call_message(
                    &message_id,
                    &call_id,
                    &subtask_id,
                    &command_id,
                    &payload,
                    &request_id,
                ),
            ));
            actions.push(wire::create_subtask(&subtask_id, &root_task_id));
            let subtask = request_parse::CliSubtask {
                task_id: subtask_id.clone(),
                command_id,
                call_id,
                transcript: String::new(),
                awaiting_answer: false,
                waiting_after_skip: false,
                saved_context: None,
            };
            (subtask_id, Some(subtask))
        }
        None => (root_task_id.clone(), None),
    };
    // A subagent's result keeps its subtask's first saved context, for a
    // request that doesn't have the subtask once it ends. A subtask with none
    // yet gets this turn's, echoed into it below, in case it ends this turn
    // too.
    let subagent = subagent.map(|mut subtask| {
        if subtask.saved_context.is_none() {
            subtask.saved_context = echo_queries
                .iter()
                .find_map(|(_, context)| context.clone())
                .map(Box::new);
        }
        subtask
    });
    // Echo this turn's user inputs into that task so the persisted proto
    // carries the full exchange (inputs never enter the task otherwise -- the
    // app's live exchange is in-memory only).
    for (echoed, context) in echo_queries {
        let message_id = request_parse::new_id();
        let message = match echoed {
            request_parse::EchoedInput::Query(query) => wire::user_query_message(
                &message_id,
                &query,
                context,
                asked_command.take().as_deref(),
                &request_id,
            ),
            request_parse::EchoedInput::System(kind) => {
                wire::system_query_message(&message_id, kind, context, &request_id)
            }
            request_parse::EchoedInput::Skill(invoked) => {
                wire::invoke_skill_message(&message_id, *invoked, context, &request_id)
            }
        };
        actions.push(wire::add_message(&task_id, message));
    }
    // 3b. The wait after an answer came back with the command still running
    //     (see `SubagentPlan::answered_wait_returned`): stop following it
    //     without running the model.
    if let Some(subtask) = subagent.as_ref().filter(|_| answered_wait_returned) {
        actions.push(stop_following(
            &registry,
            subtask,
            &root_task_id,
            STOPPED_FOLLOWING,
            &request_id,
        ));
        let _ = tx.unbounded_send(Ok(wire::client_actions(actions)));
        let _ = tx.unbounded_send(Ok(wire::finished_done(None)));
        return;
    }
    if !actions.is_empty() {
        let _ = tx.unbounded_send(Ok(wire::client_actions(actions)));
    }

    // 4. Stream the assistant turn.
    // The text message streaming now, if any. Text after a tool call or a
    // reasoning block starts a new one, so the task keeps the turn's parts in
    // the order the model produced them, and later requests send the turn back
    // as it was (#122).
    let mut open_text: Option<String> = None;
    let mut reply_text = String::new();
    let mut called_tool = false;
    let mut skipped_call = false;
    // Tool-call ids must be unique across the conversation: results are paired
    // with their calls by id, and some backends number calls per response, so
    // they reuse ids ("run_shell_command:1") from turn to turn.
    let mut tool_call_ids = used_tool_call_ids(&conversation);
    // The reasoning block streaming now, if any: its message and when it began.
    let mut open_reasoning: Option<(String, SystemTime)> = None;

    // How large the conversation is with this turn (#139). An agent that keeps
    // its own context, and a passive suggestion, which has its own prompt and
    // tools, say nothing about it.
    let mut estimate =
        (provider.sends_conversation() && !conversation.passive_suggestion).then(|| {
            let sends_back = provider.replay_filter();
            let estimate = ContextEstimate::of(&conversation, &sends_back);
            (estimate, sends_back)
        });
    let mut reported_input: Option<u32> = None;
    // Reasoning counts only once it's known whether it's sent back.
    let mut reasoning_text = String::new();

    let mut events = provider.stream(conversation);
    while let Some(event) = events.next().await {
        match event {
            ProviderEvent::ReasoningDelta(delta) => {
                if delta.is_empty() {
                    continue;
                }
                reasoning_text.push_str(&delta);
                let action = match &open_reasoning {
                    Some((message_id, _)) => wire::append_reasoning(&task_id, message_id, &delta),
                    None => {
                        open_text = None;
                        let message_id = request_parse::new_id();
                        let message =
                            wire::agent_reasoning_message(&message_id, &delta, &request_id);
                        open_reasoning = Some((message_id, SystemTime::now()));
                        wire::add_message(&task_id, message)
                    }
                };
                let _ = tx.unbounded_send(Ok(wire::client_actions(vec![action])));
            }
            ProviderEvent::ReasoningEnd(replay) => {
                let text = std::mem::take(&mut reasoning_text);
                if let Some((estimate, sends_back)) = &mut estimate
                    && let Some(replay) = &replay
                {
                    let block = Reasoning {
                        text,
                        replay: replay.clone(),
                    };
                    if sends_back(&block) {
                        estimate.add_reasoning(&block.text);
                    }
                }
                // A block with no text (omitted or redacted) still gets a
                // message: it carries what's needed to send the block back.
                let mut actions = Vec::new();
                let (message_id, started) = open_reasoning.take().unwrap_or_else(|| {
                    // Text after it is after it in the task too.
                    open_text = None;
                    let message_id = request_parse::new_id();
                    actions.push(wire::add_message(
                        &task_id,
                        wire::agent_reasoning_message(&message_id, "", &request_id),
                    ));
                    (message_id, SystemTime::now())
                });
                let server_data = replay
                    .map(|replay| replay.to_server_data())
                    .unwrap_or_default();
                actions.push(wire::finish_reasoning(
                    &task_id,
                    &message_id,
                    started.elapsed().unwrap_or_default(),
                    server_data,
                ));
                let _ = tx.unbounded_send(Ok(wire::client_actions(actions)));
            }
            ProviderEvent::TextDelta(delta) => {
                if delta.is_empty() {
                    continue;
                }
                reply_text.push_str(&delta);
                if let Some((estimate, _)) = &mut estimate {
                    estimate.add_reply(&delta);
                }
                let action = text_action(&mut open_text, &task_id, &delta, &request_id);
                let _ = tx.unbounded_send(Ok(wire::client_actions(vec![action])));
            }
            ProviderEvent::ToolCall { id, name, input } => {
                if let Some((estimate, _)) = &mut estimate {
                    estimate.add_call(&name, &input);
                }
                let tool = registry.encode(&name, &input);
                // A subagent's calls leave the history once it ends, so an id
                // reused from one could collide in the client; give them fresh
                // ones. A skipped call never reaches the client, and keeps the
                // model's id where it can: later requests replay it as made.
                let fresh_for_client = tool.is_some() && subagent.is_some();
                let id = if id.is_empty() || tool_call_ids.contains(&id) || fresh_for_client {
                    request_parse::new_id()
                } else {
                    id
                };
                tool_call_ids.insert(id.clone());
                match tool {
                    Some(tool) => {
                        called_tool = true;
                        open_text = None;
                        let is_mcp = matches!(tool, api::message::tool_call::Tool::CallMcpTool(_));
                        let message_id = request_parse::new_id();
                        let mut message =
                            wire::tool_call_message(&message_id, &id, tool, &request_id);
                        // The name the model called it by stays its name (see
                        // `McpToolNames`).
                        if is_mcp {
                            message.server_message_data = called_name_data(&name);
                        }
                        let _ =
                            tx.unbounded_send(Ok(wire::client_actions(vec![wire::add_message(
                                &task_id, message,
                            )])));
                    }
                    None => {
                        // Say so instead of dropping the call silently: otherwise the
                        // turn just ends and the agent looks stuck. The note is a
                        // message of its own that keeps the call: later requests
                        // replay the call where the model made it, with an error
                        // result, so the model hears why (see `SkippedCall`).
                        let why = match registry.unavailable_here(&name) {
                            Some(why) => {
                                tracing::warn!("uncaged: skipped a `{name}` call: {why}");
                                why
                            }
                            None => {
                                tracing::warn!(
                                    "uncaged: model called unknown tool `{name}` or gave it invalid \
                                 arguments, ignoring"
                                );
                                "that tool isn't available or its arguments were invalid"
                            }
                        };
                        let skipped = SkippedCall {
                            id,
                            name,
                            input,
                            why: why.to_string(),
                        };
                        let message_id = request_parse::new_id();
                        let mut message =
                            wire::agent_text_message(&message_id, &skipped.note(), &request_id);
                        message.server_message_data = skipped.to_server_data();
                        open_text = None;
                        let _ =
                            tx.unbounded_send(Ok(wire::client_actions(vec![wire::add_message(
                                &task_id, message,
                            )])));
                        skipped_call = true;
                    }
                }
            }
            ProviderEvent::Usage { input_tokens } => reported_input = Some(input_tokens),
            ProviderEvent::Done => break,
            ProviderEvent::CutOff(message) => {
                // The request itself went through, so its size is known.
                let usage = estimate.map(|(estimate, _)| estimate.usage(reported_input));
                let _ = tx.unbounded_send(Ok(wire::finished_error(message, usage)));
                return;
            }
            ProviderEvent::Error(message) => {
                let _ = tx.unbounded_send(Ok(wire::finished_error(message, None)));
                return;
            }
        }
    }

    // A reasoning block the provider never closed is shown as finished, but
    // can't be replayed.
    if let Some((message_id, started)) = open_reasoning {
        let _ = tx.unbounded_send(Ok(wire::client_actions(vec![wire::finish_reasoning(
            &task_id,
            &message_id,
            started.elapsed().unwrap_or_default(),
            String::new(),
        )])));
    }

    // 5. A subagent that stops without a next step would leave the command
    //    marked as followed, with nothing following it. If its call was
    //    skipped (the note says why), or it just answered the user, it goes
    //    back to waiting for the command. Otherwise, or after a second skip
    //    in a row (a wait can last two minutes, and the model would keep
    //    trying), hand the command to the user; failing that, end the
    //    subagent with what the model said.
    if let (Some(subtask), false) = (subagent, called_tool) {
        let answered = !reply_text.trim().is_empty();
        let reason = match reply_text.trim() {
            "" => STOPPED_FOLLOWING,
            text => text,
        };
        let message_id = request_parse::new_id();
        let wait_after_skip = skipped_call && !subtask.waiting_after_skip;
        let action = if wait_after_skip || (answers_user && answered) {
            // The wait is marked, so the answer stands, or so a second skip
            // hands the command over.
            let prefix = if wait_after_skip {
                SKIPPED_WAIT_ID_PREFIX
            } else {
                ANSWERED_WAIT_ID_PREFIX
            };
            let tool_call_id = format!("{prefix}{}", request_parse::new_id());
            wire::add_message(
                &task_id,
                wire::tool_call_message(
                    &message_id,
                    &tool_call_id,
                    wait_for(&subtask.command_id),
                    &request_id,
                ),
            )
        } else {
            stop_following(&registry, &subtask, &root_task_id, reason, &request_id)
        };
        let _ = tx.unbounded_send(Ok(wire::client_actions(vec![action])));
    }

    // 6. Finish.
    let _ = tx.unbounded_send(Ok(wire::finished_done(
        estimate.map(|(estimate, _)| estimate.usage(reported_input)),
    )));
}

/// Adds `text` to the text message streaming now, or starts one.
fn text_action(
    open_text: &mut Option<String>,
    task_id: &str,
    text: &str,
    request_id: &str,
) -> api::ClientAction {
    match open_text {
        Some(message_id) => wire::append_text(task_id, message_id, text),
        None => {
            let message_id = request_parse::new_id();
            let action = wire::add_message(
                task_id,
                wire::agent_text_message(&message_id, text, request_id),
            );
            *open_text = Some(message_id);
            action
        }
    }
}

/// Stops a subagent following its command: hands the command to the user,
/// or, when the client doesn't offer that, ends the subagent with `reason`.
fn stop_following(
    registry: &ToolRegistry,
    subtask: &request_parse::CliSubtask,
    root_task_id: &str,
    reason: &str,
    request_id: &str,
) -> api::ClientAction {
    let message_id = request_parse::new_id();
    if registry.offers(BUILTIN_TRANSFER_TO_USER) {
        let tool_call_id = request_parse::new_id();
        wire::add_message(
            &subtask.task_id,
            wire::tool_call_message(
                &message_id,
                &tool_call_id,
                // Not `reason`: the card sits under the model's reply, which
                // would show twice.
                transfer_to_user(HANDED_OVER_REASON),
                request_id,
            ),
        )
    } else {
        wire::add_message(
            root_task_id,
            wire::subagent_result_message(
                &message_id,
                &subtask.call_id,
                &ended_subagent(subtask, reason),
                subtask.saved_context.as_deref().cloned(),
                request_id,
            ),
        )
    }
}

/// Why the engine hands a command to the user when the subagent stops
/// without a next step (shown on the hand-over card).
const HANDED_OVER_REASON: &str = "It's still running, and the agent is done with it.";

/// How a subagent ended when it stopped without saying anything.
const STOPPED_FOLLOWING: &str = "The agent stopped following this command.";

/// The ids of the tool calls already in `conversation`.
fn used_tool_call_ids(conversation: &Conversation) -> HashSet<String> {
    conversation
        .messages
        .iter()
        .filter_map(|message| match message {
            NeutralMsg::Assistant(turn) => Some(turn),
            NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => None,
        })
        .flat_map(|turn| turn.tool_uses())
        .map(|call| call.id.clone())
        .collect()
}
