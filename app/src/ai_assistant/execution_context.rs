use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::terminal::model::session::{Session, SessionType};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarpAiOsContext {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub category: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub distribution: Option<String>,
}

/// The execution context of the active session. This struct
/// is sent as a JSON blob in our AI prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarpAiExecutionContext {
    pub os: WarpAiOsContext,
    pub shell_name: String,

    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub shell_version: Option<String>,

    /// Whether the shell runs on another host than the app, such as over SSH or in a container.
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub is_remote: bool,
}

impl WarpAiExecutionContext {
    pub fn new(session: &Arc<Session>) -> Self {
        WarpAiExecutionContext {
            os: WarpAiOsContext {
                category: session.host_info().os_category.clone(),
                distribution: session.host_info().linux_distribution.clone(),
            },
            shell_name: session.shell().shell_type().name().to_owned(),
            shell_version: session.shell().version().clone(),
            is_remote: matches!(session.session_type(), SessionType::WarpifiedRemote),
        }
    }
}
impl WarpAiExecutionContext {
    pub fn to_json_string(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }
}
