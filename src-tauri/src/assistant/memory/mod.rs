pub(crate) mod desktop;
pub(in crate::assistant) mod organize;
pub(crate) mod policy;
mod store;
pub(in crate::assistant) mod turn;
pub(in crate::assistant) mod writing;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::collections::BTreeMap;

pub(crate) use store::Store;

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
    Project { name: String, path: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Source {
    Auto,
    Manual,
    Edited,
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
    pub(crate) topics: Vec<TopicView>,
    #[cfg(test)]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) candidate_redirects: BTreeMap<u64, u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TopicView {
    pub(crate) scope: Scope,
    pub(crate) condition: Option<String>,
    pub(crate) candidates: Vec<CandidateView>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CandidateView {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) available: bool,
    pub(crate) updated_at: u64,
    pub(crate) source: Source,
    pub(crate) memory_type: MemoryType,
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
