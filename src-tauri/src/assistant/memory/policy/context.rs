use crate::assistant::memory::Snapshot;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use std::collections::HashSet;

const SECTION_MEMORY_HEADER: &str = concat!(
    "\n\n## 个性记忆（供参考）\n",
    "这些片段来自用户的四类记忆正文。结合当前任务、正文中的对象、适用条件、时间和更新时间判断适用性。",
    "遵循现有系统要求和用户本轮的明确要求。\n",
);

pub(crate) fn history_prompt_with_ids(
    snapshot: &Snapshot,
    budget: usize,
) -> (String, HashSet<u64>) {
    let mut visible = HashSet::new();
    if budget <= SECTION_MEMORY_HEADER.len() {
        return (String::new(), visible);
    }
    let mut text = SECTION_MEMORY_HEADER.to_owned();
    for entry in snapshot
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .filter(|entry| entry.available)
    {
        let mut line = json!({
            "candidateId": entry.id, "memoryType": entry.memory_type, "text": entry.text,
            "source": entry.source, "updatedAt": memory_timestamp(entry.updated_at),
        });
        if !entry.fact_quotes.is_empty() {
            line["factQuotes"] = json!(entry.fact_quotes);
        }
        let line = line.to_string();
        if text.len() + line.len() + 1 <= budget {
            text.push_str(&line);
            text.push('\n');
            visible.insert(entry.id);
        }
    }
    if visible.is_empty() {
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

fn word_appears(text: &str, word: &str) -> bool {
    !word.is_empty()
        && text.match_indices(word).any(|(start, part)| {
            let before = text[..start].chars().next_back();
            let after = text[start + part.len()..].chars().next();
            let identifier = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
            let starts_ascii = word.starts_with(identifier);
            let ends_ascii = word.ends_with(identifier);
            (!starts_ascii || !before.is_some_and(identifier))
                && (!ends_ascii || !after.is_some_and(identifier))
        })
}
