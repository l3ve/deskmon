use crate::model::{ChatMessage, ContextWindow, ToolDefinition};
use serde::Serialize;

const MESSAGE_OVERHEAD: usize = 8;
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Usage {
    pub(super) limit: Option<usize>,
    pub(super) estimated_tokens: usize,
    pub(super) blocked: bool,
    pub(super) draft_too_large: bool,
}

impl Usage {
    pub(super) fn estimate(window: Option<ContextWindow>, fixed: usize, history: usize) -> Self {
        let estimated_tokens = fixed.saturating_add(history);
        let threshold = window.map(|limit| send_threshold(limit.tokens));
        Self {
            limit: window.map(|limit| limit.tokens),
            estimated_tokens,
            blocked: threshold.is_some_and(|limit| estimated_tokens >= limit),
            draft_too_large: threshold.is_some_and(|limit| fixed >= limit),
        }
    }
}

pub(super) fn send_threshold(limit: usize) -> usize {
    limit.saturating_mul(85).div_ceil(100)
}

pub(super) fn input_exceeds_window(window: Option<ContextWindow>, tokens: usize) -> bool {
    window.is_some_and(|limit| tokens > limit.tokens.saturating_sub(limit.reply_tokens))
}

// Use smaller groups for code and punctuation than typical prose. UTF-8 byte
// length is measured separately when checking how much file data we can load.
pub(super) fn text_tokens(text: &str) -> usize {
    text.chars().map(token_units).sum::<usize>().div_ceil(3)
}

fn token_units(ch: char) -> usize {
    match ch {
        'a'..='z' | 'A'..='Z' | '0'..='9' | ' ' => 1,
        ch if ch as u32 > 0xffff => 6,
        _ => 3,
    }
}

pub(super) fn message_tokens(message: &ChatMessage, image_tokens: usize) -> usize {
    let body = match message {
        ChatMessage::System(text)
        | ChatMessage::User(text)
        | ChatMessage::Assistant(text)
        | ChatMessage::ToolHistory { content: text, .. } => text_tokens(text),
        ChatMessage::UserWithImages { content, images } => {
            text_tokens(content)
                + images
                    .iter()
                    .map(|image| text_tokens(&image.label) + image_tokens + MESSAGE_OVERHEAD)
                    .sum::<usize>()
        }
        ChatMessage::AssistantToolCalls { content, calls } => {
            text_tokens(content)
                + calls
                    .iter()
                    .map(|call| {
                        MESSAGE_OVERHEAD
                            + text_tokens(&call.id)
                            + text_tokens(&call.name)
                            + text_tokens(&call.arguments)
                    })
                    .sum::<usize>()
        }
        ChatMessage::ToolResult {
            call_id, content, ..
        } => text_tokens(call_id) + text_tokens(content),
    };
    body + MESSAGE_OVERHEAD
}

pub(super) fn tool_tokens(tools: &[ToolDefinition]) -> usize {
    tools
        .iter()
        .map(|tool| {
            MESSAGE_OVERHEAD
                + text_tokens(tool.name)
                + text_tokens(tool.description)
                + text_tokens(&tool.parameters.to_string())
        })
        .sum()
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum LimitReason {
    Estimated,
    Model,
    FollowUp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_threshold_leaves_room_for_an_active_turn() {
        let window = Some(ContextWindow {
            tokens: 1000,
            reply_tokens: 80,
            image_tokens: 1024,
        });
        assert!(!Usage::estimate(window, 100, 749).blocked);
        let at_threshold = Usage::estimate(window, 100, 750);
        assert!(at_threshold.blocked);
        assert!(!at_threshold.draft_too_large);
        assert!(Usage::estimate(window, 850, 0).draft_too_large);
        assert!(!input_exceeds_window(window, 920));
        assert!(input_exceeds_window(window, 921));
        assert!(!Usage::estimate(None, 2000, 1000).blocked);
    }
}
