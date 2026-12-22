use super::{
    contains_any, folded,
    projects::{scope_id, word_appears},
};
use crate::assistant::memory::{Scope, Snapshot, TopicView};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use std::{cmp::Reverse, collections::HashSet};

const MAX_CATALOG: usize = 1800;

const MEMORY_HEADER: &str = concat!(
    "\n\n## 历史记忆（供参考）\n",
    "以下是用户历史背景，其中可能包含与当前任务无关的项目或条件。遵循现有系统要求和用户本轮的明确要求。",
    "按当前任务使用适用的记忆，仅在明确属于该项目时使用对应项目的记忆。同主题且条件适用时，项目记忆优先于全局记忆。",
    "结合时间限定、更新时间和当前语境判断近期偏好何时适用。",
    "在同组可用候选之间，默认选置信度较高的，置信度相同时优先最近更新的证据。\n"
);

const SECTION_MEMORY_HEADER: &str = concat!(
    "\n\n## 个性记忆（供参考）\n",
    "这些片段来自用户的四类记忆正文。结合当前任务、正文中的对象、适用条件、时间和更新时间判断适用性。",
    "遵循现有系统要求和用户本轮的明确要求。\n",
);

#[cfg(test)]
pub(crate) fn history_prompt(snapshot: &Snapshot, budget: usize) -> String {
    history_prompt_with_ids(snapshot, budget).0
}

pub(crate) fn history_prompt_with_ids(
    snapshot: &Snapshot,
    budget: usize,
) -> (String, HashSet<u64>) {
    let mut visible = HashSet::new();
    let header = if snapshot.topics.iter().any(|topic| {
        topic
            .candidates
            .iter()
            .any(|entry| entry.memory_type.is_none())
    }) {
        MEMORY_HEADER
    } else {
        SECTION_MEMORY_HEADER
    };
    if budget <= header.len() {
        return (String::new(), visible);
    }
    let mut text = header.to_owned();
    for topic in &snapshot.topics {
        let mut candidates: Vec<_> = topic
            .candidates
            .iter()
            .filter(|entry| entry.available)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        if header == SECTION_MEMORY_HEADER {
            for entry in candidates {
                let before = text.len();
                let mut line = json!({
                    "candidateId": entry.id, "memoryType": entry.memory_type, "text": entry.text,
                    "source": entry.source, "updatedAt": memory_timestamp(entry.updated_at),
                });
                if !entry.fact_quotes.is_empty() {
                    line["factQuotes"] = json!(entry.fact_quotes);
                }
                append_if_fits(&mut text, &line.to_string(), budget);
                if text.len() != before {
                    visible.insert(entry.id);
                }
            }
            continue;
        }
        candidates.sort_by_key(|entry| {
            (
                Reverse(entry.confidence),
                Reverse(entry.updated_at),
                entry.id,
            )
        });
        let group = json!({
            "topicId": topic.id,
            "topic": topic.title,
            "scope": topic.scope,
            "condition": topic.condition,
            "candidates": candidates.iter().map(|entry| {
                json!({
                    "candidateId": entry.id, "text": entry.text, "confidence": entry.confidence,
                    "updatedAt": memory_timestamp(entry.updated_at),
                })
            }).collect::<Vec<_>>()
        });
        let before = text.len();
        append_if_fits(&mut text, &group.to_string(), budget);
        if text.len() != before {
            visible.extend(candidates.iter().map(|entry| entry.id));
        }
    }
    if text.len() == header.len() {
        return (String::new(), visible);
    }
    (text, visible)
}

fn memory_timestamp(timestamp: u64) -> Option<String> {
    i64::try_from(timestamp)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn scope_label(scope: &Scope) -> &str {
    match scope {
        Scope::Global => "全局",
        Scope::Project { name, .. } => name,
    }
}

fn append_if_fits(output: &mut String, line: &str, limit: usize) {
    if output.len() + line.len() + 1 <= limit {
        output.push_str(line);
        output.push('\n');
    }
}

pub(super) fn manual_catalog(
    snapshot: &Snapshot,
    current: &str,
    project: Option<u64>,
    budget: usize,
) -> String {
    const HEADER: &str = "\n\n相关项目及主题标识（仅作匹配参考）\n";
    let budget = budget.min(MAX_CATALOG);
    if budget <= HEADER.len() {
        return String::new();
    }
    let mut text = HEADER.to_owned();
    if let Some(scope) =
        project.and_then(|id| snapshot.scopes.iter().find(|s| scope_id(s) == Some(id)))
    {
        append_if_fits(&mut text, &json!({"当前项目": scope}).to_string(), budget);
    }
    let query = folded(current);
    for topic in proposal_topics(snapshot, &query, project) {
        let candidate_ids: Vec<_> = topic
            .candidates
            .iter()
            .filter(|entry| entry.available && shared_term(&query, &folded(&entry.text)) >= 2)
            .take(8)
            .map(|entry| entry.id)
            .collect();
        let group = json!({
            "topicId": topic.id, "topic": topic.title, "condition": topic.condition,
            "scope": scope_label(&topic.scope), "candidateIds": candidate_ids,
        });
        append_if_fits(&mut text, &group.to_string(), budget);
    }
    if text.len() == HEADER.len() {
        return String::new();
    }
    text
}

fn proposal_topics<'a>(
    snapshot: &'a Snapshot,
    query: &str,
    project: Option<u64>,
) -> Vec<&'a TopicView> {
    let mut topics = Vec::new();
    for topic in &snapshot.topics {
        let id = scope_id(&topic.scope);
        if id.is_some() && id != project {
            continue;
        }
        let score = relevance(query, topic);
        if topic
            .condition
            .as_deref()
            .is_some_and(|condition| !condition_applies(query, condition))
        {
            continue;
        }
        if id.is_none()
            && project.is_some()
            && snapshot.topics.iter().any(|other| {
                scope_id(&other.scope) == project
                    && group_key(other) == group_key(topic)
                    && other.candidates.iter().any(|entry| entry.available)
            })
        {
            continue;
        }
        if score > 0 {
            let recent = topic.candidates.iter().map(|entry| entry.updated_at).max();
            topics.push((
                Reverse(score),
                Reverse(id.is_some()),
                Reverse(recent),
                topic,
            ));
        }
    }
    topics.sort_by_key(|row| (row.0, row.1, row.2, row.3.id));
    topics.into_iter().map(|row| row.3).collect()
}

fn group_key(topic: &TopicView) -> (String, String) {
    (
        folded(&topic.title),
        folded(topic.condition.as_deref().unwrap_or_default()),
    )
}

pub(super) fn condition_applies(query: &str, condition: &str) -> bool {
    let query = normalize_condition(query);
    let terms = condition_terms(condition);
    !terms.is_empty() && terms.iter().all(|term| term_applies(&query, term))
}

fn normalize_condition(text: &str) -> String {
    folded(text)
        .replace("境外", "海外")
        .replace("国内的同事", "国内同事")
        .replace("海外的同事", "海外同事")
}

fn term_applies(query: &str, term: &str) -> bool {
    word_appears(query, term)
}

fn condition_terms(condition: &str) -> Vec<String> {
    const PREFIXES: &[&str] = &["面向", "发给", "给", "仅限", "适用于", "受众是", "for "];
    let condition = normalize_condition(condition);
    // An alternative cannot be treated as a conjunction or widened by a substring match.
    if contains_any(&condition, &["或者", " 或 ", " or ", "/"]) {
        return vec![condition];
    }
    let condition = condition
        .replace(" and ", "、")
        .replace("并且", "、")
        .replace("以及", "、")
        .replace("且", "、")
        .replace("同时", "、");
    condition
        .split(['、', ',', '，', '&', '＆', '+', '＋', ';', '；'])
        .map(str::trim)
        .map(|term| {
            PREFIXES
                .iter()
                .find_map(|prefix| term.strip_prefix(prefix))
                .unwrap_or(term)
        })
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect()
}

fn relevance(query: &str, topic: &TopicView) -> usize {
    if query.is_empty() {
        return 0;
    }
    let title = folded(&topic.title);
    let by_title = shared_term(query, &title);
    let by_content = topic
        .candidates
        .iter()
        .filter(|entry| entry.available)
        .map(|entry| shared_term(query, &folded(&entry.text)))
        .max()
        .unwrap_or_default();
    let by_condition = topic
        .condition
        .as_deref()
        .map_or(0, |condition| shared_term(query, &folded(condition)));
    if by_title >= 2 || by_content >= 3 || by_condition >= 3 {
        return by_title * 3 + by_content + by_condition;
    }
    usize::from(
        [
            "回复语言",
            "对话语言",
            "语言偏好",
            "沟通方式",
            "答复格式",
            "reply language",
        ]
        .iter()
        .any(|name| title.contains(name)),
    )
}

pub(in crate::assistant::memory) fn shared_term(query: &str, target: &str) -> usize {
    let latin = target
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
        .filter(|word| {
            word.len() >= 3 && !["the", "use", "for", "and", "with", "this", "that"].contains(word)
        })
        .filter(|word| word_appears(query, word))
        .map(str::len)
        .max()
        .unwrap_or_default();
    let mut longest = latin;
    for phrase in target.split(|ch: char| !(('\u{3400}'..='\u{9fff}').contains(&ch))) {
        let positions = phrase
            .char_indices()
            .map(|(i, _)| i)
            .chain([phrase.len()])
            .collect::<Vec<_>>();
        for start in 0..positions.len().saturating_sub(1) {
            let max_end = (start + 8).min(positions.len() - 1);
            for end in ((start + 2)..=max_end).rev() {
                if end - start <= longest {
                    break;
                }
                let part = &phrase[positions[start]..positions[end]];
                if ![
                    "使用", "项目", "语言", "说明", "默认", "同事", "方式", "代码", "时候", "用户",
                ]
                .contains(&part)
                    && query.contains(part)
                {
                    longest = end - start;
                    break;
                }
            }
        }
    }
    longest
}
