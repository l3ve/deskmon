use super::{
    approval::{ApprovalCard, ApprovalPreview, ApprovalPreviews},
    attachment_edit::{ConflictCard, ConflictDecision, Conflicts},
    attachments::{Attachment, Shelf},
    execution,
    memory::turn::{Feedback as MemoryFeedback, Staged as StagedMemory},
    permissions::{
        ApprovalDecision, Authorization, FileAccess, PermissionRequest, Permissions, SessionGrant,
        ToolPermissions,
    },
    trace::{TraceContext, TraceLog},
    turn::{ModelRequests, TurnContext, TurnResult},
};
use crate::model::ChatMessage;
use serde::Serialize;
use serde_json::json;
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

const MAX_CONTEXT_TURNS: usize = 12;
pub(super) const MAX_MESSAGE_BYTES: usize = 24_000;

#[derive(Default)]
pub(super) struct Session {
    trace: TraceLog,
    revision: u64,
    scope_id: u64,
    next_id: u64,
    key_status: Option<KeyStatus>,
    messages: Vec<Message>,
    history: Vec<HistoryTurn>,
    pub(super) attachments: Shelf,
    attachment_conflicts: Conflicts,
    permissions: Permissions,
    approval_previews: ApprovalPreviews,
    reply: Option<Reply>,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    role: &'static str,
    text: String,
    total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    used_skills: Vec<String>,
    completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_feedback: Option<MemoryFeedback>,
    #[serde(skip)]
    memory_context: Option<String>,
}

struct Reply {
    id: u64,
    cancel: CancellationToken,
    display_index: Option<usize>,
}

struct HistoryTurn {
    messages: Vec<ChatMessage>,
    has_attachment_reference: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyStatus {
    configured: bool,
    provider_name: String,
}

impl KeyStatus {
    pub(super) fn new(provider_name: String, configured: bool) -> Self {
        Self {
            configured,
            provider_name,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    revision: u64,
    scope_id: u64,
    key_configured: bool,
    pub(super) provider_name: Option<String>,
    messages: Vec<Message>,
    reply_running: bool,
    error: Option<String>,
    approval: Option<ApprovalCard>,
    session_grants: Vec<SessionGrant>,
    attachments: Vec<Attachment>,
    attachment_conflict: Option<ConflictCard>,
}

#[derive(Clone, Serialize)]
pub(crate) struct PermissionSnapshot {
    revision: u64,
    grants: Vec<SessionGrant>,
}
impl Session {
    pub(super) fn permission_snapshot(&self) -> PermissionSnapshot {
        PermissionSnapshot {
            revision: self.permissions.grants_revision(),
            grants: self.permissions.grants(),
        }
    }

    fn trace_scope(&self) -> TraceContext {
        self.trace.scope(self.scope_id)
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            revision: self.revision,
            scope_id: self.scope_id,
            key_configured: self
                .key_status
                .as_ref()
                .is_some_and(|status| status.configured),
            provider_name: self
                .key_status
                .as_ref()
                .map(|status| status.provider_name.clone()),
            messages: self.messages.clone(),
            reply_running: self.reply.is_some(),
            error: self.error.clone(),
            approval: self
                .permissions
                .pending()
                .map(|pending| self.approval_previews.card(&pending)),
            session_grants: self.permissions.grants(),
            attachments: self.attachments.all(),
            attachment_conflict: self.attachment_conflicts.card(),
        }
    }

    pub(super) fn cancel_reply(&mut self) {
        self.permissions.cancel_pending();
        self.approval_previews.clear();
        self.attachment_conflicts.clear();
        if let Some(reply) = self.reply.take() {
            if let Some(index) = reply.display_index {
                self.messages[index].completed = true;
            }
            self.trace_scope()
                .turn(reply.id)
                .record("cancel_requested", || json!({}));
            execution::cancel(&reply.cancel);
        }
    }

    pub(super) fn reset_chat(&mut self) {
        self.cancel_reply();
        self.permissions.clear();
        if !self.messages.is_empty() {
            self.trace_scope().record("session_ended", || json!({}));
        }
        self.scope_id += 1;
        self.messages.clear();
        self.history.clear();
        self.attachments.clear();
        self.error = None;
    }

    pub(super) fn begin_reply(
        &mut self,
        text: String,
        system_prompt: String,
    ) -> Result<TurnContext, String> {
        if self.reply.is_some() {
            return Err("请先停止当前回复".into());
        }

        self.next_id += 1;
        let id = self.next_id;
        let trace = self.trace_scope().turn(id);
        trace.record("turn_started", || json!({}));
        let cancel = CancellationToken::new();
        self.messages.push(Message {
            role: "user",
            text: text.clone(),
            total_tokens: None,
            used_skills: Vec::new(),
            completed: false,
            memory_feedback: None,
            memory_context: None,
        });
        self.error = None;
        self.reply = Some(Reply {
            id,
            cancel: cancel.clone(),
            display_index: None,
        });
        Ok(TurnContext {
            id,
            requests: Arc::new(ModelRequests::new(trace.clone())),
            trace,
            text,
            system_prompt,
            history: self
                .history
                .iter()
                .flat_map(|turn| &turn.messages)
                .cloned()
                .collect(),
            cancel,
            user_content: None,
            user_reference: None,
            memory: None,
            skills: Default::default(),
            has_attachment_history: self
                .history
                .iter()
                .any(|turn| turn.has_attachment_reference),
        })
    }

    pub(super) fn scope_id(&self) -> u64 {
        self.scope_id
    }

    pub(super) fn history_bytes(&self) -> usize {
        message_bytes(self.history.iter().flat_map(|turn| &turn.messages))
    }

    pub(super) fn recent_memory_context(&self, before: usize) -> Vec<String> {
        let mut recent: Vec<_> = self.messages[..before.min(self.messages.len())]
            .iter()
            .rev()
            .filter(|message| message.role == "user")
            .take(MAX_CONTEXT_TURNS)
            .map(|message| {
                message
                    .memory_context
                    .as_ref()
                    .unwrap_or(&message.text)
                    .clone()
            })
            .collect();
        recent.reverse();
        recent
    }

    pub(super) fn set_latest_memory_context(&mut self, context: String) {
        if let Some(message) = self
            .messages
            .last_mut()
            .filter(|message| message.role == "user")
        {
            message.memory_context = Some(context);
        }
    }

    pub(super) fn memory_selection(
        &self,
        scope: u64,
        index: usize,
        start: usize,
        end: usize,
    ) -> Result<String, String> {
        const MAX_SELECTION_UNITS: usize = 12_000;
        let invalid = || "选中的对话内容已失效，请重新选取".to_string();
        if scope != self.scope_id || start >= end || end - start > MAX_SELECTION_UNITS {
            return Err(invalid());
        }
        let message = self.messages.get(index).ok_or_else(invalid)?;
        if message.role == "assistant" && !message.completed {
            return Err("请在回复完成后选取".into());
        }
        let length = end - start;
        let selected: Vec<_> = message
            .text
            .encode_utf16()
            .skip(start)
            .take(length)
            .collect();
        if selected.len() != length {
            return Err(invalid());
        }
        let selected = String::from_utf16(&selected).map_err(|_| invalid())?;
        if selected.trim().is_empty() {
            return Err("请先选取要记住的文字".into());
        }
        Ok(selected)
    }

    fn active_reply(&mut self, id: u64) -> Result<&mut Reply, String> {
        self.reply
            .as_mut()
            .filter(|reply| reply.id == id)
            .ok_or_else(|| "请求已结束".into())
    }

    pub(super) fn begin_attachment_conflict(
        &mut self,
        turn: u64,
        path: &Path,
        can_force: bool,
    ) -> Result<(u64, tokio::sync::oneshot::Receiver<ConflictDecision>), String> {
        self.active_reply(turn)?;
        self.attachment_conflicts.begin(path, can_force)
    }

    pub(super) fn resolve_attachment_conflict(
        &mut self,
        id: u64,
        decision: ConflictDecision,
    ) -> Result<(), String> {
        let turn = self.reply.as_ref().ok_or("这条文件冲突已失效")?.id;
        let path = self.attachment_conflicts.resolve(id, decision)?;
        if decision == ConflictDecision::Cancel {
            self.permissions
                .record_denial(turn, FileAccess::Write, path);
        }
        Ok(())
    }

    pub(super) fn clear_attachment_conflict(&mut self, turn: u64) {
        if self.active_reply(turn).is_ok() {
            self.attachment_conflicts.clear();
        }
    }

    pub(super) fn append_reply(&mut self, id: u64, text: &str) -> Result<(), String> {
        let index = self.active_reply(id)?.display_index;
        if let Some(index) = index {
            self.messages[index].text.push_str(text);
        } else {
            let index = self.messages.len();
            self.messages.push(Message {
                role: "assistant",
                text: text.into(),
                total_tokens: None,
                used_skills: Vec::new(),
                completed: false,
                memory_feedback: None,
                memory_context: None,
            });
            self.active_reply(id)?.display_index = Some(index);
        }
        Ok(())
    }

    pub(super) fn update<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<(T, Snapshot, Option<PermissionSnapshot>), String> {
        let grants_revision = self.permissions.grants_revision();
        let result = action(self)?;
        self.revision += 1;
        let grants = (grants_revision != self.permissions.grants_revision())
            .then(|| self.permission_snapshot());
        Ok((result, self.snapshot(), grants))
    }

    pub(super) fn key_status(&self) -> Option<&KeyStatus> {
        self.key_status.as_ref()
    }

    pub(super) fn set_key_status(&mut self, status: KeyStatus) {
        self.key_status = Some(status);
    }

    pub(super) fn trace(&self) -> &TraceLog {
        &self.trace
    }

    pub(super) fn permissions_changed(&mut self) -> Result<(), String> {
        self.cancel_reply();
        self.permissions.invalidate();
        Ok(())
    }

    pub(super) fn revoke_permissions(&mut self, grant_id: Option<u64>) -> Result<(), String> {
        self.permissions.revoke(grant_id)?;
        self.cancel_reply();
        Ok(())
    }

    pub(super) fn resolve_approval(
        &mut self,
        approval_id: u64,
        decision: ApprovalDecision,
        directory: Option<&Path>,
    ) -> Result<(), String> {
        let turn = self
            .permissions
            .pending_turn()
            .ok_or("这条授权请求已失效")?;
        self.active_reply(turn)?;
        self.permissions.resolve(approval_id, decision, directory)
    }

    pub(super) fn register_approval_preview(
        &mut self,
        turn: u64,
        invocation: &str,
        preview: ApprovalPreview,
    ) -> Result<(), String> {
        self.active_reply(turn)?;
        self.approval_previews.register(turn, invocation, preview);
        Ok(())
    }

    pub(super) fn remove_approval_preview(&mut self, turn: u64, invocation: &str) {
        self.approval_previews.remove(turn, invocation);
    }

    pub(super) fn authorize_tool(
        &mut self,
        turn: u64,
        request: PermissionRequest,
        settings: &ToolPermissions,
    ) -> Result<Authorization, String> {
        self.active_reply(turn)?;
        self.permissions.authorize(turn, request, settings)
    }

    #[cfg(test)]
    pub(super) fn finish_reply(
        &mut self,
        id: u64,
        result: Result<TurnResult, String>,
    ) -> Result<(), String> {
        self.finish_reply_with_memory(id, result, |_| panic!("test must check memory commit"))
    }

    pub(super) fn finish_reply_with_memory(
        &mut self,
        id: u64,
        result: Result<TurnResult, String>,
        commit_memory: impl FnOnce(StagedMemory) -> MemoryFeedback,
    ) -> Result<(), String> {
        let display_index = self.active_reply(id)?.display_index;
        self.reply = None;
        self.attachment_conflicts.clear();
        if let Some(index) = display_index {
            self.messages[index].completed = true;
        }
        match result {
            Ok(turn) => {
                let trace = self.trace_scope().turn(id);
                let feedback = turn.memory.map(|staged| {
                    let staged_count = staged.drafts.len();
                    let feedback = commit_memory(staged);
                    trace.record("memory_commit", || {
                        let status = match (feedback.error.is_some(), feedback.saved.is_empty()) {
                            (true, _) => "failed",
                            (false, true) => "no_changes",
                            (false, false) => "saved",
                        };
                        let mut data = json!({
                            "status": status,
                            "stagedCount": staged_count,
                            "savedCount": feedback.saved.len(),
                        });
                        if let Some(error) = &feedback.error {
                            data["error"] = json!(error);
                        }
                        data
                    });
                    feedback
                });
                if let Some(index) = display_index {
                    self.messages[index].total_tokens = turn.total_tokens;
                    self.messages[index].used_skills = turn.used_skills;
                    self.messages[index].memory_feedback = feedback;
                }
                self.history.push(HistoryTurn {
                    messages: turn.messages,
                    has_attachment_reference: turn.has_attachment_reference,
                });
                if self.history.len() > MAX_CONTEXT_TURNS {
                    self.history.remove(0);
                }
                trace.record("turn_completed", || json!({}));
            }
            Err(error) => self.error = Some(error),
        }
        Ok(())
    }
}

pub(super) fn message_bytes<'a>(messages: impl IntoIterator<Item = &'a ChatMessage>) -> usize {
    use ChatMessage::*;
    messages.into_iter().fold(0usize, |total, message| {
        let size = match message {
            System(text) | User(text) | Assistant(text) => text.len(),
            UserWithImages { content, .. } => content.len(),
            AssistantToolCalls { content, calls } => {
                calls.iter().fold(content.len(), |size, call| {
                    size.saturating_add(call.arguments.len())
                        .saturating_add(call.name.len())
                })
            }
            ToolResult { content, .. } => content.len(),
        };
        total.saturating_add(size).saturating_add(32)
    })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
