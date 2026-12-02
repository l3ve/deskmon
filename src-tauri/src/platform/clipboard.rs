pub(crate) fn copy_text(text: &str) -> Result<(), arboard::Error> {
    arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text))
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::{NSArray, NSString};

    pub(crate) fn read_text(board: &NSPasteboard) -> Option<String> {
        board
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|text| text.to_string())
    }

    pub(crate) fn set_text(board: &NSPasteboard, text: &str) -> bool {
        board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
    }

    pub(crate) fn replace_text(board: &NSPasteboard, text: &str) -> bool {
        // Prepare the value before declaring ownership. A failed write means another owner won.
        let text = NSString::from_str(text);
        let text_type = unsafe { NSPasteboardTypeString };
        let types = NSArray::from_slice(&[text_type]);
        unsafe { board.declareTypes_owner(&types, None) };
        board.setString_forType(&text, text_type)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn writes_plain_text_with_whitespace_to_a_private_pasteboard() {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let text = "  第一行\n    第二行\n";
            assert!(replace_text(&board, text));
            let actual = read_text(&board);
            board.clearContents();
            assert_eq!(actual.as_deref(), Some(text));
        }
    }
}
