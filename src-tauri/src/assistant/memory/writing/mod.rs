use super::{policy, MemoryType, Scope, Snapshot};
use crate::assistant::attachments::HISTORY_ATTACHMENT_METADATA;
use crate::model::{ChatMessage, Completion, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(in crate::assistant) const EXTRACT_PROMPT: &str = include_str!("extract.md");
const REVIEW_PROMPT: &str = include_str!("review.md");
const REVIEW_TOOL: &str = "return_memory_review";
const MAX_EVIDENCE: usize = 3 * 1024;
pub(super) const MAX_CANDIDATES: usize = 24;
const MAX_MERGE_PARTS: usize = 12;
const MAX_REVIEW_BYTES: usize = 128 * 1024;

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
    UnsupportedCalendarYear,
    MissingRecentCondition,
    CredentialDetected,
    InvalidEntryReference,
    TurnProposalLimit,
}

pub(in crate::assistant) fn definition() -> ToolDefinition {
    let content_type = json!({"enum":["个人背景","偏好与习惯","持续事项","常用做法"]});
    let text = json!({"type":"string","maxLength":policy::MAX_TEXT});
    ToolDefinition {
        name: policy::TOOL_NAME,
        description: "提出个性记忆的新增、修改或合并。完整重复和证据不足时跳过。",
        parameters: json!({
            "type":"object",
            "additionalProperties":false,
            "required":["proposals"],
            "properties":{"proposals":{"type":"array","maxItems":12,"items":{
                "type":"object","additionalProperties":false,
                "required":["action","text","memoryType","evidence"],
                "properties":{
                    "action":{"enum":["new","update","merge"]},
                    "text":text,
                    "memoryType":content_type,
                    "evidence":{"type":"string","maxLength":MAX_EVIDENCE},
                    "reference":{"type":"object","required":["messageId","quote"],"properties":{
                        "messageId":{"type":"string"},"quote":{"type":"string","maxLength":MAX_EVIDENCE}
                    }},
                    "candidateId":{"type":"integer","minimum":1},
                    "sources":{"type":"array","maxItems":MAX_MERGE_PARTS,"items":{"type":"integer","minimum":1}},
                    "remainders":{"type":"array","maxItems":MAX_MERGE_PARTS,"items":{
                        "type":"object","required":["text","memoryType"],"additionalProperties":false,
                        "properties":{"text":text,"memoryType":content_type}
                    }}
                }
            }}}
        }),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExistingEntry<'a> {
    candidate_id: u64,
    text: &'a str,
    memory_type: Option<MemoryType>,
    condition: Option<&'a str>,
    project: Option<&'a str>,
    project_path: Option<&'a str>,
    legacy_topic: Option<&'a str>,
}

pub(super) fn existing_entries<'a>(
    snapshot: &'a Snapshot,
    visible: &HashSet<u64>,
) -> Vec<ExistingEntry<'a>> {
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
                .filter(|entry| visible.contains(&entry.id))
                .map(move |entry| ExistingEntry {
                    candidate_id: entry.id,
                    text: &entry.text,
                    memory_type: entry.memory_type,
                    condition: topic.condition.as_deref(),
                    project,
                    project_path,
                    legacy_topic: entry.memory_type.is_none().then_some(topic.title.as_str()),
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

    pub(super) fn validate(&self, authored: &str, visible: &HashSet<u64>) -> Result<(), Rejection> {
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
        if !authored.contains(self.evidence.trim())
            && self.reference.is_none()
            && !short_agreement(authored)
        {
            return Err(Rejection::EvidenceNotFound);
        }
        if self.action == Action::New
            && calendar_years(&self.text).any(|year| {
                !authored.contains(year)
                    && !reference_quote.is_some_and(|quote| quote.contains(year))
            })
        {
            return Err(Rejection::UnsupportedCalendarYear);
        }
        if self.action == Action::New && loses_recent_condition(&self.evidence, &self.text) {
            return Err(Rejection::MissingRecentCondition);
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
        valid.then_some(()).ok_or(Rejection::InvalidEntryReference)
    }

    fn into_change(
        self,
        memory_type: MemoryType,
        remainder_kinds: &[ContentKind],
    ) -> Option<Change> {
        if self.remainders.len() != remainder_kinds.len() {
            return None;
        }
        let entry = EntryContent {
            text: self.text,
            memory_type,
        };
        Some(match self.action {
            Action::New => Change::New(entry),
            Action::Update => Change::Update {
                id: self.candidate_id?,
                entry,
            },
            Action::Merge => Change::Merge {
                id: self.candidate_id?,
                sources: self.sources,
                entry,
                remainders: self
                    .remainders
                    .into_iter()
                    .zip(remainder_kinds)
                    .map(|(entry, &kind)| EntryContent {
                        memory_type: kind.into(),
                        ..entry
                    })
                    .collect(),
            },
        })
    }
}

fn calendar_years(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('年').filter_map(|(end, _)| {
        let before = text[..end].trim_end();
        let digits = before
            .trim_end_matches(|ch: char| ch.is_ascii_digit())
            .len();
        let year = &before[digits..];
        (year.len() == 4).then_some(year)
    })
}

fn loses_recent_condition(evidence: &str, text: &str) -> bool {
    let recent = ["最近", "近期", "近来", "这段时间", "这阵子"];
    let first_clause = evidence
        .trim_start()
        .split([',', '，'])
        .next()
        .unwrap_or_default()
        .trim_end();
    let timed_condition = recent.iter().any(|word| first_clause.starts_with(word))
        && (first_clause.ends_with('时') || first_clause.ends_with("时候"));
    timed_condition && !recent.iter().any(|word| text.contains(word))
}

#[cfg(test)]
#[test]
fn temporal_conditions_cannot_be_dropped_from_new_entries() {
    let evidence = "最近给我推荐美食时，辣的也多推荐一些。";
    assert!(loses_recent_condition(evidence, "用户希望多推荐辣味美食。"));
    assert!(!loses_recent_condition(
        evidence,
        "近期给用户推荐美食时，多推荐辣味。"
    ));
    assert!(!loses_recent_condition(
        "我最近搬到上海了。",
        "用户现居上海。"
    ));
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
                    prior.push('\n');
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
    proposals: &[Proposal],
    snapshot: &Snapshot,
    visible: &HashSet<u64>,
) -> Option<[ChatMessage; 2]> {
    let current = dialogue.last()?;
    let input = json!({
        "dialogue":dialogue,"currentMessageId":current.id,
        "existingMemories":existing_entries(snapshot, visible),"proposals":proposals,
    })
    .to_string();
    (input.len() <= MAX_REVIEW_BYTES).then(|| {
        [
            ChatMessage::System(REVIEW_PROMPT.into()),
            ChatMessage::User(input),
        ]
    })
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
                proposal.into_change(row.content_kind.into(), &row.remainder_kinds)
            {
                changes.push(change);
            }
        }
    }
    // No two independently approved mutations may write the same old entry.
    let mut uses = HashMap::new();
    for id in changes.iter().flat_map(Change::targets) {
        *uses.entry(id).or_insert(0) += 1;
    }
    changes.retain(|change| change.targets().all(|id| uses[&id] == 1));
    Ok(changes)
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
        let short = short_agreement(&current.text) || short_agreement(&self.current_quote);
        if short && self.mode != EvidenceMode::ShortConfirmation {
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
            return short
                && prior.last().is_some_and(|previous| {
                    previous.id == source.id && previous.role == "assistant"
                })
                && self.pending_requests.len() == 1
                && !self.pending_requests[0].trim().is_empty()
                && source.text.matches(['?', '？']).count() <= 1;
        }
        selects_option(&source.text, &rule.quote, &self.current_quote)
    }
}

fn verified_quote(quote: &str, message: &str) -> bool {
    !quote.trim().is_empty()
        && quote.len() <= MAX_EVIDENCE
        && message.contains(quote)
        && !policy::contains_credential(quote)
}

fn short_agreement(text: &str) -> bool {
    let text = text
        .trim()
        .trim_end_matches(['。', '！', '.', '!'])
        .trim()
        .to_ascii_lowercase();
    matches!(
        text.as_str(),
        "可以"
            | "行"
            | "好"
            | "好的"
            | "嗯"
            | "对"
            | "同意"
            | "就这么定"
            | "没问题"
            | "确认"
            | "yes"
            | "ok"
            | "okay"
            | "sounds good"
            | "agreed"
    )
}

fn selects_option(source: &str, quote: &str, current: &str) -> bool {
    let source = source.to_ascii_lowercase();
    let Some((first, second)) = ["或者", "或是", "还是", " or "]
        .iter()
        .find_map(|separator| source.split_once(separator))
    else {
        return true;
    };
    let current = current.to_ascii_lowercase();
    if [
        "两个都",
        "两种都",
        "都可以",
        "都同意",
        "either option",
        "both options",
    ]
    .iter()
    .any(|choice| current.contains(choice))
    {
        return true;
    }
    let quote = quote.to_ascii_lowercase();
    let first_quote = first.contains(&quote);
    let second_quote = second.contains(&quote);
    if first_quote == second_quote {
        return false;
    }
    if (first_quote
        && ["第一项", "第一种", "第一个", "前者", "first option"]
            .iter()
            .any(|s| current.contains(s)))
        || (second_quote
            && ["第二项", "第二种", "第二个", "后者", "second option"]
                .iter()
                .any(|s| current.contains(s)))
    {
        return true;
    }
    let selector = [
        "前面", "那个", "那种", "以后", "可以", "方案", "时间", "规则",
    ]
    .into_iter()
    .fold(current, |text, generic| text.replace(generic, " "));
    let first_match = policy::shared_term(&selector, first);
    let second_match = policy::shared_term(&selector, second);
    if first_quote {
        first_match >= 2 && first_match > second_match
    } else {
        second_match >= 2 && second_match > first_match
    }
}
