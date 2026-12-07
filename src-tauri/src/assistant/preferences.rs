use super::{document_collection, permissions::ToolPermissions, skills::SkillRegistry};
use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_SYSTEM_PROMPT: &str = "你是 Deskmon 桌面助手，用用户的语言回复。";

pub(super) fn default_system_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AssistantPreferences {
    #[serde(default, rename = "assistantTraceEnabled")]
    pub(crate) trace_enabled: bool,
    #[serde(default = "default_system_prompt", rename = "assistantSystemPrompt")]
    pub(crate) system_prompt: String,
    #[serde(
        default,
        deserialize_with = "ToolPermissions::deserialize_stored",
        rename = "assistantToolPermissions"
    )]
    pub(crate) tool_permissions: ToolPermissions,
    #[serde(default, rename = "assistantSkills")]
    pub(crate) skills: SkillRegistry,
    #[serde(default, rename = "assistantDocumentCollection")]
    pub(crate) document_collection: document_collection::Preferences,
}

impl Default for AssistantPreferences {
    fn default() -> Self {
        Self {
            trace_enabled: false,
            system_prompt: default_system_prompt(),
            tool_permissions: ToolPermissions::default(),
            skills: SkillRegistry::default(),
            document_collection: document_collection::Preferences::default(),
        }
    }
}

impl AssistantPreferences {
    pub(crate) fn set_system_prompt(&mut self, prompt: Option<String>) {
        self.system_prompt = prompt.unwrap_or_else(default_system_prompt);
    }
}
