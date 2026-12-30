use super::{
    approval::{ApprovalCard, ApprovalPreview, ApprovalPreviews},
    archive,
    attachment_edit::{ConflictCard, ConflictDecision, Conflicts},
    attachments::{Attachment, DraftFailure, DraftPart, SavedShelf, ScreenshotAttachment, Shelf},
    compaction::{viewer, Compaction, Readback, Summary},
    context::{self, LimitReason},
    document_collection::{self, Citation},
    execution,
    memory::turn::{Feedback as MemoryFeedback, Staged as StagedMemory},
    permissions::{
        ApprovalDecision, Authorization, FileAccess, PermissionRequest, Permissions, SessionGrant,
        ToolPermissions,
    },
    persistence::{self, Checkpoint, Store},
    tool_history,
    tools::web_search,
    trace::{TraceContext, TraceLog},
    turn::{ModelRequests, TurnContext, TurnFailure, TurnResult},
};
use crate::model::{ChatMessage, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub(super) const MAX_MESSAGE_BYTES: usize = 24_000;

#[derive(Default)]
pub(super) struct Session {
    trace: TraceLog,
    revision: u64,
    scope_id: u64,
    document_collection_enabled: bool,
    presentation: Presentation,
    presentation_revision: u64,
    target: Option<ConversationTarget>,
    target_revision: u64,
    draft: SharedDraft,
    draft_content_revision: u64,
    pending_submission: Option<(u64, u64)>,
    next_id: u64,
    key_status: Option<KeyStatus>,
    messages: Vec<Message>,
    archive_references: Vec<archive::Reference>,
    history: Vec<HistoryTurn>,
    covered: usize,
    covered_messages: usize,
    started: Option<i64>,
    store: Option<Store>,
    storage_error: Option<String>,
    last_saved: Option<Vec<u8>>,
    last_checkpoint: Option<Instant>,
    streaming_update: bool,
    tool_history: Arc<tool_history::Archive>,
    summary: Option<Summary>,
    context_revision: u64,
    compaction: Option<(u64, CancellationToken)>,
    context_limit: Option<LimitReason>,
    rejected_draft: Option<RejectedDraft>,
    pub(super) attachments: Shelf,
    attachment_conflicts: Conflicts,
    permissions: Permissions,
    approval_previews: ApprovalPreviews,
    reply: Option<Reply>,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Presentation {
    #[default]
    Closed,
    Pet,
    Full,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConversationTarget {
    pub(super) kind: TargetKind,
    pub(super) id: Option<u64>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TargetKind {
    Reply,
    Citations,
    Approval,
    Conflict,
    Editor,
    ExpiredRequest,
    ModelService,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct DraftSelection {
    start: usize,
    end: usize,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedDraft {
    revision: u64,
    parts: Vec<DraftPart>,
    selection: DraftSelection,
}

pub(super) struct Submission {
    pub(super) id: u64,
    pub(super) parts: Vec<DraftPart>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    role: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_id: Option<u64>,
    total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    used_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    web_searches: Vec<web_search::Display>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    document_citations: Vec<Citation>,
    completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_feedback: Option<MemoryFeedback>,
    #[serde(skip)]
    memory_context: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RenderedMemorySelection {
    pub(super) reply_id: u64,
    pub(super) text: String,
}

struct Reply {
    id: u64,
    cancel: CancellationToken,
    display_index: Option<usize>,
    draft: Vec<DraftPart>,
    operations: Vec<RecordedOperation>,
    attached: bool,
    added_archives: Vec<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
struct RecordedOperation {
    id: String,
    name: String,
    call: Option<ToolCall>,
    outcome: Option<RecordedOutcome>,
}

#[derive(Clone, Deserialize, Serialize)]
struct RecordedOutcome {
    failed: bool,
    result: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RejectedDraft {
    id: u64,
    parts: Vec<DraftPart>,
}

#[derive(Clone, Deserialize, Serialize)]
struct HistoryTurn {
    messages: Vec<ChatMessage>,
    has_attachment_reference: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_id: Option<u64>,
    #[serde(skip)]
    estimated_tokens: usize,
}

#[derive(Default, Deserialize, Serialize)]
struct SavedSession {
    messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    archive_references: Vec<archive::Reference>,
    citation_roots: Vec<Vec<Option<document_collection::CollectionRoot>>>,
    memory_contexts: Vec<Option<String>>,
    history: Vec<HistoryTurn>,
    covered: usize,
    #[serde(default)]
    covered_messages: usize,
    summary: Option<Summary>,
    attachments: SavedShelf,
    draft: SharedDraft,
    next_id: u64,
    document_collection_enabled: bool,
    replying: bool,
    operations: Vec<RecordedOperation>,
    reply_had_attachments: bool,
}

impl SavedSession {
    fn encode(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|error| format!("无法保存对话：{error}"))
    }

    fn history_tokens(&self) -> usize {
        self.history
            .iter()
            .flat_map(|turn| &turn.messages)
            .map(|message| context::message_tokens(message, 0))
            .sum()
    }
}

impl HistoryTurn {
    fn new(messages: Vec<ChatMessage>, has_attachment_reference: bool) -> Self {
        let estimated_tokens = messages
            .iter()
            .map(|message| context::message_tokens(message, 0))
            .sum();
        Self {
            messages,
            has_attachment_reference,
            turn_id: None,
            estimated_tokens,
        }
    }

    fn with_turn_id(mut self, turn_id: Option<u64>) -> Self {
        self.turn_id = turn_id;
        self
    }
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
    pub(super) scope_id: u64,
    pub(super) presentation: Presentation,
    presentation_revision: u64,
    target: Option<ConversationTarget>,
    target_revision: u64,
    draft: SharedDraft,
    submitting: bool,
    key_configured: bool,
    pub(super) provider_name: Option<String>,
    messages: Vec<Message>,
    archive_references: Vec<archive::Reference>,
    reply_running: bool,
    error: Option<String>,
    pub(super) approval: Option<ApprovalCard>,
    session_grants: Vec<SessionGrant>,
    attachments: Vec<Attachment>,
    document_collection_enabled: bool,
    pub(super) attachment_conflict: Option<ConflictCard>,
    context_revision: u64,
    can_compact: bool,
    compacting: bool,
    compaction_result_id: Option<u64>,
    context_limit: Option<LimitReason>,
    rejected_draft: Option<RejectedDraft>,
}

#[derive(Clone, Serialize)]
pub(crate) struct PermissionSnapshot {
    revision: u64,
    grants: Vec<SessionGrant>,
}
impl Session {
    pub(super) fn new(document_collection_enabled: bool) -> Self {
        Self {
            document_collection_enabled,
            ..Self::default()
        }
    }

    pub(super) fn open(
        document_collection_enabled: bool,
        directory: &Path,
    ) -> Result<Self, String> {
        let store = Store::open(directory)?;
        store.clean_expired(persistence::now())?;
        let mut session = Self::new(document_collection_enabled);
        store.restore(|current| {
            let mut saved: SavedSession = serde_json::from_slice(&current.payload)
                .map_err(|error| format!("无法恢复对话：{error}"))?;
            if saved.covered > saved.history.len()
                || saved.covered_messages > saved.messages.len()
                || (saved.covered > 0) != saved.summary.is_some()
            {
                return Err("归档轮次范围无效".into());
            }
            for (message, roots) in saved.messages.iter_mut().zip(saved.citation_roots) {
                for (citation, root) in message.document_citations.iter_mut().zip(roots) {
                    citation.root = root;
                }
            }
            for (message, context) in saved.messages.iter_mut().zip(saved.memory_contexts) {
                message.memory_context = context;
            }
            session.scope_id = current.id;
            session.started = current.started;
            session.messages = saved.messages;
            session.archive_references = saved.archive_references;
            session.history = saved
                .history
                .into_iter()
                .map(|turn| {
                    HistoryTurn::new(turn.messages, turn.has_attachment_reference)
                        .with_turn_id(turn.turn_id)
                })
                .collect();
            session.covered = saved.covered;
            session.covered_messages = saved.covered_messages;
            session.summary = saved.summary.map(|mut summary| {
                summary.restore_message();
                summary
            });
            session.draft = saved.draft;
            session.attachments =
                Shelf::restore(saved.attachments, |id| store.screenshot(current.id, id))?;
            session.tool_history = Arc::new(tool_history::Archive::restore(
                store.tool_records(current.id)?,
            )?);
            if let Some(summary) = &session.summary {
                session
                    .tool_history
                    .install_fragments(session.fragment_readback(summary, session.covered)?);
            }
            session.next_id = saved.next_id;
            session.last_saved = Some(current.payload);
            session.document_collection_enabled = saved.document_collection_enabled;
            if saved.replying {
                session.restore_interrupted(saved.operations, saved.reply_had_attachments);
            }
            Ok(())
        })?;
        session.store = Some(store);
        Ok(session)
    }

    pub(super) fn unavailable(document_collection_enabled: bool, error: String) -> Self {
        Self {
            storage_error: Some(error),
            ..Self::new(document_collection_enabled)
        }
    }

    fn saved(&self) -> SavedSession {
        SavedSession {
            messages: self.messages.clone(),
            archive_references: self.archive_references.clone(),
            citation_roots: self
                .messages
                .iter()
                .map(|message| {
                    message
                        .document_citations
                        .iter()
                        .map(|citation| citation.root.clone())
                        .collect()
                })
                .collect(),
            memory_contexts: self
                .messages
                .iter()
                .map(|message| message.memory_context.clone())
                .collect(),
            history: self.history.clone(),
            covered: self.covered,
            covered_messages: self.covered_messages,
            summary: self.summary.clone(),
            attachments: self.attachments.saved(),
            draft: self.draft.clone(),
            next_id: self.next_id,
            replying: self.reply.is_some(),
            operations: self
                .reply
                .as_ref()
                .map(|reply| reply.operations.clone())
                .unwrap_or_default(),
            reply_had_attachments: self.reply.as_ref().is_some_and(|reply| reply.attached),
            document_collection_enabled: self.document_collection_enabled,
        }
    }

    fn persist(&mut self) -> Result<(), String> {
        let Some(store) = &self.store else {
            return self.storage_error.clone().map_or(Ok(()), Err);
        };
        let payload = self.saved().encode()?;
        if self.last_saved.as_ref() == Some(&payload) {
            return Ok(());
        }
        store.save(
            Checkpoint {
                id: self.scope_id,
                started: self.started,
                payload: &payload,
                previous: self.last_saved.as_deref(),
            },
            self.attachments.screenshot_files(),
            &self.tool_history,
        )?;
        self.last_saved = Some(payload);
        self.last_checkpoint = Some(Instant::now());
        Ok(())
    }

    pub(super) fn checkpoint(&mut self) {
        self.storage_error = self.persist().err();
    }

    pub(super) fn storage_error(&self) -> bool {
        self.storage_error.is_some()
    }

    pub(super) fn archive_entries(&self, now: i64) -> Result<Vec<archive::Entry>, String> {
        let store = self.store.as_ref().ok_or("对话归档存储不可用")?;
        let mut entries = store.archives(now)?;
        for entry in entries
            .iter_mut()
            .filter(|entry| entry.title.is_some() && entry.compression.is_none())
        {
            let Some(archived) = store.archived_compaction(entry.id, now)? else {
                continue;
            };
            if let Some(compression) = archived.compression {
                entry.compression = Some(compression);
                continue;
            }
            let Some(summary) = archived
                .summary
                .as_deref()
                .and_then(|data| serde_json::from_slice::<Summary>(data).ok())
            else {
                continue;
            };
            if let Ok(saved) = serde_json::from_slice::<SavedSession>(&archived.payload) {
                let compression = archive::Compression::new(saved.history_tokens(), &summary);
                store.save_archive_compression(entry.id, now, compression)?;
                entry.compression = Some(compression);
            }
        }
        Ok(entries)
    }

    pub(super) fn compaction_view(
        &self,
        source: viewer::Source,
        now: i64,
    ) -> Result<Option<viewer::View>, String> {
        self.with_compaction_view(source, now, |mut view, result| {
            view.result = result
                .map(|(summary, history)| {
                    let messages: Vec<_> = history
                        .iter()
                        .map(|turn| turn.messages.as_slice())
                        .collect();
                    viewer::Projection::new(summary, &messages)
                })
                .transpose()?;
            Ok(view)
        })
    }

    pub(super) fn compaction_view_tool(
        &self,
        source: viewer::Source,
        position: viewer::ToolPosition,
        now: i64,
    ) -> Result<tool_history::InspectionDetails, String> {
        self.with_compaction_view(source, now, |_, result| {
            let (_, history) = result
                .filter(|(summary, _)| summary.id == position.result_id)
                .ok_or("压缩结果已更新，请重新查看")?;
            let message = position
                .turn
                .checked_sub(1)
                .and_then(|turn| history.get(turn))
                .and_then(|turn| {
                    position
                        .message
                        .checked_sub(1)
                        .and_then(|message| turn.messages.get(message))
                })
                .ok_or("工具记录位置无效")?;
            tool_history::inspect_tool(message, |record| match source {
                viewer::Source::Current { .. } => self.tool_history.inspect_record(record),
                viewer::Source::Archive { id } => {
                    let store = self.store.as_ref().ok_or("对话归档存储不可用")?;
                    tool_history::inspect_saved_tool(record, |position| {
                        store.tool_record(id, position)
                    })
                }
            })
        })?
        .ok_or_else(|| "压缩结果的来源已失效".into())
    }

    fn with_compaction_view<T>(
        &self,
        source: viewer::Source,
        now: i64,
        project: impl FnOnce(viewer::View, Option<(&Summary, &[HistoryTurn])>) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        match source {
            viewer::Source::Current { id } if id == self.scope_id => {
                let result = self
                    .summary
                    .as_ref()
                    .map(|summary| (summary, &self.history[..self.covered]));
                let notice = if self.compaction.is_some() {
                    Some("正在压缩上下文…".into())
                } else if self.summary.is_none() {
                    Some("尚无压缩结果".into())
                } else {
                    None
                };
                project(
                    viewer::View {
                        notice,
                        ..Default::default()
                    },
                    result,
                )
                .map(Some)
            }
            viewer::Source::Current { .. } => Ok(None),
            viewer::Source::Archive { id } => {
                let store = self.store.as_ref().ok_or("对话归档存储不可用")?;
                let Some(archived) = store.archived_compaction(id, now)? else {
                    return Ok(None);
                };
                let saved: SavedSession = serde_json::from_slice(&archived.payload)
                    .map_err(|error| format!("无法读取对话归档：{error}"))?;
                let final_summary: Option<Summary> = archived
                    .summary
                    .as_deref()
                    .map(serde_json::from_slice)
                    .transpose()
                    .map_err(|error| format!("无法读取归档摘要：{error}"))?;
                let compression = final_summary.as_ref().map(|summary| {
                    archived.compression.unwrap_or_else(|| {
                        archive::Compression::new(saved.history_tokens(), summary)
                    })
                });
                let result = if let Some(summary) = final_summary.as_ref() {
                    Some((summary, saved.history.as_slice()))
                } else if let Some(summary) = saved.summary.as_ref() {
                    Some((
                        summary,
                        saved
                            .history
                            .get(..saved.covered)
                            .ok_or("归档轮次范围无效")?,
                    ))
                } else {
                    None
                };
                let notice = if archived.pending {
                    Some("归档正在压缩…".into())
                } else if let Some(error) = archived.error {
                    Some(format!("归档压缩失败：{error}"))
                } else if result.is_none() {
                    Some("尚无压缩结果".into())
                } else {
                    None
                };
                project(
                    viewer::View {
                        title: archived.title,
                        expires_at: Some(archived.expires_at),
                        notice,
                        compression,
                        ..Default::default()
                    },
                    result,
                )
                .map(Some)
            }
        }
    }

    pub(super) fn next_archive_job(
        &self,
        now: i64,
    ) -> Result<Option<(u64, Result<Compaction, String>)>, String> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        Ok(store.pending_archive(now)?.map(|(id, payload)| {
            let job = (|| {
                let saved: SavedSession = serde_json::from_slice(&payload)
                    .map_err(|error| format!("无法读取对话归档：{error}"))?;
                if saved.covered > saved.history.len()
                    || (saved.covered > 0) != saved.summary.is_some()
                {
                    return Err("归档轮次范围无效".into());
                }
                let before = saved.history_tokens();
                let history: Vec<_> = saved
                    .history
                    .into_iter()
                    .map(|turn| turn.messages)
                    .collect();
                Ok(Compaction {
                    id: saved.next_id + 1,
                    cancel: CancellationToken::new(),
                    trace: self.trace.scope(id).compaction(saved.next_id + 1),
                    history,
                    covered: saved.covered,
                    previous: saved.summary,
                    limits: Default::default(),
                    has_attachment_reference: false,
                    reason: None,
                    before,
                    started: Instant::now(),
                })
            })();
            (id, job)
        }))
    }

    pub(super) fn finish_archive_job(
        &self,
        id: u64,
        now: i64,
        result: Result<archive::Prepared, String>,
    ) -> Result<bool, String> {
        self.store
            .as_ref()
            .ok_or("对话归档存储不可用")?
            .finish_archive(id, now, result)
    }

    pub(super) fn retry_archive(&self, id: u64, now: i64) -> Result<(), String> {
        self.store
            .as_ref()
            .ok_or("对话归档存储不可用")?
            .retry_archive(id, now)
    }

    pub(super) fn reference_sources(
        &self,
        draft: &[DraftPart],
        now: i64,
    ) -> Result<archive::Sources, String> {
        let mut sources = archive::Sources::default();
        for (id, required) in self
            .archive_references
            .iter()
            .map(|item| (item.id, false))
            .chain(DraftPart::archive_ids(draft).map(|id| (id, true)))
        {
            if sources.contains(id) {
                continue;
            }
            let saved = self
                .store
                .as_ref()
                .map(|store| store.archive_summary(id, now))
                .transpose()?
                .flatten();
            if let Some((title, bytes)) = saved {
                let summary = serde_json::from_slice(&bytes)
                    .map_err(|error| format!("无法读取归档摘要：{error}"))?;
                sources.insert(archive::Reference { id, title }, summary);
            } else if required {
                return Err(archive::UNAVAILABLE.into());
            }
        }
        Ok(sources)
    }

    pub(super) fn remove_archive_reference(&mut self, id: u64) -> Result<(), String> {
        if let Some(index) = self
            .archive_references
            .iter()
            .position(|reference| reference.id == id)
        {
            let reference = self.archive_references.remove(index);
            if let Err(error) = self.persist() {
                self.archive_references.insert(index, reference);
                return Err(error);
            }
            self.context_revision += 1;
            self.context_limit = None;
        }
        Ok(())
    }

    pub(super) fn require_archive_source(&self, id: u64, now: i64) -> Result<(), String> {
        if self
            .archive_references
            .iter()
            .any(|reference| reference.id == id)
            && self
                .store
                .as_ref()
                .ok_or(archive::UNAVAILABLE)?
                .archive_available(id, now)?
        {
            Ok(())
        } else {
            Err(archive::UNAVAILABLE.into())
        }
    }

    pub(super) fn archive_title(&self, id: u64) -> Option<String> {
        self.archive_references
            .iter()
            .find(|reference| reference.id == id)
            .map(|reference| reference.title.clone())
    }

    pub(super) fn require_archive_sources(&self, ids: &[u64], now: i64) -> Result<(), String> {
        ids.iter()
            .try_for_each(|&id| self.require_archive_source(id, now))
    }

    pub(super) fn read_archive(&self, id: u64, now: i64) -> Result<tool_history::Archive, String> {
        self.require_archive_source(id, now)?;
        let store = self.store.as_ref().ok_or(archive::UNAVAILABLE)?;
        let (_, summary) = store
            .archive_summary(id, now)?
            .ok_or(archive::UNAVAILABLE)?;
        let summary: Summary = serde_json::from_slice(&summary)
            .map_err(|error| format!("无法读取归档摘要：{error}"))?;
        let saved: SavedSession = serde_json::from_slice(&store.archive_payload(id, now)?)
            .map_err(|error| format!("无法读取对话归档：{error}"))?;
        let history: Vec<_> = saved
            .history
            .iter()
            .map(|turn| turn.messages.as_slice())
            .collect();
        let readback = summary.fragments.readback(&history)?;
        let archive = tool_history::Archive::restore(store.tool_records(id)?)?;
        archive.install_fragments(readback);
        Ok(archive)
    }

    pub(super) fn delete_archive(&self, id: u64) -> Result<(), String> {
        self.store.as_ref().ok_or("对话归档存储不可用")?.delete(id)
    }

    pub(super) fn clean_archives(&self, now: i64) -> Result<bool, String> {
        self.store
            .as_ref()
            .map_or(Ok(false), |store| store.clean_expired(now))
    }

    pub(super) fn skill_sample(
        &self,
        scope: u64,
        turn: u64,
        goal: &str,
    ) -> Option<super::skills::evolution::replay::Input> {
        use super::skills::evolution::{replay::Input, RecordedTool};
        if scope != self.scope_id {
            let store = self.store.as_ref()?;
            let now = persistence::now();
            if !store.archive_available(scope, now).ok()? {
                return None;
            }
            let saved: SavedSession =
                serde_json::from_slice(&store.archive_payload(scope, now).ok()?).ok()?;
            let reply = saved
                .messages
                .iter()
                .find(|message| message.reply_id == Some(turn))?;
            // Reuse public search hit metadata. Private archived messages and tool bodies
            // remain behind the existing scoped archive readback interface.
            let searches: Vec<_> = reply
                .web_searches
                .iter()
                .map(web_search::Display::replay_public_hits)
                .collect();
            if searches.is_empty() {
                return None;
            }
            return Some(Input {
                request: goal.into(),
                answer: None,
                tools: Vec::new(),
                searches,
            });
        }
        let index = self
            .messages
            .iter()
            .position(|message| message.reply_id == Some(turn) && message.completed)?;
        let reply = &self.messages[index];
        let request = self.messages[..index]
            .iter()
            .rev()
            .find(|message| message.role == "user")?
            .text
            .clone();
        let searches = reply
            .web_searches
            .iter()
            .map(web_search::Display::replay_result)
            .map(|(_, result)| result)
            .collect();
        let tools = self
            .history
            .iter()
            .skip(self.covered)
            .find(|entry| entry.turn_id == Some(turn) && !entry.has_attachment_reference)
            .into_iter()
            .flat_map(|entry| &entry.messages)
            .filter_map(|message| {
                let ChatMessage::ToolHistory {
                    content,
                    private: false,
                } = message
                else {
                    return None;
                };
                let value: serde_json::Value = serde_json::from_str(content).ok()?;
                let name = value["function"]["name"].as_str()?;
                if !matches!(name, "read_file" | "edit_file" | "search_file") {
                    return None;
                }
                Some(RecordedTool {
                    name: name.into(),
                    arguments: value["function"]["arguments"].as_str()?.into(),
                    result: value["result"].as_str()?.into(),
                    succeeded: value["status"] == "succeeded",
                })
            })
            .collect();
        Some(Input {
            request,
            answer: Some(reply.text.clone()),
            tools,
            searches,
        })
    }

    pub(super) fn skill_sample_available(&self, scope: u64, turn: u64, session_only: bool) -> bool {
        if scope == self.scope_id {
            return self
                .messages
                .iter()
                .any(|message| message.reply_id == Some(turn) && message.completed);
        }
        !session_only
            && self.store.as_ref().is_some_and(|store| {
                store
                    .archive_available(scope, persistence::now())
                    .unwrap_or(false)
            })
    }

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
            presentation: self.presentation,
            presentation_revision: self.presentation_revision,
            target: self.target,
            target_revision: self.target_revision,
            draft: self.draft.clone(),
            submitting: self.pending_submission.is_some(),
            key_configured: self
                .key_status
                .as_ref()
                .is_some_and(|status| status.configured),
            provider_name: self
                .key_status
                .as_ref()
                .map(|status| status.provider_name.clone()),
            messages: self.messages.clone(),
            archive_references: self.archive_references.clone(),
            reply_running: self.reply.is_some(),
            error: self.storage_error.clone().or_else(|| self.error.clone()),
            approval: self
                .permissions
                .pending()
                .map(|pending| self.approval_previews.card(&pending)),
            session_grants: self.permissions.grants(),
            attachments: self.attachments.all(),
            document_collection_enabled: self.document_collection_enabled,
            attachment_conflict: self.attachment_conflicts.card(),
            context_revision: self.context_revision,
            can_compact: self.summary.is_some() || self.covered < self.history.len(),
            compacting: self.compaction.is_some(),
            compaction_result_id: self.summary.as_ref().map(|summary| summary.id),
            context_limit: self.context_limit,
            rejected_draft: self.rejected_draft.clone(),
        }
    }

    pub(super) fn presentation(&self) -> Presentation {
        self.presentation
    }

    pub(super) fn presentation_revision(&self) -> u64 {
        self.presentation_revision
    }

    pub(super) fn set_presentation(
        &mut self,
        presentation: Presentation,
        target: Option<ConversationTarget>,
    ) {
        if self.presentation != presentation {
            self.presentation = presentation;
            self.presentation_revision += 1;
        }
        self.target = target;
        self.target_revision += 1;
    }

    pub(super) fn require_presentation(&self, presentation: Presentation) -> Result<(), String> {
        if self.presentation != presentation {
            return Err("对话已切换到另一界面".into());
        }
        Ok(())
    }

    pub(super) fn open_screenshot_draft(
        &mut self,
        scope: u64,
        screenshot: ScreenshotAttachment,
        show: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if scope != self.scope_id {
            return Err("对话已切换，请重新添加截图".into());
        }
        show()?;
        let id = self.attachments.accept_screenshot(screenshot);
        let mut parts = self.draft.parts.clone();
        parts.push(DraftPart::Attachment { id });
        let end = parts.iter().map(draft_part_length).sum();
        self.update_draft(parts, DraftSelection { start: end, end });
        if self.presentation == Presentation::Full {
            // Renew ownership for an already open editor after it flushed and released its draft.
            self.presentation_revision += 1;
        }
        self.set_presentation(
            Presentation::Full,
            Some(ConversationTarget {
                kind: TargetKind::Editor,
                id: None,
            }),
        );
        Ok(())
    }

    fn require_draft_owner(
        &self,
        owner: Presentation,
        scope: u64,
        epoch: u64,
        revision: u64,
    ) -> Result<(), String> {
        self.require_presentation(owner)?;
        if scope != self.scope_id
            || epoch != self.presentation_revision
            || revision != self.draft.revision
        {
            return Err("草稿已变化，请重试".into());
        }
        Ok(())
    }

    pub(super) fn save_draft(
        &mut self,
        owner: Presentation,
        scope: u64,
        epoch: u64,
        revision: u64,
        parts: Vec<DraftPart>,
        selection: DraftSelection,
    ) -> Result<SharedDraft, String> {
        self.require_draft_owner(owner, scope, epoch, revision)?;
        let (parts, selection) = self.with_registered_attachments(parts, selection);
        // Editor ranges count UTF-16 code units and treat a reference as one unit.
        let length = parts.iter().map(draft_part_length).sum();
        let end = selection.end.min(length);
        if self.update_draft(
            parts,
            DraftSelection {
                start: selection.start.min(end),
                end,
            },
        ) {
            self.revision += 1;
        }
        self.checkpoint();
        Ok(self.draft.clone())
    }

    fn remove_unreferenced_screenshots(&mut self) {
        if self.pending_submission.is_none() {
            self.attachments
                .remove_unreferenced_screenshots(&self.draft.parts);
        }
    }

    fn update_draft(&mut self, parts: Vec<DraftPart>, selection: DraftSelection) -> bool {
        let changed = self.draft.parts != parts;
        if changed {
            self.draft_content_revision += 1;
        }
        if !changed && self.draft.selection == selection {
            return false;
        }
        self.draft.revision += 1;
        self.draft.parts = parts;
        self.draft.selection = selection;
        if changed {
            self.remove_unreferenced_screenshots();
        }
        true
    }

    pub(super) fn remove_attachment(&mut self, id: u64, only_unsent: bool) {
        let references_id = |part: &DraftPart| matches!(part, DraftPart::Attachment { id: reference } if *reference == id);
        if only_unsent
            && (self.pending_submission.is_some() || self.draft.parts.iter().any(references_id))
        {
            return;
        }
        self.attachments.remove(id, only_unsent);
        if !only_unsent && self.draft.parts.iter().any(references_id) {
            self.remove_missing_draft_attachments();
        }
    }

    fn remove_missing_draft_attachments(&mut self) {
        let (parts, selection) =
            self.with_registered_attachments(self.draft.parts.clone(), self.draft.selection);
        self.update_draft(parts, selection);
    }

    fn with_registered_attachments(
        &self,
        mut parts: Vec<DraftPart>,
        selection: DraftSelection,
    ) -> (Vec<DraftPart>, DraftSelection) {
        let mut remaining = selection;
        let mut offset = 0;
        parts.retain(|part| {
            let removed =
                matches!(part, DraftPart::Attachment { id } if !self.attachments.contains_id(*id));
            if removed {
                remaining.start -= usize::from(offset < selection.start);
                remaining.end -= usize::from(offset < selection.end);
            }
            offset += draft_part_length(part);
            !removed
        });
        (parts, remaining)
    }

    pub(super) fn reserve_submission(
        &mut self,
        owner: Presentation,
        scope: u64,
        epoch: u64,
        revision: u64,
    ) -> Result<Submission, String> {
        self.require_draft_owner(owner, scope, epoch, revision)?;
        if self.pending_submission.is_some() || self.reply.is_some() {
            return Err("请先停止当前回复".into());
        }
        if self.compaction.is_some() {
            return Err("正在压缩上下文".into());
        }

        let mut parts = self.draft.parts.clone();
        if let Some(DraftPart::Text { text }) = parts.first_mut() {
            *text = text.trim_start().to_owned();
        }
        if let Some(DraftPart::Text { text }) = parts.last_mut() {
            *text = text.trim_end().to_owned();
        }
        parts.retain(|part| !matches!(part, DraftPart::Text { text } if text.is_empty()));
        if parts.is_empty() {
            return Err("请输入消息".into());
        }

        self.error = None;
        self.next_id += 1;
        self.pending_submission = Some((self.next_id, self.draft_content_revision));
        Ok(Submission {
            id: self.next_id,
            parts,
        })
    }

    pub(super) fn require_submission(&self, id: u64) -> Result<u64, String> {
        self.pending_submission
            .filter(|(pending, _)| *pending == id)
            .map(|(_, content_revision)| content_revision)
            .ok_or_else(|| "发送已取消".into())
    }

    pub(super) fn record_attachment_failure(
        &mut self,
        submission: u64,
        failure: &DraftFailure,
    ) -> Result<(), String> {
        self.require_submission(submission)?;
        if self.attachments.failure(failure) {
            self.remove_missing_draft_attachments();
        }
        self.error = Some(failure.message.clone());
        Ok(())
    }

    pub(super) fn abandon_submission(&mut self, id: u64) -> Result<(), String> {
        self.require_submission(id)?;
        self.pending_submission = None;
        self.remove_unreferenced_screenshots();
        Ok(())
    }

    pub(super) fn start_submission(
        &mut self,
        id: u64,
        text: String,
        system_prompt: String,
        parts: Vec<DraftPart>,
        attachments: &[Attachment],
    ) -> Result<TurnContext, String> {
        let content_revision = self.require_submission(id)?;
        let context = self.begin_reply_with_draft(text, system_prompt, parts)?;
        self.attachments.mark_sent(attachments);
        self.pending_submission = None;
        if content_revision == self.draft_content_revision {
            self.update_draft(Vec::new(), DraftSelection::default());
        } else {
            self.remove_unreferenced_screenshots();
        }
        Ok(context)
    }

    pub(super) fn cancel_reply(&mut self) {
        if self.pending_submission.take().is_some() {
            self.remove_unreferenced_screenshots();
        }
        if let Some((id, cancel)) = self.compaction.take() {
            cancel.cancel();
            self.trace_scope().compaction(id).record(
                "context_compaction_finished",
                || json!({"status":"cancelled"}),
            );
        }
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

    pub(super) fn start_new_chat(
        &mut self,
        document_collection_enabled: bool,
        now: i64,
    ) -> Result<bool, String> {
        self.persist()?;
        let archived_conversation = self.store.is_some() && self.started.is_some();
        let next = if let Some(store) = &self.store {
            let mut ended = self.saved();
            ended.draft = SharedDraft::default();
            ended.archive_references.clear();
            let unsent = ended.attachments.discard_unsent();
            let mut final_tool_records = (0, Vec::new());
            if ended.replying {
                let saved_records = store.tool_records(self.scope_id)?;
                let offset = saved_records.len();
                let tool_history = tool_history::Archive::restore(saved_records)?;
                let (turn, status) = interrupted_turn(
                    &mut ended.messages,
                    std::mem::take(&mut ended.operations),
                    ended.reply_had_attachments,
                    &tool_history,
                );
                ended.history.push(turn);
                ended.messages.push(interrupted_status(status));
                ended.replying = false;
                final_tool_records = (
                    offset,
                    tool_history
                        .encoded_from(offset)
                        .map_err(|error| error.to_string())?,
                );
            } else if ended.history.is_empty() && !ended.messages.is_empty() {
                // A rejected or cancelled initial request can leave a sent message but no model turn.
                let messages = ended
                    .messages
                    .iter()
                    .map(|message| match message.role.as_str() {
                        "user" => ChatMessage::User(
                            message
                                .memory_context
                                .clone()
                                .unwrap_or_else(|| message.text.clone()),
                        ),
                        _ => ChatMessage::Assistant(message.text.clone()),
                    })
                    .collect();
                ended.history.push(HistoryTurn::new(messages, false));
            }
            let payload = ended.encode()?;
            let next = Self::new(document_collection_enabled).saved().encode()?;
            let old = Checkpoint {
                id: self.scope_id,
                started: self.started,
                payload: &payload,
                previous: self.last_saved.as_deref(),
            };
            store.end(old, &next, now, unsent.into_iter(), final_tool_records)?;
            Some(next)
        } else {
            None
        };
        self.reset_chat(document_collection_enabled);
        self.last_saved = next;
        Ok(archived_conversation)
    }

    pub(super) fn reset_chat(&mut self, document_collection_enabled: bool) {
        self.cancel_reply();
        self.permissions.clear();
        if !self.messages.is_empty() {
            self.trace_scope().record("session_ended", || json!({}));
        }
        self.scope_id += 1;
        self.document_collection_enabled = document_collection_enabled;
        self.messages.clear();
        self.archive_references.clear();
        self.history.clear();
        self.covered = 0;
        self.covered_messages = 0;
        self.started = None;
        self.last_saved = None;
        std::mem::take(&mut self.tool_history).clear();
        self.summary = None;
        self.context_revision += 1;
        self.context_limit = None;
        self.rejected_draft = None;
        self.update_draft(Vec::new(), DraftSelection::default());
        self.attachments.clear();
        self.error = None;
    }

    #[cfg(test)]
    pub(super) fn begin_reply(
        &mut self,
        text: String,
        system_prompt: String,
    ) -> Result<TurnContext, String> {
        self.begin_reply_with_draft(text, system_prompt, Vec::new())
    }

    pub(super) fn begin_reply_with_draft(
        &mut self,
        text: String,
        system_prompt: String,
        draft: Vec<DraftPart>,
    ) -> Result<TurnContext, String> {
        if self.reply.is_some() {
            return Err("请先停止当前回复".into());
        }
        if self.compaction.is_some() {
            return Err("正在压缩上下文".into());
        }
        if self.context_limit.is_some()
            && self
                .rejected_draft
                .as_ref()
                .is_none_or(|rejected| rejected.parts == draft)
        {
            return Err("请压缩上下文、新建对话或缩短草稿后再发送".into());
        }

        let sources = self.reference_sources(&draft, persistence::now())?;
        let mut added_archives = Vec::new();
        for reference in sources.references() {
            if !self
                .archive_references
                .iter()
                .any(|existing| existing.id == reference.id)
            {
                self.archive_references.push(reference.clone());
                added_archives.push(reference.id);
            }
        }
        if !added_archives.is_empty() {
            self.context_revision += 1;
        }

        self.next_id += 1;
        let id = self.next_id;
        self.started.get_or_insert_with(persistence::now);
        let trace = self.trace_scope().turn(id);
        let trace = self
            .summary
            .as_ref()
            .map_or(trace.clone(), |summary| trace.compaction(summary.id));
        trace.record("turn_started", || json!({}));
        let cancel = CancellationToken::new();
        self.messages.push(Message {
            role: "user".into(),
            text: text.clone(),
            reply_id: None,
            total_tokens: None,
            used_skills: Vec::new(),
            web_searches: Vec::new(),
            document_citations: Vec::new(),
            completed: false,
            memory_feedback: None,
            memory_context: None,
        });
        self.error = None;
        self.context_limit = None;
        self.rejected_draft = None;
        self.reply = Some(Reply {
            id,
            cancel: cancel.clone(),
            display_index: None,
            draft,
            operations: Vec::new(),
            attached: false,
            added_archives,
        });
        Ok(TurnContext {
            id,
            clock: crate::countdown::Clock::now(),
            requests: Arc::new(ModelRequests::new(trace.clone())),
            web_search: None,
            document_collection: None,
            replay_tools: None,
            trace,
            text,
            system_prompt,
            history: self.history_messages().cloned().collect(),
            archive_context: sources.turn(),
            has_history_summary: self.summary.is_some(),
            tool_history: Arc::clone(&self.tool_history),
            cancel,
            user_content: None,
            user_reference: None,
            memory: None,
            skills: Default::default(),
            has_attachment_history: self.has_attachment_history(),
        })
    }

    pub(super) fn set_document_collection_enabled(&mut self, enabled: bool) {
        self.document_collection_enabled = enabled;
    }

    pub(super) fn document_collection_for_turn(
        &self,
        published: Option<document_collection::Snapshot>,
    ) -> Option<document_collection::Snapshot> {
        published.filter(|_| self.document_collection_enabled)
    }

    pub(super) fn document_citation(
        &self,
        reply_id: u64,
        citation_id: usize,
    ) -> Result<Citation, String> {
        self.messages
            .iter()
            .find(|message| message.reply_id == Some(reply_id))
            .and_then(|message| {
                message
                    .document_citations
                    .iter()
                    .find(|citation| citation.id == citation_id)
            })
            .cloned()
            .ok_or_else(|| "此资料引用已失效".into())
    }

    pub(super) fn scope_id(&self) -> u64 {
        self.scope_id
    }

    pub(super) fn started_at(&self) -> Option<i64> {
        self.started
    }

    fn fragment_readback(&self, summary: &Summary, covered: usize) -> Result<Readback, String> {
        let history: Vec<_> = self.history[..covered]
            .iter()
            .map(|turn| turn.messages.as_slice())
            .collect();
        summary.fragments.readback(&history)
    }

    fn history_messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.summary.iter().map(|summary| &summary.message).chain(
            self.history[self.covered..]
                .iter()
                .flat_map(|turn| &turn.messages),
        )
    }

    pub(super) fn history_tokens(&self) -> usize {
        self.summary
            .as_ref()
            .map_or(0, |summary| context::message_tokens(&summary.message, 0))
            + self.history[self.covered..]
                .iter()
                .map(|turn| turn.estimated_tokens)
                .sum::<usize>()
    }

    pub(super) fn tool_history_availability(&self) -> tool_history::Availability {
        self.tool_history.availability(self.history_messages())
    }

    pub(super) fn archive_lookup_access(
        &self,
        call: &ToolCall,
    ) -> Result<Option<tool_history::LookupAccess>, String> {
        self.tool_history.lookup_access(call)
    }

    pub(super) fn context_revision(&self) -> u64 {
        self.context_revision
    }

    pub(super) fn has_attachment_history(&self) -> bool {
        self.summary
            .as_ref()
            .is_some_and(|summary| summary.has_attachment_reference)
            || self.history[self.covered..]
                .iter()
                .any(|turn| turn.has_attachment_reference)
    }

    pub(super) fn begin_compaction(
        &mut self,
        reason: Option<LimitReason>,
    ) -> Result<Compaction, String> {
        if self.pending_submission.is_some() || self.reply.is_some() || self.compaction.is_some() {
            return Err("请先结束当前回复或压缩".into());
        }
        if self.summary.is_none() && self.covered == self.history.len() {
            return Err("当前没有可压缩的历史".into());
        }
        self.next_id += 1;
        let id = self.next_id;
        let cancel = CancellationToken::new();
        self.compaction = Some((id, cancel.clone()));
        self.error = None;
        Ok(Compaction {
            id,
            cancel,
            trace: self.trace_scope().compaction(id),
            history: self
                .history
                .iter()
                .map(|turn| turn.messages.clone())
                .collect(),
            covered: self.covered,
            previous: self.summary.clone(),
            limits: Default::default(),
            has_attachment_reference: self.has_attachment_history(),
            reason: self.context_limit.or(reason),
            before: self.history_tokens(),
            started: std::time::Instant::now(),
        })
    }

    pub(super) fn finish_compaction(
        &mut self,
        id: u64,
        result: Result<Summary, String>,
    ) -> Result<(), String> {
        if !self
            .compaction
            .as_ref()
            .is_some_and(|(active, _)| *active == id)
        {
            return Err("这次压缩已结束".into());
        }
        self.compaction = None;
        let trace = self.trace_scope().compaction(id);
        match result.and_then(|summary| {
            self.fragment_readback(&summary, self.history.len())
                .map(|readback| (summary, readback))
        }) {
            Ok((summary, readback)) => {
                let previous_summary = self.summary.replace(summary);
                let previous_covered = std::mem::replace(&mut self.covered, self.history.len());
                let previous_messages =
                    std::mem::replace(&mut self.covered_messages, self.messages.len());
                if let Err(error) = self.persist() {
                    self.summary = previous_summary;
                    self.covered = previous_covered;
                    self.covered_messages = previous_messages;
                    self.error = Some(error);
                    trace.record("context_compaction_finished", || json!({"status":"failed"}));
                    return Ok(());
                }
                self.tool_history.install_fragments(readback);
                self.context_revision += 1;
                self.context_limit = None;
                trace.record(
                    "context_compaction_finished",
                    || json!({"status":"succeeded"}),
                );
            }
            Err(error) => {
                self.error = Some(error);
                trace.record("context_compaction_finished", || json!({"status":"failed"}));
            }
        }
        Ok(())
    }

    pub(super) fn set_latest_memory_context(&mut self, context: String) {
        if let Some(reply) = &mut self.reply {
            reply.attached = true;
        }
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
        rendered: Option<&RenderedMemorySelection>,
    ) -> Result<(&str, String), String> {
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
        if let Some(rendered) = rendered {
            // The frontend owns the rendered text. Bind its selection to the sealed reply.
            if message.reply_id != Some(rendered.reply_id)
                || end > message.text.encode_utf16().count()
                || rendered.text.len() > length * 3
                || rendered.text.encode_utf16().count() != length
            {
                return Err(invalid());
            }
            if rendered.text.trim().is_empty() {
                return Err("请先选取要记住的文字".into());
            }
            return Ok((&message.role, rendered.text.clone()));
        }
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
        Ok((&message.role, selected))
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
                role: "assistant".into(),
                text: text.into(),
                reply_id: Some(id),
                total_tokens: None,
                used_skills: Vec::new(),
                web_searches: Vec::new(),
                document_citations: Vec::new(),
                completed: false,
                memory_feedback: None,
                memory_context: None,
            });
            self.active_reply(id)?.display_index = Some(index);
        }
        self.streaming_update = true;
        Ok(())
    }

    pub(super) fn update<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<(T, Snapshot, Option<PermissionSnapshot>), String> {
        let grants_revision = self.permissions.grants_revision();
        let result = action(self)?;
        if !std::mem::take(&mut self.streaming_update)
            || self
                .last_checkpoint
                .is_none_or(|last| last.elapsed() >= Duration::from_millis(200))
        {
            self.checkpoint();
        }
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

    pub(super) fn resolve_approval_from(
        &mut self,
        owner: Presentation,
        presentation_revision: u64,
        approval_id: u64,
        decision: ApprovalDecision,
        directory: Option<&Path>,
    ) -> Result<(), String> {
        self.require_presentation(owner)?;
        if self.presentation_revision != presentation_revision {
            return Err("对话界面已切换，请在当前卡片重新操作".into());
        }
        self.resolve_approval(approval_id, decision, directory)
    }

    fn resolve_approval(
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

    pub(super) fn finish_tool(
        &mut self,
        turn: u64,
        invocation: &str,
        web_search: Option<web_search::Display>,
    ) -> Result<(), String> {
        self.remove_approval_preview(turn, invocation);
        if let Some(search) = web_search {
            self.append_reply(turn, "")?;
            let index = self
                .active_reply(turn)?
                .display_index
                .expect("reply is displayed");
            self.messages[index].web_searches.push(search);
        }
        Ok(())
    }

    pub(super) fn record_tool_start(&mut self, turn: u64, call: &ToolCall) -> Result<(), String> {
        self.active_reply(turn)?;
        let reply = self.reply.as_mut().ok_or("回复已结束")?;
        let retain = !reply.attached && !super::turn::private_tool(&call.name);
        reply.operations.push(RecordedOperation {
            id: call.id.clone(),
            name: call.name.clone(),
            call: retain.then(|| call.clone()),
            outcome: None,
        });
        Ok(())
    }

    pub(super) fn record_tool_end(
        &mut self,
        turn: u64,
        id: &str,
        result: &Result<String, String>,
    ) -> Result<(), String> {
        self.active_reply(turn)?;
        let operation = self
            .reply
            .as_mut()
            .and_then(|reply| {
                reply
                    .operations
                    .iter_mut()
                    .find(|operation| operation.id == id)
            })
            .ok_or("工具操作已结束")?;
        operation.outcome = Some(RecordedOutcome {
            failed: result.is_err(),
            result: operation.call.as_ref().map(|_| match result {
                Ok(text) | Err(text) => text.clone(),
            }),
        });
        Ok(())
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
        self.finish_reply_with_memory(id, result.map_err(Into::into), |_| {
            panic!("test must check memory commit")
        })
    }

    pub(super) fn finish_reply_with_memory(
        &mut self,
        id: u64,
        result: Result<TurnResult, TurnFailure>,
        commit_memory: impl FnOnce(StagedMemory) -> MemoryFeedback,
    ) -> Result<(), String> {
        let display_index = self.active_reply(id)?.display_index;
        let reply = self.reply.take().expect("the reply is active");
        self.attachment_conflicts.clear();
        if let Some(index) = display_index {
            self.messages[index].completed = true;
        }
        match result {
            Ok(mut turn) => {
                let trace = self.trace_scope().turn(id);
                let mut feedback = turn.memory.map(|staged| {
                    let staged_count = staged.changes.len();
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
                if turn.explicit_memory {
                    feedback
                        .get_or_insert_with(MemoryFeedback::default)
                        .report_no_write();
                }
                if let Some(index) = display_index {
                    self.messages[index].total_tokens = turn.total_tokens;
                    self.messages[index].used_skills = turn.used_skills;
                    self.messages[index].memory_feedback = feedback;
                }
                if let Some(citations) = turn.document_citations {
                    if let Some(index) = display_index {
                        let message = &mut self.messages[index];
                        message.document_citations =
                            document_collection::resolve_markers(&mut message.text, &citations);
                    }
                    for message in &mut turn.messages {
                        if let ChatMessage::Assistant(text)
                        | ChatMessage::AssistantToolCalls { content: text, .. } = message
                        {
                            document_collection::resolve_markers(text, &citations);
                        }
                    }
                }
                if let Some(report) = turn.document_coverage {
                    if let Some(index) = display_index {
                        let message = &mut self.messages[index].text;
                        if !message.is_empty() {
                            message.push_str("\n\n");
                        }
                        message.push_str(&report.summary);
                        message.push_str(&report.details);
                    }
                    if let Some(ChatMessage::Assistant(text)) = turn.messages.last_mut() {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&report.summary);
                    }
                }
                self.history.push(
                    HistoryTurn::new(
                        tool_history::project(turn.messages, &self.tool_history),
                        turn.has_attachment_reference,
                    )
                    .with_turn_id(Some(id)),
                );
                self.context_revision += 1;
                trace.record("turn_completed", || json!({}));
            }
            Err(TurnFailure::ContextLimit { reason, retained }) => {
                self.context_limit = Some(reason);
                self.context_revision += 1;
                if let Some(turn) = retained {
                    self.history.push(HistoryTurn::new(
                        tool_history::project(turn.messages, &self.tool_history),
                        turn.has_attachment_reference,
                    ));
                    self.messages.push(interrupted_status(turn.operations));
                } else if display_index.is_none() {
                    self.archive_references
                        .retain(|reference| !reply.added_archives.contains(&reference.id));
                    self.messages.pop();
                    if self.messages.is_empty() {
                        self.started = None;
                    }
                    if self.draft.parts.is_empty() {
                        let end = reply.draft.iter().map(draft_part_length).sum();
                        self.update_draft(reply.draft.clone(), DraftSelection { start: end, end });
                    }
                    self.rejected_draft = Some(RejectedDraft {
                        id,
                        parts: reply.draft,
                    });
                }
            }
            Err(TurnFailure::Request(error)) => self.error = Some(error),
        }
        Ok(())
    }

    fn restore_interrupted(&mut self, operations: Vec<RecordedOperation>, attached: bool) {
        let (turn, status) =
            interrupted_turn(&mut self.messages, operations, attached, &self.tool_history);
        self.history.push(turn);
        self.messages.push(interrupted_status(status));
    }
}

fn interrupted_status(text: String) -> Message {
    Message {
        role: "assistant".into(),
        text,
        reply_id: None,
        total_tokens: None,
        used_skills: Vec::new(),
        web_searches: Vec::new(),
        document_citations: Vec::new(),
        completed: true,
        memory_feedback: None,
        memory_context: None,
    }
}

fn interrupted_turn(
    messages: &mut [Message],
    operations: Vec<RecordedOperation>,
    attached: bool,
    archive: &tool_history::Archive,
) -> (HistoryTurn, String) {
    let mut history = Vec::new();
    if let Some(user) = messages.iter().rfind(|message| message.role == "user") {
        history.push(ChatMessage::User(
            user.memory_context
                .clone()
                .unwrap_or_else(|| user.text.clone()),
        ));
    }
    if let Some(last) = messages
        .last_mut()
        .filter(|message| message.role == "assistant")
    {
        last.completed = true;
        history.push(ChatMessage::Assistant(last.text.clone()));
    }
    let mut status = String::from("回复已中断。");
    for operation in operations {
        let state = match &operation.outcome {
            Some(outcome) if outcome.failed => "失败",
            Some(_) => "已完成",
            None => "结果未确认",
        };
        status.push_str(&format!("\n{} {state}", operation.name));
        if let (Some(call), Some(outcome)) = (operation.call, operation.outcome) {
            if let Some(content) = outcome.result {
                history.push(ChatMessage::AssistantToolCalls {
                    content: String::new(),
                    calls: vec![call],
                });
                history.push(ChatMessage::ToolResult {
                    call_id: operation.id,
                    content,
                    failed: outcome.failed,
                });
            }
        }
    }
    history.push(ChatMessage::Assistant(status.clone()));
    (
        HistoryTurn::new(tool_history::project(history, archive), attached),
        status,
    )
}

fn draft_part_length(part: &DraftPart) -> usize {
    match part {
        DraftPart::Text { text } => text.encode_utf16().count(),
        _ => 1,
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
            ToolResult { content, .. } | ToolHistory { content, .. } => content.len(),
        };
        total.saturating_add(size).saturating_add(32)
    })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
