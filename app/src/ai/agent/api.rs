pub(crate) mod convert_conversation;
mod convert_from;
mod convert_to;
mod r#impl;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

pub use ai::agent::convert::ConvertToAPITypeError;
pub use convert_from::{
    user_inputs_from_messages, ConversionParams, ConvertAPIMessageToClientOutputMessage,
    MaybeAIAgentOutputMessage, MessageToAIAgentOutputMessageError,
};
use futures_lite::Stream;
use mcp::TemplatableMCPServerInfo;
pub use r#impl::generate_multi_agent_output;
use serde::Serialize;
use uncaged_agent_api::message::system_query::Type as SystemQueryType;
use uncaged_agent_api::message::Message;
use uncaged_core::execution_mode::AppExecutionMode;
use uncaged_core::features::FeatureFlag;
use uncaged_core::user_preferences::GetUserPreferences;
use uncaged_ui::{AppContext, EntityId, SingletonEntity as _};

use super::{AIAgentInput, MCPContext, MCPServer, RequestMetadata, Suggestions};
use crate::ai::agent::conversation::AIConversationId;
use crate::ai::ambient_agents::AmbientAgentTaskId;
use crate::ai::api_error::AIApiError;
use crate::ai::blocklist::{BlocklistAIPermissions, RequestInput, SessionContext};
use crate::ai::execution_profiles::profiles::AIExecutionProfilesModel;
use crate::ai::execution_profiles::AIExecutionProfileAppExt;
use crate::ai::llms::{LLMId, LLMPreferences};
use crate::ai::mcp::TemplatableMCPServerManager;
use crate::settings::AISettings;
use crate::terminal::safe_mode_settings::get_secret_obfuscation_mode;

/// Unique, server-generated conversation-scoped token to be roundtripped to the API when sending
/// requests that follow-up within a given conversation.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerConversationToken(String);

impl ServerConversationToken {
    pub fn new(id: String) -> Self {
        Self(id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<ServerConversationToken> for String {
    fn from(value: ServerConversationToken) -> Self {
        value.0
    }
}

#[derive(Debug, Clone)]
pub struct RequestParams {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) provider_sessions: uncaged_engine::SessionIds,
    pub input: Vec<AIAgentInput>,
    pub conversation_token: Option<ServerConversationToken>,
    pub forked_from_conversation_token: Option<ServerConversationToken>,
    pub ambient_agent_task_id: Option<AmbientAgentTaskId>,
    pub tasks: Vec<uncaged_agent_api::Task>,
    pub existing_suggestions: Option<Suggestions>,
    pub metadata: Option<RequestMetadata>,
    pub session_context: SessionContext,
    pub model: LLMId,
    #[allow(unused)]
    pub coding_model: LLMId,
    pub cli_agent_model: LLMId,
    pub computer_use_model: LLMId,
    pub is_memory_enabled: bool,
    pub warp_drive_context_enabled: bool,
    pub context_window_limit: Option<u32>,
    pub mcp_context: Option<MCPContext>,
    pub planning_enabled: bool,
    should_redact_secrets: bool,

    /// User-defined custom model routers referenced by the current selection: the selected
    /// model's `config_key` indexes into this registry. `None` when no custom router is selected.
    pub custom_model_routers: Option<uncaged_agent_api::request::settings::CustomModelRouters>,
    pub autonomy_level: uncaged_agent_api::AutonomyLevel,
    pub isolation_level: uncaged_agent_api::IsolationLevel,
    pub web_search_enabled: bool,
    pub ask_user_question_enabled: bool,
    pub research_agent_enabled: bool,
    pub orchestration_enabled: bool,
    pub supported_tools_override: Option<Vec<uncaged_agent_api::ToolType>>,
    /// The conversation ID of the parent agent that spawned this child agent, if any.
    pub parent_agent_id: Option<String>,
    /// The display name for this agent (e.g. "Agent 1"), assigned by the orchestrator.
    pub agent_name: Option<String>,
}

pub type Event = Result<uncaged_agent_api::ResponseEvent, Arc<AIApiError>>;

#[cfg(not(target_family = "wasm"))]
pub type ResponseStream = Pin<Box<dyn Stream<Item = Event> + Send + 'static>>;

// The WASM version of this type has no bound on `Send`, which is an unnecessary bound when
// targeting wasm because the browser is single-threaded (and we don't leverage WebWorkers for async
// execution in WoW).
#[cfg(target_family = "wasm")]
pub type ResponseStream = Pin<Box<dyn Stream<Item = Event>>>;

#[derive(Debug, Clone)]
pub struct ConversationData {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) provider_sessions: uncaged_engine::SessionIds,
    pub id: AIConversationId,
    pub tasks: Vec<uncaged_agent_api::Task>,
    pub server_conversation_token: Option<ServerConversationToken>,
    pub forked_from_conversation_token: Option<ServerConversationToken>,
    pub ambient_agent_task_id: Option<AmbientAgentTaskId>,
    pub existing_suggestions: Option<Suggestions>,
    /// Every directory the conversation has been in
    /// ([`AIConversation::saved_directories`]), ended subtasks included:
    /// `tasks` holds only the active ones.
    pub directories: BTreeSet<String>,
}

impl RequestParams {
    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self {
            input: vec![],
            #[cfg(not(target_family = "wasm"))]
            provider_sessions: Default::default(),
            conversation_token: None,
            forked_from_conversation_token: None,
            ambient_agent_task_id: None,
            tasks: vec![],
            existing_suggestions: None,
            metadata: None,
            session_context: SessionContext::new_for_test(),
            model: LLMId::from("test-model"),
            coding_model: LLMId::from("test-model"),
            cli_agent_model: LLMId::from("test-model"),
            computer_use_model: LLMId::from("test-model"),
            is_memory_enabled: false,
            warp_drive_context_enabled: false,
            context_window_limit: None,
            mcp_context: None,
            planning_enabled: false,
            should_redact_secrets: false,
            custom_model_routers: None,
            autonomy_level: Default::default(),
            isolation_level: Default::default(),
            web_search_enabled: false,
            ask_user_question_enabled: false,
            research_agent_enabled: false,
            orchestration_enabled: false,
            supported_tools_override: None,
            parent_agent_id: None,
            agent_name: None,
        }
    }

    pub fn new(
        terminal_view_id: Option<EntityId>,
        session_context: SessionContext,
        request_input: &RequestInput,
        conversation: ConversationData,
        metadata: Option<RequestMetadata>,
        app: &AppContext,
    ) -> Self {
        let ai_settings = AISettings::as_ref(app);
        let is_memory_enabled = ai_settings.is_memory_enabled(app);
        let warp_drive_context_enabled = ai_settings.is_warp_drive_context_enabled(app);

        // Build MCP context - either grouped by server or flat lists based on feature flag
        let mcp_context = if FeatureFlag::MCPGroupedServerContext.is_enabled() {
            // Group MCP tools and resources by server
            let templatable_manager = TemplatableMCPServerManager::as_ref(app);

            let mut active_servers: Vec<&TemplatableMCPServerInfo> = templatable_manager
                .get_active_templatable_servers()
                .values()
                .copied()
                .collect();

            // If file-based MCP servers are enabled, add active servers in scope of
            // the user's current working directory, and of every directory the
            // conversation has been in. A `cd` (the agent's own included) then
            // drops none of the servers the conversation was offered, so the
            // tools offered, which providers bind earlier turns to, stay the
            // same (#122).
            // The earlier directories' repositories are looked up once (see
            // `FileBasedMCPManager::repo_roots`).
            let cwd = session_context.current_working_directory().as_ref();
            let mut file_based_servers = HashMap::new();
            for directory in &conversation.directories {
                if Some(directory) != cwd {
                    file_based_servers.extend(
                        templatable_manager.get_active_file_based_servers_for_saved_directory(
                            Path::new(directory),
                            app,
                        ),
                    );
                }
            }
            if let Some(cwd) = cwd {
                file_based_servers
                    .extend(templatable_manager.get_active_file_based_servers(Path::new(cwd), app));
            }
            active_servers.extend(file_based_servers.into_values());

            // Include any ephemeral MCP servers started via the Uncaged CLI.
            active_servers.extend(
                templatable_manager
                    .get_active_cli_spawned_servers()
                    .values(),
            );

            let servers: Vec<MCPServer> = active_servers
                .into_iter()
                .map(|server| MCPServer {
                    name: server.name().to_string(),
                    description: server.description().unwrap_or_default().to_string(),
                    id: server.installation_id().to_string(),
                    resources: server.resources().to_vec(),
                    tools: server.tools().to_vec(),
                })
                .collect();

            if servers.is_empty() {
                None
            } else {
                #[allow(deprecated)]
                Some(MCPContext {
                    resources: vec![],
                    tools: vec![],
                    servers,
                })
            }
        } else {
            // Flat lists of resources and tools
            let templatable_mcp_manager = TemplatableMCPServerManager::as_ref(app);
            let resources = templatable_mcp_manager
                .resources()
                .cloned()
                .collect::<Vec<_>>();
            let tools = templatable_mcp_manager.tools().cloned().collect::<Vec<_>>();

            #[allow(deprecated)]
            (!resources.is_empty() || !tools.is_empty()).then_some(MCPContext {
                resources,
                tools,
                servers: vec![],
            })
        };

        let should_redact_secrets = get_secret_obfuscation_mode(app).should_redact_secret();

        let custom_model_routers = FeatureFlag::CustomModelRouters.is_enabled().then(|| {
            LLMPreferences::as_ref(app).custom_model_routers_for_request(
                &request_input.model_id,
                &request_input.coding_model_id,
            )
        });

        let app_execution_mode = AppExecutionMode::as_ref(app);
        let autonomy_level = if app_execution_mode.is_autonomous() {
            uncaged_agent_api::AutonomyLevel::Unsupervised
        } else {
            uncaged_agent_api::AutonomyLevel::Supervised
        };

        let isolation_level = if app_execution_mode.is_sandboxed() {
            uncaged_agent_api::IsolationLevel::Sandbox
        } else {
            uncaged_agent_api::IsolationLevel::None
        };

        let web_search_enabled =
            BlocklistAIPermissions::as_ref(app).get_web_search_enabled(app, terminal_view_id);
        let research_agent_enabled = app
            .private_user_preferences()
            .read_value("ResearchAgentEnabled")
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .unwrap_or_default();
        let ask_user_question_enabled = BlocklistAIPermissions::as_ref(app)
            .get_ask_user_question_setting(app, terminal_view_id)
            != crate::ai::execution_profiles::AskUserQuestionPermission::Never;

        let orchestration_enabled = ai_settings.is_orchestration_enabled(app)
            && BlocklistAIPermissions::as_ref(app)
                .get_run_agents_setting(app, terminal_view_id)
                .is_enabled()
            && session_context
                .session_type()
                .as_ref()
                .is_none_or(|t| matches!(t, crate::terminal::model::session::SessionType::Local));

        // Reconcile the persisted override against the active base model's
        // current `LLMContextWindow` instead of trusting whatever was stored
        // last. If the active model isn't configurable or has been removed
        // server-side, drop the override; otherwise clamp it to the model's
        // current `[min, max]` range. This closes the window between an
        // in-flight model metadata refresh and the next request.
        let context_window_limit = AIExecutionProfilesModel::as_ref(app)
            .active_profile(terminal_view_id, app)
            .data()
            .context_window_limit_for_request(app);

        Self {
            input: request_input.all_inputs().cloned().collect(),
            #[cfg(not(target_family = "wasm"))]
            provider_sessions: conversation.provider_sessions,
            conversation_token: conversation.server_conversation_token,
            forked_from_conversation_token: conversation.forked_from_conversation_token,
            ambient_agent_task_id: conversation.ambient_agent_task_id,
            tasks: conversation.tasks,
            existing_suggestions: conversation.existing_suggestions,
            context_window_limit,
            metadata,
            session_context,
            model: request_input.model_id.clone(),
            coding_model: request_input.coding_model_id.clone(),
            cli_agent_model: request_input.cli_agent_model_id.clone(),
            computer_use_model: request_input.computer_use_model_id.clone(),
            is_memory_enabled,
            warp_drive_context_enabled,
            mcp_context,
            planning_enabled: true,
            should_redact_secrets,
            custom_model_routers,
            autonomy_level,
            isolation_level,
            web_search_enabled,
            ask_user_question_enabled,
            research_agent_enabled,
            orchestration_enabled,
            supported_tools_override: request_input.supported_tools_override.clone(),
            parent_agent_id: None,
            agent_name: None,
        }
    }
}

/// Every directory the conversation has been in, as saved with the messages
/// of `tasks`: the local engine saves the terminal's working directory with
/// each user turn, each skill the user runs and each tool result it records,
/// and with the system queries it saves (Warp's server saves others, such as a hand-off's, whose
/// context the engine doesn't use).
pub(crate) fn conversation_directories<'a>(
    tasks: impl IntoIterator<Item = &'a uncaged_agent_api::Task>,
) -> BTreeSet<String> {
    tasks
        .into_iter()
        .flat_map(|task| &task.messages)
        .filter_map(|message| match message.message.as_ref()? {
            Message::UserQuery(query) => query.context.as_ref(),
            Message::SystemQuery(query) => match query.r#type.as_ref()? {
                SystemQueryType::CreateNewProject(_)
                | SystemQueryType::CloneRepository(_)
                | SystemQueryType::SummarizeConversation(_)
                | SystemQueryType::ResumeConversation(_) => query.context.as_ref(),
                SystemQueryType::AutoCodeDiff(_)
                | SystemQueryType::GeneratePassiveSuggestions(_)
                | SystemQueryType::FetchReviewComments(_)
                | SystemQueryType::HandoffRehydration(_) => None,
            },
            Message::ToolCallResult(result) => result.context.as_ref(),
            Message::InvokeSkill(invoked) => invoked.user_query.as_ref()?.context.as_ref(),
            // The engine saves no other message with a context. A passive
            // suggestion's result has one, but only Warp's server saved those.
            Message::AgentOutput(_)
            | Message::ToolCall(_)
            | Message::ServerEvent(_)
            | Message::UpdateTodos(_)
            | Message::AgentReasoning(_)
            | Message::Summarization(_)
            | Message::CodeReview(_)
            | Message::UpdateReviewComments(_)
            | Message::WebSearch(_)
            | Message::WebFetch(_)
            | Message::DebugOutput(_)
            | Message::ArtifactEvent(_)
            | Message::MessagesReceivedFromAgents(_)
            | Message::ModelUsed(_)
            | Message::EventsFromAgents(_)
            | Message::PassiveSuggestionResult(_)
            | Message::OrchestrationConfigSnapshot(_) => None,
        })
        .filter_map(|context| context.directory.as_ref())
        .map(|directory| directory.pwd.clone())
        .filter(|pwd| !pwd.is_empty())
        .collect()
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
