//! Lower a `uncaged_agent_api::Request` into the neutral conversation.
//!
//! History lives in `task_context.tasks[].messages`; the latest user turn and
//! freshly-executed tool results arrive in `input`. The two can overlap (the
//! just-typed query may already be in the task, tool results may not be yet),
//! so we dedupe by content/id to present each turn to the model exactly once.

use std::collections::HashSet;

use crate::model::{Conversation, NeutralMsg, answer_tool_calls};
use crate::proto::api;
use crate::reasoning::ReasoningReplay;
use crate::tools::{decode_history_result, decode_input_result, decode_tool_call};

pub struct ParsedHistory {
    pub messages: Vec<NeutralMsg>,
    /// The task to attach the assistant's reply to, if one already exists.
    pub target_task_id: Option<String>,
    /// Round-tripped to the client in `StreamInit`.
    pub conversation_id: String,
    /// The terminal's working directory when the user sent this turn, if known.
    pub working_directory: Option<String>,
    /// Tool results that arrived in `input` and aren't in the task history
    /// yet. The engine adds them to the task, so later requests replay each
    /// tool call with its result.
    pub new_tool_results: Vec<api::request::input::ToolCallResult>,
}

pub fn parse(request: &api::Request) -> ParsedHistory {
    // Reuse Conversation's coalescing logic as a message builder.
    let mut builder = Conversation {
        system_prompt: String::new(),
        messages: Vec::new(),
        tools: Vec::new(),
    };

    let mut seen_result_ids: HashSet<String> = HashSet::new();
    let mut target_task_id: Option<String> = None;
    let mut new_tool_results = Vec::new();

    // --- history ---
    if let Some(task_context) = &request.task_context {
        for task in &task_context.tasks {
            if !task.id.is_empty() {
                target_task_id = Some(task.id.clone());
            }
            for message in &task.messages {
                lower_history_message(message, &mut builder, &mut seen_result_ids);
            }
        }
    }

    // --- the new input turn ---
    if let Some(input) = &request.input {
        lower_input(
            input,
            &mut builder,
            &mut seen_result_ids,
            &mut new_tool_results,
        );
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
        messages: answer_tool_calls(builder.messages),
        target_task_id,
        conversation_id,
        working_directory,
        new_tool_results,
    }
}

fn lower_history_message(
    message: &api::Message,
    builder: &mut Conversation,
    seen_result_ids: &mut HashSet<String>,
) {
    use api::message::Message as M;
    match &message.message {
        Some(M::UserQuery(uq)) => builder.push_user(uq.query.clone()),
        Some(M::AgentOutput(ao)) => {
            if !ao.text.is_empty() {
                builder.push_assistant_text(ao.text.clone());
            }
        }
        Some(M::ToolCall(tc)) => builder.push_tool_use(decode_tool_call(tc)),
        Some(M::ToolCallResult(tr)) => {
            let result = decode_history_result(tr);
            seen_result_ids.insert(result.id.clone());
            builder.push_tool_result(result);
        }
        // Reasoning goes back with the assistant turn that produced it, when
        // the engine recorded how to replay it (see `reasoning.rs`). Without
        // that (an unfinished block, or one from Warp's server) it can't be
        // sent back, so it's left out.
        Some(M::AgentReasoning(ar)) => {
            if let Some(replay) = ReasoningReplay::from_server_data(&message.server_message_data) {
                builder.push_reasoning(ar.reasoning.clone(), replay);
            }
        }
        // Summaries, todos, server events, etc. are not replayed to the
        // model — they aren't part of the user-visible turn contract.
        _ => {}
    }
}

// The deprecated `UserQuery` / `ToolCallResult` direct input forms are still
// handled for robustness against older request shapes; allow their use here.
#[allow(deprecated)]
fn lower_input(
    input: &api::request::Input,
    builder: &mut Conversation,
    seen_result_ids: &mut HashSet<String>,
    new_tool_results: &mut Vec<api::request::input::ToolCallResult>,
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

    if let Some(ctx) = &input.context {
        lower_attached_context(ctx, builder);
    }

    match &input.r#type {
        Some(Type::UserInputs(user_inputs)) => {
            for item in &user_inputs.inputs {
                if let Some(I::UserQuery(uq)) = &item.input {
                    push_user_deduped(builder, &uq.query);
                }
            }
        }
        // Deprecated direct forms, still handled defensively. Results were
        // lowered above.
        Some(Type::UserQuery(uq)) => push_user_deduped(builder, &uq.query),
        Some(Type::ToolCallResult(_)) => {}
        // Hardcoded-prompt inputs: surface their user-visible text if present.
        Some(Type::CreateNewProject(p)) => push_user_deduped(builder, &p.query),
        Some(Type::CloneRepository(c)) => push_user_deduped(builder, &c.url),
        Some(Type::SummarizeConversation(s)) => {
            push_user_deduped(builder, "Summarize the conversation so far.");
            if !s.prompt.is_empty() {
                push_user_deduped(builder, &s.prompt);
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

/// Fold user-attached context (pinned terminal blocks, selected text, files)
/// from `input.context` into the current user turn. Environment context
/// (directory/git/OS/project rules) is intentionally skipped — that belongs in
/// the system prompt (see `system_prompt.rs`), not the message stream.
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
        NeutralMsg::Assistant { tool_uses, .. } => tool_uses.iter().any(|u| u.id == result.id),
        NeutralMsg::User(_) | NeutralMsg::ToolResults(_) => false,
    });
    builder.push_tool_result(result);
    if answers_a_call {
        new_tool_results.push(tr.clone());
    }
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
