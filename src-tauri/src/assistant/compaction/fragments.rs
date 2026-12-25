use crate::model::ChatMessage;
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap, fmt::Write};

const INVALID_SOURCE: &str = "压缩原文范围不完整或重复";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(in crate::assistant) struct Source {
    pub(super) turn: usize,
    pub(super) message: usize,
    pub(super) span: Option<(usize, usize)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Passage<'a> {
    turn: usize,
    message: usize,
    byte_offset: usize,
    role: &'static str,
    text: Cow<'a, str>,
}

impl Source {
    pub(super) fn passage<'a>(
        self,
        history: &'a [impl AsRef<[ChatMessage]>],
    ) -> Result<Passage<'a>, String> {
        let message = history
            .get(self.turn)
            .and_then(|turn| turn.as_ref().get(self.message))
            .ok_or(INVALID_SOURCE)?;
        let (role, text) = match message {
            ChatMessage::System(text) => ("system", Cow::Borrowed(text.as_str())),
            ChatMessage::User(text) | ChatMessage::UserWithImages { content: text, .. } => {
                ("user", Cow::Borrowed(text.as_str()))
            }
            ChatMessage::Assistant(text) => ("assistant", Cow::Borrowed(text.as_str())),
            ChatMessage::ToolHistory { content, .. } => {
                ("tool_history", Cow::Borrowed(content.as_str()))
            }
            ChatMessage::AssistantToolCalls { .. } | ChatMessage::ToolResult { .. } => (
                "tool_history",
                Cow::Owned(serde_json::to_string(message).map_err(|e| e.to_string())?),
            ),
        };
        let (byte_offset, text) = match (self.span, text_source(message)) {
            (None, None) => (0, text),
            (Some((start, end)), Some(text)) => (
                start,
                Cow::Borrowed(text.get(start..end).ok_or(INVALID_SOURCE)?),
            ),
            _ => return Err(INVALID_SOURCE.into()),
        };
        Ok(Passage {
            turn: self.turn + 1,
            message: self.message + 1,
            byte_offset,
            role,
            text,
        })
    }
}

pub(super) fn text_source(message: &ChatMessage) -> Option<&str> {
    match message {
        ChatMessage::System(text)
        | ChatMessage::User(text)
        | ChatMessage::UserWithImages { content: text, .. }
        | ChatMessage::Assistant(text) => Some(text),
        _ => None,
    }
}

// Number lossless text ranges that the model can group. Tool records stay indivisible.
pub(super) fn sources(history: &[Vec<ChatMessage>], from: usize) -> Vec<Source> {
    let mut sources = Vec::new();
    for (turn, messages) in history.iter().enumerate().skip(from) {
        for (message, item) in messages.iter().enumerate() {
            let source = Source {
                turn,
                message,
                span: None,
            };
            let Some(text) = text_source(item) else {
                sources.push(source);
                continue;
            };
            if text.is_empty() {
                sources.push(Source {
                    span: Some((0, 0)),
                    ..source
                });
                continue;
            }
            let mut start = 0;
            let mut chars = 0;
            for (offset, ch) in text.char_indices() {
                chars += 1;
                if chars == 240 || matches!(ch, '\n' | '。' | '！' | '？' | '.' | '!' | '?') {
                    let end = offset + ch.len_utf8();
                    sources.push(Source {
                        span: Some((start, end)),
                        ..source
                    });
                    start = end;
                    chars = 0;
                }
            }
            if start < text.len() {
                sources.push(Source {
                    span: Some((start, text.len())),
                    ..source
                });
            }
        }
    }
    sources
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Fragment {
    pub(super) summary: String,
    pub(super) sources: Vec<Source>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(in crate::assistant) struct Fragments {
    pub(super) entries: BTreeMap<u64, Fragment>,
    pub(super) redirects: BTreeMap<u64, u64>,
    next_id: u64,
}

impl Fragments {
    pub(super) fn insert(&mut self, summary: String, mut sources: Vec<Source>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        sources.sort_unstable();
        self.entries.insert(id, Fragment { summary, sources });
        id
    }

    pub(super) fn merge(&mut self, ids: &[u64], keep: Option<u64>, summary: String) {
        let mut sources = Vec::new();
        for id in ids {
            sources.extend(
                self.entries
                    .remove(id)
                    .expect("validated fragment ID")
                    .sources,
            );
        }
        let target = if let Some(id) = keep {
            sources.sort_unstable();
            self.entries.insert(id, Fragment { summary, sources });
            id
        } else {
            self.insert(summary, sources)
        };
        for destination in self.redirects.values_mut() {
            if ids.contains(destination) {
                *destination = target;
            }
        }
        // Only IDs that were published in an earlier compaction are retained by the caller.
        self.redirects.extend(
            ids.iter()
                .copied()
                .filter(|&id| id != target)
                .map(|id| (id, target)),
        );
    }

    pub(in crate::assistant) fn summaries(&self) -> Vec<serde_json::Value> {
        self.entries
            .iter()
            .map(|(id, entry)| serde_json::json!({"fragmentId": id, "summary": entry.summary}))
            .collect()
    }

    pub(super) fn message(&self, private: bool) -> ChatMessage {
        let content = format!(
            "已压缩的对话片段摘要：\n{}",
            serde_json::Value::Array(self.summaries())
        );
        if private {
            ChatMessage::ToolHistory { content, private }
        } else {
            ChatMessage::Assistant(content)
        }
    }

    pub(in crate::assistant) fn readback(
        &self,
        history: &[impl AsRef<[ChatMessage]>],
    ) -> Result<Readback, String> {
        self.ordered_sources(history)?;
        let mut originals = BTreeMap::new();
        for (&id, fragment) in &self.entries {
            let mut original = String::new();
            for &source in &fragment.sources {
                let passage = source.passage(history)?;
                writeln!(
                    original,
                    "{}",
                    serde_json::to_string(&passage).map_err(|e| e.to_string())?
                )
                .expect("write to String");
            }
            originals.insert(id, original);
        }
        Ok(Readback {
            originals,
            redirects: self.redirects.clone(),
        })
    }

    pub(super) fn ordered_sources(
        &self,
        history: &[impl AsRef<[ChatMessage]>],
    ) -> Result<Vec<(Source, u64)>, String> {
        let mut all: Vec<_> = self
            .entries
            .iter()
            .flat_map(|(&id, fragment)| fragment.sources.iter().map(move |&source| (source, id)))
            .collect();
        all.sort_unstable();
        let mut assigned = all.iter().copied().peekable();
        for (turn, messages) in history.iter().enumerate() {
            for (message, item) in messages.as_ref().iter().enumerate() {
                let belongs =
                    |(source, _): &(Source, u64)| (source.turn, source.message) == (turn, message);
                if !assigned.peek().is_some_and(belongs) {
                    return Err(INVALID_SOURCE.into());
                }
                if let Some(text) = text_source(item) {
                    let mut cursor = 0;
                    while let Some((source, _)) = assigned.next_if(belongs) {
                        let (start, end) = source.span.ok_or(INVALID_SOURCE)?;
                        if start != cursor
                            || start > end
                            || (!text.is_empty() && start == end)
                            || text.get(start..end).is_none()
                            || (text.is_empty() && assigned.peek().is_some_and(belongs))
                        {
                            return Err(INVALID_SOURCE.into());
                        }
                        cursor = end;
                    }
                    if cursor != text.len() {
                        return Err(INVALID_SOURCE.into());
                    }
                } else if assigned
                    .next()
                    .and_then(|(source, _)| source.span)
                    .is_some()
                    || assigned.peek().is_some_and(belongs)
                {
                    return Err(INVALID_SOURCE.into());
                }
            }
        }
        if assigned.next().is_some()
            || self.redirects.iter().any(|(old, target)| {
                self.entries.contains_key(old) || !self.entries.contains_key(target)
            })
        {
            return Err(INVALID_SOURCE.into());
        }
        Ok(all)
    }
}

#[derive(Default)]
pub(in crate::assistant) struct Readback {
    pub(in crate::assistant) originals: BTreeMap<u64, String>,
    pub(in crate::assistant) redirects: BTreeMap<u64, u64>,
}
