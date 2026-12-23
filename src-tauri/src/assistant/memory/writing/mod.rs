use super::{policy, CandidateView, MemoryType, Scope, Snapshot, Source};
use crate::assistant::attachments::HISTORY_ATTACHMENT_METADATA;
use crate::model::{ChatMessage, Completion, ToolDefinition};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(in crate::assistant) mod selection;
mod skill;
pub(super) use skill::ExtractionSkill;

const REQUEST_DECISION_INSTRUCTIONS: &str = concat!(
    "\n\n现在只补做一次主动记忆意图判定。dialogue 是原对话，currentMessageId 是当前用户消息，currentMessageDate 是这条消息的本地日期。",
    "按完整语义判断用户是否要求你把某项信息保留到未来对话，即使没有直接说「记住」。",
    "转述、假设、询问当前已经记了什么，以及仅限眼前的任务要求，都不能据此认定为主动保存。",
    "如果本轮没有主动保存意图，必须调用 propose_memory，返回 explicitRequest 为 false，proposals 为空。",
    "如果有主动保存意图，返回 explicitRequest 为 true，并且只提取属于该请求、通过前述规则的内容。无法提取也返回空数组。",
    "已有记忆以 existingMemories 为准，助手先前的口头确认不能证明已经写入。",
);
const REVIEW_PROMPT: &str = include_str!("review.md");
const REVIEW_TOOL: &str = "return_memory_review";
const MAX_EVIDENCE: usize = 3 * 1024;
pub(super) const MAX_CANDIDATES: usize = 24;
const MAX_MERGE_PARTS: usize = 12;
const MAX_REVIEW_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MemoryDecision {
    pub(super) explicit_request: bool,
    pub(super) proposals: Vec<Proposal>,
}

pub(super) fn parse_decision(arguments: &str) -> Result<MemoryDecision, policy::ParseError> {
    policy::parse_proposal_batch(arguments, |decision: &MemoryDecision| {
        decision.proposals.len()
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::assistant) struct EntryContent {
    pub(in crate::assistant) text: String,
    pub(in crate::assistant) memory_type: MemoryType,
}

#[derive(Debug)]
pub(in crate::assistant) enum Change {
    New(EntryContent),
    Update {
        id: u64,
        entry: EntryContent,
        target_quote: Option<String>,
    },
    Merge {
        id: u64,
        sources: Vec<u64>,
        entry: EntryContent,
        remainders: Vec<EntryContent>,
    },
}

impl Change {
    fn targets(&self) -> impl Iterator<Item = u64> + '_ {
        let (id, sources): (_, &[u64]) = match self {
            Self::New(_) => (None, &[]),
            Self::Update { id, .. } => (Some(*id), &[]),
            Self::Merge { id, sources, .. } => (Some(*id), sources),
        };
        id.into_iter().chain(sources.iter().copied())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    New,
    Update,
    Merge,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Proposal {
    action: Action,
    text: String,
    memory_type: MemoryType,
    evidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_quote: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sources: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remainders: Vec<EntryContent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reference {
    message_id: String,
    quote: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Rejection {
    InvalidContent,
    EvidenceNotFound,
    CredentialDetected,
    InvalidEntryReference,
    InvalidTargetQuote,
    TurnProposalLimit,
}

pub(in crate::assistant) fn definition() -> ToolDefinition {
    let mut proposals = proposal_schema();
    proposals["items"]["properties"]["reference"] = json!({
        "type":"object","required":["messageId","quote"],"properties":{
            "messageId":{"type":"string"},"quote":{"type":"string","maxLength":MAX_EVIDENCE}
        }
    });
    ToolDefinition {
        name: policy::TOOL_NAME,
        description: "按本轮语义判断用户是否主动要求跨对话记忆，并提供符合规则的写入提案。",
        parameters: json!({
            "type":"object",
            "additionalProperties":false,
            "required":["explicitRequest","proposals"],
            "properties":{
                "explicitRequest":{"type":"boolean","description":"用户明确希望在未来对话保留当前信息时为 true。"},
                "proposals":proposals
            }
        }),
    }
}

fn proposal_schema() -> Value {
    let content_type = json!({"enum":MemoryType::ALL});
    let text = json!({"type":"string","maxLength":policy::MAX_TEXT});
    json!({
        "type":"array","maxItems":12,"items":{
            "type":"object",
            "additionalProperties":false,
            "required":["action","text","memoryType","evidence"],
            "properties":{
                "action":{"enum":["new","update","merge"]},
                "text":text,
                "memoryType":content_type,
                "evidence":{"type":"string","maxLength":MAX_EVIDENCE},
                "candidateId":{"type":"integer","minimum":1},
                "targetQuote":{"type":"string","maxLength":MAX_EVIDENCE,
                    "description":"更新带 factQuotes 的合写词条时，只能选中其中一段逐字引用，text 填替换后的整句，其余字句原样保留。"},
                "sources":{"type":"array","maxItems":MAX_MERGE_PARTS,"items":{"type":"integer","minimum":1}},
                "remainders":{"type":"array","maxItems":MAX_MERGE_PARTS,"items":{
                    "type":"object","required":["text","memoryType"],"additionalProperties":false,
                    "properties":{"text":text,"memoryType":content_type}
                }}
            }
        }
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExistingEntry<'a> {
    candidate_id: u64,
    text: &'a str,
    memory_type: MemoryType,
    source: Source,
    condition: Option<&'a str>,
    project: Option<&'a str>,
    project_path: Option<&'a str>,
    fact_quotes: &'a [String],
}

fn existing_entries(
    snapshot: &Snapshot,
    include: impl Fn(&CandidateView) -> bool,
) -> Vec<ExistingEntry<'_>> {
    snapshot
        .topics
        .iter()
        .flat_map(|topic| {
            let (project, project_path) = match &topic.scope {
                Scope::Global => (None, None),
                Scope::Project { name, path, .. } => (Some(name.as_str()), path.as_deref()),
            };
            topic
                .candidates
                .iter()
                .filter(|entry| include(entry))
                .map(move |entry| ExistingEntry {
                    candidate_id: entry.id,
                    text: &entry.text,
                    memory_type: entry.memory_type,
                    source: entry.source,
                    condition: topic.condition.as_deref(),
                    project,
                    project_path,
                    fact_quotes: &entry.fact_quotes,
                })
        })
        .collect()
}

impl Proposal {
    pub(super) fn action(&self) -> &'static str {
        match self.action {
            Action::New => "new",
            Action::Update => "update",
            Action::Merge => "merge",
        }
    }

    pub(super) fn candidate_id(&self) -> Option<u64> {
        self.candidate_id
    }

    pub(super) fn validate(
        &self,
        authored: &str,
        visible: &HashSet<u64>,
        snapshot: &Snapshot,
    ) -> Result<(), Rejection> {
        let valid_text = |text: &str| policy::field(text, policy::MAX_TEXT).is_some();
        if !valid_text(&self.text)
            || self.evidence.trim().is_empty()
            || self.evidence.len() > MAX_EVIDENCE
            || self.remainders.len() > MAX_MERGE_PARTS
            || self.sources.len() > MAX_MERGE_PARTS
            || self.remainders.iter().any(|entry| !valid_text(&entry.text))
        {
            return Err(Rejection::InvalidContent);
        }
        let reference_quote = self
            .reference
            .as_ref()
            .map(|reference| reference.quote.as_str());
        if reference_quote.is_some_and(|quote| quote.is_empty() || quote.len() > MAX_EVIDENCE) {
            return Err(Rejection::InvalidContent);
        }
        if [
            Some(self.text.as_str()),
            Some(self.evidence.as_str()),
            reference_quote,
        ]
        .into_iter()
        .flatten()
        .chain(self.remainders.iter().map(|entry| entry.text.as_str()))
        .any(policy::contains_credential)
        {
            return Err(Rejection::CredentialDetected);
        }
        if !authored.contains(self.evidence.trim()) && self.reference.is_none() {
            return Err(Rejection::EvidenceNotFound);
        }
        let has_merge_parts = !self.sources.is_empty() || !self.remainders.is_empty();
        let known_target = self.candidate_id.is_some_and(|id| visible.contains(&id));
        let valid = match self.action {
            Action::New => self.candidate_id.is_none() && !has_merge_parts,
            Action::Update => known_target && !has_merge_parts,
            Action::Merge => {
                known_target
                    && has_merge_parts
                    && self
                        .sources
                        .iter()
                        .all(|id| visible.contains(id) && Some(*id) != self.candidate_id)
                    && self.sources.iter().collect::<HashSet<_>>().len() == self.sources.len()
            }
        };
        if !valid {
            return Err(Rejection::InvalidEntryReference);
        }
        if self.action == Action::Merge
            && snapshot
                .topics
                .iter()
                .flat_map(|topic| &topic.candidates)
                .any(|entry| {
                    !entry.fact_quotes.is_empty()
                        && (self.candidate_id == Some(entry.id) || self.sources.contains(&entry.id))
                })
        {
            return Err(Rejection::InvalidEntryReference);
        }
        match (self.action, self.candidate_id, self.target_quote.as_deref()) {
            (Action::Update, Some(id), quote) => {
                let existing = snapshot
                    .topics
                    .iter()
                    .flat_map(|topic| &topic.candidates)
                    .find(|entry| entry.id == id)
                    .ok_or(Rejection::InvalidEntryReference)?;
                if !existing.fact_quotes.is_empty() {
                    if quote
                        .and_then(|quote| {
                            patched_fact_quotes(
                                &existing.text,
                                &existing.fact_quotes,
                                quote,
                                self.text.trim(),
                            )
                        })
                        .is_none()
                    {
                        return Err(Rejection::InvalidTargetQuote);
                    }
                } else if let Some(quote) = quote {
                    if !verified_quote(quote, &existing.text)
                        || !replacement_preserves_context(&existing.text, quote, self.text.trim())
                    {
                        return Err(Rejection::InvalidTargetQuote);
                    }
                } else if existing.source == Source::Edited {
                    return Err(Rejection::InvalidTargetQuote);
                }
            }
            (_, _, Some(_)) => return Err(Rejection::InvalidTargetQuote),
            _ => {}
        }
        Ok(())
    }

    fn into_reviewed_change(
        mut self,
        memory_type: MemoryType,
        remainder_kinds: &[ContentKind],
    ) -> Option<Change> {
        if self.remainders.len() != remainder_kinds.len() {
            return None;
        }
        self.memory_type = memory_type;
        for (entry, &kind) in self.remainders.iter_mut().zip(remainder_kinds) {
            entry.memory_type = kind.into();
        }
        self.into_change()
    }

    fn into_change(self) -> Option<Change> {
        let entry = EntryContent {
            text: self.text,
            memory_type: self.memory_type,
        };
        Some(match self.action {
            Action::New => Change::New(entry),
            Action::Update => Change::Update {
                id: self.candidate_id?,
                entry,
                target_quote: self.target_quote,
            },
            Action::Merge => Change::Merge {
                id: self.candidate_id?,
                sources: self.sources,
                entry,
                remainders: self.remainders,
            },
        })
    }
}

pub(super) fn replacement_preserves_context(
    original: &str,
    quote: &str,
    replacement: &str,
) -> bool {
    if quote.trim().is_empty() || original.find(quote) != original.rfind(quote) {
        return false;
    }
    original.split_once(quote).is_some_and(|(before, after)| {
        replacement
            .strip_prefix(before)
            .and_then(|remainder| remainder.strip_suffix(after))
            .is_some_and(|changed| {
                let repeated_start =
                    !before.is_empty() && changed.starts_with(before) && !quote.starts_with(before);
                let repeated_end =
                    !after.is_empty() && changed.ends_with(after) && !quote.ends_with(after);
                !changed.trim().is_empty() && !repeated_start && !repeated_end
            })
    })
}

pub(super) fn valid_fact_quotes(text: &str, quotes: &[String]) -> bool {
    if quotes.len() < 2 {
        return false;
    }
    let mut spans = Vec::with_capacity(quotes.len());
    for quote in quotes {
        let Some(start) = text.find(quote) else {
            return false;
        };
        if quote.trim().is_empty() || quote.trim() != quote || text.rfind(quote) != Some(start) {
            return false;
        }
        spans.push(start..start + quote.len());
    }
    spans.sort_unstable_by_key(|span| span.start);
    spans.windows(2).all(|pair| pair[0].end <= pair[1].start)
}

pub(super) fn patched_fact_quotes(
    original: &str,
    quotes: &[String],
    quote: &str,
    replacement: &str,
) -> Option<Vec<String>> {
    let index = quotes.iter().position(|fact| fact == quote)?;
    if !replacement_preserves_context(original, quote, replacement) {
        return None;
    }
    let (before, after) = original.split_once(quote)?;
    let updated = replacement.strip_prefix(before)?.strip_suffix(after)?;
    if updated.contains(['\r', '\n']) {
        return None;
    }
    let mut next = quotes.to_vec();
    next[index] = updated.to_owned();
    valid_fact_quotes(replacement, &next).then_some(next)
}

#[derive(Serialize)]
pub(super) struct TurnDialogue {
    id: String,
    role: &'static str,
    text: String,
}

pub(super) fn dialogue(history: &[ChatMessage], authored: &str) -> Vec<TurnDialogue> {
    let mut dialogue: Vec<_> = history
        .iter()
        .filter_map(|message| match message {
            ChatMessage::User(text) => Some((
                "user",
                text.split_once(HISTORY_ATTACHMENT_METADATA)
                    .map_or(text.as_str(), |(body, _)| body),
            )),
            ChatMessage::Assistant(text)
            | ChatMessage::AssistantToolCalls { content: text, .. }
                if !text.is_empty() =>
            {
                Some(("assistant", text.as_str()))
            }
            _ => None,
        })
        .map(|(role, text)| (role, text.to_owned()))
        .fold(Vec::<(&str, String)>::new(), |mut lines, (role, text)| {
            if let Some((prior_role, prior)) = lines.last_mut() {
                if role == "assistant" && *prior_role == role {
                    prior.push_str(&text);
                    return lines;
                }
            }
            lines.push((role, text));
            lines
        });
    dialogue.push(("user", authored.to_owned()));
    dialogue
        .into_iter()
        .enumerate()
        .map(|(index, (role, text))| TurnDialogue {
            id: format!("m{}", index + 1),
            role,
            text,
        })
        .collect()
}

pub(super) fn review_messages(
    dialogue: &[TurnDialogue],
    date: NaiveDate,
    proposals: &[Proposal],
    snapshot: &Snapshot,
    visible: &HashSet<u64>,
) -> Option<[ChatMessage; 2]> {
    let mut input = evidence_input(dialogue, date, snapshot, visible)?;
    input["proposals"] = json!(proposals);
    private_messages(REVIEW_PROMPT, input)
}

pub(super) fn request_decision_messages(
    extraction_prompt: &str,
    history: &[ChatMessage],
    authored: &str,
    date: NaiveDate,
    snapshot: &Snapshot,
    visible: &HashSet<u64>,
) -> Option<[ChatMessage; 2]> {
    let dialogue = dialogue(history, authored);
    private_messages(
        format!("{extraction_prompt}{REQUEST_DECISION_INSTRUCTIONS}"),
        evidence_input(&dialogue, date, snapshot, visible)?,
    )
}

fn evidence_input(
    dialogue: &[TurnDialogue],
    date: NaiveDate,
    snapshot: &Snapshot,
    visible: &HashSet<u64>,
) -> Option<serde_json::Value> {
    let current = dialogue.last()?;
    Some(json!({
        "dialogue":dialogue,"currentMessageId":current.id,"currentMessageDate":date.to_string(),
        "existingMemories":existing_entries(snapshot, |entry| visible.contains(&entry.id)),
    }))
}

fn private_messages(
    prompt: impl Into<String>,
    input: serde_json::Value,
) -> Option<[ChatMessage; 2]> {
    let input = input.to_string();
    (input.len() <= MAX_REVIEW_BYTES)
        .then(|| [ChatMessage::System(prompt.into()), ChatMessage::User(input)])
}

pub(super) fn review_definition() -> ToolDefinition {
    let content_kind =
        json!({"enum":["ongoing_matter","personal_choice","procedure","background"]});
    ToolDefinition {
        name: REVIEW_TOOL,
        description: "返回全部候选的独立复核结果。",
        parameters: json!({
            "type":"object","required":["decisions"],"additionalProperties":false,
            "properties":{"decisions":{"type":"array","items":{
                "type":"object","additionalProperties":false,
                "required":["index","pendingRequests","supportingRules","lifetime","assertion","mode","currentQuote",
                    "contentKind","remainderKinds","evidenceOk","targetOk","contentOk","futureOk","decision"],
                "properties":{
                    "index":{"type":"integer","minimum":0},
                    "pendingRequests":{"type":"array","items":{"type":"string"}},
                    "supportingRules":{"type":"array","items":{"type":"object","required":["messageId","quote"],
                        "properties":{"messageId":{"type":"string"},"quote":{"type":"string"}}}},
                    "lifetime":{"enum":["future","one_off","unknown"]},
                    "assertion":{"enum":["stated","adopted","unsupported"]},
                    "mode":{"enum":["direct","short_confirmation","explicit_reference"]},
                    "currentQuote":{"type":"string"},
                    "contentKind":content_kind,
                    "remainderKinds":{"type":"array","items":content_kind},
                    "evidenceOk":{"type":"boolean"},"targetOk":{"type":"boolean"},
                    "contentOk":{"type":"boolean"},"futureOk":{"type":"boolean"},
                    "reason":{"type":"string"},"decision":{"enum":["pass","skip"]}
                }
            }}}
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    decisions: Vec<ReviewDecision>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewDecision {
    index: usize,
    pending_requests: Vec<String>,
    supporting_rules: Vec<Reference>,
    lifetime: Lifetime,
    assertion: Assertion,
    mode: EvidenceMode,
    current_quote: String,
    content_kind: ContentKind,
    #[serde(default)]
    remainder_kinds: Vec<ContentKind>,
    evidence_ok: bool,
    target_ok: bool,
    content_ok: bool,
    future_ok: bool,
    decision: Decision,
    #[serde(default, rename = "reason")]
    _reason: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EvidenceMode {
    Direct,
    ShortConfirmation,
    ExplicitReference,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Lifetime {
    Future,
    OneOff,
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Assertion {
    Stated,
    Adopted,
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Pass,
    Skip,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ContentKind {
    Background,
    PersonalChoice,
    OngoingMatter,
    Procedure,
}

impl From<ContentKind> for MemoryType {
    fn from(kind: ContentKind) -> Self {
        match kind {
            ContentKind::Background => Self::Background,
            ContentKind::PersonalChoice => Self::Preference,
            ContentKind::OngoingMatter => Self::OngoingMatter,
            ContentKind::Procedure => Self::Procedure,
        }
    }
}

pub(super) fn accept(
    proposals: Vec<Proposal>,
    dialogue: &[TurnDialogue],
    response: Completion,
) -> Result<Vec<Change>, ()> {
    let Completion::ToolCalls { calls, .. } = response else {
        return Err(());
    };
    let [call] = calls.as_slice() else {
        return Err(());
    };
    if call.name != REVIEW_TOOL || call.arguments.len() > MAX_REVIEW_BYTES {
        return Err(());
    }
    let review: Review = serde_json::from_str(&call.arguments).map_err(|_| ())?;
    if review.decisions.len() != proposals.len()
        || review
            .decisions
            .iter()
            .map(|row| row.index)
            .collect::<HashSet<_>>()
            .len()
            != proposals.len()
        || review
            .decisions
            .iter()
            .any(|row| row.index >= proposals.len())
    {
        return Err(());
    }
    let by_index: HashMap<_, _> = review
        .decisions
        .into_iter()
        .map(|row| (row.index, row))
        .collect();
    let mut changes = Vec::new();
    for (index, proposal) in proposals.into_iter().enumerate() {
        let Some(row) = by_index.get(&index) else {
            continue;
        };
        if row.supports(dialogue) {
            if let Some(change) =
                proposal.into_reviewed_change(row.content_kind.into(), &row.remainder_kinds)
            {
                changes.push(change);
            }
        }
    }
    discard_overlapping_changes(&mut changes);
    Ok(changes)
}

fn discard_overlapping_changes(changes: &mut Vec<Change>) {
    let mut uses = HashMap::new();
    for id in changes.iter().flat_map(Change::targets) {
        *uses.entry(id).or_insert(0) += 1;
    }
    changes.retain(|change| change.targets().all(|id| uses[&id] == 1));
}

impl ReviewDecision {
    fn supports(&self, dialogue: &[TurnDialogue]) -> bool {
        if !matches!(self.decision, Decision::Pass)
            || !matches!(self.lifetime, Lifetime::Future)
            || matches!(self.assertion, Assertion::Unsupported)
            || !self.evidence_ok
            || !self.target_ok
            || !self.content_ok
            || !self.future_ok
        {
            return false;
        }
        let Some((current, prior)) = dialogue.split_last() else {
            return false;
        };
        if !verified_quote(&self.current_quote, &current.text) {
            return false;
        }
        if self.mode == EvidenceMode::Direct {
            return self.supporting_rules.is_empty();
        }
        let [rule] = self.supporting_rules.as_slice() else {
            return false;
        };
        let Some(source) = prior.iter().find(|message| message.id == rule.message_id) else {
            return false;
        };
        if !matches!(self.assertion, Assertion::Adopted)
            || !verified_quote(&rule.quote, &source.text)
        {
            return false;
        }
        if self.mode == EvidenceMode::ShortConfirmation {
            return prior
                .last()
                .is_some_and(|previous| previous.id == source.id && previous.role == "assistant")
                && self.pending_requests.len() == 1
                && !self.pending_requests[0].trim().is_empty();
        }
        true
    }
}

fn verified_quote(quote: &str, message: &str) -> bool {
    !quote.trim().is_empty()
        && quote.len() <= MAX_EVIDENCE
        && message.contains(quote)
        && !policy::contains_credential(quote)
}
