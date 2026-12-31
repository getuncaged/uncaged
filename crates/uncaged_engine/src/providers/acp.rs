//! CLI-agent bridge over the Agent Client Protocol (ACP).
//!
//! Spawns a local CLI agent the user already pays for (e.g. a Claude/Gemini ACP
//! binary) and bridges its streamed text into Agent Mode.
//!
//! Sessions are PERSISTENT per conversation: the first turn in a tab spawns the
//! CLI and opens an ACP session; later turns reuse that same process + session
//! so the agent keeps its own context (and doesn't re-pay a cold start every
//! turn). A conversation maps 1:1 to a Warp tab's agent thread, so this is
//! effectively "one CLI session per tab", which is what you want from a stateful
//! CLI agent. Switching the conversation to another agent ends the session: the new
//! agent starts its own, without the earlier messages.
//!
//! IMPORTANT, documented honestly: an ACP agent runs *its own* tool loop in its
//! *own* process, so this path does NOT drive Warp's native client-side tools /
//! permission UI — it surfaces the agent's text output. A permission request is
//! therefore declined, and the text says so. The one native feature it does
//! get is codebase search: every session is handed Uncaged's code search MCP server
//! (see [`crate::code_search`]) when the agent can reach HTTP MCP servers. For the full native
//! Agent Mode experience powered by your own model, use the Anthropic or
//! OpenAI-compatible providers. ACP method/shape details vary by agent and
//! protocol version; treat this as a starting point to adapt per agent.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;

use super::{Provider, ProviderEvent};
use crate::acp_config::{self, AgentConfig};
use crate::code_search;
use crate::config::AcpEffort;
use crate::model::{Conversation, NeutralMsg};

/// A live CLI process plus the ACP session opened against it. Held across turns.
struct AcpSession {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    session_id: String,
    /// The agent this is a session of: the command it was started with, and how it takes
    /// its effort. The session, and its id, are never used for another one.
    command: Vec<String>,
    effort_via: AcpEffort,
    /// The folder the session works in. Kept so a reopened session resumes in the same
    /// place (Claude Code files its sessions by folder).
    working_directory: Option<String>,
    /// The model and effort the session is running with, so a change in the menu can be
    /// applied to the live session instead of waiting for the next spawn. For an agent
    /// given its effort as a config option, `effort` is the value Uncaged set on its
    /// thought-level option (`None`: left as the agent had it).
    model: Option<String>,
    effort: Option<String>,
    /// The session config options the agent advertised, as of its latest answer.
    config: AgentConfig,
    /// The thought-level option's value when the session opened, put back when the
    /// choice returns to Default. `None` when the agent didn't report one: then
    /// nothing is put back.
    initial_thought_level: Option<String>,
    /// The thought-level option's value as the agent reported it after Uncaged last
    /// applied the level (or when the session opened). A different value later means
    /// the agent changed it by itself, e.g. after a model change.
    thought_level_seen: Option<String>,
    /// Monotonic JSON-RPC request id — must keep climbing for the life of the
    /// session so responses can be matched unambiguously.
    next_id: u64,
}

/// Persistent ACP sessions keyed by conversation id. The outer lock is held only
/// briefly to fetch/insert a per-conversation slot; the turn itself holds just
/// that conversation's async lock, so different tabs run concurrently while turns
/// within one tab stay serialized (which they already are on the client side).
type SessionSlot = Arc<AsyncMutex<Option<AcpSession>>>;
static SESSIONS: LazyLock<StdMutex<HashMap<String, SessionSlot>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn slot_for(conversation_id: &str) -> SessionSlot {
    let mut map = SESSIONS.lock().unwrap();
    map.entry(conversation_id.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
        .clone()
}

/// A Finder-launched macOS app inherits only a minimal `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so agent CLIs installed via nvm / Homebrew
/// / `~/.local/bin` are invisible to it. Ask the user's login shell for the real
/// PATH once (markers guard against noisy rc output) and reuse it for spawns.
static USER_PATH: LazyLock<Option<String>> = LazyLock::new(|| {
    // Tests spawn fake agents by absolute path and must not run the developer's shell
    // profile.
    if cfg!(test) {
        return None;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let out = path_probe(&shell).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let path = s
        .split("__UNCAGED_PATH__")
        .nth(1)?
        .split("__END__")
        .next()?
        .trim();
    (!path.is_empty()).then(|| path.to_string())
});

// This PATH probe uses a Unix login shell. Windows has no login shell to ask,
// so the console-window flash the lint guards against doesn't arise here.
#[allow(clippy::disallowed_types)]
fn path_probe(shell: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(shell);
    cmd.env_remove("UNCAGED_API_KEY")
        .args(["-lic", r#"printf '__UNCAGED_PATH__%s__END__' "$PATH""#]);
    cmd
}

fn agent_command(program: &str, args: &[String], path: Option<&str>) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        // The CLI uses its own credentials. Claude Code also refuses to launch
        // "inside another Claude Code session" when these markers are present.
        .env_remove("UNCAGED_API_KEY")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_SSE_PORT");
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    cmd
}

/// Resolve a bare program name (e.g. `claude-code-acp`) to an absolute path using
/// the user's real PATH, so spawning works regardless of the app's own PATH. An
/// already-qualified path or an unresolved name is returned unchanged.
fn resolve_program(program: &str) -> String {
    if program.contains('/') {
        return program.to_string();
    }
    if let Some(path) = USER_PATH.as_deref() {
        for dir in path.split(':').filter(|d| !d.is_empty()) {
            let candidate = std::path::Path::new(dir).join(program);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    program.to_string()
}

#[derive(Clone)]
pub struct AcpProvider {
    pub command: Vec<String>,
    /// Passed to the agent at `session/new` (best-effort — agents that don't
    /// understand a model hint ignore it). `None` lets the CLI use its default.
    pub model: Option<String>,
    /// The effort; see `effort_via` for how it's sent.
    pub effort: Option<String>,
    /// How the effort reaches the agent: Claude Code's Agent SDK options at
    /// `session/new` (the level as resolved), or the agent's `thought_level` config
    /// option (the saved choice, resolved against the levels the agent advertises).
    pub effort_via: AcpEffort,
    /// Manual levels that replace the agent's advertised ones (config option only).
    pub effort_levels: Vec<String>,
    /// The roster connection under which the agent's options are remembered for the
    /// picker (config option only).
    pub connection_id: Option<String>,
    /// The tab's agent-thread id; the key under which we keep the CLI session.
    pub conversation_id: String,
    /// The terminal's folder when the turn was sent. A new session starts there; a live
    /// session keeps the folder it started in.
    pub working_directory: Option<String>,
}

impl Provider for AcpProvider {
    /// The agent keeps the conversation in its own session.
    fn sends_conversation(&self) -> bool {
        false
    }

    fn stream(&self, conversation: Conversation) -> BoxStream<'static, ProviderEvent> {
        let (tx, rx) = mpsc::unbounded();
        let provider = self.clone();
        tokio::spawn(async move {
            if let Err(err) = provider.run(conversation, &tx).await {
                let _ = tx.unbounded_send(ProviderEvent::Error(err.to_string()));
            }
        });
        rx.boxed()
    }
}

impl AcpProvider {
    async fn run(
        &self,
        conversation: Conversation,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<()> {
        let prompt_text = latest_prompt(&conversation);
        let slot = slot_for(&self.conversation_id);
        let mut guard = slot.lock().await;

        // The conversation was switched to another agent. This comes first: nothing below may
        // hand that agent the old one's session. Dropping the session stops its process.
        if guard.as_ref().is_some_and(|session| !self.owns(session)) {
            *guard = None;
        }

        // (Re)establish the session if we don't have a live one. A previously
        // stored session whose child has exited is treated as absent so we
        // transparently respawn (e.g. the CLI crashed or was killed).
        if guard.as_mut().is_none_or(session_is_dead) {
            let working_directory = usable_directory(self.working_directory.as_deref());
            *guard = Some(self.open_session(None, working_directory, tx).await?);
        }

        // Claude Code's effort is fixed when a session is created, so a changed effort
        // reopens the session, resuming the same conversation so the agent keeps its
        // context. A config option is set on the live session below instead.
        if self.effort_via == AcpEffort::ClaudeCodeOptions
            && let Some(session) = guard.as_ref()
            && session.effort != self.effort
        {
            let resume = session.session_id.clone();
            let working_directory = session.working_directory.clone();
            *guard = None;
            *guard = Some(
                self.open_session(Some(resume), working_directory, tx)
                    .await?,
            );
        }

        // A changed model is switched on the live session.
        let session = guard.as_mut().expect("session established above");
        if session.model != self.model {
            if let Some(model) = self.model.as_ref().filter(|m| !m.is_empty()) {
                self.select_model(session, model, tx).await;
            }
            session.model = self.model.clone();
        }

        // After the model, whose change can change the levels the agent offers.
        if self.effort_via == AcpEffort::ConfigOption {
            self.apply_thought_level(session, tx).await;
        }

        // Reuse the live session for this turn. If the pipe breaks mid-turn,
        // drop the session so the *next* turn respawns cleanly rather than
        // wedging the tab on a dead process.
        if let Err(err) = prompt_turn(session, &prompt_text, tx).await {
            *guard = None;
            return Err(err);
        }

        let _ = tx.unbounded_send(ProviderEvent::Done);
        Ok(())
    }

    /// Whether `session` was opened with this agent.
    fn owns(&self, session: &AcpSession) -> bool {
        session.command == self.command && session.effort_via == self.effort_via
    }

    /// Spawn the CLI and complete the ACP handshake (`initialize` +
    /// `session/new`), returning a session ready to take prompts. `resume` is the id of an
    /// earlier session to continue, for agents that support it (Claude Code).
    async fn open_session(
        &self,
        resume: Option<String>,
        working_directory: Option<String>,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) -> anyhow::Result<AcpSession> {
        let Some((program, args)) = self.command.split_first() else {
            anyhow::bail!("ACP provider has no command configured");
        };

        // Resolve against the user's real PATH and hand the child that PATH too,
        // so both the CLI and anything IT spawns (node, etc.) are findable.
        let resolved = resolve_program(program);
        let mut cmd = agent_command(&resolved, args, USER_PATH.as_deref());
        // Run the agent where the user is working, so its own tools (and its project
        // settings) see the same files the terminal does.
        if let Some(directory) = working_directory.as_deref() {
            cmd.current_dir(directory);
        }
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!(
                    "couldn't find `{program}` on your PATH. Install your agent CLI \
                     (for Claude Code: `npm install -g @zed-industries/claude-code-acp`) \
                     and make sure it's on your PATH, then reconnect."
                )
            } else {
                anyhow::anyhow!("failed to start `{program}`: {e}")
            }
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        let mut lines = BufReader::new(stdout).lines();

        send(
            &mut stdin,
            1,
            "initialize",
            json!({ "protocolVersion": 1, "clientCapabilities": {} }),
        )
        .await?;
        let initialized = read_result(&mut lines, &mut stdin, 1, tx).await?;

        // ACP wants an absolute folder; "." keeps the old behaviour when the terminal's
        // folder is unknown.
        let cwd = working_directory.clone().unwrap_or_else(|| ".".to_string());
        let mcp_servers: Vec<Value> = working_directory
            .as_deref()
            .filter(|_| supports_http_mcp(&initialized))
            .and_then(code_search::acp_server_entry)
            .into_iter()
            .collect();
        // Only Claude Code reads its effort here; every other agent gets a config option.
        let claude_code_effort = self
            .effort
            .as_deref()
            .filter(|_| self.effort_via == AcpEffort::ClaudeCodeOptions);
        let new_session =
            new_session_params(&cwd, mcp_servers, claude_code_effort, resume.as_deref());
        send(&mut stdin, 2, "session/new", new_session).await?;
        let session = read_result(&mut lines, &mut stdin, 2, tx).await?;
        let session_id = session
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let config = AgentConfig::parse(session.get("configOptions"));

        // Select the configured model. Agents that advertise `availableModels` in
        // the `session/new` result accept `session/set_model` (Claude Code's ids are
        // e.g. `default` / `sonnet` / `haiku` / `opus[1m]`). Best-effort: ignore a
        // failure so an unknown id, or an agent without model switching, still runs.
        let mut session = AcpSession {
            child,
            stdin,
            lines,
            session_id,
            command: self.command.clone(),
            effort_via: self.effort_via,
            working_directory,
            model: self.model.clone(),
            effort: claude_code_effort.map(str::to_string),
            initial_thought_level: config
                .thought_level
                .as_ref()
                .and_then(|option| option.current_value.clone()),
            thought_level_seen: config
                .thought_level
                .as_ref()
                .and_then(|option| option.current_value.clone()),
            config,
            next_id: 3,
        };
        self.remember_options(&session);
        if let Some(model) = self.model.as_ref().filter(|m| !m.is_empty()) {
            self.select_model(&mut session, model, tx).await;
        }
        Ok(session)
    }

    /// Select `model` on a live session: through the agent's `model` config option when
    /// it has one that lists `model`, else `session/set_model` (a model the option
    /// doesn't offer goes the way it did before config options). Claude Code keeps
    /// `session/set_model`. Best-effort either way.
    async fn select_model(
        &self,
        session: &mut AcpSession,
        model: &str,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) {
        let option = session
            .config
            .model
            .as_ref()
            .filter(|_| self.effort_via == AcpEffort::ConfigOption)
            .filter(|option| option.values.iter().any(|value| value == model))
            .map(|option| (option.id.clone(), option.current_value.clone()));
        match option {
            Some((_, current)) if current.as_deref() == Some(model) => {}
            Some((config_id, _)) => {
                set_config_option(session, &config_id, model, tx).await;
                self.remember_options(session);
            }
            None => set_model(session, model, tx).await,
        }
    }

    /// Bring the agent's thought-level option in line with the saved choice: set the
    /// level when one is chosen, and put back the agent's own value when the choice
    /// returns to Default on a session where a level was set. With Default on a new
    /// session, or an agent without the option, nothing is sent. A level already set
    /// is set again only when the agent has since reported another value by itself
    /// (it reset it, e.g. after a model change); a refused level isn't repeated.
    async fn apply_thought_level(
        &self,
        session: &mut AcpSession,
        tx: &mpsc::UnboundedSender<ProviderEvent>,
    ) {
        let Some(option) = session.config.thought_level.clone() else {
            return;
        };
        let wanted =
            acp_config::thought_level_value(&option, self.effort.as_deref(), &self.effort_levels);
        let reported = option.current_value.clone();
        let reset_by_agent =
            wanted.is_some() && reported != session.thought_level_seen && reported != wanted;
        if wanted == session.effort && !reset_by_agent {
            return;
        }
        let value = wanted
            .clone()
            .or_else(|| session.initial_thought_level.clone());
        if let Some(value) = value {
            set_config_option(session, &option.id, &value, tx).await;
            self.remember_options(session);
        }
        // Set once, even if the agent refused it, so a refusal isn't repeated every turn.
        session.effort = wanted;
        session.thought_level_seen = session
            .config
            .thought_level
            .as_ref()
            .and_then(|option| option.current_value.clone());
    }

    /// Keep what the agent advertises for the picker, under the connection.
    fn remember_options(&self, session: &AcpSession) {
        if self.effort_via == AcpEffort::ConfigOption
            && let Some(connection_id) = &self.connection_id
        {
            acp_config::remember(connection_id, &session.config);
        }
    }
}

/// Set a session config option (`session/set_config_option`), best effort, and take
/// the agent's options from its answer, which lists them all as they now stand.
async fn set_config_option(
    session: &mut AcpSession,
    config_id: &str,
    value: &str,
    tx: &mpsc::UnboundedSender<ProviderEvent>,
) {
    let id = session.next_id;
    session.next_id += 1;
    let params = set_config_option_params(&session.session_id, config_id, value);
    if send(&mut session.stdin, id, "session/set_config_option", params)
        .await
        .is_err()
    {
        return;
    }
    if let Ok(result) = read_result(&mut session.lines, &mut session.stdin, id, tx).await
        && let Some(options) = result.get("configOptions")
    {
        session.config = AgentConfig::parse(Some(options));
    }
}

/// The `session/set_config_option` params for a `select` option.
fn set_config_option_params(session_id: &str, config_id: &str, value: &str) -> Value {
    json!({ "sessionId": session_id, "configId": config_id, "value": value })
}

/// The `session/new` params. Claude Code's ACP adapter spreads
/// `_meta.claudeCode.options` into its Agent SDK options, which is where effort and
/// resume live. Other agents ignore `_meta`. With no effort and nothing to resume the
/// params carry no `_meta` at all.
fn new_session_params(
    cwd: &str,
    mcp_servers: Vec<Value>,
    effort: Option<&str>,
    resume: Option<&str>,
) -> Value {
    let mut claude_code_options = serde_json::Map::new();
    if let Some(effort) = effort {
        claude_code_options.insert("effort".into(), json!(effort));
    }
    if let Some(resume) = resume {
        claude_code_options.insert("resume".into(), json!(resume));
    }
    let mut params = json!({ "cwd": cwd, "mcpServers": mcp_servers });
    if !claude_code_options.is_empty() {
        params["_meta"] = json!({ "claudeCode": { "options": claude_code_options } });
    }
    params
}

/// Select `model` on a live session. Agents that advertise `availableModels` in the
/// `session/new` result accept `session/set_model` (Claude Code's ids are e.g. `default` /
/// `sonnet` / `haiku` / `opus[1m]`). Best-effort: an unknown id, or an agent without model
/// switching, keeps running on its current model.
async fn set_model(
    session: &mut AcpSession,
    model: &str,
    tx: &mpsc::UnboundedSender<ProviderEvent>,
) {
    let id = session.next_id;
    session.next_id += 1;
    let params = json!({ "sessionId": session.session_id, "modelId": model });
    if send(&mut session.stdin, id, "session/set_model", params)
        .await
        .is_ok()
    {
        let _ = read_result(&mut session.lines, &mut session.stdin, id, tx).await;
    }
}

/// `true` if the child process has already exited (so the session is unusable).
fn session_is_dead(session: &mut AcpSession) -> bool {
    matches!(session.child.try_wait(), Ok(Some(_)) | Err(_))
}

/// Send one user turn to an existing session and stream its reply. The session's
/// request-id keeps climbing so responses stay unambiguous across turns.
async fn prompt_turn(
    session: &mut AcpSession,
    prompt_text: &str,
    tx: &mpsc::UnboundedSender<ProviderEvent>,
) -> anyhow::Result<()> {
    let id = session.next_id;
    session.next_id += 1;
    let session_id = session.session_id.clone();
    send(
        &mut session.stdin,
        id,
        "session/prompt",
        json!({
            "sessionId": session_id,
            "prompt": [{ "type": "text", "text": prompt_text }],
        }),
    )
    .await?;
    read_result(&mut session.lines, &mut session.stdin, id, tx).await?;
    Ok(())
}

/// Write one JSON-RPC request line to the agent's stdin.
async fn send(
    stdin: &mut tokio::process::ChildStdin,
    id: u64,
    method: &str,
    params: Value,
) -> anyhow::Result<()> {
    write_message(
        stdin,
        &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )
    .await
}

/// Read lines until the JSON-RPC response with `id` arrives, forwarding any
/// `session/update` text chunks to the event stream along the way, and answering every
/// request the agent makes, since it waits for the reply before going on.
async fn read_result(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stdin: &mut tokio::process::ChildStdin,
    id: u64,
    tx: &mpsc::UnboundedSender<ProviderEvent>,
) -> anyhow::Result<Value> {
    // A declined message is a paragraph of its own among the agent's text.
    let mut sent_text = false;
    let mut after_declined = false;
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        // A request or notification from the agent. Never a response, even with the id
        // being waited for: both sides number their own requests.
        if let Some(method) = message.get("method") {
            let method = method.as_str().unwrap_or_default();
            // Notification: streamed agent output.
            if method == "session/update" {
                if let Some(mut text) = extract_chunk_text(&message).filter(|t| !t.is_empty()) {
                    if after_declined {
                        text.insert_str(0, "\n\n");
                    }
                    let _ = tx.unbounded_send(ProviderEvent::TextDelta(text));
                    sent_text = true;
                    after_declined = false;
                }
            } else if let Some(request_id) = message.get("id")
                && let Some(mut declined) =
                    answer_request(stdin, request_id, method, message.get("params")).await?
            {
                if sent_text {
                    declined.insert_str(0, "\n\n");
                }
                let _ = tx.unbounded_send(ProviderEvent::TextDelta(declined));
                sent_text = true;
                after_declined = true;
            }
            continue;
        }

        // Response to one of our requests.
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            if let Some(error) = message.get("error") {
                let msg = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ACP error");
                anyhow::bail!("{msg}");
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }
    anyhow::bail!("ACP agent closed the stream before responding");
}

/// Reply to a request from the agent. Returns what to tell the user, if anything was
/// declined.
async fn answer_request(
    stdin: &mut tokio::process::ChildStdin,
    request_id: &Value,
    method: &str,
    params: Option<&Value>,
) -> anyhow::Result<Option<String>> {
    if method != "session/request_permission" {
        respond_error(stdin, request_id, -32601, "Method not found").await?;
        return Ok(None);
    }
    let params = params.unwrap_or(&Value::Null);

    // The agent asking to run Uncaged's code search: it only reads the on-device
    // index, so allow it.
    if code_search::is_own_tool_permission(params)
        && let Some(option_id) = allow_option(params)
    {
        respond(
            stdin,
            request_id,
            json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
        )
        .await?;
        return Ok(None);
    }

    // The text bridge can't show a prompt, so nothing else is allowed.
    respond(
        stdin,
        request_id,
        json!({ "outcome": decline_outcome(params) }),
    )
    .await?;
    Ok(Some(declined_message(params)))
}

/// Write one JSON-RPC response line to the agent's stdin.
async fn respond(
    stdin: &mut tokio::process::ChildStdin,
    id: &Value,
    result: Value,
) -> anyhow::Result<()> {
    write_message(
        stdin,
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    )
    .await
}

/// Write one JSON-RPC error response line to the agent's stdin.
async fn respond_error(
    stdin: &mut tokio::process::ChildStdin,
    id: &Value,
    code: i64,
    message: &str,
) -> anyhow::Result<()> {
    let error = json!({ "code": code, "message": message });
    write_message(
        stdin,
        &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    )
    .await
}

async fn write_message(
    stdin: &mut tokio::process::ChildStdin,
    message: &Value,
) -> anyhow::Result<()> {
    let line = serde_json::to_string(message)?;
    stdin.write_all(line.as_bytes()).await?;
    stdin.write_all(b"\n").await?;
    stdin.flush().await?;
    Ok(())
}

/// The option of a permission request that allows the call, preferring "allow once":
/// "allow always" can leave a lasting permission the user didn't choose.
fn allow_option(params: &Value) -> Option<String> {
    ["allow_once", "allow_always"]
        .iter()
        .find_map(|kind| option_of_kind(params, kind))
}

/// The id of a permission request's option of this `kind`.
fn option_of_kind(params: &Value, kind: &str) -> Option<String> {
    params
        .get("options")?
        .as_array()?
        .iter()
        .filter(|option| option.get("kind").and_then(Value::as_str) == Some(kind))
        .find_map(|option| option.get("optionId").and_then(Value::as_str))
        .map(str::to_string)
}

/// The `outcome` that declines a permission request. Never `reject_always`: that would
/// store a lasting refusal the user didn't choose.
fn decline_outcome(params: &Value) -> Value {
    match option_of_kind(params, "reject_once") {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

/// What the conversation says about a declined permission request.
fn declined_message(params: &Value) -> String {
    let title = params
        .pointer("/toolCall/title")
        .and_then(Value::as_str)
        .and_then(title_code_span)
        .map(|title| format!(": {title}"))
        .unwrap_or_default();
    format!(
        "Declined the agent's request for permission{title}. Uncaged can't show approval \
         prompts for CLI agents yet. To allow this, change the CLI's own permission settings."
    )
}

/// A tool call's title as one short code span, so that what the agent wrote can't
/// render as links or formatting. `None` for a blank title.
fn title_code_span(title: &str) -> Option<String> {
    const MAX_CHARS: usize = 200;
    // Claude Code already wraps a command in backticks, escaping the ones inside.
    let title = match title
        .strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
    {
        Some(inner) => inner.replace("\\`", "`"),
        None => title.to_string(),
    };
    let mut title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return None;
    }
    if let Some((end, _)) = title.char_indices().nth(MAX_CHARS) {
        title.truncate(end);
        title.push('…');
    }
    // The frame must be longer than any run of backticks inside it.
    let longest_run = title
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let frame = "`".repeat(longest_run + 1);
    let pad = if title.starts_with('`') || title.ends_with('`') {
        " "
    } else {
        ""
    };
    Some(format!("{frame}{pad}{title}{pad}{frame}"))
}

/// Whether the agent's `initialize` result says it can connect to HTTP MCP servers.
fn supports_http_mcp(initialized: &Value) -> bool {
    initialized
        .pointer("/agentCapabilities/mcpCapabilities/http")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `directory` if it is an absolute path to a folder that exists; ACP needs one, and
/// spawning into a missing folder would fail.
fn usable_directory(directory: Option<&str>) -> Option<String> {
    let directory = directory?;
    let path = std::path::Path::new(directory);
    (path.is_absolute() && path.is_dir()).then(|| directory.to_string())
}

fn extract_chunk_text(message: &Value) -> Option<String> {
    let update = message.get("params")?.get("update")?;
    let kind = update.get("sessionUpdate").and_then(Value::as_str)?;
    if kind != "agent_message_chunk" {
        return None;
    }
    let text = update.get("content")?.get("text")?.as_str()?;
    Some(text.to_string())
}

/// What to send the agent this turn: the user's latest message, or, when the
/// turn starts from tool results (the engine's own wait on a running command),
/// those results, so the agent hears what happened instead of the old message
/// again.
fn latest_prompt(conversation: &Conversation) -> String {
    match conversation.messages.last() {
        Some(NeutralMsg::ToolResults(results)) => results
            .iter()
            .map(|result| result.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Some(NeutralMsg::User(_) | NeutralMsg::Assistant(_)) | None => {
            latest_user_text(conversation)
        }
    }
}

fn latest_user_text(conversation: &Conversation) -> String {
    conversation
        .messages
        .iter()
        .rev()
        .find_map(|m| match m {
            NeutralMsg::User(text) => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "acp_tests.rs"]
mod tests;
