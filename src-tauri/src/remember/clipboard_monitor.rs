use super::recent::normalize_text;

#[derive(Default)]
pub(super) struct ClipboardMonitor {
    #[cfg(target_os = "macos")]
    revision: Option<isize>,
    initialized: bool,
    last_text: Option<String>,
}

impl ClipboardMonitor {
    #[cfg(target_os = "macos")]
    pub(super) fn poll(&mut self, board: &objc2_app_kit::NSPasteboard) -> Option<(String, bool)> {
        let revision = board.changeCount();
        if self.revision == Some(revision) {
            return None;
        }
        let text = crate::platform::clipboard::macos::read_text(board);
        if board.changeCount() != revision {
            return None;
        }
        self.revision = Some(revision);
        self.observe(text.as_deref())
    }

    pub(super) fn observe(&mut self, text: Option<&str>) -> Option<(String, bool)> {
        let initialized = std::mem::replace(&mut self.initialized, true);
        let Some((text, truncated)) = text.and_then(normalize_text) else {
            self.last_text = None;
            return None;
        };
        if self.last_text.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last_text = Some(text.clone());
        initialized.then_some((text, truncated))
    }

    pub(super) fn record_local_copy(&mut self, text: String) {
        self.last_text = Some(text);
    }
}
