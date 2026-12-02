use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(try_from = "u8", into = "u8")]
pub(crate) enum PermissionLevel {
    #[default]
    Ask = 0,
    Read = 1,
    Write = 2,
}
impl TryFrom<u8> for PermissionLevel {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Ask),
            1 => Ok(Self::Read),
            2 => Ok(Self::Write),
            _ => Err("文件权限等级必须为 0、1 或 2"),
        }
    }
}
impl From<PermissionLevel> for u8 {
    fn from(value: PermissionLevel) -> Self {
        value as u8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(into = "PermissionLevel")]
pub(super) enum FileAccess {
    Read,
    Write,
}

impl From<FileAccess> for PermissionLevel {
    fn from(access: FileAccess) -> Self {
        match access {
            FileAccess::Read => Self::Read,
            FileAccess::Write => Self::Write,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectoryRule {
    pub(crate) path: PathBuf,
    pub(crate) level: PermissionLevel,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ToolPermissions {
    pub(crate) default_level: PermissionLevel,
    pub(crate) directories: Vec<DirectoryRule>,
}

impl ToolPermissions {
    // Invalid saved rules fall back to asking for approval without resetting
    // unrelated preferences. New patches use strict validation below.
    pub(crate) fn deserialize_stored<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let permissions = serde_json::from_value::<Self>(value)
            .ok()
            .filter(|permissions| {
                let mut seen = HashSet::new();
                permissions.directories.iter().all(|rule| {
                    rule.path.is_absolute()
                        && rule
                            .path
                            .components()
                            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
                        && seen.insert(&rule.path)
                })
            });
        Ok(permissions.unwrap_or_default())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolPermissionsPatch {
    default_level: Option<PermissionLevel>,
    directories: Option<Vec<DirectoryRule>>,
}
impl ToolPermissionsPatch {
    pub(crate) fn apply(self, current: &mut ToolPermissions) -> Result<(), String> {
        if let Some(value) = self.default_level {
            current.default_level = value;
        }
        if let Some(mut rules) = self.directories {
            let existing: HashSet<_> = current
                .directories
                .iter()
                .map(|rule| rule.path.clone())
                .collect();
            let mut seen = HashSet::new();
            for rule in &mut rules {
                // Saved canonical scopes stay bound to their stored path, even after
                // the directory disappears or is replaced by a symlink.
                if existing.contains(&rule.path) {
                    if !seen.insert(rule.path.clone()) {
                        return Err("同一个目录不能重复配置权限".into());
                    }
                    continue;
                }
                let expanded = if let Ok(rest) = rule.path.strip_prefix("~/") {
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .ok_or("无法确定用户目录")?
                        .join(rest)
                } else {
                    rule.path.clone()
                };
                if !expanded.is_absolute() {
                    return Err("授权目录需要绝对路径或 ~/ 路径".into());
                }
                rule.path = expanded
                    .canonicalize()
                    .map_err(|_| format!("授权目录不存在或无法访问：{}", rule.path.display()))?;
                if !rule.path.is_dir() {
                    return Err("授权范围必须是目录".into());
                }
                if !seen.insert(rule.path.clone()) {
                    return Err("同一个目录不能重复配置权限".into());
                }
            }
            current.directories = rules;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ScopeKind {
    File,
    Directory,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionGrant {
    pub(crate) id: u64,
    pub(crate) path: PathBuf,
    pub(crate) kind: ScopeKind,
    pub(crate) level: PermissionLevel,
}
// The authorization contract contains capabilities and resources only.
// New resource categories extend this enum without changing authorize_tool.
#[derive(Clone, Debug)]
pub(super) enum PermissionRequirement {
    File { path: PathBuf, access: FileAccess },
    Directory { path: PathBuf },
}
impl PermissionRequirement {
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::File { path, .. } | Self::Directory { path } => path,
        }
    }
    pub(super) fn access(&self) -> FileAccess {
        match self {
            Self::File { access, .. } => *access,
            Self::Directory { .. } => FileAccess::Read,
        }
    }
    pub(super) fn session_directories(&self) -> Vec<PathBuf> {
        match self {
            Self::File { path, .. } => path.ancestors().skip(1).map(Path::to_path_buf).collect(),
            Self::Directory { path } => path.ancestors().map(Path::to_path_buf).collect(),
        }
    }
}
#[derive(Clone, Debug)]
pub(super) struct PermissionRequest<R = PermissionRequirement> {
    pub(super) invocation_id: String,
    pub(super) tool_name: String,
    pub(super) requirement: R,
}
#[derive(Clone, Debug)]
pub(super) struct PendingAuthorization {
    pub(super) id: u64,
    pub(super) turn_id: u64,
    pub(super) request: PermissionRequest,
}
// The policy result is independent of tool execution and approval presentation.
pub(super) struct Authorization {
    pub(super) validity: CancellationToken,
    pub(super) decision: Option<oneshot::Receiver<bool>>,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ApprovalDecision {
    Once,
    SessionFile,
    SessionDirectory,
    Deny,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Check {
    Allow,
    Ask,
    Deny,
}
struct PendingApproval {
    authorization: PendingAuthorization,
    sender: oneshot::Sender<bool>,
}
#[derive(Default)]
pub(super) struct Permissions {
    next_id: u64,
    next_grant_id: u64,
    grants_revision: u64,
    pending: Option<PendingApproval>,
    grants: Vec<SessionGrant>,
    denied: HashSet<(u64, FileAccess, PathBuf)>,
    revision_cancel: CancellationToken,
}
impl Permissions {
    pub(super) fn authorize(
        &mut self,
        turn: u64,
        request: PermissionRequest,
        settings: &ToolPermissions,
    ) -> Result<Authorization, String> {
        let decision = match self.check(turn, &request.requirement, settings) {
            Check::Deny => return Err("本轮已拒绝该工具操作，请按用户决定继续".into()),
            Check::Allow => None,
            Check::Ask => Some(self.request(turn, request)),
        };
        Ok(Authorization {
            validity: self.revision_cancel(),
            decision,
        })
    }
    pub(super) fn check(
        &self,
        turn: u64,
        requirement: &PermissionRequirement,
        settings: &ToolPermissions,
    ) -> Check {
        match requirement {
            PermissionRequirement::File { path, access } => {
                self.check_file(turn, *access, path, settings)
            }
            PermissionRequirement::Directory { path } => {
                self.check_path(turn, FileAccess::Read, path, settings, ScopeKind::Directory)
            }
        }
    }
    fn check_file(
        &self,
        turn: u64,
        access: FileAccess,
        path: &Path,
        settings: &ToolPermissions,
    ) -> Check {
        self.check_path(turn, access, path, settings, ScopeKind::File)
    }
    fn check_path(
        &self,
        turn: u64,
        access: FileAccess,
        path: &Path,
        settings: &ToolPermissions,
        kind: ScopeKind,
    ) -> Check {
        if self.denied.contains(&(turn, access, path.to_owned())) {
            return Check::Deny;
        }
        let session = self
            .grants
            .iter()
            .filter(|rule| match rule.kind {
                ScopeKind::File => kind == ScopeKind::File && rule.path == path,
                ScopeKind::Directory => path.starts_with(&rule.path),
            })
            .max_by_key(|rule| (rule.kind == ScopeKind::File, rule.path.components().count()));
        let level = session.map(|rule| rule.level).unwrap_or_else(|| {
            settings
                .directories
                .iter()
                .filter(|rule| path.starts_with(&rule.path))
                .max_by_key(|rule| rule.path.components().count())
                .map(|rule| rule.level)
                .unwrap_or(settings.default_level)
        });
        if level >= PermissionLevel::from(access) {
            Check::Allow
        } else {
            Check::Ask
        }
    }
    pub(super) fn grants(&self) -> Vec<SessionGrant> {
        self.grants.clone()
    }
    pub(super) fn grants_revision(&self) -> u64 {
        self.grants_revision
    }
    pub(super) fn pending(&self) -> Option<PendingAuthorization> {
        self.pending.as_ref().map(|p| p.authorization.clone())
    }
    pub(super) fn cancel_pending(&mut self) {
        self.pending = None;
    }
    pub(super) fn invalidate(&mut self) {
        self.cancel_pending();
        self.denied.clear();
        super::execution::cancel(&self.revision_cancel);
        self.revision_cancel = CancellationToken::new();
    }
    pub(super) fn clear(&mut self) {
        self.grants.clear();
        self.grants_revision += 1;
        self.invalidate();
    }
    pub(super) fn revoke(&mut self, id: Option<u64>) -> Result<(), String> {
        if let Some(id) = id {
            let index = self
                .grants
                .iter()
                .position(|grant| grant.id == id)
                .ok_or("这条会话授权已失效")?;
            self.grants.remove(index);
        } else {
            self.grants.clear();
        }
        self.grants_revision += 1;
        self.invalidate();
        Ok(())
    }
    pub(super) fn revision_cancel(&self) -> CancellationToken {
        self.revision_cancel.clone()
    }
    pub(super) fn pending_turn(&self) -> Option<u64> {
        self.pending.as_ref().map(|p| p.authorization.turn_id)
    }
    pub(super) fn record_denial(&mut self, turn: u64, access: FileAccess, path: PathBuf) {
        self.denied.insert((turn, access, path));
    }
    pub(super) fn request(
        &mut self,
        turn_id: u64,
        request: PermissionRequest,
    ) -> oneshot::Receiver<bool> {
        self.next_id += 1;
        let (sender, receiver) = oneshot::channel();
        self.pending = Some(PendingApproval {
            authorization: PendingAuthorization {
                id: self.next_id,
                turn_id,
                request,
            },
            sender,
        });
        receiver
    }
    pub(super) fn resolve(
        &mut self,
        id: u64,
        decision: ApprovalDecision,
        directory: Option<&Path>,
    ) -> Result<(), String> {
        let pending = self
            .pending
            .as_ref()
            .filter(|p| p.authorization.id == id)
            .ok_or("这条授权请求已失效")?;
        let requirement = &pending.authorization.request.requirement;
        let access = requirement.access();
        let path = requirement.path().to_owned();
        let grant = match decision {
            ApprovalDecision::SessionFile => {
                if !matches!(requirement, PermissionRequirement::File { .. }) {
                    return Err("目录操作请选择目录授权".into());
                }
                Some((path.clone(), ScopeKind::File))
            }
            ApprovalDecision::SessionDirectory => {
                let directory = directory
                    .filter(|candidate| {
                        pending
                            .authorization
                            .request
                            .requirement
                            .session_directories()
                            .iter()
                            .any(|ancestor| ancestor == *candidate)
                    })
                    .ok_or("请选择授权范围中列出的目录")?;
                Some((directory.to_owned(), ScopeKind::Directory))
            }
            _ => None,
        };
        let pending = self.pending.take().ok_or("这条授权请求已失效")?;
        pending
            .sender
            .send(!matches!(decision, ApprovalDecision::Deny))
            .map_err(|_| "这条授权请求已失效")?;
        if matches!(decision, ApprovalDecision::Deny) {
            self.record_denial(pending.authorization.turn_id, access, path);
        }
        if let Some((path, kind)) = grant {
            let level = PermissionLevel::from(access);
            if let Some(existing) = self
                .grants
                .iter_mut()
                .find(|rule| rule.path == path && rule.kind == kind)
            {
                existing.level = level;
            } else {
                self.next_grant_id += 1;
                self.grants.push(SessionGrant {
                    id: self.next_grant_id,
                    path,
                    kind,
                    level,
                });
            }
            self.grants_revision += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileAccess::{Read, Write},
        *,
    };
    fn file_request(access: FileAccess, path: &str) -> PermissionRequest {
        PermissionRequest {
            invocation_id: "call_test".into(),
            tool_name: "file operation".into(),
            requirement: PermissionRequirement::File {
                path: path.into(),
                access,
            },
        }
    }
    fn policy(level: u8, directories: &[(&str, u8)]) -> ToolPermissions {
        serde_json::from_value(serde_json::json!({
            "defaultLevel":level,
            "directories":directories.iter().map(|(path,level)|serde_json::json!({"path":path,"level":level})).collect::<Vec<_>>()
        })).unwrap()
    }
    fn grant(state: &mut Permissions, access: FileAccess, path: &str, directory: Option<&str>) {
        let receiver = state.request(1, file_request(access, path));
        let id = state.pending().unwrap().id;
        state
            .resolve(
                id,
                if directory.is_some() {
                    ApprovalDecision::SessionDirectory
                } else {
                    ApprovalDecision::SessionFile
                },
                directory.map(Path::new),
            )
            .unwrap();
        assert!(receiver.blocking_recv().unwrap());
    }

    #[test]
    fn directory_reads_ignore_single_file_grants_and_honor_more_specific_directory_levels() {
        let mut state = Permissions::default();
        grant(&mut state, Read, "/project/folder", None);
        let requirement = PermissionRequirement::Directory {
            path: "/project/folder".into(),
        };
        assert_eq!(state.check(2, &requirement, &policy(0, &[])), Check::Ask);
        assert_eq!(
            state.check(2, &requirement, &policy(0, &[("/project", 1)])),
            Check::Allow
        );
        assert_eq!(
            state.check(2, &requirement, &policy(2, &[("/project/folder", 0)])),
            Check::Ask
        );
        grant(&mut state, Read, "/project/other", Some("/project"));
        assert_eq!(state.check(2, &requirement, &policy(0, &[])), Check::Allow);
    }

    #[test]
    fn read_dir_uses_read_level_and_grants_the_selected_directory() {
        let mut state = Permissions::default();
        let requirement = PermissionRequirement::Directory {
            path: "/project/folder".into(),
        };
        assert_eq!(state.check(1, &requirement, &policy(0, &[])), Check::Ask);
        assert_eq!(state.check(1, &requirement, &policy(1, &[])), Check::Allow);
        assert_eq!(state.check(1, &requirement, &policy(2, &[])), Check::Allow);
        let mut request = file_request(Read, "/project/folder");
        request.requirement = requirement.clone();
        request.tool_name = "read_dir".into();
        let allowed = state.authorize(1, request, &policy(0, &[])).unwrap();
        let id = state.pending().unwrap().id;
        assert!(state
            .resolve(id, ApprovalDecision::SessionFile, None)
            .is_err());
        state
            .resolve(
                id,
                ApprovalDecision::SessionDirectory,
                Some(Path::new("/project/folder")),
            )
            .unwrap();
        assert!(allowed.decision.unwrap().blocking_recv().unwrap());
        assert_eq!(state.grants()[0].kind, ScopeKind::Directory);
        assert_eq!(state.check(2, &requirement, &policy(0, &[])), Check::Allow);
        assert_eq!(
            state.check_file(2, Read, Path::new("/project/folder/a"), &policy(0, &[])),
            Check::Allow
        );
        assert_eq!(
            state.check_file(2, Write, Path::new("/project/folder/a"), &policy(0, &[])),
            Check::Ask
        );
        state.revoke(None).unwrap();
        assert_eq!(state.check(2, &requirement, &policy(0, &[])), Check::Ask);
    }

    #[test]
    fn authorization_provides_allow_ask_and_deny_without_execution_or_ui_dependencies() {
        let mut state = Permissions::default();
        let allowed = state
            .authorize(1, file_request(Read, "/project/a"), &policy(1, &[]))
            .unwrap();
        assert!(allowed.decision.is_none());
        assert!(!allowed.validity.is_cancelled());
        let pending = state
            .authorize(2, file_request(Write, "/project/a"), &policy(0, &[]))
            .unwrap();
        let id = state.pending().unwrap().id;
        state.resolve(id, ApprovalDecision::Deny, None).unwrap();
        assert!(!pending.decision.unwrap().blocking_recv().unwrap());
        assert!(state
            .authorize(2, file_request(Write, "/project/a"), &policy(2, &[]))
            .is_err());
        state.invalidate();
        assert!(allowed.validity.is_cancelled());
    }

    #[test]
    fn approval_and_grant_use_declared_access_regardless_of_display_name() {
        let path = Path::new("/project/a");
        for (access, expected_level, wire_level) in [
            (Read, PermissionLevel::Read, 1),
            (Write, PermissionLevel::Write, 2),
        ] {
            let mut state = Permissions::default();
            let policy = ToolPermissions::default();
            assert_eq!(state.check_file(1, access, path, &policy), Check::Ask);

            let receiver = state.request(
                1,
                PermissionRequest {
                    tool_name: "inspect_notes".into(),
                    ..file_request(access, path.to_str().unwrap())
                },
            );
            let card = state.pending().unwrap();
            assert_eq!(card.request.tool_name, "inspect_notes");
            assert_eq!(u8::from(PermissionLevel::from(access)), wire_level);
            assert_eq!(
                state.check(1, &card.request.requirement, &policy),
                Check::Ask
            );
            state
                .resolve(card.id, ApprovalDecision::SessionFile, None)
                .unwrap();

            assert!(receiver.blocking_recv().unwrap());
            assert_eq!(state.grants()[0].level, expected_level);
            assert_eq!(state.check_file(2, access, path, &policy), Check::Allow);
        }
    }
    #[test]
    fn defaults_and_legacy_settings_require_approval_and_invalid_levels_are_rejected() {
        let state = Permissions::default();
        for settings in [
            ToolPermissions::default(),
            serde_json::from_str(r#"{"readFile":"allow","editFile":"deny"}"#).unwrap(),
        ] {
            assert_eq!(
                state.check_file(1, Read, Path::new("/project/a"), &settings),
                Check::Ask
            );
        }
        assert!(serde_json::from_str::<ToolPermissions>(r#"{"defaultLevel":3}"#).is_err());
    }
    #[test]
    fn directory_rules_use_the_deepest_component_boundary_and_global_fallback() {
        let state = Permissions::default();
        let settings = policy(1, &[("/project", 2), ("/project/data", 0)]);
        assert_eq!(
            state.check_file(1, Write, Path::new("/project/a"), &settings),
            Check::Allow
        );
        assert_eq!(
            state.check_file(1, Read, Path::new("/project/data/a"), &settings),
            Check::Ask
        );
        assert_eq!(
            state.check_file(1, Write, Path::new("/project-other/a"), &settings),
            Check::Ask
        );
        assert_eq!(
            state.check_file(1, Read, Path::new("/other/a"), &settings),
            Check::Allow
        );
    }
    #[test]
    fn session_rules_strictly_override_settings_even_when_lower_and_file_beats_directory() {
        let mut state = Permissions::default();
        grant(&mut state, Write, "/project/a", Some("/project"));
        grant(&mut state, Read, "/project/data/a", Some("/project/data"));
        grant(&mut state, Write, "/project/data/special", None);
        assert_eq!(
            state.check_file(2, Write, Path::new("/project/a"), &policy(0, &[])),
            Check::Allow
        );
        assert_eq!(
            state.check_file(2, Write, Path::new("/project/data/a"), &policy(2, &[])),
            Check::Ask
        );
        assert_eq!(
            state.check_file(2, Read, Path::new("/project/data/a"), &policy(0, &[])),
            Check::Allow
        );
        assert_eq!(
            state.check_file(
                2,
                Write,
                Path::new("/project/data/special"),
                &policy(0, &[])
            ),
            Check::Allow
        );
        assert_eq!(
            state.check_file(2, Read, Path::new("/project-other/a"), &policy(0, &[])),
            Check::Ask
        );
    }
    #[test]
    fn rejection_is_scoped_to_access_turn_and_path_and_once_does_not_grant() {
        let mut state = Permissions::default();
        let rx = state.request(3, file_request(Read, "/project/a"));
        state
            .resolve(state.pending().unwrap().id, ApprovalDecision::Deny, None)
            .unwrap();
        assert!(!rx.blocking_recv().unwrap());
        assert_eq!(
            state.check_file(3, Read, Path::new("/project/a"), &policy(2, &[])),
            Check::Deny
        );
        assert_eq!(
            state.check_file(4, Read, Path::new("/project/a"), &policy(2, &[])),
            Check::Allow
        );
        assert_eq!(
            state.check_file(3, Write, Path::new("/project/a"), &policy(2, &[])),
            Check::Allow
        );
        assert_eq!(
            state.check_file(3, Read, Path::new("/project/b"), &policy(2, &[])),
            Check::Allow
        );
        let rx = state.request(4, file_request(Write, "/project/a"));
        state
            .resolve(state.pending().unwrap().id, ApprovalDecision::Once, None)
            .unwrap();
        assert!(rx.blocking_recv().unwrap());
        assert!(state.grants().is_empty());
    }
    #[test]
    fn revoking_one_rule_preserves_others_and_invalidates_workers_and_pending_cards() {
        let mut state = Permissions::default();
        grant(&mut state, Read, "/project/a", None);
        grant(&mut state, Write, "/project/b", None);
        let removed = state.grants()[0].id;
        let token = state.revision_cancel();
        let rx = state.request(2, file_request(Read, "/project/c"));
        let card = state.pending().unwrap().id;
        state.revoke(Some(removed)).unwrap();
        assert!(token.is_cancelled());
        assert!(rx.blocking_recv().is_err());
        assert!(state.resolve(card, ApprovalDecision::Once, None).is_err());
        assert_eq!(state.grants().len(), 1);
        assert_eq!(
            state.check_file(3, Read, Path::new("/project/a"), &policy(0, &[])),
            Check::Ask
        );
        assert_eq!(
            state.check_file(3, Write, Path::new("/project/b"), &policy(0, &[])),
            Check::Allow
        );
        state.clear();
        assert!(state.grants().is_empty());
        grant(&mut state, Read, "/project/a", None);
        assert_ne!(state.grants()[0].id, removed);
    }
    #[test]
    fn settings_change_invalidates_operations_but_preserves_session_levels() {
        let mut state = Permissions::default();
        grant(&mut state, Read, "/project/a", None);
        let token = state.revision_cancel();
        state.invalidate();
        assert!(token.is_cancelled());
        assert_eq!(
            state.check_file(2, Write, Path::new("/project/a"), &policy(2, &[])),
            Check::Ask
        );
    }
    #[test]
    fn directory_approval_must_select_an_actual_ancestor_from_the_card() {
        let mut state = Permissions::default();
        let rx = state.request(1, file_request(Write, "/project/a"));
        let card = state.pending().unwrap();
        assert!(state
            .resolve(
                card.id,
                ApprovalDecision::SessionDirectory,
                Some(Path::new("/other"))
            )
            .is_err());
        state
            .resolve(
                card.id,
                ApprovalDecision::SessionDirectory,
                Some(Path::new("/project")),
            )
            .unwrap();
        assert!(rx.blocking_recv().unwrap());
        assert_eq!(state.grants().len(), 1);
    }
}
