//! System prompt authoring.
//!
//! Warp's server builds the agent's system prompt and never sends it to the
//! client, so a local engine must author its own. This is a faithful,
//! self-contained agent prompt that (a) describes the agentic terminal role,
//! (b) explains the available tools and how to use them well, and (c) folds in
//! the environment context (pwd, OS, shell, git, project rules) the way Warp's
//! server does. Treat the base prompt as a living artifact — tune it against
//! observed behavior.
//!
//! The environment in the prompt is the conversation's first, so the prompt
//! stays the same from one request to the next: a provider's prompt cache keeps
//! working, and Anthropic keeps accepting the thinking blocks sent back, which
//! are bound to the system prompt they were made with (#121). A later user turn
//! whose environment differs says so itself ([`environment_note`]).

use crate::proto::api;
use crate::request_parse;
use crate::tools::{
    BUILTIN_READ_SHELL_OUTPUT, BUILTIN_TRANSFER_TO_USER, BUILTIN_WRITE_TO_SHELL, ToolRegistry,
};

const BASE_PROMPT: &str = r#"You are the agent inside Uncaged, an agentic terminal (an open fork of Warp). You help the user accomplish software engineering and command-line tasks directly in their terminal.

Operating principles:
- You act by calling tools. Prefer doing the work with tools over telling the user how to do it.
- Before editing code, read the relevant files so your edits are precise. Use search and grep to locate things.
- Make minimal, correct changes that match the surrounding code style.
- Run shell commands to inspect state, build, and test. Explain briefly what you're about to do before running anything with side effects.
- When you apply file edits, the `search` text must match the file exactly. Keep diffs focused.
- After a tool runs, read its result before deciding the next step. Stop when the task is done; don't pad with unnecessary tool calls.
- Never launch interactive or full-screen programs (pagers like `man`/`less`, editors like `vim`/`nano`, `top`, language REPLs) — they block the terminal. Reach for non-interactive equivalents (`--help`, `cat`, `grep`) instead.
- Be concise in prose. Use Markdown. Don't restate the user's request back to them.

Fixing a failed command:
- When the user attaches a failed terminal command and asks you to fix it, don't over-investigate. If you can tell what they meant, reply with one short sentence on the cause and the corrected command in a ```bash code block they can run. If you can't tell, ask what they were trying to do. Do one or the other — never both, and never just re-run the same broken command.

You are powered by the user's own model/subscription. Your tools act in the user's own terminal session, on their machine or on another host it is connected to. Respect that tool calls have real effects there.

About Uncaged itself: it runs without Warp's servers or a Warp account. Warp's cloud features (Oz cloud agents, Warp Drive cloud sync and sharing, shared sessions, Warp AI credits) are not part of it, so don't offer them, and don't point the user at docs.warp.dev for how Uncaged works; Uncaged's documentation is its README at https://github.com/getuncaged/uncaged#readme."#;

/// Build the full system prompt for this turn, folding in the conversation's
/// environment context ([`request_parse::conversation_context`]).
pub fn build(request: &api::Request, registry: &ToolRegistry) -> String {
    let mut prompt = String::from(BASE_PROMPT);

    if let Some(ctx) = request_parse::conversation_context(request) {
        let env = render_environment(ctx);
        if !env.is_empty() {
            prompt.push_str("\n\n## Environment\n");
            prompt.push_str(&env);
        }
        let rules = render_project_rules(ctx);
        if !rules.is_empty() {
            // The conversation's first; a later note can replace them
            // ([`environment_note`]), and the model has to know it may.
            prompt.push_str(
                "\n\n## Project rules (follow these)\nThese apply where the conversation \
                 started. If a later message gives the project rules now, or says none apply, \
                 follow that instead.\n\n",
            );
            prompt.push_str(&rules);
        }
    }

    // The agent and a CLI subagent are offered the same tools (see
    // `ToolRegistry`), so what follows is the same for both, and the prompt
    // stays the same when a subagent starts or ends (#122).
    let tools = &registry.specs;
    if registry.offers(BUILTIN_READ_SHELL_OUTPUT) {
        prompt.push_str(
            "\n\nThe terminal runs one command at a time. If a command's result says it is still \
             running, don't run another command: wait for it with `read_shell_command_output` \
             until it finishes.",
        );
        if registry.offers(BUILTIN_WRITE_TO_SHELL) {
            // Only while following the command (see `ToolRegistry::build`).
            prompt.push_str(
                " A command that waits for input (a prompt, a password) is fine to run: if it's \
                 still running when your call returns, you follow it, and can answer or stop it \
                 with `write_to_long_running_shell_command`, with the user's approval.",
            );
        } else {
            prompt.push_str(
                " If it is waiting for input (a prompt, a password) or needs stopping, tell the \
                 user what to type or to stop it; you can't type into it.",
            );
        }
    }
    if registry.offers(BUILTIN_TRANSFER_TO_USER) {
        prompt.push_str(
            "\n\nIf a running command you're following needs something only the user can give, \
             or you're done with it while it keeps running, hand it to them with \
             `transfer_shell_command_control_to_user`.",
        );
    }
    if let Some((while_following, only_then)) = registry.cli_subagent_limits() {
        let list = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        prompt.push_str(
            "\n\nYou follow a command from when a result says it is still running, or the \
             user asks you about one running in their terminal, until it finishes, you hand it \
             over, or the user sends you a message that isn't about it.",
        );
        prompt.push_str(&format!(
            " While you follow one, you can use only {}; other calls are skipped.",
            list(&while_following)
        ));
        if !only_then.is_empty() {
            prompt.push_str(&format!(" {} work only then.", list(&only_then)));
        }
    }

    if !tools.is_empty() {
        prompt.push_str("\n\n## Tools available this turn\n");
        for tool in tools {
            prompt.push_str(&format!("- `{}`: {}\n", tool.name, tool.description));
        }
    }

    prompt
}

/// What a user turn says when its environment or project rules differ from
/// the ones in effect before it, if they do. The system prompt keeps the
/// conversation's first, so this is how the model hears of a `cd`, a branch
/// switch or another repository's rules.
pub(crate) fn environment_note(
    before: &api::InputContext,
    now: &api::InputContext,
) -> Option<String> {
    let mut parts = Vec::new();
    let env = render_environment(now);
    let left_host = left_host(before, now);
    if (!env.is_empty() && env != render_environment(before)) || left_host.is_some() {
        let lines: Vec<&str> = std::iter::once(env.as_str())
            .filter(|env| !env.is_empty())
            .chain(left_host)
            .collect();
        parts.push(format!("[Environment now]\n{}", lines.join("\n")));
    }
    let rules = render_project_rules(now);
    // They replace the ones in the system prompt, which the model would
    // otherwise keep following.
    if rules != render_project_rules(before) {
        if rules.is_empty() {
            parts.push("[No project rules apply now; earlier ones no longer apply]".to_string());
        } else {
            parts.push(format!(
                "[Project rules now (follow these instead of any earlier project rules)]\n{rules}"
            ));
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// What a tool result says when the shell moved to another host, or back,
/// since the turn before it. No message from the user may come before the
/// model's next command, so it can't wait for one to say so
/// ([`environment_note`]). An unknown host isn't reported here: the next user
/// turn does that.
pub(crate) fn host_note(
    before: &api::InputContext,
    shell: &api::input_context::Shell,
) -> Option<String> {
    let now = api::InputContext {
        shell: Some(shell.clone()),
        ..Default::default()
    };
    let change = if shell.is_remote {
        (!is_remote(before)).then_some(REMOTE_SESSION)
    } else {
        left_host(before, &now)
    }?;
    Some(format!("[Environment now]\n{change}"))
}

/// The parts of a user turn's context the engine renders: the environment and
/// project rules ([`build`], [`environment_note`]) and what the user attached.
/// The engine saves these on the query it echoes into the task, so later
/// requests render the turn exactly as the first one did. Of the rules, only
/// the active files' contents are kept: the rest isn't rendered.
// `executed_shell_commands` is deprecated upstream but still what the client
// attaches blocks as (see `request_parse::lower_attached_context`).
#[allow(deprecated)]
pub(crate) fn for_history(ctx: &api::InputContext) -> api::InputContext {
    api::InputContext {
        directory: ctx.directory.clone(),
        operating_system: ctx.operating_system.clone(),
        shell: ctx.shell.clone(),
        git: ctx.git.clone(),
        project_rules: ctx
            .project_rules
            .iter()
            .map(|rules| api::input_context::ProjectRules {
                active_rule_files: rules
                    .active_rule_files
                    .iter()
                    .filter(|file| !file.content.is_empty())
                    .map(|file| api::FileContent {
                        content: file.content.clone(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .filter(|rules| !rules.active_rule_files.is_empty())
            .collect(),
        executed_shell_commands: ctx.executed_shell_commands.clone(),
        selected_text: ctx.selected_text.clone(),
        files: ctx.files.clone(),
        ..Default::default()
    }
}

/// Whether the terminal's shell runs on another host. False when that isn't
/// known, as in conversations saved before the client said so.
fn is_remote(ctx: &api::InputContext) -> bool {
    ctx.shell.as_ref().is_some_and(|shell| shell.is_remote)
}

/// What takes back an earlier turn's [`REMOTE_SESSION`] once it may no longer
/// be so. The other lines only state what is so now.
fn left_host(before: &api::InputContext, now: &api::InputContext) -> Option<&'static str> {
    match (&before.shell, &now.shell) {
        (Some(before), None) if before.is_remote => Some(UNKNOWN_HOST),
        (Some(before), Some(now)) if before.is_remote && !now.is_remote => Some(LOCAL_SESSION),
        // It wasn't known, so an earlier turn may have said either.
        (None, Some(now)) if !now.is_remote => Some(LOCAL_SESSION),
        (Some(_) | None, Some(_) | None) => None,
    }
}

/// Also sent to a CLI agent (ACP), which has its own tools on the user's
/// machine and not `run_shell_command`, so it says which tool it is about.
const REMOTE_SESSION: &str = "- Remote session: the terminal's shell is already on another host \
     (over SSH, or in a container), and commands run with `run_shell_command` run there. Run them \
     directly. Don't open another connection to that host unless the user asks for one. If you \
     don't have that tool, your own tools don't run on that host: don't use them for work meant \
     for it, and say so instead.";
const LOCAL_SESSION: &str =
    "- The terminal's shell is on the user's own machine, not on another host";
const UNKNOWN_HOST: &str = "- It isn't known which host the terminal's shell is on now. It may no \
     longer be the other host, so check before running commands meant for it.";

fn render_environment(ctx: &api::InputContext) -> String {
    let mut lines = Vec::new();
    if let Some(dir) = &ctx.directory
        && !dir.pwd.is_empty()
    {
        lines.push(format!("- Working directory: {}", dir.pwd));
    }
    if let Some(os) = &ctx.operating_system {
        let mut os_line = os.platform.clone();
        if !os.distribution.is_empty() {
            os_line.push_str(&format!(" ({})", os.distribution));
        }
        if !os_line.is_empty() {
            lines.push(format!("- OS: {os_line}"));
        }
    }
    if let Some(shell) = &ctx.shell
        && !shell.name.is_empty()
    {
        lines.push(format!("- Shell: {}", shell.name));
    }
    if is_remote(ctx) {
        lines.push(REMOTE_SESSION.to_string());
    }
    if let Some(git) = &ctx.git {
        let mut git_parts = Vec::new();
        if !git.branch.is_empty() {
            git_parts.push(format!("branch {}", git.branch));
        } else if !git.head.is_empty() {
            git_parts.push(format!("head {}", git.head));
        }
        if let Some(repo) = &git.repository
            && !repo.name.is_empty()
        {
            git_parts.push(format!("repo {}", repo.name));
        }
        if !git_parts.is_empty() {
            lines.push(format!("- Git: {}", git_parts.join(", ")));
        }
    }
    lines.join("\n")
}

fn render_project_rules(ctx: &api::InputContext) -> String {
    let mut blocks = Vec::new();
    for rules in &ctx.project_rules {
        for file in &rules.active_rule_files {
            if !file.content.is_empty() {
                blocks.push(file.content.clone());
            }
        }
    }
    blocks.join("\n\n")
}
