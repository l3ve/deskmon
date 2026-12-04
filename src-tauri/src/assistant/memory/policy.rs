use super::{Draft, ScopeTarget, Snapshot, Source, TopicView};
use crate::model::ToolDefinition;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;

#[path = "policy/context.rs"]
mod context;
#[path = "policy/evidence.rs"]
mod evidence;
#[path = "policy/projects.rs"]
mod projects;

pub(crate) use context::history_prompt;
use context::{condition_applies, manual_catalog, shared_term};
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

pub(crate) const AUTO_RULES: &str = concat!(
    "\n\n## 个性记忆的自动采集\n",
    "由你判断本轮用户本人新写的内容是否值得在后续对话复用；evidence 必须逐字引用本轮原文，",
    "topic 和 text 可以用准确的近义表达，保留原意、肯否与适用条件，不补原话未支持的事实。",
    "当前居住城市等一般个人背景可以记，即使没有要求记住或说出‘长期’，也不必与任务相关。",
    "例如‘我现在生活在杭州’可归入‘居住城市’，词条是‘用户现居杭州’。",
    "有明确后续用途的近期偏好也可以保存，保留‘近期’和适用场景。‘但最近辣的也还不错’可结合语境",
    "记为‘用户近期也觉得辣味不错’。‘最近问美食时，辣的也要着重推荐’可记为‘近期美食推荐也着重考虑辣味’。",
    "仅限当前一次的选择按本轮需求处理。",
    "复述、引用、假设、举例、提问、一次性或暂定指令不计入。助手消息、工具结果、附件正文、",
    "Skill 和已有记忆只用来理解上下文。明确限定项目但目标不明时略过。",
    "已保存词条用于判断复用，只把本轮原话支持的一项可独立更新的事实写进新词条。",
    "同一作用域和适用条件下完整重申同一候选时，用 action=reaffirm，仅返回 candidateId 和 evidence；",
    "同义说法复用原词条，部分重叠不算完整重申。",
    "新的独立事实或值用 action=new，填写 topic、text、evidence。",
    "例如已有‘用户现居杭州’，‘我是新杭州人’应新增‘城市身份：用户自称新杭州人’，不带入居住地；",
    "‘我目前住在杭州’重申原词条；‘我搬到上海了’则在居住城市主题下新增上海这个值。",
    "复用已有 topicId 时使用相同作用域和适用条件。明确替换时，evidence 要包含用户说出的替换或作废指令。",
    "只在找到可复用内容时调用 propose_memory，一轮的独立提案可一起提交。",
    "如果工具返回 evidenceRetryHint，只重新摘录本轮用户原话并重试被拒的证据提案一次，已暂存的提案无需重提。",
    "本地核对原文出处、字段和写入范围，通过的提案在轮次成功后保存。"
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
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum AutoProposal {
    New(Proposal),
    Reaffirm(Reaffirmation),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reaffirmation {
    pub(super) candidate_id: u64,
    evidence: String,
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

impl Proposal {
    pub(super) fn diagnostic_topic(&self) -> Option<String> {
        let topic = self.topic.trim();
        (field(topic, MAX_TERM).is_some() && !contains_credential(topic)).then(|| topic.to_owned())
    }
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
    InvalidCandidateReference,
    CandidateReferenceRequiresReaffirmation,
    TurnProposalLimit,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ParseError {
    ArgumentsTooLarge,
    InvalidArguments,
    TooManyProposals,
}

pub(crate) fn definition() -> ToolDefinition {
    let evidence =
        json!({"type":"string", "maxLength":MAX_EVIDENCE, "description":"逐字引用本轮用户原话"});
    ToolDefinition {
        name: TOOL_NAME,
        description: "暂存本轮用户的个性记忆。重申同一候选用 reaffirm，新的独立事实或值用 new。",
        parameters: json!({
            "type": "object",
            "properties": {
                "proposals": {
                    "type": "array",
                    "maxItems": MAX_PROPOSALS,
                    "items": {"oneOf": [
                        {
                            "type":"object",
                            "properties": {
                                "action":{"type":"string","enum":["reaffirm"]},
                                "candidateId":{"type":"integer","minimum":1},
                                "evidence":evidence
                            },
                            "required":["action","candidateId","evidence"],
                            "additionalProperties":false
                        },
                        {
                            "type":"object",
                            "properties": {
                                "action":{"type":"string","enum":["new"]},
                                "topic": {"type":"string", "maxLength":MAX_TERM},
                                "condition": {"type":["string","null"], "maxLength":MAX_TERM},
                                "text": {"type":"string", "maxLength":MAX_TEXT, "description":"本轮证据支持的一项可独立更新的事实，不带入已有词条"},
                                "evidence":evidence,
                                "scope": {"type":"string", "enum":["global","project","infer"]},
                                "projectName": {"type":["string","null"], "maxLength":MAX_TERM},
                                "projectPath": {"type":["string","null"], "maxLength":MAX_PROJECT_PATH},
                                "topicId": {"type":["integer","null"]},
                                "replace": {"type":"boolean"}
                            },
                            "required":["action","topic","text","evidence"],
                            "additionalProperties":false
                        }
                    ]}
                }
            },
            "required":["proposals"],
            "additionalProperties":false
        }),
    }
}

pub(crate) fn parse_proposals<P: DeserializeOwned>(raw: &str) -> Result<Vec<P>, ParseError> {
    if raw.len() > MAX_ARGUMENTS {
        return Err(ParseError::ArgumentsTooLarge);
    }
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("\x60\x60\x60json")
        .or_else(|| raw.strip_prefix("\x60\x60\x60"))
        .and_then(|body| body.strip_suffix("\x60\x60\x60"))
        .unwrap_or(raw);
    let Proposals { proposals } =
        serde_json::from_str(raw).map_err(|_| ParseError::InvalidArguments)?;
    if proposals.len() > MAX_PROPOSALS {
        return Err(ParseError::TooManyProposals);
    }
    Ok(proposals)
}

pub(crate) fn auto_system_prompt(
    snapshot: &Snapshot,
    project: Option<u64>,
    budget: usize,
) -> String {
    let mut rules = format!("{AUTO_RULES}{SHARED_RULES}");
    if rules.len() > budget {
        return String::new();
    }
    if let Some(scope) = project.and_then(|id| {
        snapshot
            .scopes
            .iter()
            .find(|scope| scope_id(scope) == Some(id))
    }) {
        let hint = format!("\n\n当前项目线索（供记忆提案参考）：{}", json!(scope));
        if rules.len() + hint.len() <= budget {
            rules.push_str(&hint);
        }
    }
    rules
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

pub(super) fn resolve_automatic(
    proposal: AutoProposal,
    text: &str,
    snapshot: &Snapshot,
    project: Option<u64>,
    discovered: Option<&ScopeTarget>,
) -> Result<(Draft, usize), Rejection> {
    match proposal {
        AutoProposal::New(proposal) => {
            if proposal.candidate_id.is_some() {
                return Err(Rejection::CandidateReferenceRequiresReaffirmation);
            }
            match resolve_proposal(proposal, Source::Auto, text, snapshot, project, discovered)? {
                (Decision::Ready(draft), offset) => Ok((draft, offset)),
                (Decision::NeedsScope { .. }, _) => Err(Rejection::UnresolvedScope),
            }
        }
        AutoProposal::Reaffirm(reaffirmation) => {
            let excerpt = evidence::find(text, reaffirmation.evidence.trim())?;
            let (group, candidate) = snapshot
                .topics
                .iter()
                .find_map(|group| {
                    group
                        .candidates
                        .iter()
                        .find(|entry| entry.id == reaffirmation.candidate_id)
                        .map(|candidate| (group, candidate))
                })
                .ok_or(Rejection::InvalidCandidateReference)?;
            if [
                excerpt.statement,
                &group.title,
                &candidate.text,
                group.condition.as_deref().unwrap_or_default(),
            ]
            .into_iter()
            .any(contains_credential)
            {
                return Err(Rejection::CredentialDetected);
            }
            let (proposal_scope_hint, expected_scope) = match scope_id(&group.scope) {
                Some(id) => (ProposalScope::Project, ScopeTarget::Project { id }),
                None => (ProposalScope::Global, ScopeTarget::Global),
            };
            let hint = ScopeHint {
                scope: proposal_scope_hint,
                ..ScopeHint::default()
            };
            let scope = proposal_scope(hint, snapshot, excerpt.statement, project, discovered)
                .filter(|scope| *scope == expected_scope)
                .ok_or(Rejection::UnresolvedScope)?;
            Ok((
                Draft {
                    scope,
                    topic: group.title.clone(),
                    condition: group.condition.clone(),
                    text: candidate.text.clone(),
                    replace: false,
                },
                excerpt.offset,
            ))
        }
    }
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
