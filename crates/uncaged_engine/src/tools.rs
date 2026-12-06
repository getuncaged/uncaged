//! Tool registry: the bridge between a provider's function-calling and Warp's
//! native, client-executed tools.
//!
//! Warp ships the *capabilities* (a `ToolType` enum) and executes tool calls
//! locally, but it does NOT send the model-facing JSON schemas — those live on
//! Warp's server. So this module authors a JSON Schema for each built-in tool,
//! encodes a model's `tool_use` into the corresponding Warp `ToolCall` proto
//! (which the client then runs in the user's PTY / filesystem), and decodes the
//! `ToolCallResult` the client sends back into text the model can read.
//!
//! MCP tools are the easy case: their real schemas *do* arrive in the request's
//! `mcp_context`, so we forward them verbatim and route calls to `CallMCPTool`.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::model::{ToolResult, ToolSpec, ToolUse};
use crate::proto::{api, json_to_struct, struct_to_json};

/// Built-in tools Uncaged knows how to schema + encode. Other `ToolType`s
/// the client advertises are simply not exposed to the model (the model can't
/// call what it can't see), which is safe.
const BUILTIN_RUN_SHELL: &str = "run_shell_command";
const BUILTIN_READ_FILES: &str = "read_files";
const BUILTIN_SEARCH_CODEBASE: &str = "search_codebase";
const BUILTIN_APPLY_DIFFS: &str = "apply_file_diffs";
const BUILTIN_GREP: &str = "grep";
const BUILTIN_FILE_GLOB: &str = "file_glob";
// Follow up on a command still running after the client stopped waiting for it
// (it reports a `LongRunningShellCommandSnapshot` with a `command_id`).
pub(crate) const BUILTIN_READ_SHELL_OUTPUT: &str = "read_shell_command_output";
const BUILTIN_WRITE_TO_SHELL: &str = "write_to_long_running_shell_command";
/// Hand a running command to the user (offered only while the agent follows
/// one, as a CLI subagent).
pub(crate) const BUILTIN_TRANSFER_TO_USER: &str = "transfer_shell_command_control_to_user";
/// The longest wait the client honours for one read.
const MAX_WAIT_SECONDS: f64 = 120.0;
// Not a PTY/filesystem tool: calling this emits a `SuggestPrompt` the client
// renders as a one-click chip (passive follow-up suggestions). See
// `request_parse::lower_passive_suggestion`.
const BUILTIN_SUGGEST_PROMPT: &str = "suggest_prompt";

/// Every built-in tool's name, offered this turn or not. An MCP tool is never
/// offered under one of these: its calls would run the built-in instead (#90).
const BUILTIN_NAMES: &[&str] = &[
    BUILTIN_RUN_SHELL,
    BUILTIN_READ_FILES,
    BUILTIN_SEARCH_CODEBASE,
    BUILTIN_APPLY_DIFFS,
    BUILTIN_GREP,
    BUILTIN_FILE_GLOB,
    BUILTIN_READ_SHELL_OUTPUT,
    BUILTIN_WRITE_TO_SHELL,
    BUILTIN_TRANSFER_TO_USER,
    BUILTIN_SUGGEST_PROMPT,
];

/// The longest tool name model APIs accept.
const MAX_TOOL_NAME_LEN: usize = 64;

struct McpToolRef {
    server_id: String,
    /// The tool's own name on its server, which may differ from the name it's
    /// offered under (see [`McpToolNames`]).
    name: String,
}

/// The names MCP tools are offered to the model under, keyed by (server id,
/// tool name) (#90, #93, #94).
///
/// - A tool keeps its own name when it's a valid tool name (letters, digits,
///   `_` and `-`, at most 64 characters), no other server has a tool by that
///   name, and it isn't a built-in tool's. These names are reserved first, so
///   an alias can never take one.
/// - Every other tool gets the alias `<server>__<tool>`, cleaned up the same
///   way. When two installations would get the same alias, or the alias is
///   already taken, each gets a suffix derived from its server id instead
///   (`jira__get_issue_3f9a1c`). None of them takes the bare alias, so an alias
///   never moves from one installation to another between turns, whatever
///   order the servers arrive in.
/// - A past call to a tool that's no longer offered (its server disconnected)
///   is replayed under a valid name that can't match a tool on offer.
///
/// Built from the request alone, so the registry and the history replay agree
/// on every name.
#[derive(Default)]
pub(crate) struct McpToolNames {
    names: HashMap<(String, String), String>,
    /// Every name in use this turn: the built-ins and the offered MCP tools.
    taken: HashSet<String>,
}

impl McpToolNames {
    pub(crate) fn from_request(request: &api::Request) -> Self {
        let mut taken: HashSet<String> =
            BUILTIN_NAMES.iter().map(|name| name.to_string()).collect();
        let Some(ctx) = request.mcp_context.as_ref() else {
            return Self {
                names: HashMap::new(),
                taken,
            };
        };

        // Every (server id, tool) once, with the server's label for aliases.
        let mut tools: Vec<(String, String, String)> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for server in &ctx.servers {
            let label = if server.name.trim().is_empty() {
                server.id.clone()
            } else {
                server.name.clone()
            };
            for tool in &server.tools {
                if seen.insert((server.id.clone(), tool.name.clone())) {
                    tools.push((server.id.clone(), label.clone(), tool.name.clone()));
                }
            }
        }
        // A stable order, whatever order the client lists servers in.
        tools.sort_by(|a, b| (&a.0, &a.2).cmp(&(&b.0, &b.2)));

        let mut uses: HashMap<&str, usize> = HashMap::new();
        for (_, _, tool) in &tools {
            *uses.entry(tool.as_str()).or_default() += 1;
        }

        // 1. Tools that keep their own names reserve them.
        let mut names = HashMap::new();
        let mut needs_alias = Vec::new();
        for (server_id, label, tool) in &tools {
            let keeps_own_name = is_valid_tool_name(tool)
                && uses.get(tool.as_str()) == Some(&1)
                && !taken.contains(tool);
            if keeps_own_name {
                taken.insert(tool.clone());
                names.insert((server_id.clone(), tool.clone()), tool.clone());
            } else {
                let alias = clean_tool_name(&format!("{label}__{tool}"));
                needs_alias.push((server_id, tool, alias));
            }
        }

        // 2. Aliases. One shared by several installations, or already taken,
        //    gets a per-server suffix for every installation using it.
        let mut alias_uses: HashMap<&str, usize> = HashMap::new();
        for (_, _, alias) in &needs_alias {
            *alias_uses.entry(alias.as_str()).or_default() += 1;
        }
        let mut assigned = Vec::new();
        for (server_id, tool, alias) in &needs_alias {
            let shared = alias_uses.get(alias.as_str()) != Some(&1);
            let name = if !shared && !taken.contains(alias) {
                alias.clone()
            } else {
                with_suffix(alias, &short_hash(&format!("{server_id}\0{tool}")))
            };
            assigned.push((server_id, tool, name));
        }
        for (server_id, tool, name) in assigned {
            // A clash left after the suffix (practically never) gets a counter.
            let mut unique = name.clone();
            let mut n = 2;
            while taken.contains(&unique) {
                unique = with_suffix(&name, &n.to_string());
                n += 1;
            }
            taken.insert(unique.clone());
            names.insert(((*server_id).clone(), (*tool).clone()), unique);
        }

        Self { names, taken }
    }

    /// The name the tool `tool` on server `server_id` is offered under.
    fn offered_name(&self, server_id: &str, tool: &str) -> Option<&str> {
        self.names
            .get(&(server_id.to_string(), tool.to_string()))
            .map(String::as_str)
    }

    /// The name a past call to `tool` on `server_id` is replayed under: its
    /// offered name, or, for a tool no longer offered, a valid name that no
    /// offered tool has (#94).
    fn replay_name(&self, server_id: &str, tool: &str) -> String {
        if let Some(name) = self.offered_name(server_id, tool) {
            return name.to_string();
        }
        if is_valid_tool_name(tool) && !self.taken.contains(tool) {
            return tool.to_string();
        }
        let base = clean_tool_name(&format!("unavailable_{}__{tool}", short_hash(server_id)));
        let mut name = base.clone();
        let mut n = 2;
        while self.taken.contains(&name) {
            name = with_suffix(&base, &n.to_string());
            n += 1;
        }
        name
    }
}

/// `name` + `_<suffix>`, cut so the whole stays within the length limit.
fn with_suffix(name: &str, suffix: &str) -> String {
    let suffix = format!("_{suffix}");
    let keep = MAX_TOOL_NAME_LEN.saturating_sub(suffix.len());
    format!("{}{suffix}", truncate_chars(name, keep))
}

/// Six hex digits of a stable hash (FNV-1a) of `value`: the same on every
/// turn, run and platform.
fn short_hash(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:06x}", hash & 0xff_ffff)
}

fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_LEN
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `name` with every character a tool name can't have replaced by `_`, cut to
/// the longest length model APIs accept.
fn clean_tool_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = truncate_chars(&cleaned, MAX_TOOL_NAME_LEN);
    if cleaned.is_empty() {
        "mcp_tool".to_string()
    } else {
        cleaned
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Everything the engine needs to present tools to a model and translate calls
/// in both directions.
pub struct ToolRegistry {
    pub specs: Vec<ToolSpec>,
    mcp: HashMap<String, McpToolRef>,
    /// Whether the model may type into a running command: only in a CLI
    /// subagent. The client shows the Allow / Take over approval for such a
    /// write only in a subagent's view, so a write from the main conversation
    /// waits forever for an approval nobody can give (#66). There the model
    /// asks the user to answer or stop the command instead.
    pub(crate) pty_writes: bool,
}

impl ToolRegistry {
    /// Build the registry from the request's advertised tool capabilities and
    /// MCP context. A CLI subagent (`for_cli_subagent`) gets the tools the
    /// client lists for one, which are the ones its view can show.
    pub fn build(request: &api::Request, for_cli_subagent: bool) -> Self {
        let mut specs = Vec::new();
        let mut mcp = HashMap::new();

        let settings = request.settings.as_ref();
        let agent_tools = settings
            .map(|s| s.supported_tools.as_slice())
            .unwrap_or_default();
        let cli_agent_tools = settings
            .map(|s| s.supported_cli_agent_tools.as_slice())
            .unwrap_or_default();
        // Handing a command to the user is only for a subagent following one.
        // Without a list for subagents, one gets the agent's tools.
        let (supported, supports_transfer) = if for_cli_subagent && !cli_agent_tools.is_empty() {
            let transfer = api::ToolType::TransferShellCommandControlToUser as i32;
            (cli_agent_tools, cli_agent_tools.contains(&transfer))
        } else {
            (agent_tools, false)
        };

        // Only expose a built-in if the client said it supports it. `ToolType`
        // values are proto enum i32s; compare against the known variants.
        let supports = |t: api::ToolType| supported.is_empty() || supported.contains(&(t as i32));

        if supports(api::ToolType::RunShellCommand) {
            specs.push(spec_run_shell());
        }
        if supports(api::ToolType::ReadFiles) {
            specs.push(spec_read_files());
        }
        if supports(api::ToolType::SearchCodebase) {
            specs.push(spec_search_codebase());
        }
        if supports(api::ToolType::ApplyFileDiffs) {
            specs.push(spec_apply_diffs());
        }
        if supports(api::ToolType::Grep) {
            specs.push(spec_grep());
        }
        if supports(api::ToolType::FileGlobV2) {
            specs.push(spec_file_glob());
        }
        // Only for the passive-suggestion request. The client treats a
        // suggestion from an ordinary turn as running until the user acts on
        // its chip, so the turn would look unfinished (#89).
        let is_passive_suggestion = matches!(
            request
                .input
                .as_ref()
                .and_then(|input| input.r#type.as_ref()),
            Some(api::request::input::Type::GeneratePassiveSuggestions(_))
        );
        if is_passive_suggestion && supports(api::ToolType::SuggestPrompt) {
            specs.push(spec_suggest_prompt());
        }
        if supports(api::ToolType::ReadShellCommandOutput) {
            specs.push(spec_read_shell_output());
        }
        let pty_writes = for_cli_subagent;
        if pty_writes && supports(api::ToolType::WriteToLongRunningShellCommand) {
            specs.push(spec_write_to_shell());
        }
        if supports_transfer {
            specs.push(spec_transfer_to_user());
        }

        // MCP tools: forward name/description/schema verbatim, remember which
        // server each came from so we can populate `CallMCPTool.server_id`.
        // (A CLI subagent can't call them.)
        if let Some(ctx) = request.mcp_context.as_ref().filter(|_| !for_cli_subagent) {
            let names = McpToolNames::from_request(request);
            // A stable order, whatever order the client lists servers in: the
            // tools and the system prompt that lists them stay the same from
            // one request to the next (#121).
            let mut offered: Vec<_> = ctx
                .servers
                .iter()
                .flat_map(|server| server.tools.iter().map(move |tool| (server, tool)))
                .collect();
            offered.sort_by(|(a, a_tool), (b, b_tool)| {
                (&a.id, &a_tool.name).cmp(&(&b.id, &b_tool.name))
            });
            for (server, tool) in offered {
                let Some(name) = names.offered_name(&server.id, &tool.name) else {
                    continue;
                };
                if mcp.contains_key(name) {
                    // The same tool listed twice on one server.
                    continue;
                }
                let schema = tool
                    .input_schema
                    .as_ref()
                    .map(struct_to_json)
                    .unwrap_or_else(|| json!({ "type": "object" }));
                specs.push(ToolSpec {
                    name: name.to_string(),
                    description: tool.description.clone(),
                    schema,
                });
                mcp.insert(
                    name.to_string(),
                    McpToolRef {
                        server_id: server.id.clone(),
                        name: tool.name.clone(),
                    },
                );
            }
        }

        Self {
            specs,
            mcp,
            pty_writes,
        }
    }

    /// Whether the model is offered the tool called `name`.
    pub fn offers(&self, name: &str) -> bool {
        self.specs.iter().any(|spec| spec.name == name)
    }

    /// Encode a model `tool_use` into the Warp `ToolCall` oneof payload, so the
    /// client can execute it natively. Returns `None` for an unknown tool, or one
    /// not offered this turn (a CLI subagent gets only some of them).
    pub fn encode(&self, name: &str, input: &Value) -> Option<api::message::tool_call::Tool> {
        use api::message::tool_call as tc;
        if !self.offers(name) {
            return None;
        }
        match name {
            BUILTIN_RUN_SHELL => Some(tc::Tool::RunShellCommand(tc::RunShellCommand {
                command: str_field(input, "command"),
                ..Default::default()
            })),
            BUILTIN_READ_FILES => {
                let files = str_array(input, "paths")
                    .into_iter()
                    .map(|name| tc::read_files::File {
                        name,
                        ..Default::default()
                    })
                    .collect();
                Some(tc::Tool::ReadFiles(tc::ReadFiles { files }))
            }
            BUILTIN_SEARCH_CODEBASE => Some(tc::Tool::SearchCodebase(tc::SearchCodebase {
                query: str_field(input, "query"),
                path_filters: str_array(input, "path_filters"),
                codebase_path: str_field(input, "codebase_path"),
            })),
            BUILTIN_GREP => Some(tc::Tool::Grep(tc::Grep {
                queries: str_array(input, "queries"),
                path: str_field(input, "path"),
            })),
            BUILTIN_FILE_GLOB => Some(tc::Tool::FileGlobV2(tc::FileGlobV2 {
                patterns: str_array(input, "patterns"),
                search_dir: str_field(input, "search_dir"),
                max_matches: int_field(input, "max_matches"),
                max_depth: int_field(input, "max_depth"),
                min_depth: int_field(input, "min_depth"),
            })),
            BUILTIN_APPLY_DIFFS => Some(tc::Tool::ApplyFileDiffs(encode_apply_diffs(input))),
            BUILTIN_READ_SHELL_OUTPUT => {
                use tc::read_shell_command_output::Delay;
                // No `wait_seconds`: wait for the command to finish (the
                // client caps any wait at two minutes).
                let delay = match input.get("wait_seconds") {
                    None | Some(Value::Null) => Delay::OnCompletion(()),
                    Some(seconds) => {
                        // Models sometimes send the number as a string ("30").
                        let seconds = seconds
                            .as_f64()
                            .or_else(|| seconds.as_str().and_then(|s| s.trim().parse().ok()))
                            .filter(|s: &f64| s.is_finite())?;
                        Delay::Duration(prost_types::Duration {
                            seconds: seconds.round().clamp(0.0, MAX_WAIT_SECONDS) as i64,
                            nanos: 0,
                        })
                    }
                };
                Some(tc::Tool::ReadShellCommandOutput(
                    tc::ReadShellCommandOutput {
                        command_id: str_field(input, "command_id"),
                        delay: Some(delay),
                    },
                ))
            }
            // Not offered (see `pty_writes`): a call is skipped with a note.
            BUILTIN_WRITE_TO_SHELL if !self.pty_writes => None,
            BUILTIN_WRITE_TO_SHELL => {
                use tc::write_to_long_running_shell_command::Mode;
                use tc::write_to_long_running_shell_command::mode::Mode as M;
                // Never guess at what to type: a malformed call writes nothing.
                let text = input.get("input")?.as_str()?;
                // A "line" is the text plus Enter, sent as-is. (The client's own
                // line mode also sends Ctrl-A first, which a plain `read` or
                // `input()` takes as part of the answer.)
                let bytes = match input.get("mode").map(Value::as_str) {
                    None | Some(Some("line")) => format!("{text}\r"),
                    Some(Some("raw")) => unescape_keys(text),
                    Some(_) => return None,
                };
                Some(tc::Tool::WriteToLongRunningShellCommand(
                    tc::WriteToLongRunningShellCommand {
                        input: bytes.into_bytes(),
                        mode: Some(Mode {
                            mode: Some(M::Raw(())),
                        }),
                        command_id: str_field(input, "command_id"),
                    },
                ))
            }
            BUILTIN_TRANSFER_TO_USER => Some(transfer_to_user(&str_field(input, "reason"))),
            // `label` is optional in the schema; an empty string maps to the
            // proto's "no label" (the client falls back to showing `prompt`).
            BUILTIN_SUGGEST_PROMPT => Some(tc::Tool::SuggestPrompt(tc::SuggestPrompt {
                is_trigger_irrelevant: false,
                display_mode: Some(tc::suggest_prompt::DisplayMode::PromptChip(
                    tc::suggest_prompt::PromptChip {
                        prompt: str_field(input, "prompt"),
                        label: str_field(input, "label"),
                    },
                )),
            })),
            other => {
                let mcp = self.mcp.get(other)?;
                Some(tc::Tool::CallMcpTool(tc::CallMcpTool {
                    name: mcp.name.clone(),
                    args: Some(json_to_struct(input)),
                    server_id: mcp.server_id.clone(),
                }))
            }
        }
    }
}

fn encode_apply_diffs(input: &Value) -> api::message::tool_call::ApplyFileDiffs {
    use api::message::tool_call::apply_file_diffs as afd;
    let diffs = input
        .get("diffs")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|d| afd::FileDiff {
                    file_path: str_field(d, "file_path"),
                    search: str_field(d, "search"),
                    replace: str_field(d, "replace"),
                })
                .collect()
        })
        .unwrap_or_default();
    let new_files = input
        .get("new_files")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|f| afd::NewFile {
                    file_path: str_field(f, "file_path"),
                    content: str_field(f, "content"),
                })
                .collect()
        })
        .unwrap_or_default();
    let deleted_files = str_array(input, "deleted_files")
        .into_iter()
        .map(|file_path| afd::DeleteFile { file_path })
        .collect();
    api::message::tool_call::ApplyFileDiffs {
        summary: str_field(input, "summary"),
        diffs,
        new_files,
        deleted_files,
        ..Default::default()
    }
}

/// Recover a neutral `ToolUse` from a Warp `ToolCall` stored in history, so the
/// provider sees a consistent prior-turn tool call.
#[cfg(test)]
pub fn decode_tool_call(call: &api::message::ToolCall) -> ToolUse {
    decode_tool_call_named(call, &McpToolNames::default())
}

/// [`decode_tool_call`], with MCP calls under the names their tools are
/// offered under this turn (see [`McpToolNames`]).
pub(crate) fn decode_tool_call_named(
    call: &api::message::ToolCall,
    mcp_names: &McpToolNames,
) -> ToolUse {
    use api::message::tool_call::Tool;
    let (name, input) = match &call.tool {
        Some(Tool::RunShellCommand(c)) => (BUILTIN_RUN_SHELL, json!({ "command": c.command })),
        Some(Tool::ReadFiles(r)) => {
            let paths: Vec<String> = r.files.iter().map(|f| f.name.clone()).collect();
            (BUILTIN_READ_FILES, json!({ "paths": paths }))
        }
        Some(Tool::SearchCodebase(s)) => (
            BUILTIN_SEARCH_CODEBASE,
            json!({ "query": s.query, "path_filters": s.path_filters, "codebase_path": s.codebase_path }),
        ),
        Some(Tool::Grep(g)) => (
            BUILTIN_GREP,
            json!({ "queries": g.queries, "path": g.path }),
        ),
        Some(Tool::FileGlobV2(g)) => (
            BUILTIN_FILE_GLOB,
            json!({ "patterns": g.patterns, "search_dir": g.search_dir }),
        ),
        Some(Tool::ApplyFileDiffs(a)) => (BUILTIN_APPLY_DIFFS, json!({ "summary": a.summary })),
        Some(Tool::ReadShellCommandOutput(r)) => {
            use api::message::tool_call::read_shell_command_output::Delay;
            let input = match r.delay {
                Some(Delay::Duration(d)) => {
                    json!({ "command_id": r.command_id, "wait_seconds": d.seconds })
                }
                Some(Delay::OnCompletion(())) => json!({ "command_id": r.command_id }),
                // The client's default: read after two seconds.
                None => json!({ "command_id": r.command_id, "wait_seconds": 2 }),
            };
            (BUILTIN_READ_SHELL_OUTPUT, input)
        }
        Some(Tool::WriteToLongRunningShellCommand(w)) => {
            use api::message::tool_call::write_to_long_running_shell_command::mode::Mode as M;
            let mode = match w.mode.and_then(|m| m.mode) {
                Some(M::Raw(())) | None => "raw",
                Some(M::Line(())) => "line",
                Some(M::Block(())) => "block",
            };
            (
                BUILTIN_WRITE_TO_SHELL,
                json!({
                    "command_id": w.command_id,
                    "input": String::from_utf8_lossy(&w.input),
                    "mode": mode,
                }),
            )
        }
        Some(Tool::TransferShellCommandControlToUser(t)) => {
            (BUILTIN_TRANSFER_TO_USER, json!({ "reason": t.reason }))
        }
        Some(Tool::CallMcpTool(m)) => {
            return ToolUse {
                id: call.tool_call_id.clone(),
                name: mcp_names.replay_name(&m.server_id, &m.name),
                input: m.args.as_ref().map(struct_to_json).unwrap_or(json!({})),
            };
        }
        _ => ("unknown_tool", json!({})),
    };
    ToolUse {
        id: call.tool_call_id.clone(),
        name: name.to_string(),
        input,
    }
}

/// Decode a history `ToolCallResult` into neutral text for the model.
pub fn decode_history_result(result: &api::message::ToolCallResult) -> ToolResult {
    use api::message::tool_call_result::Result as R;
    let (content, is_error) = match &result.result {
        Some(R::RunShellCommand(r)) => format_shell_result(r, Replay::History),
        Some(R::ReadFiles(r)) => format_read_files(r),
        Some(R::SearchCodebase(r)) => format_search(r),
        Some(R::ApplyFileDiffs(r)) => format_apply_diffs(r),
        Some(R::Grep(r)) => format_grep(r),
        Some(R::FileGlobV2(r)) => format_file_glob(r),
        Some(R::CallMcpTool(r)) => format_mcp(r),
        Some(R::ReadShellCommandOutput(r)) => format_read_shell_output(r, Replay::History),
        Some(R::WriteToLongRunningShellCommand(r)) => format_write_to_shell(r, Replay::History),
        Some(R::TransferShellCommandControlToUser(r)) => {
            format_transfer_to_user(r, Replay::History)
        }
        Some(other) => (format!("{other:?}"), false),
        None => ("(no result)".to_string(), false),
    };
    ToolResult {
        id: result.tool_call_id.clone(),
        content,
        is_error,
    }
}

/// Decode a freshly-received input `ToolCallResult` (the results the client
/// just produced) into neutral text. Structurally identical to the history
/// variant but a distinct generated type.
pub fn decode_input_result(result: &api::request::input::ToolCallResult) -> ToolResult {
    use api::request::input::tool_call_result::Result as R;
    let (content, is_error) = match &result.result {
        Some(R::RunShellCommand(r)) => format_shell_result(r, Replay::Live),
        Some(R::ReadFiles(r)) => format_read_files(r),
        Some(R::SearchCodebase(r)) => format_search(r),
        Some(R::ApplyFileDiffs(r)) => format_apply_diffs(r),
        Some(R::Grep(r)) => format_grep(r),
        Some(R::FileGlobV2(r)) => format_file_glob(r),
        Some(R::CallMcpTool(r)) => format_mcp(r),
        Some(R::ReadShellCommandOutput(r)) => format_read_shell_output(r, Replay::Live),
        Some(R::WriteToLongRunningShellCommand(r)) => format_write_to_shell(r, Replay::Live),
        Some(R::TransferShellCommandControlToUser(r)) => format_transfer_to_user(r, Replay::Live),
        Some(other) => (format!("{other:?}"), false),
        None => ("(no result)".to_string(), false),
    };
    ToolResult {
        id: result.tool_call_id.clone(),
        content,
        is_error,
    }
}

/// What a shell result says about the command it's about.
#[derive(Debug, PartialEq)]
pub enum CommandState {
    /// Still running; the id the agent follows it by.
    Running(String),
    /// Finished, or no longer there. The id, when the result names it.
    Ended(Option<String>),
}

/// The state of the command `result` reports on, if it's a result for one.
/// A finished `run_shell_command` isn't one: it was never followed up.
pub fn command_state(result: &api::request::input::ToolCallResult) -> Option<CommandState> {
    use api::request::input::tool_call_result::Result as R;
    match &result.result {
        Some(R::RunShellCommand(r)) => {
            use api::run_shell_command_result::Result as S;
            match &r.result {
                Some(S::LongRunningCommandSnapshot(s)) => {
                    Some(CommandState::Running(s.command_id.clone()))
                }
                Some(S::CommandFinished(_)) | Some(S::PermissionDenied(_)) | None => None,
            }
        }
        Some(R::ReadShellCommandOutput(r)) => {
            use api::read_shell_command_output_result::Result as S;
            match &r.result {
                Some(S::LongRunningCommandSnapshot(s)) => {
                    Some(CommandState::Running(s.command_id.clone()))
                }
                Some(S::CommandFinished(f)) => Some(ended(&f.command_id)),
                Some(S::Error(_)) => Some(CommandState::Ended(None)),
                None => None,
            }
        }
        Some(R::WriteToLongRunningShellCommand(r)) => {
            use api::write_to_long_running_shell_command_result::Result as S;
            match &r.result {
                Some(S::LongRunningCommandSnapshot(s)) => {
                    Some(CommandState::Running(s.command_id.clone()))
                }
                Some(S::CommandFinished(f)) => Some(ended(&f.command_id)),
                Some(S::Error(_)) => Some(CommandState::Ended(None)),
                None => None,
            }
        }
        Some(R::TransferShellCommandControlToUser(r)) => {
            use api::transfer_shell_command_control_to_user_result::Result as S;
            match &r.result {
                Some(S::LongRunningCommandSnapshot(s)) => {
                    Some(CommandState::Running(s.command_id.clone()))
                }
                Some(S::CommandFinished(f)) => Some(ended(&f.command_id)),
                Some(S::Error(_)) => Some(CommandState::Ended(None)),
                None => None,
            }
        }
        Some(_) | None => None,
    }
}

fn ended(command_id: &str) -> CommandState {
    CommandState::Ended((!command_id.is_empty()).then(|| command_id.to_string()))
}

/// The command the user asked about while it runs: its `command_id`, and what
/// the model is told about it (the full snapshot when `replay` is `Live`, the
/// short record kept in the subagent call otherwise).
pub fn running_command_brief(
    running: &api::RunningShellCommand,
    replay: Replay,
) -> Option<(String, String)> {
    let snapshot = running.snapshot.as_ref()?;
    if snapshot.command_id.is_empty() {
        return None;
    }
    let (text, _) = format_snapshot(&running.command, snapshot, replay);
    Some((
        snapshot.command_id.clone(),
        format!("The user is asking about this command, running in their terminal:\n{text}"),
    ))
}

/// A finished CLI subagent, as the model sees it: one wait on the command,
/// answered with the subagent's summary of how it ended.
pub fn cli_subagent_as_tool_call(
    tool_call_id: &str,
    command_id: &str,
    payload: &str,
) -> (ToolUse, ToolResult) {
    (
        ToolUse {
            id: tool_call_id.to_string(),
            name: BUILTIN_READ_SHELL_OUTPUT.to_string(),
            input: json!({ "command_id": command_id }),
        },
        ToolResult {
            id: tool_call_id.to_string(),
            content: payload.to_string(),
            is_error: false,
        },
    )
}

// ---- result formatters (Warp result proto -> human/model-readable text) ----

/// Whether a result is being shown to the model for the first time (this
/// request's input) or replayed from the conversation's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replay {
    Live,
    History,
}

/// How many trailing lines of a still-running command's output are replayed
/// from history. The live result shows all of it.
const HISTORY_SNAPSHOT_LINES: usize = 40;

fn format_shell_result(r: &api::RunShellCommandResult, replay: Replay) -> (String, bool) {
    use api::run_shell_command_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished(&r.command, f),
        Some(R::PermissionDenied(_)) => (
            format!("$ {}\n(permission denied by user)", r.command),
            true,
        ),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot(&r.command, s, replay),
        None => (format!("$ {}\n(no output)", r.command), false),
    }
}

fn format_read_shell_output(
    r: &api::ReadShellCommandOutputResult,
    replay: Replay,
) -> (String, bool) {
    use api::read_shell_command_output_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished(&r.command, f),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot(&r.command, s, replay),
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

fn format_write_to_shell(
    r: &api::WriteToLongRunningShellCommandResult,
    replay: Replay,
) -> (String, bool) {
    use api::write_to_long_running_shell_command_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished("", f),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot("", s, replay),
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

fn format_transfer_to_user(
    r: &api::TransferShellCommandControlToUserResult,
    replay: Replay,
) -> (String, bool) {
    use api::transfer_shell_command_control_to_user_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => {
            let (text, is_error) = format_finished("", f);
            (
                format!("The command finished while the user had it.\n{text}"),
                is_error,
            )
        }
        Some(R::LongRunningCommandSnapshot(s)) => {
            let (text, is_error) = format_snapshot("", s, replay);
            (
                format!("The user handed the command back to you.\n{text}"),
                is_error,
            )
        }
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

/// The tool call that hands the running command to the user, with `reason`
/// shown to them.
pub fn transfer_to_user(reason: &str) -> api::message::tool_call::Tool {
    api::message::tool_call::Tool::TransferShellCommandControlToUser(
        api::message::tool_call::TransferShellCommandControlToUser {
            reason: reason.to_string(),
        },
    )
}

/// The tool-call id prefix of the wait the engine adds after a CLI subagent
/// answers the user, so the answer isn't taken back by a tool call after it.
///
/// The engine keeps no state between requests, and the id is the one part of
/// a tool call the client sends back unchanged (and never shows), so the
/// prefix is how a later request tells this wait from the model's own reads.
pub const ANSWERED_WAIT_ID_PREFIX: &str = "uncaged-answered-";

/// The tool-call id prefix of the wait the engine adds after a CLI subagent's
/// tool call was skipped (see [`ANSWERED_WAIT_ID_PREFIX`] for why a prefix).
/// A second skip in a row hands the command over instead of waiting again.
pub const SKIPPED_WAIT_ID_PREFIX: &str = "uncaged-skipped-";

/// The command a `read_shell_command_output` or
/// `write_to_long_running_shell_command` call follows up on.
pub fn followed_command_id(call: &api::message::ToolCall) -> Option<&str> {
    use api::message::tool_call::Tool;
    match &call.tool {
        Some(Tool::ReadShellCommandOutput(r)) => Some(&r.command_id),
        Some(Tool::WriteToLongRunningShellCommand(w)) => Some(&w.command_id),
        Some(_) | None => None,
    }
}

/// The tool call that waits for command `command_id` to finish.
pub fn wait_for(command_id: &str) -> api::message::tool_call::Tool {
    use api::message::tool_call::read_shell_command_output::Delay;
    api::message::tool_call::Tool::ReadShellCommandOutput(
        api::message::tool_call::ReadShellCommandOutput {
            command_id: command_id.to_string(),
            delay: Some(Delay::OnCompletion(())),
        },
    )
}

/// `$ command`, when the result names it.
fn command_line(command: &str) -> String {
    if command.is_empty() {
        String::new()
    } else {
        format!("$ {command}\n")
    }
}

fn format_finished(command: &str, f: &api::ShellCommandFinished) -> (String, bool) {
    (
        format!(
            "{}(exit code {})\n{}",
            command_line(command),
            f.exit_code,
            f.output
        ),
        f.exit_code != 0,
    )
}

/// A command the client stopped waiting for while it was still running. The
/// terminal can't run another command until it finishes, so tell the model how
/// to follow up on it. Replayed from history, it is only a short record: the
/// command has usually finished since, and the full output and the hint would
/// otherwise repeat on every later request.
fn format_snapshot(
    command: &str,
    s: &api::LongRunningShellCommandSnapshot,
    replay: Replay,
) -> (String, bool) {
    if replay == Replay::History {
        let lines: Vec<&str> = s.output.lines().collect();
        let tail = lines[lines.len().saturating_sub(HISTORY_SNAPSHOT_LINES)..].join("\n");
        return (
            format!(
                "{}(was still running at this point, command_id: {})\n{tail}",
                command_line(command),
                s.command_id,
            ),
            false,
        );
    }
    let screen = if s.is_alt_screen_active {
        "It is showing a full-screen program. Its screen"
    } else {
        "Its output so far"
    };
    // The client marks where the cursor is, which shows what's being typed into.
    let cursor = if !s.cursor.is_empty() && s.output.contains(&s.cursor) {
        format!(" ({} marks the cursor)", s.cursor)
    } else {
        String::new()
    };
    (
        format!(
            "{}(still running, command_id: {id})\n\
             {screen}{cursor}:\n{output}\n\n\
             The terminal can't run another command until this one finishes. Use \
             `{BUILTIN_READ_SHELL_OUTPUT}` with command_id \"{id}\" to wait for it or check on \
             it.",
            command_line(command),
            id = s.command_id,
            output = s.output,
        ),
        false,
    )
}

fn format_shell_error(e: &api::ShellCommandError) -> (String, bool) {
    use api::shell_command_error::Type;
    let message = match e.r#type {
        Some(Type::CommandNotFound(())) => {
            "No command with that command_id is running in this terminal."
        }
        None => "The command could not be reached.",
    };
    (message.to_string(), true)
}

fn format_read_files(r: &api::ReadFilesResult) -> (String, bool) {
    use api::read_files_result::Result as R;
    match &r.result {
        Some(R::TextFilesSuccess(s)) => {
            let body = s
                .files
                .iter()
                .map(format_file_content)
                .collect::<Vec<_>>()
                .join("\n\n");
            (body, false)
        }
        // The client sends every successful read in this form (#63), so the
        // model has to see the text here, not just a file count.
        Some(R::AnyFilesSuccess(s)) => {
            use api::any_file_content::Content;
            let body = s
                .files
                .iter()
                .map(|file| match &file.content {
                    Some(Content::TextContent(f)) => format_file_content(f),
                    Some(Content::BinaryContent(b)) => format!(
                        "===== {} =====\n(binary file, {} bytes; not shown)",
                        b.file_path,
                        b.data.len()
                    ),
                    None => "(empty file entry)".to_string(),
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            (body, false)
        }
        Some(R::Error(e)) => (format!("Error reading files: {}", e.message), true),
        None => ("(no result)".to_string(), false),
    }
}

/// One file's text under a header naming it (and the lines, for a partial read).
fn format_file_content(f: &api::FileContent) -> String {
    let lines = match &f.line_range {
        Some(range) => format!(" (lines {}-{})", range.start, range.end),
        None => String::new(),
    };
    format!("===== {}{lines} =====\n{}", f.file_path, f.content)
}

fn format_search(r: &api::SearchCodebaseResult) -> (String, bool) {
    use api::search_codebase_result::Result as R;
    match &r.result {
        Some(R::Success(s)) => {
            let body = s
                .files
                .iter()
                .map(|f| format!("===== {} =====\n{}", f.file_path, f.content))
                .collect::<Vec<_>>()
                .join("\n\n");
            (body, false)
        }
        Some(R::Error(e)) => (format!("Search error: {}", e.message), true),
        None => ("(no matches)".to_string(), false),
    }
}

fn format_apply_diffs(r: &api::ApplyFileDiffsResult) -> (String, bool) {
    use api::apply_file_diffs_result::Result as R;
    match &r.result {
        Some(R::Success(s)) => {
            let updated = s.updated_files_v2.len();
            let deleted = s.deleted_files.len();
            (
                format!("Applied diffs: {updated} file(s) updated, {deleted} deleted."),
                false,
            )
        }
        Some(R::Error(e)) => (format!("Failed to apply diffs: {}", e.message), true),
        None => ("(no result)".to_string(), false),
    }
}

fn format_grep(r: &api::GrepResult) -> (String, bool) {
    use api::grep_result::Result as R;
    match &r.result {
        Some(R::Success(s)) => {
            let lines = s
                .matched_files
                .iter()
                .map(|file| {
                    let nums: Vec<String> = file
                        .matched_lines
                        .iter()
                        .map(|l| l.line_number.to_string())
                        .collect();
                    format!("{} (lines: {})", file.file_path, nums.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            (
                if lines.is_empty() {
                    "(no matches)".to_string()
                } else {
                    lines
                },
                false,
            )
        }
        Some(R::Error(e)) => (format!("Grep error: {}", e.message), true),
        None => ("(no matches)".to_string(), false),
    }
}

fn format_file_glob(r: &api::FileGlobV2Result) -> (String, bool) {
    use api::file_glob_v2_result::Result as R;
    match &r.result {
        Some(R::Success(s)) => {
            let paths: Vec<String> = s
                .matched_files
                .iter()
                .map(|m| m.file_path.clone())
                .collect();
            (
                if paths.is_empty() {
                    "(no files matched)".to_string()
                } else {
                    paths.join("\n")
                },
                false,
            )
        }
        Some(R::Error(e)) => (format!("Glob error: {}", e.message), true),
        None => ("(no files matched)".to_string(), false),
    }
}

fn format_mcp(r: &api::CallMcpToolResult) -> (String, bool) {
    use api::call_mcp_tool_result::Result as R;
    match &r.result {
        Some(R::Success(s)) => {
            use api::call_mcp_tool_result::success::result::Result as Inner;
            let parts: Vec<String> = s
                .results
                .iter()
                .map(|item| match &item.result {
                    Some(Inner::Text(t)) => t.text.clone(),
                    Some(Inner::Image(_)) => "[image]".to_string(),
                    Some(Inner::Resource(_)) => "[resource]".to_string(),
                    None => String::new(),
                })
                .collect();
            (parts.join("\n"), false)
        }
        Some(R::Error(e)) => (format!("MCP tool error: {}", e.message), true),
        None => ("(no result)".to_string(), false),
    }
}

// ---- JSON Schemas for built-in tools ----

fn spec_run_shell() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_RUN_SHELL.into(),
        description: "Run a shell command in the user's terminal. The command runs on the user's \
            machine in their current working directory; the user may be asked to approve it."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The shell command to run." }
            },
            "required": ["command"]
        }),
    }
}

fn spec_read_shell_output() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_READ_SHELL_OUTPUT.into(),
        description: "Wait for a command that is still running (one whose result said \
            \"still running\" and gave a command_id) and read its output. By default this \
            waits until the command finishes, for up to two minutes; if it is still running \
            then, you get its output so far and can wait again."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "command_id": {
                    "type": "string",
                    "description": "The command_id from the command's \"still running\" result."
                },
                "wait_seconds": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_WAIT_SECONDS,
                    "description": "Read the output after this many seconds (at most 120) \
                        instead of waiting for the command to finish. Use 0 to read it now."
                }
            },
            "required": ["command_id"]
        }),
    }
}

/// Raw input with the control keys a model spelled out as escapes, `\u0003` or
/// `\x03` (Ctrl-C), turned into those characters. Models often send the
/// escape itself, as text, instead of the character it stands for. Only
/// control keys: `\x41` in, say, a Windows path stays as typed.
fn unescape_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let digits = match rest.as_bytes().get(1) {
            Some(b'x') => 2,
            Some(b'u') => 4,
            _ => 0,
        };
        let key = rest
            .get(2..2 + digits)
            .filter(|hex| digits > 0 && hex.chars().all(|c| c.is_ascii_hexdigit()))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32)
            .filter(char::is_ascii_control);
        match key {
            Some(key) => {
                out.push(key);
                rest = &rest[2 + digits..];
            }
            None => {
                out.push('\\');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn spec_write_to_shell() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_WRITE_TO_SHELL.into(),
        description: "Send input to a command that is still running, for example to answer \
            its prompt, or to stop it with Ctrl-C (mode \"raw\", input \"\\u0003\"). The \
            user may be asked to approve it. Returns the command's output afterwards."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "command_id": {
                    "type": "string",
                    "description": "The command_id from the command's \"still running\" result."
                },
                "input": { "type": "string", "description": "The text to send." },
                "mode": {
                    "type": "string",
                    "enum": ["line", "raw"],
                    "description": "\"line\" (default) types the text and presses Enter; \
                        \"raw\" sends it as given, for control keys (an escape like \\u0003 \
                        or \\x03 is sent as that character)."
                }
            },
            "required": ["command_id", "input"]
        }),
    }
}

fn spec_transfer_to_user() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_TRANSFER_TO_USER.into(),
        description: "Hand the running command you're following to the user: when it needs \
            something only they can give (a password, a choice), or when you're done with it \
            but it keeps running. They can take it over or decline. Returns the command's \
            state when they hand it back or it finishes."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "Shown to the user: what you need from them, or why you're \
                        handing it over."
                }
            },
            "required": ["reason"]
        }),
    }
}

fn spec_suggest_prompt() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_SUGGEST_PROMPT.into(),
        description: "Suggest a single helpful follow-up command or action for the user, \
            shown as a one-click chip."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "The exact follow-up shell command or agent prompt to suggest"
                },
                "label": {
                    "type": "string",
                    "description": "A short human-readable label for the suggestion chip, e.g. 'Check git status'"
                }
            },
            "required": ["prompt"]
        }),
    }
}

fn spec_read_files() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_READ_FILES.into(),
        description: "Read the full contents of one or more files by path.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "File paths to read (absolute or relative to the working directory)."
                }
            },
            "required": ["paths"]
        }),
    }
}

fn spec_search_codebase() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_SEARCH_CODEBASE.into(),
        description: "Search the local codebase index for the code most relevant to a query. \
            Matching is by keyword, so include the words the code itself would use: likely \
            function, type or file names, and domain terms (\"tab drag reorder\" rather than \
            \"how do tabs move\"). Returns the best-matching chunks with their line ranges; \
            use grep for exact strings."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Keywords and identifiers to look for." },
                "path_filters": { "type": "array", "items": { "type": "string" } },
                "codebase_path": { "type": "string", "description": "Absolute path to the codebase to search. Optional." }
            },
            "required": ["query"]
        }),
    }
}

fn spec_grep() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_GREP.into(),
        description: "Search file contents for literal strings or regex patterns.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "queries": { "type": "array", "items": { "type": "string" }, "description": "Patterns to search for." },
                "path": { "type": "string", "description": "File or directory to search in. Optional." }
            },
            "required": ["queries"]
        }),
    }
}

fn spec_file_glob() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_FILE_GLOB.into(),
        description: "Find files whose names match glob patterns (supports ?, *, []).".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "patterns": { "type": "array", "items": { "type": "string" } },
                "search_dir": { "type": "string", "description": "Directory to search in. Optional." },
                "max_matches": { "type": "integer" },
                "max_depth": { "type": "integer" },
                "min_depth": { "type": "integer" }
            },
            "required": ["patterns"]
        }),
    }
}

fn spec_apply_diffs() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_APPLY_DIFFS.into(),
        description: "Edit files by search/replace, create new files, or delete files. Each diff \
            replaces an exact `search` string with `replace` in the given file."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "summary": { "type": "string", "description": "A short summary of the change." },
                "diffs": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_path": { "type": "string" },
                            "search": { "type": "string", "description": "Exact text to replace." },
                            "replace": { "type": "string", "description": "Replacement text." }
                        },
                        "required": ["file_path", "search", "replace"]
                    }
                },
                "new_files": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_path": { "type": "string" },
                            "content": { "type": "string" }
                        },
                        "required": ["file_path", "content"]
                    }
                },
                "deleted_files": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["summary"]
        }),
    }
}

// ---- small JSON accessors ----

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn str_array(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn int_field(value: &Value, key: &str) -> i32 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0) as i32
}
