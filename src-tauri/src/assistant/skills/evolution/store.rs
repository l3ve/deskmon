use super::versions::{self, Bundle, Diff, PendingWrite, Version};
use crate::platform::atomic_file;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

pub(super) const THRESHOLD: usize = 3;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct State {
    pub(super) tasks: BTreeMap<String, Task>,
    pub(super) workflows: BTreeMap<String, Workflow>,
    pub(super) skills: BTreeMap<String, SkillState>,
    pub(super) processed_turns: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Workflow {
    pub(super) goal: String,
    pub(super) requirements: Vec<String>,
    pub(super) steps: Vec<String>,
    pub(super) skill_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Task {
    pub(super) goal: String,
    pub(super) requirements: Vec<String>,
    pub(super) steps: Vec<String>,
    pub(super) delivery: String,
    pub(super) evidence: Vec<String>,
    #[serde(default)]
    pub(super) successful_tools: BTreeSet<String>,
    pub(super) session: u64,
    pub(super) turn: u64,
    #[serde(default)]
    pub(super) local_time: Option<chrono::NaiveDateTime>,
    pub(super) completed: bool,
    pub(super) workflow: Option<String>,
    pub(super) skills: BTreeMap<String, String>,
    pub(super) explicit: bool,
    pub(super) saved: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Feedback {
    pub(super) task: String,
    pub(super) version: String,
    pub(super) expected: String,
    pub(super) observed: String,
    pub(super) evidence: String,
    pub(super) used: bool,
    #[serde(default)]
    pub(super) direct: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Point {
    pub(super) rule: String,
    pub(super) scope: String,
    pub(super) feedback: Vec<Feedback>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct SkillState {
    pub(super) automatic: bool,
    pub(super) current: Option<Version>,
    pub(super) past: Vec<Version>,
    pub(super) candidate: Option<Candidate>,
    pub(super) points: BTreeMap<String, Point>,
    pub(super) decided: BTreeSet<String>,
    pub(super) write: Option<PendingWrite>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Candidate {
    pub(super) version: Version,
    pub(super) base: Bundle,
    pub(super) point: String,
    pub(super) feedback: Vec<Feedback>,
    pub(super) review: Review,
    #[serde(default)]
    pub(super) attempted: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "camelCase")]
pub(super) enum Review {
    Pending,
    MissingData(String),
    MissingCapability(String),
    Failed(String),
    Passed,
}

impl Review {
    fn manual(&self) -> bool {
        matches!(self, Self::MissingData(_) | Self::MissingCapability(_))
    }
}

pub(crate) struct Store {
    directory: Option<PathBuf>,
    state: Mutex<Result<State, String>>,
    pub(super) worker: tokio::sync::Mutex<()>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct SkillEvolution {
    automatic: bool,
    current: Option<VersionEntry>,
    history: Vec<VersionEntry>,
    candidate: Option<CandidateEntry>,
}

#[derive(Serialize)]
struct VersionEntry {
    id: String,
    at: i64,
    reason: String,
}

#[derive(Serialize)]
struct CandidateEntry {
    id: String,
    reason: String,
    review: Review,
}

#[derive(Serialize)]
pub(crate) struct ReviewDetails {
    reason: String,
    review: Review,
    changes: Vec<Diff>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub(crate) enum Action {
    SetAutomatic { enabled: bool },
    Upgrade { version: String },
    Skip { version: String },
    Rollback { version: String },
}

impl Store {
    pub(crate) fn open(directory: Option<PathBuf>) -> Self {
        let state = directory
            .as_deref()
            .map(read)
            .unwrap_or_else(|| Err("Skill 存储不可用".into()));
        Self {
            directory,
            state: Mutex::new(state),
            worker: tokio::sync::Mutex::new(()),
        }
    }

    pub(super) fn directory(&self) -> Result<&Path, String> {
        self.directory
            .as_deref()
            .ok_or_else(|| "Skill 存储不可用".into())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Result<State, String>>, String> {
        self.state.lock().map_err(|_| "Skill 状态暂不可用".into())
    }

    pub(super) fn state(&self) -> Result<State, String> {
        self.lock()?.clone()
    }

    pub(in crate::assistant) fn forget_registration(&self, id: &str) -> Result<(), String> {
        self.update(|state| {
            if let Some(skill) = state.skills.get_mut(id) {
                skill.automatic = false;
            }
            for (workflow_id, workflow) in &mut state.workflows {
                if workflow.skill_id.as_deref() != Some(id) {
                    continue;
                }
                workflow.skill_id = None;
                for task in state
                    .tasks
                    .values_mut()
                    .filter(|task| task.workflow.as_ref() == Some(workflow_id))
                {
                    task.saved = true;
                }
            }
            Ok(())
        })
    }

    pub(in crate::assistant) fn resume_pending(
        &self,
        registry: &super::super::SkillRegistry,
    ) -> Result<(), String> {
        let mut guard = self.lock()?;
        let mut next = guard.clone()?;
        for (id, skill) in &mut next.skills {
            let Some(write) = skill.write.clone() else {
                continue;
            };
            let Ok(entry) = registry.find(id) else {
                continue;
            };
            self.recover(&entry.path, skill, write)?;
            skill.write = None;
        }
        if next.skills.values().all(|skill| skill.write.is_none())
            && guard
                .as_ref()
                .is_ok_and(|state| state.skills.values().all(|skill| skill.write.is_none()))
        {
            return Ok(());
        }
        self.save(&next)?;
        *guard = Ok(next);
        Ok(())
    }

    pub(super) fn update<T>(
        &self,
        operation: impl FnOnce(&mut State) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = self.lock()?;
        let mut next = guard.clone()?;
        let result = operation(&mut next)?;
        self.save(&next)?;
        *guard = Ok(next);
        Ok(result)
    }

    fn save(&self, state: &State) -> Result<(), String> {
        let directory = self.directory()?;
        fs::create_dir_all(directory).map_err(|_| "无法创建 Skill 数据目录")?;
        atomic_file::replace(
            &directory.join("state.json"),
            atomic_file::Access::Private,
            |file| serde_json::to_writer(file, state).map_err(std::io::Error::other),
        )
        .map_err(|_| "无法保存 Skill 优化状态".into())
    }

    pub(in crate::assistant) fn summary(&self, id: &str) -> SkillEvolution {
        let Ok(guard) = self.lock() else {
            return SkillEvolution::default();
        };
        guard
            .as_ref()
            .ok()
            .and_then(|state| state.skills.get(id))
            .map_or_else(SkillEvolution::default, |skill| SkillEvolution {
                automatic: skill.automatic,
                current: skill.current.as_ref().map(VersionEntry::from),
                history: skill.past.iter().map(VersionEntry::from).collect(),
                candidate: skill
                    .candidate
                    .as_ref()
                    .filter(|item| item.review.manual())
                    .map(|candidate| CandidateEntry {
                        id: candidate.version.id.clone(),
                        reason: candidate.version.reason.clone(),
                        review: candidate.review.clone(),
                    }),
            })
    }

    pub(in crate::assistant) fn review(
        &self,
        id: &str,
        version: &str,
    ) -> Result<ReviewDetails, String> {
        let state = self.state()?;
        if let Some(skill) = state.skills.get(id) {
            if let Some(previous) = skill.past.iter().find(|item| item.id == version) {
                let current = skill.current.as_ref().ok_or("找不到当前 Skill 版本")?;
                return Ok(ReviewDetails {
                    reason: previous.reason.clone(),
                    review: Review::Passed,
                    changes: previous.bundle.changes_from(&current.bundle),
                });
            }
        }
        let candidate = candidate(&state, id, version)?;
        if !candidate.review.manual() {
            return Err("此候选当前无需人工判断".into());
        }
        Ok(ReviewDetails {
            reason: candidate.version.reason.clone(),
            review: candidate.review.clone(),
            changes: candidate.version.bundle.changes_from(&candidate.base),
        })
    }

    pub(in crate::assistant) fn action(
        &self,
        id: &str,
        source: &Path,
        action: Action,
    ) -> Result<(), String> {
        match action {
            Action::SetAutomatic { enabled } => self.update(|state| {
                let skill = state.skills.entry(id.to_owned()).or_default();
                if enabled && skill.current.is_none() {
                    skill.current = Some(Version::new(
                        Bundle::baseline(source, None, [])?,
                        "开启自动优化时的版本".into(),
                    ));
                }
                skill.automatic = enabled;
                Ok(())
            }),
            Action::Skip { version } => self.update(|state| {
                if !candidate(state, id, &version)?.review.manual() {
                    return Err("此候选当前无需人工判断".into());
                }
                let skill = state.skills.get_mut(id).ok_or("找不到 Skill 版本记录")?;
                skill.decided.insert(version);
                skill.candidate = None;
                Ok(())
            }),
            Action::Upgrade { version } => self.publish(id, source, &version, false),
            Action::Rollback { version } => self.rollback(id, source, &version),
        }
    }

    pub(super) fn publish(
        &self,
        id: &str,
        source: &Path,
        version: &str,
        automatic: bool,
    ) -> Result<(), String> {
        self.commit(id, source, |skill| {
            let candidate = skill
                .candidate
                .as_ref()
                .filter(|value| value.version.id == version)
                .ok_or("此 Skill 候选已失效，请刷新列表")?;
            let allowed = if automatic {
                skill.automatic && matches!(candidate.review, Review::Passed)
            } else {
                candidate.review.manual()
            };
            if !allowed {
                return Err("此 Skill 候选当前不能发布".into());
            }
            Ok((
                candidate.base.clone(),
                candidate.version.clone(),
                Some(version.to_owned()),
            ))
        })
    }

    pub(super) fn rebase(&self, id: &str, version: &str) -> Result<bool, String> {
        self.update(|state| {
            let Some(skill) = state.skills.get_mut(id) else {
                return Ok(false);
            };
            let Some(candidate) = skill.candidate.take() else {
                return Ok(false);
            };
            if candidate.version.id != version {
                skill.candidate = Some(candidate);
                return Ok(false);
            }
            if let Some(point) = skill.points.get_mut(&candidate.point) {
                for feedback in &mut point.feedback {
                    if candidate.feedback.iter().any(|item| {
                        item.task == feedback.task && item.evidence == feedback.evidence
                    }) {
                        feedback.used = false;
                    }
                }
            }
            Ok(true)
        })
    }

    fn rollback(&self, id: &str, source: &Path, target: &str) -> Result<(), String> {
        self.commit(id, source, |skill| {
            let version = skill
                .past
                .iter()
                .find(|item| item.id == target)
                .ok_or("此 Skill 版本已不可恢复")?;
            let keys = version.bundle.0.keys().cloned();
            let current = Bundle::baseline(
                source,
                skill.current.as_ref().map(|value| &value.bundle),
                keys,
            )?;
            let mut target = version.clone();
            for (path, content) in &current.0 {
                target
                    .bundle
                    .0
                    .entry(path.clone())
                    .or_insert_with(|| content.clone());
            }
            Ok((current, target, None))
        })
    }

    fn commit(
        &self,
        id: &str,
        source: &Path,
        build: impl FnOnce(&SkillState) -> Result<(Bundle, Version, Option<String>), String>,
    ) -> Result<(), String> {
        let mut guard = self.lock()?;
        let mut state = guard.clone()?;
        let skill = state.skills.entry(id.to_owned()).or_default();
        if let Some(existing) = skill.write.take() {
            self.recover(source, skill, existing)?;
            self.save(&state)?;
            *guard = Ok(state.clone());
        }
        let skill = state.skills.get_mut(id).ok_or("找不到 Skill 版本记录")?;
        let (base, target, candidate_id) = build(skill)?;
        if !base.matches(source)? {
            return Err("当前 Skill 已修改，请重新查看候选".into());
        }
        let active = skill
            .current
            .as_ref()
            .filter(|version| {
                version
                    .bundle
                    .0
                    .iter()
                    .all(|(path, content)| base.0.get(path) == Some(content))
            })
            .cloned()
            .unwrap_or_else(|| Version::new(base.clone(), "发布前的 Skill 版本".into()));
        let mut previous = skill.past.clone();
        if let Some(old) = &skill.current {
            if old.id != active.id {
                previous.insert(0, old.clone());
            }
        }
        let write = PendingWrite {
            source: source.to_owned(),
            previous: base.clone(),
            past: versions::preceding(&active, &previous, &target.id, &base),
            next: target,
            candidate_id,
        };
        skill.write = Some(write.clone());
        self.save(&state)?;
        *guard = Ok(state.clone());
        write.next.bundle.install(source, &write.previous)?;
        let skill = state.skills.get_mut(id).ok_or("找不到 Skill 版本记录")?;
        finish_write(skill, write);
        self.save(&state)?;
        *guard = Ok(state);
        Ok(())
    }

    fn recover(
        &self,
        source: &Path,
        skill: &mut SkillState,
        write: PendingWrite,
    ) -> Result<(), String> {
        if source != write.source {
            return Err("Skill 源目录已改变，无法恢复上一次发布".into());
        }
        if write.next.bundle.matches(source)? {
            finish_write(skill, write);
        } else if !write.previous.matches(source)? {
            write
                .previous
                .restore_interrupted(source, &write.next.bundle)?;
        }
        Ok(())
    }
}

fn finish_write(skill: &mut SkillState, write: PendingWrite) {
    if let Some(candidate_id) = write.candidate_id {
        skill.decided.insert(candidate_id);
    }
    skill.current = Some(write.next);
    skill.past = write.past;
    skill.write = None;
    skill.candidate = None;
}

fn candidate<'a>(state: &'a State, id: &str, version: &str) -> Result<&'a Candidate, String> {
    state
        .skills
        .get(id)
        .and_then(|skill| skill.candidate.as_ref())
        .filter(|item| item.version.id == version)
        .ok_or_else(|| "此 Skill 候选已失效，请刷新列表".into())
}

fn read(directory: &Path) -> Result<State, String> {
    match fs::read(directory.join("state.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "Skill 优化记录无法读取".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(State::default()),
        Err(_) => Err("无法打开 Skill 优化记录".into()),
    }
}

impl From<&Version> for VersionEntry {
    fn from(version: &Version) -> Self {
        Self {
            id: version.id.clone(),
            at: version.at,
            reason: version.reason.clone(),
        }
    }
}
