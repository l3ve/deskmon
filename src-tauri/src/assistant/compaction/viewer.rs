use super::{fragments::text_source, Summary};
use crate::{
    assistant::{archive, tool_history},
    model::ChatMessage,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Source {
    Current { id: u64 },
    Archive { id: u64 },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolPosition {
    pub(in crate::assistant) result_id: u64,
    pub(in crate::assistant) turn: usize,
    pub(in crate::assistant) message: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct View {
    pub(in crate::assistant) title: Option<String>,
    pub(in crate::assistant) expires_at: Option<i64>,
    pub(in crate::assistant) notice: Option<String>,
    pub(in crate::assistant) compression: Option<archive::Compression>,
    pub(in crate::assistant) result: Option<Projection>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::assistant) struct Projection {
    id: u64,
    summaries: Vec<serde_json::Value>,
    messages: Vec<OriginalMessage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginalMessage {
    turn: usize,
    message: usize,
    #[serde(flatten)]
    content: OriginalContent,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum OriginalContent {
    Text {
        role: &'static str,
        ranges: Vec<OriginalRange>,
    },
    Tool {
        fragment_id: u64,
        name: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginalRange {
    fragment_id: u64,
    byte_offset: usize,
    text: String,
}

impl Projection {
    pub(in crate::assistant) fn new(
        summary: &Summary,
        history: &[impl AsRef<[ChatMessage]>],
    ) -> Result<Self, String> {
        let mut sources = summary
            .fragments
            .ordered_sources(history)?
            .into_iter()
            .peekable();
        let mut messages = Vec::new();
        for (turn, history_turn) in history.iter().enumerate() {
            for (message, item) in history_turn.as_ref().iter().enumerate() {
                let content = if let Some(text) = text_source(item) {
                    let mut ranges: Vec<OriginalRange> = Vec::new();
                    while let Some((source, fragment_id)) = sources
                        .next_if(|(source, _)| (source.turn, source.message) == (turn, message))
                    {
                        let (start, end) = source.span.ok_or("压缩原文范围无效")?;
                        let portion = text.get(start..end).ok_or("压缩原文范围无效")?;
                        if let Some(previous) = ranges
                            .last_mut()
                            .filter(|range| range.fragment_id == fragment_id)
                        {
                            previous.text.push_str(portion);
                        } else {
                            ranges.push(OriginalRange {
                                fragment_id,
                                byte_offset: start,
                                text: portion.into(),
                            });
                        }
                    }
                    let role = match item {
                        ChatMessage::User(_) | ChatMessage::UserWithImages { .. } => "user",
                        ChatMessage::System(_) => "system",
                        _ => "assistant",
                    };
                    OriginalContent::Text { role, ranges }
                } else {
                    let (_, fragment_id) = sources.next().ok_or("压缩工具记录范围无效")?;
                    OriginalContent::Tool {
                        fragment_id,
                        name: tool_history::inspection_name(item),
                    }
                };
                messages.push(OriginalMessage {
                    turn: turn + 1,
                    message: message + 1,
                    content,
                });
            }
        }
        Ok(Self {
            id: summary.id,
            summaries: summary.fragments.summaries(),
            messages,
        })
    }
}
