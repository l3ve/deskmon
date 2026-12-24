mod approval;
mod archive;
mod attachment_edit;
mod attachments;
mod compaction;
mod context;
pub(crate) mod desktop;
pub(crate) mod document_collection;
mod execution;
pub(crate) mod memory;
mod permissions;
mod persistence;
mod preferences;
mod session;
pub(crate) mod skills;
mod tool_history;
mod tools;
mod trace;
mod turn;

pub(crate) use desktop::{configure_trace, tool_permissions_changed, Assistant};
pub(crate) use permissions::ToolPermissionsPatch;

pub(crate) use preferences::AssistantPreferences;
#[cfg(test)]
pub(crate) use preferences::DEFAULT_SYSTEM_PROMPT;
