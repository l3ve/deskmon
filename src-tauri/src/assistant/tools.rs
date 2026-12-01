use super::permissions::FileAccess;
use crate::model::ToolDefinition;
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

const READ_FILE: &str = "read_file";
const EDIT_FILE: &str = "edit_file";
const SEARCH_FILE: &str = "search_file";
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_SEARCH_RESULTS: usize = 20;
const MAX_SEARCH_RESULTS: usize = 100;
const MAX_SEARCH_LINE_CHARS: usize = 400;
const MAX_SEARCH_RESULT_BYTES: usize = 64 * 1024;
const SEARCH_ARGUMENTS_REQUIRED: &str =
    "search_file 需要 path 和非空单行 query，max_results 可选且必须为 1 到 100 的整数";
const UNAVAILABLE: &str = "无法读取文件，请检查路径、文件权限和文件是否存在";
const REGULAR_FILE_REQUIRED: &str = "请提供普通文件的路径";
const TOO_LARGE: &str = "文件超过 8 MiB，请提供较小的文本文件";
const USER_PATH_REQUIRED: &str = "请提供完整的本地绝对路径或 ~/ 路径";
const EDIT_ARGUMENTS_REQUIRED: &str = "edit_file 需要 path、old_text 和 new_text 三个字符串参数";
const WRITE_FAILED: &str = "无法保存文件，请检查文件和所在目录的权限以及可用空间";
const FILE_CHANGED: &str = "文件内容已变化，请重新读取后再修改";
static EDIT_LOCK: Mutex<()> = Mutex::new(());
static COMMIT_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn cancel_tool_execution(cancel: &CancellationToken) {
    let _guard = COMMIT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cancel.cancel();
}

fn with_file_commit<T>(
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
    commit: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let _guard = COMMIT_LOCK.lock().map_err(|_| "文件提交暂不可用")?;
    if cancel.is_cancelled() || permission_cancel.is_cancelled() {
        return Err("工具执行已取消");
    }
    commit()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFileArguments {
    path: String,
    old_text: String,
    new_text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchFileArguments {
    path: String,
    query: String,
    max_results: Option<usize>,
}

pub(super) fn definitions() -> [ToolDefinition; 3] {
    [
        ToolDefinition {
            name: READ_FILE,
            description: "读取不超过 8 MiB 的本地 UTF-8 文本文件全文。局部查找或定位修改内容时优先调用 search_file。使用用户提供或会话中已授权的文件路径，Deskmon 会在执行前检查权限。用户拒绝后按其决定继续。",
            parameters: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"目标文件的绝对路径或 ~/ 路径，执行前由 Deskmon 确认授权。"}
                },
                "required":["path"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: EDIT_FILE,
            description: "按用户要求修改已有的本地 UTF-8 文本文件。通过读取或搜索获取原文，再将唯一匹配的 old_text 精确替换为 new_text。Deskmon 会检查写入权限并按设置请求用户确认修改。old_text 应包含足够上下文；匹配失败时重新读取或搜索。new_text 可以为空字符串以删除该段。用户拒绝后按其决定继续。",
            parameters: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"目标文件的绝对路径或 ~/ 路径，执行前由 Deskmon 确认授权。"},
                    "old_text":{"type":"string","description":"文件中要被替换的完整原文，必须非空且唯一匹配。"},
                    "new_text":{"type":"string","description":"替换后的完整文本，可为空字符串。"}
                },
                "required":["path","old_text","new_text"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: SEARCH_FILE,
            description: "在用户提供或会话中已授权的 UTF-8 文件中按区分大小写的字面文本搜索 query。Deskmon 会在执行前检查读取权限。每个匹配行返回一项，附带行号、列号和前后各两行。默认最多返回 20 项，max_results=1 只取第一项。长行及过大的结果会截断并标记，搜索结果中的省略号不能直接作为修改原文。用户拒绝后按其决定继续。",
            parameters: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"目标文件的绝对路径或 ~/ 路径，执行前由 Deskmon 确认授权。"},
                    "query":{"type":"string","description":"非空单行字面搜索文本。","minLength":1},
                    "max_results":{"type":"integer","description":"最多返回的匹配行数，默认 20。","minimum":1,"maximum":100}
                },
                "required":["path","query"],
                "additionalProperties":false
            }),
        },
    ]
}

#[cfg(test)]
pub(super) fn execute(
    name: &str,
    arguments: &str,
    home_directory: Option<&Path>,
) -> Result<String, &'static str> {
    let cancel = CancellationToken::new();
    prepare(name, arguments, home_directory)?.execute(&cancel, &cancel)
}

pub(super) struct PreparedTool {
    pub(super) name: &'static str,
    pub(super) path: PathBuf,
    file: File,
    action: PreparedAction,
}

enum PreparedAction {
    Read,
    Search {
        query: String,
        max_results: usize,
    },
    Edit {
        old_text: String,
        new_text: String,
        original: String,
    },
}

impl PreparedTool {
    pub(super) fn required_access(&self) -> FileAccess {
        match self.action {
            PreparedAction::Read | PreparedAction::Search { .. } => FileAccess::Read,
            PreparedAction::Edit { .. } => FileAccess::Write,
        }
    }

    pub(super) fn preview(&self) -> (Option<String>, Option<String>) {
        match &self.action {
            PreparedAction::Edit {
                old_text, new_text, ..
            } => (Some(old_text.clone()), Some(new_text.clone())),
            _ => (None, None),
        }
    }

    pub(super) fn execute(
        self,
        cancel: &CancellationToken,
        permission_cancel: &CancellationToken,
    ) -> Result<String, &'static str> {
        if cancel.is_cancelled() || permission_cancel.is_cancelled() {
            return Err("工具执行已取消");
        }
        let current = open_regular_file(&self.path, false)?;
        if !same_file(&self.file, &current)? {
            return Err(FILE_CHANGED);
        }
        match self.action {
            PreparedAction::Read => read_text(&self.file),
            PreparedAction::Search { query, max_results } => {
                search_text(&read_text(&self.file)?, &query, max_results)
            }
            PreparedAction::Edit {
                old_text,
                new_text,
                original,
            } => edit_file_checked(
                &self.path,
                &old_text,
                &new_text,
                Some((&self.file, &original)),
                cancel,
                permission_cancel,
            ),
        }
    }
}

pub(super) fn prepare(
    name: &str,
    arguments: &str,
    home_directory: Option<&Path>,
) -> Result<PreparedTool, &'static str> {
    let (name, raw_path, action) = match name {
        READ_FILE => {
            let arguments = serde_json::from_str::<ReadFileArguments>(arguments)
                .map_err(|_| USER_PATH_REQUIRED)?;
            (READ_FILE, arguments.path, PreparedAction::Read)
        }
        EDIT_FILE => {
            let arguments = serde_json::from_str::<EditFileArguments>(arguments)
                .map_err(|_| EDIT_ARGUMENTS_REQUIRED)?;
            (
                EDIT_FILE,
                arguments.path,
                PreparedAction::Edit {
                    old_text: arguments.old_text,
                    new_text: arguments.new_text,
                    original: String::new(),
                },
            )
        }
        SEARCH_FILE => {
            let arguments = serde_json::from_str::<SearchFileArguments>(arguments)
                .map_err(|_| SEARCH_ARGUMENTS_REQUIRED)?;
            let max_results = arguments.max_results.unwrap_or(DEFAULT_SEARCH_RESULTS);
            validate_search(&arguments.query, max_results)?;
            (
                SEARCH_FILE,
                arguments.path,
                PreparedAction::Search {
                    query: arguments.query,
                    max_results,
                },
            )
        }
        _ => return Err("此工具未注册"),
    };
    let resolved = resolve_path(&raw_path, home_directory)?;
    let file = open_regular_file(&resolved, false)?;
    let path = resolved.canonicalize().map_err(|_| UNAVAILABLE)?;
    let current = open_regular_file(&path, false)?;
    if !same_file(&file, &current)? {
        return Err(FILE_CHANGED);
    }
    let action = match action {
        PreparedAction::Edit {
            old_text, new_text, ..
        } => {
            if old_text.is_empty() {
                return Err("old_text 必须非空");
            }
            let original = read_text(&file)?;
            PreparedAction::Edit {
                old_text,
                new_text,
                original,
            }
        }
        action => action,
    };
    Ok(PreparedTool {
        name,
        path,
        file,
        action,
    })
}

fn resolve_path(path: &str, home_directory: Option<&Path>) -> Result<PathBuf, &'static str> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return Err(USER_PATH_REQUIRED);
    }
    if let Some(relative) = path.strip_prefix("~/") {
        let home = home_directory.ok_or("无法定位用户主目录，请提供绝对路径")?;
        return Ok(home.join(relative.trim_start_matches('/')));
    }
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(USER_PATH_REQUIRED);
    }
    Ok(path.to_path_buf())
}

fn open_regular_file(path: &Path, writable: bool) -> Result<File, &'static str> {
    if !fs::symlink_metadata(path)
        .map_err(|_| UNAVAILABLE)?
        .is_file()
    {
        return Err(REGULAR_FILE_REQUIRED);
    }
    let mut options = OpenOptions::new();
    options.read(true).write(writable);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| UNAVAILABLE)?;
    let metadata = file.metadata().map_err(|_| UNAVAILABLE)?;
    if !metadata.is_file() {
        return Err(REGULAR_FILE_REQUIRED);
    }
    Ok(file)
}

fn read_text(file: &File) -> Result<String, &'static str> {
    let metadata = file.metadata().map_err(|_| UNAVAILABLE)?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(TOO_LARGE);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(TOO_LARGE);
    }
    String::from_utf8(bytes).map_err(|_| "文件不是 UTF-8 文本")
}

#[cfg(test)]
fn read_file(path: &Path) -> Result<String, &'static str> {
    read_text(&open_regular_file(path, false)?)
}

fn validate_search(query: &str, max_results: usize) -> Result<(), &'static str> {
    if query.is_empty()
        || query.contains(['\r', '\n'])
        || !(1..=MAX_SEARCH_RESULTS).contains(&max_results)
    {
        return Err(SEARCH_ARGUMENTS_REQUIRED);
    }
    Ok(())
}

#[cfg(test)]
fn search_file(path: &Path, query: &str, max_results: usize) -> Result<String, &'static str> {
    search_text(&read_file(path)?, query, max_results)
}

fn search_text(content: &str, query: &str, max_results: usize) -> Result<String, &'static str> {
    validate_search(query, max_results)?;
    // Splitting on LF keeps CRLF bytes intact in context that may later be used for editing.
    let lines: Vec<&str> = content.split('\n').collect();
    let mut matches = Vec::new();
    let mut matched_lines = 0;
    let mut result_bytes = 512;
    let mut full = false;
    for (index, line) in lines.iter().enumerate() {
        let Some(column) = line.find(query) else {
            continue;
        };
        matched_lines += 1;
        if full || matches.len() == max_results {
            continue;
        }
        let start_line = index.saturating_sub(2);
        let end_line = (index + 3).min(lines.len());
        let mut context = Vec::new();
        let mut context_truncated = false;
        for (offset, text) in lines[start_line..end_line].iter().enumerate() {
            let focus = if start_line + offset == index {
                column
            } else {
                0
            };
            let (preview, truncated) = search_line_preview(text, focus);
            context.push(preview);
            context_truncated |= truncated;
        }
        let (text, line_truncated) = search_line_preview(line, column);
        let found = json!({
            "line_number":index + 1,
            "column":line[..column].chars().count() + 1,
            "text":text,
            "context_start_line":start_line + 1,
            "context":context.join("\n"),
            "context_truncated":context_truncated || line_truncated
        });
        let bytes = found.to_string().len() + 1;
        if result_bytes + bytes > MAX_SEARCH_RESULT_BYTES {
            full = true;
            continue;
        }
        result_bytes += bytes;
        matches.push(found);
    }
    Ok(json!({
        "matched_lines":matched_lines,
        "truncated":matches.len() < matched_lines,
        "matches":matches
    })
    .to_string())
}

fn search_line_preview(line: &str, focus: usize) -> (String, bool) {
    let count = line.chars().count();
    if count <= MAX_SEARCH_LINE_CHARS {
        return (line.to_owned(), false);
    }
    let start = line[..focus].chars().count().saturating_sub(80);
    let mut preview = String::new();
    if start > 0 {
        preview.push('…');
    }
    preview.extend(line.chars().skip(start).take(MAX_SEARCH_LINE_CHARS));
    if start + MAX_SEARCH_LINE_CHARS < count {
        preview.push('…');
    }
    (preview, true)
}

#[cfg(test)]
fn edit_file(path: &Path, old_text: &str, new_text: &str) -> Result<String, &'static str> {
    let cancel = CancellationToken::new();
    edit_file_checked(path, old_text, new_text, None, &cancel, &cancel)
}

fn same_file(first: &File, second: &File) -> Result<bool, &'static str> {
    let first = first.metadata().map_err(|_| FILE_CHANGED)?;
    let second = second.metadata().map_err(|_| FILE_CHANGED)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((first.dev(), first.ino()) == (second.dev(), second.ino()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(first.len() == second.len() && first.modified().ok() == second.modified().ok())
    }
}

fn edit_file_checked(
    path: &Path,
    old_text: &str,
    new_text: &str,
    expected: Option<(&File, &str)>,
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
) -> Result<String, &'static str> {
    if old_text.is_empty() {
        return Err("old_text 必须非空，请先读取文件并提供要替换的原文");
    }
    let _guard = EDIT_LOCK.lock().map_err(|_| "文件修改暂不可用")?;
    let parent = path
        .parent()
        .ok_or(WRITE_FAILED)?
        .canonicalize()
        .map_err(|_| WRITE_FAILED)?;
    let path = parent.join(path.file_name().ok_or(WRITE_FAILED)?);
    let original = open_regular_file(&path, true)?;
    let metadata = original.metadata().map_err(|_| UNAVAILABLE)?;
    let content = read_text(&original)?;
    if let Some((file, previewed)) = expected {
        if !same_file(file, &original)? || content != previewed {
            return Err("审批后的文件内容已变化，请重新读取并申请修改");
        }
    }
    let start = content
        .find(old_text)
        .ok_or("原文未找到，请重新读取文件后再修改")?;
    let next = start
        + old_text
            .chars()
            .next()
            .ok_or(EDIT_ARGUMENTS_REQUIRED)?
            .len_utf8();
    if content[next..].contains(old_text) {
        return Err("原文匹配了多处，请提供更多上下文以定位唯一位置");
    }
    let output_len = content.len() - old_text.len() + new_text.len();
    if output_len as u64 > MAX_FILE_BYTES {
        return Err("修改后的文件超过 8 MiB，请缩小修改内容");
    }
    if old_text == new_text {
        return Ok(json!({"path":path,"changed":false,"replacements":0}).to_string());
    }
    let mut output = content.clone();
    output.replace_range(start..start + old_text.len(), new_text);
    let mut temporary = tempfile::Builder::new()
        .prefix(".deskmon-edit-")
        .tempfile_in(&parent)
        .map_err(|_| WRITE_FAILED)?;
    temporary
        .write_all(output.as_bytes())
        .map_err(|_| WRITE_FAILED)?;
    #[cfg(target_os = "macos")]
    {
        use std::{os::fd::AsRawFd, os::unix::fs::MetadataExt};
        // Preserve ownership before copying mode bits, since chown can clear those bits.
        if unsafe {
            libc::fchown(
                temporary.as_file().as_raw_fd(),
                metadata.uid(),
                metadata.gid(),
            )
        } != 0
        {
            return Err(WRITE_FAILED);
        }
    }
    temporary
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|_| WRITE_FAILED)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // Copy ACLs and extended attributes from open files before replacing the directory entry.
        let copied = unsafe {
            libc::fcopyfile(
                original.as_raw_fd(),
                temporary.as_file().as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
            )
        };
        if copied != 0 {
            return Err(WRITE_FAILED);
        }
    }
    temporary.as_file().sync_all().map_err(|_| WRITE_FAILED)?;

    // Recheck the current target before committing the completed replacement.
    let current = open_regular_file(&path, false)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let latest = current.metadata().map_err(|_| FILE_CHANGED)?;
        if (latest.dev(), latest.ino()) != (metadata.dev(), metadata.ino()) {
            return Err(FILE_CHANGED);
        }
    }
    if read_text(&current)? != content {
        return Err(FILE_CHANGED);
    }
    with_file_commit(cancel, permission_cancel, || {
        temporary.persist(&path).map_err(|_| WRITE_FAILED)?;
        Ok(())
    })?;
    Ok(json!({"path":path,"changed":true,"replacements":1}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn prepared_tools_declare_access_before_authorization() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        let read = json!({ "path": path });
        let search = json!({ "path": path, "query": "old" });
        let edit = json!({ "path": path, "old_text": "old", "new_text": "new" });
        for (name, arguments, access) in [
            (READ_FILE, &read, FileAccess::Read),
            (SEARCH_FILE, &search, FileAccess::Read),
            (EDIT_FILE, &edit, FileAccess::Write),
        ] {
            let prepared = prepare(name, &arguments.to_string(), None).unwrap();
            assert_eq!(prepared.required_access(), access);
        }
        assert_eq!(
            prepare("inspect_notes", &read.to_string(), None).err(),
            Some("此工具未注册"),
        );
    }

    #[test]
    fn cancellation_returns_only_after_an_in_progress_commit_has_finished() {
        use std::{sync::mpsc, thread, time::Duration};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        let mut temporary = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        temporary.write_all(b"new").unwrap();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let (entered, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let target = path.clone();
        let worker = thread::spawn(move || {
            with_file_commit(&worker_cancel, &worker_cancel, || {
                entered.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(5)).unwrap();
                temporary.persist(target).map_err(|_| WRITE_FAILED)?;
                Ok(())
            })
            .unwrap();
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let (attempting, attempted) = mpsc::channel();
        let (finished, completed) = mpsc::channel();
        let cancelling = thread::spawn(move || {
            attempting.send(()).unwrap();
            cancel_tool_execution(&cancel);
            finished.send(()).unwrap();
        });
        attempted.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completed.recv_timeout(Duration::from_millis(50)).is_err());
        release.send(()).unwrap();
        completed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "new");
        worker.join().unwrap();
        cancelling.join().unwrap();
    }

    #[test]
    fn approved_edits_are_bound_to_the_previewed_file_contents() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old\nother").unwrap();
        let arguments = json!({"path":path,"old_text":"old","new_text":"new"}).to_string();
        let prepared = prepare(EDIT_FILE, &arguments, None).unwrap();
        assert_eq!(prepared.preview(), (Some("old".into()), Some("new".into())));
        fs::write(&path, "old\nchanged outside the preview").unwrap();
        let cancel = CancellationToken::new();
        assert!(prepared
            .execute(&cancel, &cancel)
            .unwrap_err()
            .contains("审批后的文件内容已变化"));
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "old\nchanged outside the preview"
        );
    }

    #[test]
    fn revoked_prepared_edits_and_replaced_read_targets_do_not_execute() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        let arguments = json!({"path":path,"old_text":"old","new_text":"new"}).to_string();
        let prepared = prepare(EDIT_FILE, &arguments, None).unwrap();
        let cancel = CancellationToken::new();
        let revoked = CancellationToken::new();
        revoked.cancel();
        assert!(prepared.execute(&cancel, &revoked).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        let read = prepare(READ_FILE, &json!({"path":path}).to_string(), None).unwrap();
        let next = directory.path().join("next.txt");
        fs::write(&next, "replacement").unwrap();
        fs::rename(next, &path).unwrap();
        assert!(read.execute(&cancel, &cancel).is_err());
    }

    #[test]
    fn search_returns_multiple_matching_lines_with_context_and_can_limit_results() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "开头\nneedle one\n中间\nneedle two\n结尾").unwrap();
        let arguments = json!({"path":path,"query":"needle"}).to_string();
        let result: Value =
            serde_json::from_str(&execute("search_file", &arguments, None).unwrap()).unwrap();
        assert_eq!(result["matched_lines"], 2);
        assert_eq!(result["matches"][0]["line_number"], 2);
        assert_eq!(result["matches"][1]["line_number"], 4);
        assert!(result["matches"][0]["context"]
            .as_str()
            .unwrap()
            .contains("开头"));
        assert_eq!(result["truncated"], false);

        let limited: Value = serde_json::from_str(
            &execute(
                "search_file",
                &json!({"path":path,"query":"needle","max_results":1}).to_string(),
                None,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(limited["matched_lines"], 2);
        assert_eq!(limited["matches"].as_array().unwrap().len(), 1);
        assert_eq!(limited["truncated"], true);
    }

    #[test]
    fn search_is_literal_and_returns_empty_results_when_the_case_differs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "before\r\nA.*B A.*B\r\nafter").unwrap();
        let result: Value = serde_json::from_str(&search_file(&path, "A.*B", 20).unwrap()).unwrap();
        assert_eq!(result["matched_lines"], 1);
        assert_eq!(result["matches"][0]["line_number"], 2);
        assert_eq!(
            result["matches"][0]["context"],
            "before\r\nA.*B A.*B\r\nafter"
        );
        let empty: Value = serde_json::from_str(&search_file(&path, "a.*b", 20).unwrap()).unwrap();
        assert_eq!(empty["matched_lines"], 0);
        assert_eq!(empty["matches"], json!([]));
        assert_eq!(empty["truncated"], false);
        for (query, limit) in [("", 20), ("two\nlines", 20), ("x", 0), ("x", 101)] {
            assert!(search_file(&path, query, limit).is_err());
        }
    }

    #[test]
    fn search_truncates_long_unicode_lines_around_the_match_and_bounds_output() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let long_line = format!("{}needle{}", "字".repeat(2000), "尾".repeat(1000));
        fs::write(&path, long_line).unwrap();
        let result: Value =
            serde_json::from_str(&search_file(&path, "needle", 20).unwrap()).unwrap();
        assert_eq!(result["matches"][0]["column"], 2001);
        assert_eq!(result["matches"][0]["context_truncated"], true);
        assert!(result["matches"][0]["text"]
            .as_str()
            .unwrap()
            .contains("needle"));
        assert!(
            result["matches"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 402
        );

        fs::write(
            &path,
            format!("needle{}", "字".repeat(1000))
                .repeat(100)
                .replace("needle", "\nneedle"),
        )
        .unwrap();
        let bounded = search_file(&path, "needle", 100).unwrap();
        assert!(bounded.len() <= MAX_SEARCH_RESULT_BYTES);
        let result: Value = serde_json::from_str(&bounded).unwrap();
        assert_eq!(result["matched_lines"], 100);
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn edits_a_user_supplied_path_and_returns_the_result() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("我的 笔记.md");
        fs::write(&path, "标题\r\n旧的内容\r\n结尾").unwrap();
        let arguments = json!({
            "path":path,"old_text":"旧的内容","new_text":"新的内容"
        })
        .to_string();
        let result = execute("edit_file", &arguments, None).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "标题\r\n新的内容\r\n结尾"
        );
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["replacements"], 1);
        assert_eq!(result["path"], json!(path.canonicalize().unwrap()));
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn refuses_missing_ambiguous_and_empty_matches_without_changing_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "aaaa").unwrap();
        for old in ["missing", "aaa", ""] {
            let arguments = json!({"path":path,"old_text":old,"new_text":"new"}).to_string();
            assert!(execute("edit_file", &arguments, None).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "aaaa");
        }
    }

    #[test]
    fn edits_expand_home_paths_and_can_delete_a_unique_section() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "before\nremove\nafter").unwrap();
        let arguments = json!({
            "path":"~/notes.txt","old_text":"remove\n","new_text":""
        })
        .to_string();
        execute(EDIT_FILE, &arguments, Some(directory.path())).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "before\nafter");
        assert!(execute(
            EDIT_FILE,
            r#"{"path":"~/notes.txt","new_text":"new"}"#,
            Some(directory.path())
        )
        .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "before\nafter");
    }

    #[cfg(unix)]
    #[test]
    fn editing_preserves_file_permissions_and_rejects_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        edit_file(&path, "old", "new").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let link = directory.path().join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(edit_file(&link, "new", "replaced").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "new");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn editing_preserves_extended_attributes_acl_and_ownership() {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        assert!(std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.deskmon.test", "preserve-me"])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let before = fs::metadata(&path).unwrap();
        edit_file(&path, "old", "new").unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!((before.uid(), before.gid()), (after.uid(), after.gid()));
        let output = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.deskmon.test"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "preserve-me"
        );
        let acl = std::process::Command::new("/bin/ls")
            .arg("-le")
            .arg(&path)
            .output()
            .unwrap();
        assert!(String::from_utf8(acl.stdout)
            .unwrap()
            .contains("everyone allow read"));
    }

    #[test]
    fn rejects_output_exceeding_the_file_limit_without_leaving_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        let replacement = "x".repeat(MAX_FILE_BYTES as usize + 1);
        assert!(edit_file(&path, "old", &replacement).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn rejects_a_relative_or_missing_path() {
        assert_eq!(
            execute(READ_FILE, r#"{"path":"notes.txt"}"#, None).unwrap_err(),
            USER_PATH_REQUIRED
        );
        assert_eq!(
            execute(READ_FILE, "{}", None).unwrap_err(),
            USER_PATH_REQUIRED
        );
    }

    #[test]
    fn rejects_an_oversized_file_and_non_utf8_content() {
        assert_eq!(MAX_FILE_BYTES, 8 * 1024 * 1024);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, vec![b'a'; MAX_FILE_BYTES as usize]).unwrap();
        assert_eq!(read_file(&path).unwrap().len() as u64, MAX_FILE_BYTES);
        fs::write(&path, vec![b'a'; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(read_file(&path).unwrap_err().contains("8 MiB"));
        fs::write(&path, [0xff]).unwrap();
        assert!(read_file(&path).unwrap_err().contains("UTF-8"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_missing_path_and_a_symbolic_link() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let other = directory.path().join("other.txt");
        fs::write(&other, "链接指向的正文").unwrap();
        assert_eq!(read_file(&path).unwrap_err(), UNAVAILABLE);
        std::os::unix::fs::symlink(other, &path).unwrap();
        assert_eq!(read_file(&path).unwrap_err(), REGULAR_FILE_REQUIRED);
    }

    #[test]
    fn reads_the_latest_file_after_an_atomic_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let replacement = directory.path().join("saving.txt");
        fs::write(&path, "旧正文").unwrap();
        fs::write(&replacement, "新正文").unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(read_file(&path).unwrap(), "新正文");
    }
}
