pub(crate) mod desktop;
pub(in crate::assistant) mod organize;
pub(crate) mod policy;
mod store;
pub(in crate::assistant) mod turn;
pub(in crate::assistant) mod writing;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) use store::{OrganizationPreview, Store, ORGANIZATION_PROMPT};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) enum MemoryType {
    #[serde(rename = "个人背景")]
    Background,
    #[serde(rename = "偏好与习惯")]
    Preference,
    #[serde(rename = "持续事项")]
    OngoingMatter,
    #[serde(rename = "常用做法")]
    Procedure,
}

impl MemoryType {
    pub(super) const ALL: [Self; 4] = [
        Self::Background,
        Self::Preference,
        Self::OngoingMatter,
        Self::Procedure,
    ];
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SectionSnapshot {
    revision: u64,
    sections: [Section; 4],
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Section {
    memory_type: MemoryType,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Scope {
    Global,
    Project {
        id: u64,
        name: String,
        path: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ScopeTarget {
    Global,
    Project { id: u64 },
    NewProject { name: String, path: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Source {
    Auto,
    Manual,
    Edited,
}

#[derive(Clone, Debug)]
pub(crate) struct Draft {
    pub(crate) scope: ScopeTarget,
    pub(crate) topic: String,
    pub(crate) condition: Option<String>,
    pub(crate) text: String,
    pub(crate) replace: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Evidence {
    pub(crate) source: Source,
    pub(crate) key: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub(crate) revision: u64,
    pub(crate) scopes: Vec<Scope>,
    pub(crate) topics: Vec<TopicView>,
    pub(crate) can_undo: bool,
    pub(crate) can_undo_organization: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) candidate_redirects: BTreeMap<u64, u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TopicView {
    pub(crate) id: u64,
    pub(crate) scope: Scope,
    pub(crate) title: String,
    pub(crate) condition: Option<String>,
    pub(crate) candidates: Vec<CandidateView>,
    pub(crate) revoked: Vec<CandidateView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CandidateView {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) confidence: u8,
    pub(crate) available: bool,
    pub(crate) updated_at: u64,
    pub(crate) source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_type: Option<MemoryType>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) fact_quotes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedEntry {
    pub(crate) topic_id: u64,
    pub(crate) candidate_id: u64,
    pub(crate) text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) memory_type: Option<MemoryType>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ApplyResult {
    pub(crate) saved: Vec<SavedEntry>,
    pub(crate) snapshot: Snapshot,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum Action {
    Replace { id: u64, text: String },
    Confidence { id: u64, value: u8 },
    Move { id: u64, scope: ScopeTarget },
    MoveReplace { id: u64, scope: ScopeTarget },
    Delete { id: u64 },
    Undo,
    UndoOrganization,
}
