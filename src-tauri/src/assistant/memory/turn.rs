use super::{policy, writing, SavedEntry, Snapshot};
use crate::{
    assistant::trace::TraceContext,
    model::{ChatClient, ChatMessage, Completion},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashSet, path::Path};
use tokio_util::sync::CancellationToken;

pub(in crate::assistant) struct Capture {
    snapshot: Snapshot,
    visible: HashSet<u64>,
    authored: String,
    prompt: String,
    skill: Option<writing::ExtractionSkill>,
    explicit_request: Option<bool>,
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
    pub(in crate::assistant) explicit_request: bool,
    pub(in crate::assistant) staged_count: usize,
    pub(in crate::assistant) proposals: Vec<ProposalDiagnostic>,
}

impl StageReport {
    pub(in crate::assistant) fn tool_result(&self) -> String {
        let mut rejections = Vec::new();
        let mut retry_evidence = false;
        let mut retry_time = false;
        let mut retry_target_quote = false;
        for (index, proposal) in self.proposals.iter().enumerate() {
            if let Some(reason) = &proposal.rejection {
                rejections.push(json!({"proposalIndex":index,"reason":reason}));
                retry_evidence |= matches!(reason, writing::Rejection::EvidenceNotFound);
                retry_target_quote |= matches!(reason, writing::Rejection::InvalidTargetQuote);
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
        if retry_target_quote {
            result["targetQuoteRetryHint"] = json!(
                "只重试修改引用有误的提案。targetQuote 须逐字摘录已有正文里唯一需要替换的片段。text 填写修改后的整条正文，保留引文之外的所有原文。"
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

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct Feedback {
    pub(in crate::assistant) saved: Vec<SavedEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::assistant) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::assistant) notice: Option<String>,
}

impl Feedback {
    pub(in crate::assistant) fn report_no_write(&mut self) {
        if self.saved.is_empty() && self.error.is_none() {
            self.notice = Some("本轮没有新增或修改个性记忆。".into());
        }
    }
}

impl Capture {
    pub(in crate::assistant) fn prepare(
        snapshot: Snapshot,
        authored: String,
        budget: usize,
        app_data: Option<&Path>,
    ) -> Option<Self> {
        let has_authored_text = !authored.trim().is_empty();
        let skill = has_authored_text.then(|| writing::ExtractionSkill::select(app_data, budget));
        let instructions = skill.as_ref().filter(|skill| skill.included_in_prompt);
        let (mut prompt, visible) = policy::history_prompt_with_ids(
            &snapshot,
            budget.saturating_sub(instructions.map_or(0, |skill| skill.instructions.len() + 2)),
        );
        if let Some(instructions) = instructions {
            prompt.push_str("\n\n");
            prompt.push_str(&instructions.instructions);
        }
        (!prompt.is_empty() || has_authored_text).then_some(Self {
            snapshot,
            visible,
            authored,
            prompt,
            skill,
            explicit_request: None,
            proposals: Vec::new(),
        })
    }

    pub(in crate::assistant) fn prompt(&self) -> &str {
        &self.prompt
    }

    pub(in crate::assistant) fn proposing(&self) -> bool {
        self.skill
            .as_ref()
            .is_some_and(|skill| skill.included_in_prompt)
    }

    pub(in crate::assistant) fn record_skill(&self, trace: &TraceContext) {
        if let Some(skill) = &self.skill {
            skill.record(trace);
        }
    }

    pub(in crate::assistant) fn stage(
        &mut self,
        arguments: &str,
    ) -> Result<StageReport, StageError> {
        if !self.proposing() {
            return Err(StageError::CaptureDisabled);
        }
        let decision = writing::parse_decision(arguments).map_err(StageError::Parse)?;
        Ok(self.stage_decision(decision))
    }

    fn stage_decision(&mut self, decision: writing::MemoryDecision) -> StageReport {
        let writing::MemoryDecision {
            explicit_request,
            proposals,
        } = decision;
        self.explicit_request = Some(self.explicit_request.unwrap_or(false) || explicit_request);
        let before = self.proposals.len();
        let mut diagnostics = Vec::with_capacity(proposals.len());
        for proposal in proposals {
            let action = proposal.action();
            let candidate_id = proposal.candidate_id();
            let rejection = if self.proposals.len() >= writing::MAX_CANDIDATES {
                Some(writing::Rejection::TurnProposalLimit)
            } else {
                match proposal.validate(&self.authored, &self.visible, &self.snapshot) {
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
        StageReport {
            explicit_request,
            staged_count: self.proposals.len() - before,
            proposals: diagnostics,
        }
    }

    fn review_request(&self, history: &[ChatMessage]) -> Option<ReviewRequest> {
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

    fn finish(self, request: ReviewRequest, response: Completion) -> Result<Option<Staged>, ()> {
        let changes = writing::accept(self.proposals, &request.dialogue, response)?;
        Ok((!changes.is_empty()).then_some(Staged {
            revision: self.snapshot.revision,
            changes,
        }))
    }

    pub(in crate::assistant) async fn complete(
        mut self,
        client: &ChatClient,
        key: &str,
        history: &[ChatMessage],
        cancel: &CancellationToken,
        trace: &TraceContext,
        mut account_usage: impl FnMut(Option<u64>),
    ) -> (Option<Staged>, bool) {
        if let Some(skill) = self
            .skill
            .as_ref()
            .filter(|_| self.explicit_request.is_none() && !cancel.is_cancelled())
        {
            let outcome = if let Some(messages) = writing::request_decision_messages(
                &skill.instructions,
                history,
                &self.authored,
                &self.snapshot,
                &self.visible,
            ) {
                let tool = definition();
                let response = client
                    .complete_required_tool(key, &messages, &tool, cancel)
                    .await;
                account_usage(response.as_ref().ok().and_then(Completion::total_tokens));
                match response {
                    Ok(Completion::ToolCalls { calls, .. }) => match calls.as_slice() {
                        [call] if call.name == tool.name => {
                            writing::parse_decision(&call.arguments)
                                .map(|mut decision| {
                                    if !decision.explicit_request {
                                        decision.proposals.clear();
                                    }
                                    self.stage_decision(decision)
                                })
                                .map_err(|_| "invalid_decision")
                        }
                        _ => Err("invalid_decision"),
                    },
                    Ok(_) => Err("invalid_decision"),
                    Err(_) => Err("model_error"),
                }
            } else {
                Err("unavailable")
            };
            trace.record("memory_request_decision", || match &outcome {
                Ok(report) => json!({"status":"checked","explicitRequest":report.explicit_request,"stagedCount":report.staged_count,
                    "proposals":report.proposals}),
                Err(reason) => json!({"status":reason,"stagedCount":0}),
            });
        }
        let explicit = self.explicit_request.unwrap_or(false);
        if self.proposals.is_empty() || cancel.is_cancelled() {
            return (None, explicit);
        }
        let proposed = self.proposals.len();
        let outcome = if let Some(review) = self.review_request(history) {
            let response = client
                .complete_required_tool(key, &review.messages, &review.tool, cancel)
                .await;
            account_usage(response.as_ref().ok().and_then(Completion::total_tokens));
            response
                .map_err(|_| "model_error")
                .and_then(|response| self.finish(review, response).map_err(|_| "invalid_review"))
        } else {
            Err("unavailable")
        };
        trace.record("memory_review", || match &outcome {
            Ok(staged) => json!({"status":"checked","proposed":proposed,
                "accepted":staged.as_ref().map_or(0, |staged| staged.changes.len())}),
            Err(reason) => json!({"status":reason,"proposed":proposed,"accepted":0}),
        });
        (outcome.ok().flatten(), explicit)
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
