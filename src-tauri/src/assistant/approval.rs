use super::permissions::{PendingAuthorization, PermissionLevel, PermissionRequirement};
use serde::Serialize;
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ApprovalPreview {
    None,
    TextReplacement { old_text: String, new_text: String },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApprovalCard {
    pub(super) id: u64,
    pub(super) tool_name: String,
    pub(super) path: PathBuf,
    pub(super) old_text: Option<String>,
    pub(super) new_text: Option<String>,
    required_level: PermissionLevel,
    directories: Vec<PathBuf>,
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
        let (old_text, new_text) = match self
            .entries
            .get(&(pending.turn_id, pending.request.invocation_id.clone()))
        {
            Some(ApprovalPreview::TextReplacement { old_text, new_text }) => {
                (Some(old_text.clone()), Some(new_text.clone()))
            }
            _ => (None, None),
        };
        let PermissionRequirement::File { path, access } = &pending.request.requirement;
        ApprovalCard {
            id: pending.id,
            tool_name: pending.request.tool_name.clone(),
            path: path.clone(),
            old_text,
            new_text,
            required_level: PermissionLevel::from(*access),
            directories: pending.request.requirement.session_directories(),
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
        assert_eq!(value["oldText"], "old <tag>");
        assert_eq!(value["newText"], "new <tag>");
        assert_eq!(value["requiredLevel"], 2);
        assert_eq!(value["path"], "/project/a");
        assert_eq!(value["toolName"], "edit_file");
        assert_eq!(value["directories"], serde_json::json!(["/project", "/"]));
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
