use super::new_id;
use serde::Serialize;

pub(super) const RECENT_LIMIT: usize = 10;
const TEXT_LIMIT: usize = 5000;
const PREVIEW_CHARS: usize = 20;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecentEntry {
    pub(super) id: String,
    pub(super) text: String,
    pub(super) preview: String,
    pub(super) truncated: bool,
}

pub(super) fn normalize_text(text: &str) -> Option<(String, bool)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut chars = text.chars();
    let shortened = chars.by_ref().take(TEXT_LIMIT).collect();
    Some((shortened, chars.next().is_some()))
}

#[derive(Default)]
pub(super) struct RecentHistory {
    entries: Vec<RecentEntry>,
}

impl RecentHistory {
    pub(super) fn push(&mut self, text: String, truncated: bool) {
        self.entries.retain(|entry| entry.text != text);
        let mut chars = text.chars();
        let mut preview: String = chars.by_ref().take(PREVIEW_CHARS).collect();
        if chars.next().is_some() {
            preview.push_str("...");
        }
        self.entries.insert(
            0,
            RecentEntry {
                id: new_id("recent"),
                text,
                preview: preview.replace('\n', " "),
                truncated,
            },
        );
        self.entries.truncate(RECENT_LIMIT);
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.entries.retain(|entry| entry.id != id);
    }

    pub(super) fn get(&self, id: &str) -> Option<&RecentEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub(super) fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_text_is_trimmed_and_truncated_without_breaking_unicode() {
        assert_eq!(normalize_text("  \n"), None);
        assert_eq!(
            normalize_text("  hello\nworld  "),
            Some(("hello\nworld".into(), false))
        );
        assert_eq!(
            normalize_text(&"中".repeat(TEXT_LIMIT + 1)),
            Some(("中".repeat(TEXT_LIMIT), true))
        );
    }
}
