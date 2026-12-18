use super::{policy, writing, SavedEntry, Snapshot};
use crate::model::{ChatMessage, Completion};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

pub(in crate::assistant) struct Capture {
    snapshot: Snapshot,
    visible: HashSet<u64>,
    authored: String,
    prompt: String,
    proposing: bool,
    proposals: Vec<writing::Proposal>,
}

pub(in crate::assistant) struct Staged {
    pub(in crate::assistant) revision: u64,
    pub(in crate::assistant) changes: Vec<writing::Change>,
}

pub(in crate::assistant) struct ReviewRequest {
    pub(in crate::assistant) messages: [ChatMessage; 2],
    pub(in crate::assistant) tool: crate::model::ToolDefinition,
    dialogue: Vec<writing::TurnDialogue>,
}

pub(in crate::assistant) struct StageReport {
    pub(in crate::assistant) staged_count: usize,
    pub(in crate::assistant) proposals: Vec<ProposalDiagnostic>,
}

impl StageReport {
    pub(in crate::assistant) fn tool_result(&self) -> String {
        let mut rejections = Vec::new();
        let mut retry_evidence = false;
        let mut retry_time = false;
        for (index, proposal) in self.proposals.iter().enumerate() {
            if let Some(reason) = &proposal.rejection {
                rejections.push(json!({"proposalIndex":index,"reason":reason}));
                retry_evidence |= matches!(reason, writing::Rejection::EvidenceNotFound);
                retry_time |= matches!(
                    reason,
                    writing::Rejection::UnsupportedCalendarYear
                        | writing::Rejection::MissingRecentCondition
                );
            }
        }
        let mut result = json!({"staged":self.staged_count});
        if !rejections.is_empty() {
            result["rejections"] = json!(rejections);
        }
        if retry_evidence {
            result["evidenceRetryHint"] = json!(
                "只重试证据有误的提案。从本轮用户原话中逐字摘录连续片段，保留必要的时间和条件。"
            );
        }
        if retry_time {
            result["timeRetryHint"] = json!(
                "只重试时间有误的提案。保留用户原话中的相对时间和期限，保持其余已通过的提案。"
            );
        }
        result.to_string()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct ProposalDiagnostic {
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_id: Option<u64>,
    rejection: Option<writing::Rejection>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::assistant) enum StageError {
    CaptureDisabled,
    #[serde(untagged)]
    Parse(policy::ParseError),
}

impl StageError {
    pub(in crate::assistant) fn tool_message(&self) -> &'static str {
        match self {
            Self::CaptureDisabled => "本轮未启用自动记忆",
            Self::Parse(_) => "记忆提案格式无效",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct Feedback {
    pub(in crate::assistant) saved: Vec<SavedEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::assistant) error: Option<String>,
}

impl Capture {
    pub(in crate::assistant) fn prepare(
        snapshot: Snapshot,
        authored: String,
        budget: usize,
    ) -> Option<Self> {
        let proposing = !authored.trim().is_empty() && writing::EXTRACT_PROMPT.len() + 2 <= budget;
        let instructions = if proposing {
            writing::EXTRACT_PROMPT
        } else {
            ""
        };
        let (mut prompt, visible) = policy::history_prompt_with_ids(
            &snapshot,
            budget.saturating_sub(instructions.len() + if proposing { 2 } else { 0 }),
        );
        if proposing {
            prompt.push_str("\n\n");
            prompt.push_str(instructions);
        }
        (!prompt.is_empty()).then_some(Self {
            snapshot,
            visible,
            authored,
            prompt,
            proposing,
            proposals: Vec::new(),
        })
    }

    pub(in crate::assistant) fn prompt(&self) -> &str {
        &self.prompt
    }

    pub(in crate::assistant) fn proposing(&self) -> bool {
        self.proposing
    }

    pub(in crate::assistant) fn stage(
        &mut self,
        arguments: &str,
    ) -> Result<StageReport, StageError> {
        if !self.proposing {
            return Err(StageError::CaptureDisabled);
        }
        let proposals =
            policy::parse_proposals::<writing::Proposal>(arguments).map_err(StageError::Parse)?;
        let before = self.proposals.len();
        let mut diagnostics = Vec::with_capacity(proposals.len());
        for proposal in proposals {
            let action = proposal.action();
            let candidate_id = proposal.candidate_id();
            let rejection = if self.proposals.len() >= writing::MAX_CANDIDATES {
                Some(writing::Rejection::TurnProposalLimit)
            } else {
                match proposal.validate(&self.authored, &self.visible) {
                    Ok(()) => {
                        if !self.proposals.contains(&proposal) {
                            self.proposals.push(proposal);
                        }
                        None
                    }
                    Err(rejection) => Some(rejection),
                }
            };
            diagnostics.push(ProposalDiagnostic {
                action,
                candidate_id,
                rejection,
            });
        }
        Ok(StageReport {
            staged_count: self.proposals.len() - before,
            proposals: diagnostics,
        })
    }

    pub(in crate::assistant) fn candidate_count(&self) -> usize {
        self.proposals.len()
    }

    pub(in crate::assistant) fn review_request(
        &self,
        history: &[ChatMessage],
    ) -> Option<ReviewRequest> {
        if self.proposals.is_empty() {
            return None;
        }
        let dialogue = writing::dialogue(history, &self.authored);
        let messages =
            writing::review_messages(&dialogue, &self.proposals, &self.snapshot, &self.visible)?;
        Some(ReviewRequest {
            dialogue,
            messages,
            tool: writing::review_definition(),
        })
    }

    pub(in crate::assistant) fn finish(
        self,
        request: ReviewRequest,
        response: Completion,
    ) -> Result<Option<Staged>, ()> {
        let changes = writing::accept(self.proposals, &request.dialogue, response)?;
        Ok((!changes.is_empty()).then_some(Staged {
            revision: self.snapshot.revision,
            changes,
        }))
    }
}

pub(in crate::assistant) fn definition() -> crate::model::ToolDefinition {
    writing::definition()
}

pub(in crate::assistant) fn remove_tool_history(messages: &mut Vec<ChatMessage>) {
    let mut removed = HashSet::new();
    messages.retain_mut(|message| match message {
        ChatMessage::AssistantToolCalls { calls, content } => {
            calls.retain(|call| {
                if call.name == policy::TOOL_NAME {
                    removed.insert(call.id.clone());
                    false
                } else {
                    true
                }
            });
            if !calls.is_empty() {
                return true;
            }
            if content.is_empty() {
                return false;
            }
            *message = ChatMessage::Assistant(std::mem::take(content));
            true
        }
        ChatMessage::ToolResult { call_id, .. } => !removed.contains(call_id),
        _ => true,
    });
}
