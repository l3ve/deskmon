mod writing;

use super::{
    policy::{field, MAX_TEXT},
    CandidateView, Evidence, MemoryType, SavedEntry, Scope, Snapshot, Source, TopicView,
};
use crate::platform::atomic_file::{self, Access};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

const FORMAT_VERSION: u8 = 1;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EVIDENCE_KEY_BYTES: usize = 512;
const MAX_BATCH_ENTRIES: usize = 64;
const AUTO_WEIGHT: f64 = 1.0;
const LATEST_BONUS: f64 = 0.5;

pub(crate) struct Store {
    path: PathBuf,
    database: Mutex<Database>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Database {
    version: u8,
    revision: u64,
    next_id: u64,
    last_timestamp: u64,
    projects: Vec<Project>,
    topics: Vec<Topic>,
    receipts: Vec<Receipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    manual_claims: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    candidate_redirects: BTreeMap<u64, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    section_trailing: BTreeMap<MemoryType, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    organized_sections: Option<String>,
}

impl Default for Database {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            revision: 0,
            next_id: 1,
            last_timestamp: 0,
            projects: Vec::new(),
            topics: Vec::new(),
            receipts: Vec::new(),
            manual_claims: BTreeMap::new(),
            candidate_redirects: BTreeMap::new(),
            section_trailing: BTreeMap::new(),
            organized_sections: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Project {
    id: u64,
    name: String,
    path: Option<String>,
}

impl From<&Project> for Scope {
    fn from(project: &Project) -> Self {
        Self::Project {
            name: project.name.clone(),
            path: project.path.clone(),
        }
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Topic {
    id: u64,
    project: Option<u64>,
    title: String,
    condition: Option<String>,
    candidates: Vec<Candidate>,
    revoked: Vec<Candidate>,
    latest: Option<u64>,
    paused_total: Option<f64>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Candidate {
    id: u64,
    text: String,
    weight: f64,
    updated_at: u64,
    last_evidence: Option<u64>,
    source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_type: Option<MemoryType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    section_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fact_quotes: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Receipt {
    source: Source,
    key: String,
    candidate_ids: Vec<u64>,
}

impl Store {
    pub(crate) fn open(path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            database: Mutex::new(read_database(&path)?),
            path,
        })
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot, String> {
        Ok(self.lock()?.snapshot())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Database>, String> {
        self.database
            .lock()
            .map_err(|_| "个性记忆暂时不可用".into())
    }

    fn commit(&self, current: &mut Database, mut next: Database) -> Result<(), String> {
        next.revision += 1;
        write_database(&self.path, &next)?;
        *current = next;
        Ok(())
    }
}

impl Database {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            revision: self.revision,
            topics: self
                .topics
                .iter()
                .filter_map(|topic| topic.view(&self.projects))
                .collect(),
            #[cfg(test)]
            candidate_redirects: self.live_candidate_redirects(),
        }
    }

    fn check_revision(&self, expected: u64) -> Result<(), String> {
        if self.revision == expected {
            Ok(())
        } else {
            Err("个性记忆已更新，请刷新后重试".into())
        }
    }

    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn timestamp(&mut self) -> u64 {
        let now = chrono::Utc::now()
            .timestamp_millis()
            .try_into()
            .unwrap_or(0);
        self.last_timestamp = self.last_timestamp.saturating_add(1).max(now);
        self.last_timestamp
    }

    fn location(&self, id: u64) -> Result<(usize, usize), String> {
        self.topics
            .iter()
            .enumerate()
            .find_map(|(topic_index, topic)| {
                topic
                    .candidates
                    .iter()
                    .position(|candidate| candidate.id == id)
                    .map(|candidate_index| (topic_index, candidate_index))
            })
            .ok_or_else(|| "这条个性记忆已不可用".into())
    }

    fn saved_entries(&self, ids: &[u64]) -> Vec<SavedEntry> {
        let mut seen = HashSet::new();
        ids.iter()
            .filter_map(|&id| self.canonical_candidate(id))
            .filter(|&id| seen.insert(id))
            .filter_map(|id| {
                let (topic, candidate) = self.location(id).ok()?;
                let topic = &self.topics[topic];
                Some(SavedEntry {
                    topic_id: topic.id,
                    candidate_id: id,
                    text: topic.candidates[candidate].text.clone(),
                    memory_type: topic.candidates[candidate].memory_type,
                })
            })
            .collect()
    }

    fn canonical_candidate(&self, mut id: u64) -> Option<u64> {
        for _ in 0..=self.candidate_redirects.len() {
            match self.candidate_redirects.get(&id) {
                Some(&next) => id = next,
                None => return Some(id),
            }
        }
        None
    }

    #[cfg(test)]
    fn live_candidate_redirects(&self) -> BTreeMap<u64, u64> {
        if self.candidate_redirects.is_empty() {
            return BTreeMap::new();
        }
        let live: HashSet<_> = self
            .topics
            .iter()
            .flat_map(|topic| topic.candidates.iter().map(|candidate| candidate.id))
            .collect();
        self.candidate_redirects
            .keys()
            .filter_map(|&id| {
                let target = self.canonical_candidate(id)?;
                live.contains(&target).then_some((id, target))
            })
            .collect()
    }

    fn remove_candidate(&mut self, index: usize, candidate: usize) -> Candidate {
        let topic = &mut self.topics[index];
        let removed = topic.candidates.remove(candidate);
        if topic.latest == Some(removed.id) {
            topic.latest = None;
        }
        if topic.candidates.is_empty() {
            self.topics.remove(index);
        }
        removed
    }
}

impl Topic {
    fn new(id: u64, project: Option<u64>, title: String, condition: Option<String>) -> Self {
        Self {
            id,
            project,
            title,
            condition,
            candidates: Vec::new(),
            revoked: Vec::new(),
            latest: None,
            paused_total: None,
        }
    }

    fn effective(&self, candidate: &Candidate) -> f64 {
        candidate.weight
            + if candidate.weight > 0.0 && self.latest == Some(candidate.id) {
                LATEST_BONUS
            } else {
                0.0
            }
    }

    fn view(&self, projects: &[Project]) -> Option<TopicView> {
        let mut ranked: Vec<_> = self
            .candidates
            .iter()
            .filter_map(|candidate| {
                Some((candidate, candidate.memory_type?, self.effective(candidate)))
            })
            .collect();
        if ranked.is_empty() {
            return None;
        }
        ranked.sort_by(|(a, _, a_score), (b, _, b_score)| {
            b_score
                .total_cmp(a_score)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        let scope = self
            .project
            .and_then(|id| projects.iter().find(|project| project.id == id))
            .map_or(Scope::Global, Scope::from);
        Some(TopicView {
            scope,
            condition: self.condition.clone(),
            candidates: ranked
                .into_iter()
                .map(|(candidate, memory_type, score)| CandidateView {
                    id: candidate.id,
                    text: candidate.text.clone(),
                    available: score > 0.0,
                    updated_at: candidate.updated_at,
                    source: candidate.source,
                    memory_type,
                    fact_quotes: candidate.fact_quotes.clone(),
                })
                .collect(),
        })
    }
}

fn folded(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['。', '.', '！', '!', '？', '?', '；', ';', '，', ','])
        .trim_end()
        .to_lowercase()
}

fn bounded(value: &str, maximum: usize, label: &str) -> Result<String, String> {
    field(value, maximum)
        .map(|_| value.trim().into())
        .ok_or_else(|| format!("{label}为空、过长或包含无效字符"))
}

fn read_database(path: &Path) -> Result<Database, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Database::default()),
        Err(error) => return storage_read_error(error),
    };
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES as u64 {
        return Err("个性记忆文件类型或大小无效".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("个性记忆文件权限不安全".into());
        }
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut data))
        .or_else(storage_read_error)?;
    if data.len() > MAX_FILE_BYTES {
        return Err("个性记忆文件超出大小限制".into());
    }
    let database: Database = serde_json::from_slice(&data).map_err(|_| "个性记忆文件格式无效")?;
    if database.version != FORMAT_VERSION {
        return Err("当前版本不支持此个性记忆文件".into());
    }
    let project_ids: HashSet<_> = database.projects.iter().map(|project| project.id).collect();
    if project_ids.len() != database.projects.len()
        || database
            .topics
            .iter()
            .any(|topic| topic.project.is_some_and(|id| !project_ids.contains(&id)))
    {
        return Err("个性记忆文件的项目作用域无效".into());
    }
    Ok(database)
}

fn storage_read_error<T>(error: io::Error) -> Result<T, String> {
    Err(format!("无法读取个性记忆：{error}"))
}

fn write_database(path: &Path, database: &Database) -> Result<(), String> {
    let data = serde_json::to_vec(database).map_err(|_| "无法编码个性记忆")?;
    if data.len() > MAX_FILE_BYTES {
        return Err("个性记忆已达到存储上限".into());
    }
    if let Some(parent) = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| format!("无法创建个性记忆目录：{error}"))?;
    }
    atomic_file::replace(path, Access::Private, |file| file.write_all(&data))
        .map_err(|error| format!("无法保存个性记忆：{error}"))
}
