//! The Agent's read-only access to the directory authorized as a document collection.

mod coverage;
pub(crate) mod desktop;
mod index;
mod passages;
mod root;
mod runtime;
mod search;
mod semantic_index;
mod semantic_model;
#[cfg(all(test, target_os = "macos"))]
pub(in crate::assistant) mod tests;
mod turn;
mod watch;

const STORAGE_DIRECTORY: &str = "document-collection";

pub(super) use coverage::Report;
pub(super) use index::Snapshot;
pub(super) use root::CollectionRoot;
pub(crate) use root::{Preferences, RetrievalMode};
pub(crate) use runtime::Runtime;
pub(super) use turn::{
    coverage_definition, definition, is_collection_tool, remove_tool_history, resolve_markers,
    Citation, Turn, CHECK_TOOL_NAME, GUIDANCE, TOOL_NAME,
};

#[cfg(test)]
pub(in crate::assistant) mod test_fixtures;
