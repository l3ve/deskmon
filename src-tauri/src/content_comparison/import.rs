use super::{validate_text, MAX_BYTES, TOO_MANY_BYTES};
use std::{fs::OpenOptions, io::Read, path::Path};

pub(super) fn read_text(path: &Path) -> Result<String, &'static str> {
    const UNREADABLE: &str = "无法读取文件";
    const REGULAR_FILE: &str = "请拖入一个普通文本文件";
    const UNSUPPORTED: &str = "仅支持 UTF-8 文本文件";

    if !path.symlink_metadata().map_err(|_| UNREADABLE)?.is_file() {
        return Err(REGULAR_FILE);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| UNREADABLE)?;
    let metadata = file.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() {
        return Err(REGULAR_FILE);
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err(TOO_MANY_BYTES);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err(TOO_MANY_BYTES);
    }
    let text = String::from_utf8(bytes).map_err(|_| UNSUPPORTED)?;
    if text.contains('\0')
        || text
            .trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with("%PDF-")
    {
        return Err(UNSUPPORTED);
    }
    validate_text(&text)?;
    Ok(text)
}
