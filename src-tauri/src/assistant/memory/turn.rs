#[cfg(test)]
use super::Source;
use super::{policy, Draft, SavedEntry, ScopeTarget, Snapshot};
use crate::model::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

const MAX_TURN_PROPOSALS: usize = 24;

pub(in crate::assistant) struct Capture {
    snapshot: Snapshot,
    authored: String,
    project: Option<u64>,
    discovered: Option<ScopeTarget>,
    prompt: String,
    proposing: bool,
    drafts: Vec<(usize, Draft)>,
}

pub(in crate::assistant) struct Staged {
    pub(in crate::assistant) revision: u64,
    pub(in crate::assistant) drafts: Vec<Draft>,
}

pub(in crate::assistant) struct StageReport {
    pub(in crate::assistant) staged_count: usize,
    pub(in crate::assistant) proposals: Vec<ProposalDiagnostic>,
}

impl StageReport {
    pub(in crate::assistant) fn tool_result(&self) -> String {
        let mut rejections = Vec::new();
        let mut retry_evidence = false;
        for (index, proposal) in self.proposals.iter().enumerate() {
            if let Some(reason) = proposal.rejection {
                rejections.push(json!({"proposalIndex": index, "reason": reason}));
                retry_evidence |= matches!(
                    reason,
                    policy::Rejection::EvidenceNotFound | policy::Rejection::InvalidEvidenceLength
                );
            }
        }

        let mut result = json!({"staged": self.staged_count});
        if !rejections.is_empty() {
            result["rejections"] = json!(rejections);
        }
        if retry_evidence {
            result["evidenceRetryHint"] = json!(concat!(
                "proposalIndex 从 0 开始。只重试因证据被拒的提案一次。",
                "从本轮用户原话中重新逐字摘录一段较短的连续文字，保留必要的时间与条件。找不到就跳过。"
            ));
        }
        result.to_string()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct ProposalDiagnostic {
    action: &'static str,
    topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_id: Option<u64>,
    rejection: Option<policy::Rejection>,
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
        task: &str,
        recent: &[String],
        budget: usize,
    ) -> Option<Self> {
        let project = policy::select_project(&snapshot, task, recent);
        let discovered = if project.is_none() {
            policy::discover_project(&snapshot, task, recent)
        } else {
            None
        };
        let instructions = if authored.trim().is_empty() {
            String::new()
        } else {
            policy::auto_system_prompt(&snapshot, project, budget)
        };
        let proposing = !instructions.is_empty();
        let mut prompt =
            policy::history_prompt(&snapshot, budget.saturating_sub(instructions.len()));
        prompt.push_str(&instructions);
        (!prompt.is_empty()).then_some(Self {
            snapshot,
            authored,
            project,
            discovered,
            prompt,
            proposing,
            drafts: Vec::new(),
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
        let proposals = policy::parse_proposals::<policy::AutoProposal>(arguments)
            .map_err(StageError::Parse)?;
        let before = self.drafts.len();
        let mut diagnostics = Vec::with_capacity(proposals.len());
        for proposal in proposals {
            let (action, topic, candidate_id) = match &proposal {
                policy::AutoProposal::New(entry) => ("new", entry.diagnostic_topic(), None),
                policy::AutoProposal::Reaffirm(entry) => {
                    ("reaffirm", None, Some(entry.candidate_id))
                }
            };
            let rejection = if self.drafts.len() >= MAX_TURN_PROPOSALS {
                Some(policy::Rejection::TurnProposalLimit)
            } else {
                match policy::resolve_automatic(
                    proposal,
                    &self.authored,
                    &self.snapshot,
                    self.project,
                    self.discovered.as_ref(),
                ) {
                    Ok((draft, offset)) => {
                        self.drafts.push((offset, draft));
                        None
                    }
                    Err(rejection) => Some(rejection),
                }
            };
            diagnostics.push(ProposalDiagnostic {
                action,
                topic,
                candidate_id,
                rejection,
            });
        }
        Ok(StageReport {
            staged_count: self.drafts.len() - before,
            proposals: diagnostics,
        })
    }

    pub(in crate::assistant) fn finish(mut self) -> Option<Staged> {
        self.drafts.sort_by_key(|(offset, _)| *offset);
        (!self.drafts.is_empty()).then_some(Staged {
            revision: self.snapshot.revision,
            drafts: self.drafts.into_iter().map(|(_, draft)| draft).collect(),
        })
    }
}

pub(in crate::assistant) fn remove_tool_history(messages: &mut Vec<ChatMessage>) {
    let mut removed = HashSet::new();
    messages.retain_mut(|message| match message {
        ChatMessage::AssistantToolCalls { calls, .. } => {
            calls.retain(|call| {
                if call.name == policy::TOOL_NAME {
                    removed.insert(call.id.clone());
                    false
                } else {
                    true
                }
            });
            !calls.is_empty()
        }
        ChatMessage::ToolResult { call_id, .. } => !removed.contains(call_id),
        _ => true,
    });
}

#[cfg(test)]
#[test]
fn separates_city_identity_reaffirmation_and_a_new_residence() {
    use super::{Evidence, Store};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let save = |authored: &str, proposal: serde_json::Value| {
        let mut capture = Capture::prepare(
            store.snapshot().unwrap(),
            authored.into(),
            authored,
            &[],
            12_000,
        )
        .unwrap();
        let result = capture.stage(&json!({"proposals":[proposal]}).to_string());
        assert_eq!(result.unwrap().staged_count, 1, "{authored}");
        let staged = capture.finish().unwrap();
        store
            .apply(
                staged.drafts,
                Evidence {
                    source: Source::Auto,
                    key: authored.into(),
                },
                staged.revision,
            )
            .unwrap()
            .saved
            .pop()
            .unwrap()
    };

    let residence = save(
        "记住我生活在杭州",
        json!({
            "action":"new", "topic":"居住城市", "text":"用户现居杭州", "evidence":"记住我生活在杭州",
        }),
    );
    let identity = save(
        "我是新杭州人",
        json!({
            "action":"new", "topic":"城市身份", "text":"用户自称新杭州人", "evidence":"我是新杭州人",
        }),
    );
    assert_ne!(residence.topic_id, identity.topic_id);

    let repeat = save(
        "我目前住在杭州",
        json!({
            "action":"reaffirm", "candidateId":residence.candidate_id, "evidence":"我目前住在杭州",
        }),
    );
    assert_eq!(repeat.candidate_id, residence.candidate_id);
    assert_eq!(repeat.text, residence.text);

    let changed = save(
        "我搬到上海了",
        json!({
            "action":"new", "topicId":residence.topic_id, "topic":"现居地", "text":"用户现居上海", "evidence":"我搬到上海了",
        }),
    );
    assert_eq!(changed.topic_id, residence.topic_id);
    assert_ne!(changed.candidate_id, residence.candidate_id);

    let persisted = Store::open(path).unwrap().snapshot().unwrap();
    let residence_group = persisted
        .topics
        .iter()
        .find(|topic| topic.id == residence.topic_id)
        .unwrap();
    let identity_group = persisted
        .topics
        .iter()
        .find(|topic| topic.id == identity.topic_id)
        .unwrap();
    assert_eq!(persisted.topics.len(), 2);
    assert_eq!(residence_group.candidates.len(), 2);
    assert!(residence_group
        .candidates
        .iter()
        .any(|candidate| candidate.id == residence.candidate_id && candidate.confidence == 57));
    assert_eq!(identity_group.candidates[0].text, "用户自称新杭州人");
    assert_eq!(identity_group.candidates[0].confidence, 100);
}

#[cfg(test)]
#[test]
fn stages_corrections_in_user_order_even_when_the_model_reverses_them() {
    let first = "之前英文规则作废，以后改用中文写提交说明";
    let last = "之前中文规则作废，以后改用英文写提交说明";
    let authored = format!("{first}。{last}。");
    let mut capture = Capture::prepare(
        Snapshot::default(),
        authored.clone(),
        &authored,
        &[],
        12_000,
    )
    .unwrap();
    let proposal = |evidence, text| {
        json!({
            "action":"new", "scope": "global", "topic": "提交说明语言", "evidence": evidence,
            "text": text, "replace": true,
        })
    };
    capture
        .stage(
            &json!({"proposals": [
                proposal(last, "提交说明用英文"),
                proposal(first, "提交说明用中文"),
            ]})
            .to_string(),
        )
        .unwrap();
    let drafts = capture.finish().unwrap().drafts;
    assert_eq!(
        drafts
            .iter()
            .map(|draft| draft.text.as_str())
            .collect::<Vec<_>>(),
        ["提交说明用中文", "提交说明用英文"]
    );
    assert!(drafts.iter().all(|draft| draft.replace));
}
