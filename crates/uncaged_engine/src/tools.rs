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

use serde::{Deserialize, Serialize};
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
pub(crate) const BUILTIN_WRITE_TO_SHELL: &str = "write_to_long_running_shell_command";
/// Hand a running command to the user (only while the agent follows one, as a
/// CLI subagent).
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
/// - A tool the model has called keeps the name it called it by, which the
///   engine saved with the call ([`called_name_data`]), reserved before all
///   of the above: a server that turns up later with a tool by the same name
///   (from a directory the conversation moves to, say) gets the alias, and
///   the past call and its tool keep their names (#122).
/// - A past call to a tool that's no longer offered (its server disconnected)
///   is replayed under the name it was called by or, without one, a valid
///   name that can't match a tool on offer.
///
/// Built from the request alone, so the registry and the history replay agree
/// on every name.
#[derive(Default)]
pub(crate) struct McpToolNames {
    names: HashMap<(String, String), String>,
    /// The names past calls were made by, offered or not.
    called: HashMap<(String, String), String>,
    /// Every name in use this turn: the built-ins and the offered MCP tools.
    taken: HashSet<String>,
}

impl McpToolNames {
    pub(crate) fn from_request(request: &api::Request) -> Self {
        let mut taken: HashSet<String> =
            BUILTIN_NAMES.iter().map(|name| name.to_string()).collect();
        let called = called_names(request, &mut taken);
        let Some(ctx) = request.mcp_context.as_ref() else {
            return Self {
                names: HashMap::new(),
                called,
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

        // 1. Tools that keep their own names reserve them: the name they
        //    were called by, or their own.
        let mut names = HashMap::new();
        let mut needs_alias = Vec::new();
        // The aliases called tools would have had: they still count in
        // step 2, so calling one installation renames no other.
        let mut called_aliases = Vec::new();
        for (server_id, label, tool) in &tools {
            let called_name = called.get(&(server_id.clone(), tool.clone()));
            let keeps_own_name = is_valid_tool_name(tool)
                && uses.get(tool.as_str()) == Some(&1)
                && (called_name == Some(tool) || !taken.contains(tool));
            if let Some(name) = called_name {
                names.insert((server_id.clone(), tool.clone()), name.clone());
                if !keeps_own_name {
                    called_aliases.push(clean_tool_name(&format!("{label}__{tool}")));
                }
                continue;
            }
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
        let aliases = needs_alias.iter().map(|(_, _, alias)| alias);
        for alias in aliases.chain(&called_aliases) {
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

        Self {
            names,
            called,
            taken,
        }
    }

    /// The name the tool `tool` on server `server_id` is offered under.
    pub(crate) fn offered_name(&self, server_id: &str, tool: &str) -> Option<&str> {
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
        if let Some(name) = self.called.get(&(server_id.to_string(), tool.to_string())) {
            return name.clone();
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

/// Whether `request` asks for passive suggestions: a background request, not
/// a turn of the conversation.
pub(crate) fn is_passive_suggestion(request: &api::Request) -> bool {
    matches!(
        request
            .input
            .as_ref()
            .and_then(|input| input.r#type.as_ref()),
        Some(api::request::input::Type::GeneratePassiveSuggestions(_))
    )
}

/// The key a call's `server_message_data` holds the name the model called an
/// MCP tool by under ([`McpToolNames`]).
const CALLED_NAME_KEY: &str = "uncaged_called_name_v1";

/// The `server_message_data` of an MCP call the model made as `name`.
pub(crate) fn called_name_data(name: &str) -> String {
    json!({ CALLED_NAME_KEY: name }).to_string()
}

/// The names past MCP calls in `request` were made by, keyed by (server id,
/// tool name), each reserved in `taken`. One that's no longer valid or
/// free (practically never) isn't kept.
fn called_names(
    request: &api::Request,
    taken: &mut HashSet<String>,
) -> HashMap<(String, String), String> {
    use api::message::Message as M;
    use api::message::tool_call::Tool;
    let mut found: Vec<(String, (String, String))> = request
        .task_context
        .iter()
        .flat_map(|context| &context.tasks)
        .flat_map(|task| &task.messages)
        .filter_map(|message| {
            let Some(M::ToolCall(call)) = &message.message else {
                return None;
            };
            let Some(Tool::CallMcpTool(mcp)) = &call.tool else {
                return None;
            };
            let data: Value = serde_json::from_str(&message.server_message_data).ok()?;
            let name = data.get(CALLED_NAME_KEY)?.as_str()?;
            Some((name.to_string(), (mcp.server_id.clone(), mcp.name.clone())))
        })
        .collect();
    // The client may send tasks in any order.
    found.sort();
    let mut called = HashMap::new();
    for (name, tool) in found {
        if called.contains_key(&tool) || !is_valid_tool_name(&name) || taken.contains(&name) {
            continue;
        }
        taken.insert(name.clone());
        called.insert(tool, name);
    }
    called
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
///
/// The agent and a CLI subagent following a running command are offered the
/// same tools, so the tools and the system prompt that lists them stay the
/// same when a subagent starts or ends (#122). A call that doesn't apply where
/// the model is ([`ToolRegistry::unavailable_here`]) is skipped with a note
/// saying why.
pub struct ToolRegistry {
    pub specs: Vec<ToolSpec>,
    mcp: HashMap<String, McpToolRef>,
    /// Whether this turn is a CLI subagent's.
    in_cli_subagent: bool,
    /// The offered tools a CLI subagent can call: the ones the client lists
    /// for one, which are the ones its view can show. It can't call MCP tools.
    cli_subagent_tools: HashSet<String>,
    /// The offered tools only a CLI subagent can call.
    cli_subagent_only: HashSet<String>,
}

impl ToolRegistry {
    /// Build the registry from the request's advertised tool capabilities and
    /// MCP context, for the agent or for a CLI subagent (`in_cli_subagent`).
    /// Both are offered every tool either can call.
    pub fn build(request: &api::Request, in_cli_subagent: bool) -> Self {
        let mut specs = Vec::new();
        let mut mcp = HashMap::new();

        let settings = request.settings.as_ref();
        let agent_tools = settings
            .map(|s| s.supported_tools.as_slice())
            .unwrap_or_default();
        let cli_agent_tools = settings
            .map(|s| s.supported_cli_agent_tools.as_slice())
            .unwrap_or_default();
        // Without a list for subagents, one gets the agent's tools. Handing
        // a command to the user is only for a subagent following one.
        let (subagent_list, supports_transfer) = if cli_agent_tools.is_empty() {
            (agent_tools, false)
        } else {
            let transfer = api::ToolType::TransferShellCommandControlToUser as i32;
            (cli_agent_tools, cli_agent_tools.contains(&transfer))
        };

        // Only expose a built-in if the client said it supports it. `ToolType`
        // values are proto enum i32s; compare against the known variants.
        // A passive suggestion's request is no conversational turn: its own
        // list (just `suggest_prompt`) is all it gets, and no subagent ever
        // follows from it. An empty list there means no tools (the client
        // sends one when the user turned prompt suggestions off), not all.
        let is_passive_suggestion = is_passive_suggestion(request);
        let listed = |list: &[i32], t: api::ToolType| list.is_empty() || list.contains(&(t as i32));
        let for_agent = |t: api::ToolType| {
            if is_passive_suggestion {
                agent_tools.contains(&(t as i32))
            } else {
                listed(agent_tools, t)
            }
        };
        let for_subagent = |t: api::ToolType| !is_passive_suggestion && listed(subagent_list, t);
        let mut cli_subagent_tools = HashSet::new();
        let mut cli_subagent_only = HashSet::new();
        // Offers `spec` when either can call it.
        let mut offer = |spec: ToolSpec, agent: bool, subagent: bool| {
            if subagent {
                cli_subagent_tools.insert(spec.name.clone());
                if !agent {
                    cli_subagent_only.insert(spec.name.clone());
                }
            }
            if agent || subagent {
                specs.push(spec);
            }
        };

        use api::ToolType as T;
        offer(
            spec_run_shell(),
            for_agent(T::RunShellCommand),
            for_subagent(T::RunShellCommand),
        );
        offer(
            spec_read_files(),
            for_agent(T::ReadFiles),
            for_subagent(T::ReadFiles),
        );
        offer(
            spec_search_codebase(),
            for_agent(T::SearchCodebase),
            for_subagent(T::SearchCodebase),
        );
        offer(
            spec_apply_diffs(),
            for_agent(T::ApplyFileDiffs),
            for_subagent(T::ApplyFileDiffs),
        );
        offer(spec_grep(), for_agent(T::Grep), for_subagent(T::Grep));
        offer(
            spec_file_glob(),
            for_agent(T::FileGlobV2),
            for_subagent(T::FileGlobV2),
        );
        // Only for the passive-suggestion request. The client treats a
        // suggestion from an ordinary turn as running until the user acts on
        // its chip, so the turn would look unfinished (#89).
        if is_passive_suggestion {
            offer(spec_suggest_prompt(), for_agent(T::SuggestPrompt), false);
        }
        offer(
            spec_read_shell_output(),
            for_agent(T::ReadShellCommandOutput),
            for_subagent(T::ReadShellCommandOutput),
        );
        // Typing into a running command is only for a CLI subagent. The
        // client shows the Allow / Take over approval for such a write only in
        // a subagent's view, so a write from the main conversation waits
        // forever for an approval nobody can give (#66).
        offer(
            spec_write_to_shell(),
            false,
            for_subagent(T::WriteToLongRunningShellCommand),
        );
        offer(
            spec_transfer_to_user(),
            false,
            supports_transfer && !is_passive_suggestion,
        );

        // MCP tools: forward name/description/schema verbatim, remember which
        // server each came from so we can populate `CallMCPTool.server_id`.
        // (A CLI subagent can't call them, and neither can a passive
        // suggestion's request: its list is all it gets.)
        if let Some(ctx) = request
            .mcp_context
            .as_ref()
            .filter(|_| !is_passive_suggestion)
        {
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
            in_cli_subagent,
            cli_subagent_tools,
            cli_subagent_only,
        }
    }

    /// Whether the model is offered the tool called `name`.
    pub fn offers(&self, name: &str) -> bool {
        self.specs.iter().any(|spec| spec.name == name)
    }

    /// Why the offered tool `name` can't be called where the model is now
    /// (in a CLI subagent or not), if it can't.
    pub fn unavailable_here(&self, name: &str) -> Option<&'static str> {
        if !self.offers(name) {
            return None;
        }
        if self.in_cli_subagent {
            (!self.cli_subagent_tools.contains(name))
                .then_some("it isn't available while you follow a running command")
        } else {
            self.cli_subagent_only
                .contains(name)
                .then_some("it works only while you follow a running command")
        }
    }

    /// The offered tools a CLI subagent can call, and those only it can
    /// call, in the order they're offered, when the two differ from what the
    /// agent can call (for the system prompt). Nothing when a subagent can
    /// call no tool at all (a passive suggestion's request, say).
    pub(crate) fn cli_subagent_limits(&self) -> Option<(Vec<&str>, Vec<&str>)> {
        let names = |set: &HashSet<String>| -> Vec<&str> {
            self.specs
                .iter()
                .map(|spec| spec.name.as_str())
                .filter(|name| set.contains(*name))
                .collect()
        };
        let all_for_subagent = self
            .specs
            .iter()
            .all(|spec| self.cli_subagent_tools.contains(&spec.name));
        (!self.cli_subagent_tools.is_empty()
            && (!all_for_subagent || !self.cli_subagent_only.is_empty()))
        .then(|| {
            (
                names(&self.cli_subagent_tools),
                names(&self.cli_subagent_only),
            )
        })
    }

    /// Encode a model `tool_use` into the Warp `ToolCall` oneof payload, so the
    /// client can execute it natively. Returns `None` for an unknown tool, one
    /// not offered this turn, or one that doesn't apply where the model is
    /// ([`Self::unavailable_here`]).
    pub fn encode(&self, name: &str, input: &Value) -> Option<api::message::tool_call::Tool> {
        use api::message::tool_call as tc;
        if !self.offers(name) || self.unavailable_here(name).is_some() {
            return None;
        }
        match name {
            BUILTIN_RUN_SHELL => Some(tc::Tool::RunShellCommand(tc::RunShellCommand {
                command: str_field(input, "command"),
                risk_category: command_risk(input).into(),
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

fn decode_apply_diffs(call: &api::message::tool_call::ApplyFileDiffs) -> Value {
    let mut input = json!({ "summary": call.summary });
    // Legacy v4a_updates have no representation in the engine’s tool schema.
    // Protobuf stores omitted and empty lists alike. Replay only populated ones.
    if !call.diffs.is_empty() {
        input["diffs"] = call
            .diffs
            .iter()
            .map(|diff| {
                json!({
                    "file_path": diff.file_path,
                    "search": diff.search,
                    "replace": diff.replace,
                })
            })
            .collect();
    }
    if !call.new_files.is_empty() {
        input["new_files"] = call
            .new_files
            .iter()
            .map(|file| {
                json!({
                    "file_path": file.file_path,
                    "content": file.content,
                })
            })
            .collect();
    }
    if !call.deleted_files.is_empty() {
        input["deleted_files"] = call
            .deleted_files
            .iter()
            .map(|file| file.file_path.as_str())
            .collect();
    }
    input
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
        Some(Tool::RunShellCommand(c)) => {
            let mut input = json!({ "command": c.command });
            // Calls from before the parameter existed replay as they were made.
            if let Some(risk) = command_risk_label(c.risk_category()) {
                input["risk"] = json!(risk);
            }
            (BUILTIN_RUN_SHELL, input)
        }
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
        Some(Tool::ApplyFileDiffs(a)) => (BUILTIN_APPLY_DIFFS, decode_apply_diffs(a)),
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
        Some(R::RunShellCommand(r)) => format_shell_result(r),
        Some(R::ReadFiles(r)) => format_read_files(r),
        Some(R::SearchCodebase(r)) => format_search(r),
        Some(R::ApplyFileDiffs(r)) => format_apply_diffs(r),
        Some(R::Grep(r)) => format_grep(r),
        Some(R::FileGlobV2(r)) => format_file_glob(r),
        Some(R::CallMcpTool(r)) => format_mcp(r),
        Some(R::ReadShellCommandOutput(r)) => format_read_shell_output(r),
        Some(R::WriteToLongRunningShellCommand(r)) => format_write_to_shell(r),
        Some(R::TransferShellCommandControlToUser(r)) => format_transfer_to_user(r),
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
        Some(R::RunShellCommand(r)) => format_shell_result(r),
        Some(R::ReadFiles(r)) => format_read_files(r),
        Some(R::SearchCodebase(r)) => format_search(r),
        Some(R::ApplyFileDiffs(r)) => format_apply_diffs(r),
        Some(R::Grep(r)) => format_grep(r),
        Some(R::FileGlobV2(r)) => format_file_glob(r),
        Some(R::CallMcpTool(r)) => format_mcp(r),
        Some(R::ReadShellCommandOutput(r)) => format_read_shell_output(r),
        Some(R::WriteToLongRunningShellCommand(r)) => format_write_to_shell(r),
        Some(R::TransferShellCommandControlToUser(r)) => format_transfer_to_user(r),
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
/// the model is told about it, the same live and from the subagent call that
/// keeps it (#122).
pub fn running_command_brief(running: &api::RunningShellCommand) -> Option<(String, String)> {
    let snapshot = running.snapshot.as_ref()?;
    if snapshot.command_id.is_empty() {
        return None;
    }
    let (text, _) = format_snapshot(&running.command, snapshot);
    Some((
        snapshot.command_id.clone(),
        format!("The user is asking about this command, running in their terminal:\n{text}"),
    ))
}

/// A finished CLI subagent whose subtask the request doesn't have, as the
/// model sees it: one wait on the command, answered with the subagent's
/// summary of how it ended.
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

/// How many trailing lines of a still-running command's output its result
/// shows ([`output_tail`]).
const SNAPSHOT_LINES: usize = 100;

/// The most bytes of those lines it shows: a minified file or a progress bar
/// can be one very long line.
const SNAPSHOT_BYTES: usize = 16_000;

/// The end of a running command's `output` that the model is shown, and if
/// that isn't all of it, how much it is. Every later request repeats it, so
/// it is kept short: the last [`SNAPSHOT_LINES`] lines, and of those the last
/// [`SNAPSHOT_BYTES`] bytes.
pub(crate) fn output_tail(output: &str) -> (String, Option<String>) {
    let lines: Vec<&str> = output.lines().collect();
    let shown = lines[lines.len().saturating_sub(SNAPSHOT_LINES)..].join("\n");
    if shown.len() > SNAPSHOT_BYTES {
        let mut cut_at = shown.len() - SNAPSHOT_BYTES;
        while !shown.is_char_boundary(cut_at) {
            cut_at += 1;
        }
        let shown = shown[cut_at..].to_string();
        let cut = format!("the last {} bytes", shown.len());
        return (shown, Some(cut));
    }
    let cut = (lines.len() > SNAPSHOT_LINES)
        .then(|| format!("the last {SNAPSHOT_LINES} of {} lines", lines.len()));
    (shown, cut)
}

fn format_shell_result(r: &api::RunShellCommandResult) -> (String, bool) {
    use api::run_shell_command_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished(&r.command, f),
        Some(R::PermissionDenied(_)) => (
            format!("$ {}\n(permission denied by user)", r.command),
            true,
        ),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot(&r.command, s),
        None => (format!("$ {}\n(no output)", r.command), false),
    }
}

fn format_read_shell_output(r: &api::ReadShellCommandOutputResult) -> (String, bool) {
    use api::read_shell_command_output_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished(&r.command, f),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot(&r.command, s),
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

fn format_write_to_shell(r: &api::WriteToLongRunningShellCommandResult) -> (String, bool) {
    use api::write_to_long_running_shell_command_result::Result as R;
    match &r.result {
        Some(R::CommandFinished(f)) => format_finished("", f),
        Some(R::LongRunningCommandSnapshot(s)) => format_snapshot("", s),
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

fn format_transfer_to_user(r: &api::TransferShellCommandControlToUserResult) -> (String, bool) {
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
            let (text, is_error) = format_snapshot("", s);
            (
                format!("The user handed the command back to you.\n{text}"),
                is_error,
            )
        }
        Some(R::Error(e)) => format_shell_error(e),
        None => ("(no result)".to_string(), false),
    }
}

/// A tool call the engine didn't send the client: a tool that isn't offered,
/// doesn't apply where the model is, or got arguments it can't use. The note
/// the user sees keeps it in its `server_message_data` (which the client sends
/// back unchanged), and later requests replay it as the model made it, with
/// an error result: the turn the model made is the one it gets back (#122).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// Why it was skipped.
    pub why: String,
}

/// The key `server_message_data` holds a [`SkippedCall`] under.
const SKIPPED_CALL_KEY: &str = "uncaged_skipped_call_v1";

impl SkippedCall {
    /// What the user sees, in the note's text.
    pub fn note(&self) -> String {
        format!("(Skipped a `{}` call: {}.)", self.name, self.why)
    }

    pub fn to_server_data(&self) -> String {
        json!({ SKIPPED_CALL_KEY: self }).to_string()
    }

    /// Reads back [`Self::to_server_data`]; anything else is `None`.
    pub fn from_server_data(data: &str) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        let mut value: Value = serde_json::from_str(data).ok()?;
        serde_json::from_value(value.get_mut(SKIPPED_CALL_KEY)?.take()).ok()
    }

    /// The call, as the model made it, and its result. A name or input
    /// model APIs would reject in a past call (a name with a dot, arguments
    /// that aren't an object) is made one they accept: kept as made, it would
    /// fail every later request of the conversation.
    pub fn as_tool_call(&self) -> (ToolUse, ToolResult) {
        let name = if is_valid_tool_name(&self.name) {
            self.name.clone()
        } else {
            clean_tool_name(&self.name)
        };
        let input = if self.input.is_object() {
            self.input.clone()
        } else {
            json!({})
        };
        (
            ToolUse {
                id: self.id.clone(),
                name,
                input,
            },
            ToolResult {
                id: self.id.clone(),
                content: format!("The call was skipped: {}.", self.why),
                is_error: true,
            },
        )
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
/// to follow up on it.
///
/// It reads the same on every request, from this one's input and from the
/// history alike: a turn the model has answered must not change under it
/// (#122). So the output is cut to its end ([`output_tail`]), which every
/// later request repeats; the full output comes when the command finishes.
fn format_snapshot(command: &str, s: &api::LongRunningShellCommandSnapshot) -> (String, bool) {
    let (shown, cut) = output_tail(&s.output);
    let cut = cut.map(|cut| format!(" ({cut})")).unwrap_or_default();
    let screen = if s.is_alt_screen_active {
        "It is showing a full-screen program. Its screen"
    } else {
        "Its output so far"
    };
    // The client marks where the cursor is, which shows what's being typed into.
    let cursor = if !s.cursor.is_empty() && shown.contains(&s.cursor) {
        format!(" ({} marks the cursor)", s.cursor)
    } else {
        String::new()
    };
    (
        format!(
            "{}(still running, command_id: {id})\n\
             {screen}{cut}{cursor}:\n{shown}\n\n\
             The terminal can't run another command until this one finishes. Use \
             `{BUILTIN_READ_SHELL_OUTPUT}` with command_id \"{id}\" to wait for it or check on \
             it.",
            command_line(command),
            id = s.command_id,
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

/// What the model said `run_shell_command` would do. A missing or unknown label
/// stays unspecified, which the client treats as needing the user's approval.
fn command_risk(input: &Value) -> api::RiskCategory {
    match input.get("risk").and_then(Value::as_str) {
        Some("read_only") => api::RiskCategory::ReadOnly,
        Some("local_change") => api::RiskCategory::NontrivialLocalChange,
        Some("external_change") => api::RiskCategory::ExternalChange,
        Some("destructive") => api::RiskCategory::Risky,
        Some(_) | None => api::RiskCategory::Unspecified,
    }
}

/// The label [`command_risk`] reads as `risk`.
fn command_risk_label(risk: api::RiskCategory) -> Option<&'static str> {
    match risk {
        api::RiskCategory::Unspecified => None,
        api::RiskCategory::ReadOnly => Some("read_only"),
        api::RiskCategory::TrivialLocalChange | api::RiskCategory::NontrivialLocalChange => {
            Some("local_change")
        }
        api::RiskCategory::ExternalChange => Some("external_change"),
        api::RiskCategory::Risky => Some("destructive"),
    }
}

fn spec_run_shell() -> ToolSpec {
    ToolSpec {
        name: BUILTIN_RUN_SHELL.into(),
        description: "Run a shell command in the user's terminal session, in its current working \
            directory. In a remote session the command runs on that host. In Bash and Zsh each \
            call runs in a subshell. Keep directory changes, exports, environment activation (including nvm), \
            job control and commands that depend on them in the same call. The user may be asked to approve it."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The shell command to run." },
                "risk": {
                    "type": "string",
                    "enum": ["read_only", "local_change", "external_change", "destructive"],
                    "description": "The most serious thing any part of the command does. \
                        read_only: only reads, and changes nothing anywhere. local_change: \
                        creates or changes files, packages, settings or processes on this \
                        machine. external_change: changes something outside this machine, or \
                        sends data out, such as a push, a deploy or an upload. destructive: \
                        deletes, overwrites or rewrites something that may not be \
                        recoverable, or runs with elevated rights. If unsure, pick the more \
                        serious one."
                }
            },
            "required": ["command", "risk"]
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
