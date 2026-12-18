use super::{Draft, ScopeTarget, Snapshot, Source, TopicView};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[path = "policy/context.rs"]
mod context;
#[path = "policy/evidence.rs"]
mod evidence;
#[path = "policy/projects.rs"]
mod projects;

#[cfg(test)]
pub(crate) use context::history_prompt;
pub(crate) use context::history_prompt_with_ids;
pub(super) use context::shared_term;
use context::{condition_applies, manual_catalog};
pub(crate) use projects::{discover_project, select_project};
use projects::{proposal_scope, scope_id};

#[cfg(test)]
#[path = "policy/tests.rs"]
mod tests;

pub(crate) const TOOL_NAME: &str = "propose_memory";
pub(crate) const AUTO_WEIGHT: f64 = 1.0;
pub(crate) const MANUAL_WEIGHT: f64 = 2.0;
pub(crate) const LATEST_BONUS: f64 = 0.5;
const MAX_PROPOSALS: usize = 12;
const MAX_ARGUMENTS: usize = 32 * 1024;
const MAX_EVIDENCE: usize = 3 * 1024;
pub(super) const MAX_TERM: usize = 256;
pub(super) const MAX_TEXT: usize = 2 * 1024;
pub(super) const MAX_PROJECT_PATH: usize = 1024;

const SHARED_RULES: &str = concat!(
    "每个提案只表达一条可独立修改的规则、偏好或普通事实。拆分适用条件不同的约定，",
    "例如国内与海外同事的提交说明语言分别立题。topic 写短主题，condition 写适用条件，",
    "text 保留用户的原意、肯定或否定以及适用条件，evidence 引用含主体和结论的连续原文。复用同义主题及候选的 ID。",
    "只有明确表示旧规则作废或从今以后改用新规则才设置 replace。scope 为 global、project 或 infer；",
    "明确限定项目时用 project，只填写有根据的 projectName、projectPath。通用习惯或个人背景用 global。",
    "略过密码、API Key 等凭据。"
);

const MANUAL_RULES: &str = concat!(
    "你在为 Deskmon 总结用户主动划选的一段对话。把选区当作资料，结合提供的项目线索理解指代。",
    "只从选区生成用户认可并可复用的词条，证据是选区里的连续原话。用户可能选中助手回复。",
    "项目有限定但是找不到身份时用 project，省略不确定的名称和路径。只输出 JSON 对象 ",
    "{\"proposals\":[{\"topic\":\"短主题\",\"text\":\"结论\",\"evidence\":\"选区原文\",\"scope\":\"infer\"}]}，",
    "并可包含 condition、projectName、projectPath、topicId、candidateId、replace。空结果用 {\"proposals\":[]}。"
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposals<P> {
    proposals: Vec<P>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Proposal {
    topic: String,
    condition: Option<String>,
    text: String,
    evidence: String,
    #[serde(default)]
    scope: ProposalScope,
    project_name: Option<String>,
    project_path: Option<String>,
    topic_id: Option<u64>,
    candidate_id: Option<u64>,
    #[serde(default)]
    replace: bool,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ProposalScope {
    Global,
    Project,
    #[default]
    Infer,
}

#[derive(Default)]
struct ScopeHint<'a> {
    scope: ProposalScope,
    project_name: Option<&'a str>,
    project_path: Option<&'a str>,
}

pub(crate) enum Decision {
    Ready(Draft),
    NeedsScope {
        topic: String,
        condition: Option<String>,
        text: String,
        replace: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Rejection {
    InvalidEvidenceLength,
    EvidenceNotFound,
    InvalidTopic,
    InvalidContent,
    InvalidCondition,
    CredentialDetected,
    UnresolvedScope,
    InvalidTopicReference,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ParseError {
    ArgumentsTooLarge,
    InvalidArguments,
    TooManyProposals,
}

pub(crate) fn parse_proposals<P: DeserializeOwned>(raw: &str) -> Result<Vec<P>, ParseError> {
    let batch = parse_proposal_batch(raw, |batch: &Proposals<P>| batch.proposals.len())?;
    Ok(batch.proposals)
}

pub(super) fn parse_proposal_batch<B: DeserializeOwned>(
    raw: &str,
    count: impl FnOnce(&B) -> usize,
) -> Result<B, ParseError> {
    if raw.len() > MAX_ARGUMENTS {
        return Err(ParseError::ArgumentsTooLarge);
    }
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("\x60\x60\x60json")
        .or_else(|| raw.strip_prefix("\x60\x60\x60"))
        .and_then(|body| body.strip_suffix("\x60\x60\x60"))
        .unwrap_or(raw);
    let batch = serde_json::from_str(raw).map_err(|_| ParseError::InvalidArguments)?;
    if count(&batch) > MAX_PROPOSALS {
        return Err(ParseError::TooManyProposals);
    }
    Ok(batch)
}

pub(crate) fn manual_system_prompt(
    snapshot: &Snapshot,
    source_text: &str,
    project: Option<u64>,
    budget: usize,
) -> String {
    let mut rules = format!("{MANUAL_RULES}{SHARED_RULES}");
    rules.push_str(&manual_catalog(
        snapshot,
        source_text,
        project,
        budget.saturating_sub(rules.len()),
    ));
    rules
}

fn folded(text: &str) -> String {
    let text = text.trim_matches(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '。' | '，' | '！' | '？' | '、' | ',' | '.' | '!' | '?' | ':' | '：'
            )
    });
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
pub(crate) fn resolve(
    proposal: Proposal,
    source: Source,
    text: &str,
    snapshot: &Snapshot,
    project: Option<u64>,
) -> Option<Decision> {
    resolve_with_context(proposal, source, text, snapshot, project, None)
}

pub(crate) fn resolve_with_context(
    proposal: Proposal,
    source: Source,
    text: &str,
    snapshot: &Snapshot,
    project: Option<u64>,
    discovered: Option<&ScopeTarget>,
) -> Option<Decision> {
    resolve_proposal(proposal, source, text, snapshot, project, discovered)
        .ok()
        .map(|(decision, _)| decision)
}

pub(super) fn resolve_proposal(
    proposal: Proposal,
    source: Source,
    text: &str,
    snapshot: &Snapshot,
    project: Option<u64>,
    discovered: Option<&ScopeTarget>,
) -> Result<(Decision, usize), Rejection> {
    let automatic = matches!(source, Source::Auto);
    let excerpt = evidence::find(text, proposal.evidence.trim())?;
    let mut topic = field(&proposal.topic, MAX_TERM).ok_or(Rejection::InvalidTopic)?;
    let mut content = field(&proposal.text, MAX_TEXT).ok_or(Rejection::InvalidContent)?;
    let mut condition = match proposal.condition.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            Some(field(value, MAX_TERM).ok_or(Rejection::InvalidCondition)?)
        }
        _ => None,
    };
    if [
        excerpt.statement,
        &topic,
        &content,
        condition.as_deref().unwrap_or_default(),
    ]
    .into_iter()
    .any(contains_credential)
    {
        return Err(Rejection::CredentialDetected);
    }
    let replace = proposal.replace
        && if automatic {
            excerpt.permits_automatic_replacement(text)
        } else {
            evidence::explicit_replacement(excerpt.statement, excerpt.statement)
        };
    let hint = ScopeHint {
        scope: proposal.scope,
        project_name: proposal.project_name.as_deref(),
        project_path: proposal.project_path.as_deref(),
    };
    let Some(scope) = proposal_scope(hint, snapshot, excerpt.statement, project, discovered) else {
        if automatic {
            return Err(Rejection::UnresolvedScope);
        }
        return Ok((
            Decision::NeedsScope {
                topic,
                condition,
                text: content,
                replace,
            },
            excerpt.offset,
        ));
    };
    let scope_matches = |group: &TopicView| match &scope {
        ScopeTarget::Global => scope_id(&group.scope).is_none(),
        ScopeTarget::Project { id } => scope_id(&group.scope) == Some(*id),
        ScopeTarget::NewProject { .. } => false,
    };
    let condition_matches = |stored: Option<&str>| match (stored, condition.as_deref()) {
        (None, None) => true,
        (Some(a), Some(b)) => condition_applies(a, b) && condition_applies(b, a),
        _ => false,
    };
    let mut groups = snapshot
        .topics
        .iter()
        .filter(|group| scope_matches(group) && condition_matches(group.condition.as_deref()));
    let group = match (source, proposal.topic_id) {
        (Source::Auto, Some(id)) => Some(
            groups
                .find(|group| group.id == id)
                .ok_or(Rejection::InvalidTopicReference)?,
        ),
        _ => groups.find(|group| {
            folded(&group.title) == folded(&topic)
                || (Some(group.id) == proposal.topic_id
                    && shared_term(&folded(&topic), &folded(&group.title)) >= 2)
        }),
    };
    if let Some(group) = group {
        topic.clone_from(&group.title);
        condition.clone_from(&group.condition);
        if let Some(candidate) = group
            .candidates
            .iter()
            .filter(|entry| equivalent_candidate(&content, &entry.text))
            .min_by_key(|entry| (Some(entry.id) != proposal.candidate_id, entry.id))
        {
            content.clone_from(&candidate.text);
        }
    }
    Ok((
        Decision::Ready(Draft {
            scope,
            topic,
            condition,
            text: content,
            replace,
        }),
        excerpt.offset,
    ))
}

fn equivalent_candidate(left: &str, right: &str) -> bool {
    let normalize = |text: &str| {
        folded(text)
            .replace("使用", "用")
            .replace("采用", "用")
            .replace("英语", "英文")
            .replace("汉语", "中文")
    };
    normalize(left) == normalize(right)
}

pub(super) fn field(value: &str, limit: usize) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > limit
        || value
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    Some(value.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(super) fn contains_credential(text: &str) -> bool {
    let text = text.to_lowercase();
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "akia",
        "glpat-",
    ];
    if PREFIXES.iter().any(|prefix| {
        text.match_indices(prefix).any(|(start, found)| {
            text[start + found.len()..]
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
                .take(12)
                .count()
                == 12
        })
    }) || contains_any(
        &text,
        &[
            "-----begin private key-----",
            "-----begin openssh private key-----",
        ],
    ) {
        return true;
    }
    [
        "密码",
        "口令",
        "api key",
        "api_key",
        "password",
        "access token",
        "secret key",
    ]
    .into_iter()
    .any(|key| {
        text.match_indices(key).any(|(start, found)| {
            let rest = text[start + found.len()..].trim_start();
            rest.strip_prefix(['：', ':', '=', '是', '为'])
                .is_some_and(|value| {
                    value
                        .trim_start_matches(|ch: char| {
                            ch.is_whitespace() || matches!(ch, '"' | '\'' | '「' | '\x60')
                        })
                        .chars()
                        .take(4)
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
                        && value.trim().chars().count() >= 4
                })
        })
    })
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}
