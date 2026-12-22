mod organization;
mod writing;

pub(crate) use organization::{OrganizationPreview, ORGANIZATION_PROMPT};
use organization::{OrganizationRun, OrganizationUndo};

use super::{
    policy::{
        field, AUTO_WEIGHT, LATEST_BONUS, MANUAL_WEIGHT, MAX_PROJECT_PATH, MAX_TERM, MAX_TEXT,
    },
    Action, ApplyResult, CandidateView, Draft, Evidence, MemoryType, SavedEntry, Scope,
    ScopeTarget, Snapshot, Source, TopicView,
};
use crate::platform::atomic_file::{self, Access};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

const FORMAT_VERSION: u8 = 1;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EVIDENCE_KEY_BYTES: usize = 512;
const MAX_BATCH_ENTRIES: usize = 64;

pub(crate) struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    database: Database,
    undo: Option<Deletion>,
    organization: Option<OrganizationRun>,
    organization_undo: Option<OrganizationUndo>,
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
            id: project.id,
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

#[derive(Clone)]
struct Deletion {
    index: usize,
    previous: Topic,
    remaining: Option<Topic>,
}

struct Proposal {
    topic: String,
    condition: Option<String>,
    text: String,
    replace: bool,
}

type GroupKey = (Option<u64>, String, Option<String>);

impl Store {
    pub(crate) fn open(path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            state: Mutex::new(State {
                database: read_database(&path)?,
                undo: None,
                organization: None,
                organization_undo: None,
            }),
            path,
        })
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot, String> {
        Ok(self.lock()?.snapshot())
    }

    pub(super) fn refresh_saved(&self, saved: &[SavedEntry]) -> Result<Vec<SavedEntry>, String> {
        let ids: Vec<_> = saved.iter().map(|entry| entry.candidate_id).collect();
        Ok(self.lock()?.database.saved_entries(&ids))
    }

    pub(crate) fn apply(
        &self,
        drafts: Vec<Draft>,
        evidence: Evidence,
        expected_revision: u64,
    ) -> Result<ApplyResult, String> {
        if evidence.source == Source::Edited {
            return Err("编辑个性记忆需要使用管理入口".into());
        }
        if drafts.len() > MAX_BATCH_ENTRIES
            || evidence.key.is_empty()
            || evidence.key.len() > MAX_EVIDENCE_KEY_BYTES
        {
            return Err("个性记忆提交超出允许范围".into());
        }
        let mut state = self.lock()?;
        if let Some(receipt) = state
            .database
            .receipts
            .iter()
            .find(|entry| entry.source == evidence.source && entry.key == evidence.key)
        {
            return Ok(ApplyResult {
                saved: state.database.saved_entries(&receipt.candidate_ids),
                snapshot: state.snapshot(),
            });
        }
        if evidence.source == Source::Manual {
            return self.apply_manual(&mut state, drafts, &evidence.key, expected_revision);
        }
        state.database.check_revision(expected_revision)?;
        let mut next = state.database.clone();
        let groups = next.group_proposals(drafts)?;
        let mut ids = Vec::new();
        for (key, proposals) in groups {
            if let Some(proposal) = unambiguous_proposal(proposals) {
                ids.push(next.add_evidence(key.0, proposal, Source::Auto, AUTO_WEIGHT));
            }
        }
        if !ids.is_empty() {
            next.receipts.push(Receipt {
                source: evidence.source,
                key: evidence.key,
                candidate_ids: ids.clone(),
            });
            self.commit(&mut state, next)?;
        }
        Ok(ApplyResult {
            saved: state.database.saved_entries(&ids),
            snapshot: state.snapshot(),
        })
    }

    fn apply_manual(
        &self,
        state: &mut State,
        drafts: Vec<Draft>,
        selection: &str,
        expected_revision: u64,
    ) -> Result<ApplyResult, String> {
        let mut next = state.database.clone();
        let mut ids = Vec::new();
        let mut changed = false;
        for (group, proposals) in next.group_proposals(drafts)? {
            let Some(proposal) = unambiguous_proposal(proposals) else {
                continue;
            };
            let claim = manual_claim(selection, &group, &proposal.text)?;
            if let Some(&id) = next.manual_claims.get(&claim) {
                ids.push(id);
            } else {
                if !changed {
                    state.database.check_revision(expected_revision)?;
                    changed = true;
                }
                let id = next.add_evidence(group.0, proposal, Source::Manual, MANUAL_WEIGHT);
                next.manual_claims.insert(claim, id);
                ids.push(id);
            }
        }
        if changed {
            self.commit(state, next)?;
        }
        Ok(ApplyResult {
            saved: state.database.saved_entries(&ids),
            snapshot: state.snapshot(),
        })
    }

    pub(crate) fn mutate(
        &self,
        action: Action,
        expected_revision: u64,
    ) -> Result<Snapshot, String> {
        let mut state = self.lock()?;
        if matches!(action, Action::UndoOrganization) {
            return self.undo_organization(&mut state);
        }
        state.database.check_revision(expected_revision)?;
        let mut next = state.database.clone();
        let replace_target = matches!(action, Action::MoveReplace { .. });
        match action {
            Action::Delete { id } => {
                let undo = next.delete(id)?;
                self.commit(&mut state, next)?;
                state.undo = Some(undo);
            }
            Action::Undo => {
                let undo = state
                    .undo
                    .as_ref()
                    .filter(|deletion| deletion.can_restore(&next))
                    .ok_or("这次删除已无法撤销，请刷新个性记忆")?;
                undo.restore(&mut next);
                self.commit(&mut state, next)?;
                state.undo = None;
            }
            Action::UndoOrganization => unreachable!(),
            Action::Replace { id, text } => {
                next.replace(id, text)?;
                self.commit(&mut state, next)?;
            }
            Action::Confidence { id, value } => {
                next.set_confidence(id, value)?;
                self.commit(&mut state, next)?;
            }
            Action::Move { id, scope } | Action::MoveReplace { id, scope } => {
                if next.move_candidate(id, scope, replace_target)? {
                    self.commit(&mut state, next)?;
                }
            }
        }
        Ok(state.snapshot())
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state.lock().map_err(|_| "个性记忆暂时不可用".into())
    }

    fn commit(&self, current: &mut State, mut next: Database) -> Result<(), String> {
        next.revision += 1;
        write_database(&self.path, &next)?;
        organization::record_commit(current, &next);
        current.database = next;
        Ok(())
    }
}

impl State {
    fn snapshot(&self) -> Snapshot {
        let mut scopes = vec![Scope::Global];
        scopes.extend(self.database.projects.iter().map(Scope::from));
        Snapshot {
            revision: self.database.revision,
            scopes,
            topics: self
                .database
                .topics
                .iter()
                .map(|topic| topic.view(&self.database.projects))
                .collect(),
            can_undo_organization: self.organization_undo.is_some(),
            candidate_redirects: self.database.live_candidate_redirects(),
            can_undo: self
                .undo
                .as_ref()
                .is_some_and(|undo| undo.can_restore(&self.database)),
        }
    }
}

impl Database {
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

    fn resolve_scope(&mut self, target: ScopeTarget) -> Result<Option<u64>, String> {
        match target {
            ScopeTarget::Global => Ok(None),
            ScopeTarget::Project { id } if self.projects.iter().any(|scope| scope.id == id) => {
                Ok(Some(id))
            }
            ScopeTarget::Project { .. } => Err("所选项目已不可用，请重新选择作用域".into()),
            ScopeTarget::NewProject { name, path } => {
                let name = bounded(&name, MAX_TERM, "项目名称")?;
                let path = path.as_deref().map(project_path).transpose()?.flatten();
                if let Some(found) = self.projects.iter().find(|project| match &path {
                    Some(path) => project.path.as_ref() == Some(path),
                    None => project.path.is_none() && folded(&project.name) == folded(&name),
                }) {
                    return Ok(Some(found.id));
                }
                let id = self.id();
                self.projects.push(Project { id, name, path });
                Ok(Some(id))
            }
        }
    }

    fn group_proposals(
        &mut self,
        drafts: Vec<Draft>,
    ) -> Result<BTreeMap<GroupKey, Vec<Proposal>>, String> {
        let mut groups: BTreeMap<GroupKey, Vec<Proposal>> = BTreeMap::new();
        for draft in drafts {
            let project = self.resolve_scope(draft.scope)?;
            let topic = bounded(&draft.topic, MAX_TERM, "记忆主题")?;
            let condition = draft
                .condition
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(|value| bounded(value, MAX_TERM, "适用条件"))
                .transpose()?;
            let text = bounded(&draft.text, MAX_TEXT, "记忆内容")?;
            groups
                .entry(group_key(project, &topic, condition.as_deref()))
                .or_default()
                .push(Proposal {
                    topic,
                    condition,
                    text,
                    replace: draft.replace,
                });
        }
        Ok(groups)
    }

    fn topic_index(
        &self,
        project: Option<u64>,
        title: &str,
        condition: Option<&str>,
    ) -> Option<usize> {
        let key = group_key(project, title, condition);
        self.topics.iter().position(|topic| topic.key() == key)
    }

    fn find_or_add_topic(
        &mut self,
        project: Option<u64>,
        title: String,
        condition: Option<String>,
    ) -> usize {
        if let Some(index) = self.topic_index(project, &title, condition.as_deref()) {
            return index;
        }
        let id = self.id();
        let index = self.topics.len();
        self.topics.push(Topic::new(id, project, title, condition));
        index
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

    fn add_evidence(
        &mut self,
        project: Option<u64>,
        proposal: Proposal,
        source: Source,
        weight: f64,
    ) -> u64 {
        let topic_index = self.find_or_add_topic(project, proposal.topic, proposal.condition);
        let time = self.timestamp();
        let id = self.candidate_id(topic_index, &proposal.text);
        let topic = &mut self.topics[topic_index];
        let mut candidate = topic.take_or_create(id, proposal.text, source, time);
        if proposal.replace {
            topic.revoked.append(&mut topic.candidates);
        }
        candidate.weight += weight;
        candidate.source = source;
        candidate.updated_at = time;
        candidate.last_evidence = Some(time);
        topic.latest = Some(id);
        topic.paused_total = None;
        topic.candidates.push(candidate);
        id
    }

    fn candidate_id(&mut self, topic_index: usize, text: &str) -> u64 {
        let key = folded(text);
        self.topics[topic_index]
            .candidates
            .iter()
            .filter(|candidate| folded(&candidate.text) == key)
            .max_by_key(|candidate| candidate.weight > 0.0)
            .map(|candidate| candidate.id)
            .unwrap_or_else(|| self.id())
    }

    fn replace(&mut self, original: u64, text: String) -> Result<(), String> {
        let text = bounded(&text, MAX_TEXT, "记忆内容")?;
        let (index, _) = self.location(original)?;
        let id = self.candidate_id(index, &text);
        let time = self.timestamp();
        let topic = &mut self.topics[index];
        let mut chosen = topic.take_or_create(id, text.clone(), Source::Edited, time);
        if chosen.text != text {
            chosen.fact_quotes.clear();
        }
        chosen.text = text;
        chosen.source = Source::Edited;
        chosen.updated_at = time;
        topic.activate_replacement(chosen);
        Ok(())
    }

    fn set_confidence(&mut self, id: u64, requested: u8) -> Result<(), String> {
        if requested > 100 {
            return Err("置信度须在 0% 到 100% 之间".into());
        }
        let (topic_index, index) = self.location(id)?;
        let time = self.timestamp();
        self.topics[topic_index].set_confidence(index, requested, time)
    }

    fn delete(&mut self, id: u64) -> Result<Deletion, String> {
        let (index, candidate) = self.location(id)?;
        let previous = self.topics[index].clone();
        self.remove_candidate(index, candidate);
        Ok(Deletion {
            index,
            remaining: self
                .topics
                .iter()
                .find(|topic| topic.id == previous.id)
                .cloned(),
            previous,
        })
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

    fn move_candidate(
        &mut self,
        id: u64,
        target: ScopeTarget,
        replace: bool,
    ) -> Result<bool, String> {
        let (source, index) = self.location(id)?;
        let project = self.resolve_scope(target)?;
        let topic = &self.topics[source];
        if topic.project == project {
            return Ok(false);
        }
        let (title, condition) = (topic.title.clone(), topic.condition.clone());
        let carried_latest = topic.latest == Some(id);
        let mut moved = self.remove_candidate(source, index);
        moved.updated_at = self.timestamp();
        moved.source = Source::Edited;
        let destination = self.find_or_add_topic(project, title, condition);
        self.topics[destination].receive_candidate(moved, carried_latest, replace);
        Ok(true)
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

    fn key(&self) -> GroupKey {
        group_key(self.project, &self.title, self.condition.as_deref())
    }

    fn take_or_create(&mut self, id: u64, text: String, source: Source, time: u64) -> Candidate {
        if let Some(index) = self
            .candidates
            .iter()
            .position(|candidate| candidate.id == id)
        {
            return self.candidates.remove(index);
        }
        Candidate {
            id,
            text,
            weight: 0.0,
            updated_at: time,
            last_evidence: None,
            source,
            memory_type: None,
            section_prefix: None,
            fact_quotes: Vec::new(),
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

    fn set_confidence(&mut self, index: usize, requested: u8, time: u64) -> Result<(), String> {
        let scores: Vec<_> = self
            .candidates
            .iter()
            .map(|candidate| self.effective(candidate))
            .collect();
        let total = scores.iter().sum::<f64>();
        let others = scores
            .iter()
            .enumerate()
            .filter(|(position, _)| *position != index)
            .map(|(_, score)| score)
            .sum::<f64>();
        if others == 0.0 && (1..100).contains(&requested) {
            return Err(
                "只有一条可用词条时可设为 0% 或 100%，请先启用其他词条以分配剩余分数".into(),
            );
        }
        let total = if total == 0.0 {
            self.paused_total.unwrap_or(AUTO_WEIGHT)
        } else {
            total
        };
        let selected = total * (f64::from(requested) / 100.0);
        let remainder = total - selected;
        for (position, candidate) in self.candidates.iter_mut().enumerate() {
            candidate.weight = if position == index {
                candidate.updated_at = time;
                candidate.source = Source::Edited;
                selected
            } else if others > 0.0 {
                scores[position] / others * remainder
            } else {
                0.0
            };
        }
        self.latest = None;
        self.paused_total = (requested == 0 && others == 0.0).then_some(total);
        Ok(())
    }

    fn activate_replacement(&mut self, mut chosen: Candidate) {
        self.revoked.append(&mut self.candidates);
        if chosen.weight == 0.0 {
            chosen.weight = self.paused_total.unwrap_or(AUTO_WEIGHT);
        }
        self.latest = None;
        self.paused_total = None;
        self.candidates.push(chosen);
    }

    fn receive_candidate(&mut self, mut moved: Candidate, carried_latest: bool, replace: bool) {
        let latest_evidence = self
            .candidates
            .iter()
            .find(|candidate| Some(candidate.id) == self.latest)
            .and_then(|candidate| candidate.last_evidence);
        let marker_wins = carried_latest && moved.last_evidence >= latest_evidence;
        let key = folded(&moved.text);
        if let Some(index) = self
            .candidates
            .iter()
            .position(|candidate| folded(&candidate.text) == key)
        {
            let merged = self.candidates.remove(index);
            if !replace {
                moved.id = merged.id;
            }
            moved.weight += merged.weight;
            moved.last_evidence = moved.last_evidence.max(merged.last_evidence);
        }
        if replace {
            self.activate_replacement(moved);
            return;
        }
        if marker_wins {
            self.latest = Some(moved.id);
        }
        if moved.weight > 0.0 {
            self.paused_total = None;
        }
        self.candidates.push(moved);
    }

    fn view(&self, projects: &[Project]) -> TopicView {
        let mut ranked: Vec<_> = self
            .candidates
            .iter()
            .map(|candidate| (candidate, self.effective(candidate)))
            .collect();
        ranked.sort_by(|(a, a_score), (b, b_score)| {
            b_score
                .total_cmp(a_score)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        let weights: Vec<_> = ranked.iter().map(|(_, weight)| *weight).collect();
        let confidences = confidences(&weights);
        let scope = self
            .project
            .and_then(|id| projects.iter().find(|project| project.id == id))
            .map_or(Scope::Global, Scope::from);
        TopicView {
            id: self.id,
            scope,
            title: self.title.clone(),
            condition: self.condition.clone(),
            candidates: ranked
                .into_iter()
                .zip(confidences)
                .map(|((candidate, score), confidence)| candidate.view(confidence, score > 0.0))
                .collect(),
            revoked: self
                .revoked
                .iter()
                .map(|candidate| candidate.view(0, false))
                .collect(),
        }
    }
}

impl Candidate {
    fn view(&self, confidence: u8, available: bool) -> CandidateView {
        CandidateView {
            id: self.id,
            text: self.text.clone(),
            confidence,
            available,
            updated_at: self.updated_at,
            source: self.source,
            memory_type: self.memory_type,
            fact_quotes: self.fact_quotes.clone(),
        }
    }
}

impl Deletion {
    fn can_restore(&self, database: &Database) -> bool {
        let matching = database.topic_index(
            self.previous.project,
            &self.previous.title,
            self.previous.condition.as_deref(),
        );
        matching.map(|index| &database.topics[index]) == self.remaining.as_ref()
    }

    fn restore(&self, database: &mut Database) {
        if let Some(index) = database
            .topics
            .iter()
            .position(|topic| topic.id == self.previous.id)
        {
            database.topics[index] = self.previous.clone();
        } else {
            let index = self.index.min(database.topics.len());
            database.topics.insert(index, self.previous.clone());
        }
    }
}

fn unambiguous_proposal(mut proposals: Vec<Proposal>) -> Option<Proposal> {
    if let Some(final_correction) = proposals.iter().rposition(|proposal| proposal.replace) {
        return Some(proposals.swap_remove(final_correction));
    }
    let first = folded(&proposals.first()?.text);
    proposals
        .iter()
        .all(|proposal| folded(&proposal.text) == first)
        .then(|| proposals.swap_remove(0))
}

fn manual_claim(selection: &str, group: &GroupKey, text: &str) -> Result<String, String> {
    // Fingerprinting keeps deleted memory text out of receipts.
    let parts = serde_json::to_vec(&(selection, group, folded(text)))
        .map_err(|_| "无法编码个性记忆的手动确认".to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(parts)))
}

fn group_key(project: Option<u64>, title: &str, condition: Option<&str>) -> GroupKey {
    (project, folded(title), condition.map(folded))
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

fn project_path(value: &str) -> Result<Option<String>, String> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    let value = bounded(value, MAX_PROJECT_PATH, "项目路径")?;
    let path = Path::new(&value);
    if !path.is_absolute() {
        return Err("项目路径必须是绝对路径".into());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            part => normalized.push(part),
        }
    }
    Ok(Some(normalized.to_string_lossy().into_owned()))
}

fn confidences(weights: &[f64]) -> Vec<u8> {
    let total: f64 = weights.iter().sum();
    if total == 0.0 {
        return vec![0; weights.len()];
    }
    let shares: Vec<_> = weights
        .iter()
        .map(|weight| weight / total * 100.0)
        .collect();
    let mut rounded: Vec<u8> = shares.iter().map(|share| share.floor() as u8).collect();
    let assigned: usize = rounded.iter().map(|&value| usize::from(value)).sum();
    let mut by_remainder: Vec<_> = (0..weights.len()).collect();
    by_remainder.sort_by(|&a, &b| shares[b].fract().total_cmp(&shares[a].fract()));
    for index in by_remainder
        .into_iter()
        .take(100_usize.saturating_sub(assigned))
    {
        rounded[index] += 1;
    }
    rounded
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
