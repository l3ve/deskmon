use super::permissions::{
    BashPermissions, FileAccess, PendingAuthorization, PermissionLevel, PermissionRequirement,
};
use serde::Serialize;
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ApprovalPreview {
    None,
    TextReplacement { old_text: String, new_text: String },
    Bash { command: String, cwd: PathBuf },
    WebSearch(WebSearchApproval),
    ConversationArchive(ArchiveApproval),
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
enum ApprovalKind {
    FileRead,
    FileEdit,
    DirectoryRead,
    Bash,
    WebSearch,
    ConversationArchive,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApprovalCard {
    pub(super) id: u64,
    pub(super) tool_name: String,
    kind: ApprovalKind,
    pub(super) path: PathBuf,
    pub(super) old_text: Option<String>,
    pub(super) new_text: Option<String>,
    required_level: Option<PermissionLevel>,
    directories: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bash: Option<BashApproval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search: Option<WebSearchApproval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive: Option<ArchiveApproval>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArchiveApproval {
    pub(super) started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_title: Option<String>,
    pub(super) description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct WebSearchApproval {
    pub(super) query: String,
    pub(super) provider: String,
}

#[derive(Clone, Serialize)]
struct BashApproval {
    command: String,
    cwd: PathBuf,
    #[serde(flatten)]
    permissions: BashPermissions,
}

#[derive(Default)]
pub(super) struct ApprovalPreviews {
    entries: HashMap<(u64, String), ApprovalPreview>,
}
impl ApprovalPreviews {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn register(&mut self, turn: u64, invocation: &str, preview: ApprovalPreview) {
        self.entries.insert((turn, invocation.to_owned()), preview);
    }
    pub(super) fn remove(&mut self, turn: u64, invocation: &str) {
        self.entries.remove(&(turn, invocation.to_owned()));
    }
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
    pub(super) fn card(&self, pending: &PendingAuthorization) -> ApprovalCard {
        let preview = self
            .entries
            .get(&(pending.turn_id, pending.request.invocation_id.clone()));
        let (old_text, new_text) = match preview {
            Some(ApprovalPreview::TextReplacement { old_text, new_text }) => {
                (Some(old_text.clone()), Some(new_text.clone()))
            }
            _ => (None, None),
        };
        let requirement = &pending.request.requirement;
        let kind = match requirement {
            PermissionRequirement::Bash(_) => ApprovalKind::Bash,
            PermissionRequirement::WebSearch => ApprovalKind::WebSearch,
            PermissionRequirement::ConversationArchive(_) => ApprovalKind::ConversationArchive,
            PermissionRequirement::Directory { .. } => ApprovalKind::DirectoryRead,
            PermissionRequirement::File {
                access: FileAccess::Read,
                ..
            } => ApprovalKind::FileRead,
            PermissionRequirement::File {
                access: FileAccess::Write,
                ..
            } => ApprovalKind::FileEdit,
        };
        let file_target = requirement.file_target();
        let bash = match (requirement, preview) {
            (
                PermissionRequirement::Bash(permissions),
                Some(ApprovalPreview::Bash { command, cwd }),
            ) => Some(BashApproval {
                command: command.clone(),
                cwd: cwd.clone(),
                permissions: permissions.clone(),
            }),
            _ => None,
        };
        let web_search = match (requirement, preview) {
            (PermissionRequirement::WebSearch, Some(ApprovalPreview::WebSearch(details))) => {
                Some(details.clone())
            }
            _ => None,
        };
        ApprovalCard {
            id: pending.id,
            tool_name: pending.request.tool_name.clone(),
            kind,
            path: file_target
                .map(|(path, _)| path.to_owned())
                .unwrap_or_default(),
            old_text,
            new_text,
            required_level: file_target.map(|(_, access)| PermissionLevel::from(access)),
            directories: requirement.session_directories(),
            bash,
            web_search,
            archive: match preview {
                Some(ApprovalPreview::ConversationArchive(details)) => Some(details.clone()),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::permissions::{
        FileAccess, PermissionRequest, PermissionRequirement, Permissions,
    };
    fn request(invocation: &str) -> PermissionRequest {
        PermissionRequest {
            invocation_id: invocation.into(),
            tool_name: "edit_file".into(),
            requirement: PermissionRequirement::File {
                path: "/project/a".into(),
                access: FileAccess::Write,
            },
        }
    }
    #[test]
    fn directory_card_offers_the_directory_itself_as_a_session_scope() {
        let mut permissions = Permissions::default();
        let mut directory = request("dir");
        directory.requirement = PermissionRequirement::Directory {
            path: "/project/folder".into(),
        };
        let _waiting = permissions.request(3, directory);
        let card = ApprovalPreviews::default().card(&permissions.pending().unwrap());
        let value = serde_json::to_value(card).unwrap();
        assert_eq!(value["kind"], "directoryRead");
        assert_eq!(value["requiredLevel"], 1);
        assert_eq!(value["directories"][0], "/project/folder");
    }

    #[test]
    fn edit_preview_is_joined_by_turn_and_invocation_without_entering_permissions() {
        let mut permissions = Permissions::default();
        let _waiting = permissions.request(3, request("call_edit"));
        let mut previews = ApprovalPreviews::default();
        previews.register(
            3,
            "call_edit",
            ApprovalPreview::TextReplacement {
                old_text: "old <tag>".into(),
                new_text: "new <tag>".into(),
            },
        );
        let card = previews.card(&permissions.pending().unwrap());
        let value = serde_json::to_value(card).unwrap();
        assert_eq!(value["kind"], "fileEdit");
        assert_eq!(value["oldText"], "old <tag>");
        assert_eq!(value["newText"], "new <tag>");
        assert_eq!(value["requiredLevel"], 2);
        assert_eq!(value["path"], "/project/a");
        assert_eq!(value["toolName"], "edit_file");
        assert_eq!(value["directories"], serde_json::json!(["/project", "/"]));
    }

    #[test]
    fn bash_approval_exposes_command_working_directory_and_each_requested_capability() {
        use crate::assistant::permissions::BashDirectory;
        let mut permissions = Permissions::default();
        let mut request = request("bash-test");
        request.requirement = PermissionRequirement::Bash(BashPermissions {
            directories: vec![
                BashDirectory {
                    path: "/skills/report".into(),
                    access: FileAccess::Read,
                },
                BashDirectory {
                    path: "/project".into(),
                    access: FileAccess::Write,
                },
            ],
            network: true,
        });
        let _waiting = permissions.request(3, request);
        let mut previews = ApprovalPreviews::default();
        previews.register(
            3,
            "bash-test",
            ApprovalPreview::Bash {
                command: "git status".into(),
                cwd: "/project".into(),
            },
        );
        let card = previews.card(&permissions.pending().unwrap());
        let value = serde_json::to_value(card).unwrap();
        assert_eq!(value["kind"], "bash");
        assert_eq!(
            value["bash"],
            serde_json::json!({
                "command":"git status",
                "cwd":"/project",
                "directories":[{"path":"/skills/report","access":1},{"path":"/project","access":2}],
                "network":true
            })
        );
    }

    #[test]
    fn file_approval_kind_follows_the_declared_access() {
        let mut permissions = Permissions::default();
        let mut read_request = request("call_read");
        read_request.requirement = PermissionRequirement::File {
            path: "/project/a".into(),
            access: FileAccess::Read,
        };
        let _waiting = permissions.request(3, read_request);
        let card = ApprovalPreviews::default().card(&permissions.pending().unwrap());
        let value = serde_json::to_value(card).unwrap();
        assert_eq!(value["kind"], "fileRead");
        assert_eq!(value["toolName"], "edit_file");
    }
    #[test]
    fn other_invocations_and_turns_cannot_reuse_an_edit_preview() {
        let mut previews = ApprovalPreviews::default();
        previews.register(
            3,
            "call_edit",
            ApprovalPreview::TextReplacement {
                old_text: "secret old".into(),
                new_text: "secret new".into(),
            },
        );
        let mut permissions = Permissions::default();
        let _first = permissions.request(3, request("call_other"));
        let card = previews.card(&permissions.pending().unwrap());
        assert!(card.old_text.is_none());
        let _next = permissions.request(4, request("call_edit"));
        let card = previews.card(&permissions.pending().unwrap());
        assert!(card.old_text.is_none());
        previews.remove(3, "call_edit");
        assert!(previews.entries.is_empty());
        previews.register(4, "call_edit", ApprovalPreview::None);
        previews.clear();
        assert!(previews.entries.is_empty());
    }
}
