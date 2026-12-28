#[cfg(test)]
use super::super::execution::cancel as cancel_execution;
use super::super::execution::with_commit as with_file_commit;
use super::super::{
    approval::ApprovalPreview,
    permissions::{FileAccess, PermissionRequest, PermissionRequirement},
};
use super::paths::resolve_path;
use super::{ExecutionContext, PreparedOperation, Tool, ToolFuture};
use crate::model::{ToolCall, ToolDefinition};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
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
const EDIT_ARGUMENTS_REQUIRED: &str =
    "edit_file 需要非空 old_text、new_text，以及 path 或正整数 attachment（两者只能提供一个）";
const WRITE_FAILED: &str = "无法保存文件，请检查文件和所在目录的权限以及可用空间";
const FILE_CHANGED: &str = "文件内容已变化，请重新读取后再修改";
static EDIT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentRead {
    attachment: usize,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReadTarget {
    Path(ReadFileArguments),
    Attachment(AttachmentRead),
}

pub(in crate::assistant) fn attachment_read(
    call: &ToolCall,
) -> Result<Option<usize>, &'static str> {
    if call.name != READ_FILE {
        return Ok(None);
    }
    match serde_json::from_str::<ReadTarget>(&call.arguments)
        .map_err(|_| "read_file 需要 path 或正整数 attachment，两者只能提供一个")?
    {
        ReadTarget::Path(arguments) if !arguments.path.is_empty() => Ok(None),
        ReadTarget::Path(_) => Err(USER_PATH_REQUIRED),
        ReadTarget::Attachment(read) if read.attachment > 0 => Ok(Some(read.attachment)),
        ReadTarget::Attachment(_) => Err("attachment 必须是本轮文本附件的正整数编号"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathEditArguments {
    path: String,
    old_text: String,
    new_text: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::assistant) struct AttachmentEdit {
    pub(in crate::assistant) attachment: usize,
    pub(in crate::assistant) old_text: String,
    pub(in crate::assistant) new_text: String,
}

impl AttachmentEdit {
    pub(in crate::assistant) fn preview(&self) -> ApprovalPreview {
        replacement_preview(&self.old_text, &self.new_text)
    }

    pub(in crate::assistant) fn permission(
        &self,
        path: PathBuf,
        invocation_id: &str,
    ) -> PermissionRequest {
        PermissionRequest {
            invocation_id: invocation_id.into(),
            tool_name: EDIT_FILE.into(),
            requirement: PermissionRequirement::File {
                path,
                access: FileAccess::Write,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EditFileArguments {
    Path(PathEditArguments),
    Attachment(AttachmentEdit),
}

fn parse_edit_arguments(arguments: &str) -> Result<EditFileArguments, &'static str> {
    if !arguments.trim_start().starts_with('{') {
        return Err(EDIT_ARGUMENTS_REQUIRED);
    }
    let arguments = serde_json::from_str::<EditFileArguments>(arguments)
        .map_err(|_| EDIT_ARGUMENTS_REQUIRED)?;
    let old_text = match &arguments {
        EditFileArguments::Path(edit) => &edit.old_text,
        EditFileArguments::Attachment(edit) if edit.attachment > 0 => &edit.old_text,
        EditFileArguments::Attachment(_) => return Err(EDIT_ARGUMENTS_REQUIRED),
    };
    if old_text.is_empty() {
        return Err("old_text 必须非空");
    }
    Ok(arguments)
}

pub(in crate::assistant) fn attachment_edit(
    call: &ToolCall,
) -> Result<Option<AttachmentEdit>, &'static str> {
    if call.name != EDIT_FILE {
        return Ok(None);
    }
    match parse_edit_arguments(&call.arguments)? {
        EditFileArguments::Path(_) => Ok(None),
        EditFileArguments::Attachment(edit) => Ok(Some(edit)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchFileArguments {
    path: String,
    query: String,
    max_results: Option<usize>,
}

fn definitions() -> [ToolDefinition; 3] {
    [
        ToolDefinition {
            name: READ_FILE,
            description: "读取 UTF-8 文本。当前用户消息的附件正文已随消息完整提供，可以直接回答。需要再次查看同一正文时使用 attachment 编号，无需路径或再次授权。其他本地文件使用 path（绝对路径或 ~/ 路径），Deskmon 会检查读取权限，单文件不超过 8 MiB。用户拒绝后按其决定继续。",
            parameters: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"附件以外的本地文件绝对路径或 ~/ 路径，执行前由 Deskmon 确认授权。"},
                    "attachment":{"type":"integer","minimum":1,"description":"当前用户消息中的文本附件编号，返回本次发送已读取的完整正文。"}
                },
                "oneOf":[{"required":["path"]},{"required":["attachment"]}],
                "additionalProperties":false
            }),
        },
        edit_definition(false),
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

fn edit_definition(attachment_only: bool) -> ToolDefinition {
    let mut parameters = json!({
        "type":"object",
        "properties":{
            "attachment":{"type":"integer","minimum":1,"description":"本条用户消息中的文本附件编号，从 1 开始。"},
            "old_text":{"type":"string","minLength":1,"description":"文件中要被替换的完整原文，必须非空且唯一匹配。"},
            "new_text":{"type":"string","description":"替换后的完整文本，可为空字符串。"}
        },
        "required":["old_text","new_text"],
        "additionalProperties":false
    });
    let description = if attachment_only {
        parameters["required"] = json!(["attachment", "old_text", "new_text"]);
        "根据刚重新读取的正文，为同一个文本附件重新生成一次精确替换。old_text 必须在最新正文中唯一匹配，new_text 可以为空字符串以删除该段。"
    } else {
        parameters["properties"]["path"] = json!({
            "type":"string",
            "description":"目标文件的绝对路径或 ~/ 路径，执行前由 Deskmon 确认授权。"
        });
        parameters["oneOf"] = json!([{"required":["attachment"]}, {"required":["path"]}]);
        "按用户要求修改已有的本地 UTF-8 文本文件。修改本条用户消息中的文本附件时提供附件编号 attachment，否则提供 path。根据文件原文将唯一匹配的 old_text 精确替换为 new_text。old_text 应包含足够上下文，new_text 可以为空字符串以删除该段。Deskmon 会检查写入权限并按设置请求用户确认，用户拒绝后按其决定继续。"
    };
    ToolDefinition {
        name: EDIT_FILE,
        description,
        parameters,
    }
}

pub(in crate::assistant) fn attachment_edit_definition() -> ToolDefinition {
    edit_definition(true)
}

struct PreparedFile {
    path: PathBuf,
    version: FileVersion,
    action: PreparedAction,
}

// Metadata only: preparing an approval must never open or read the file body.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileVersion {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}
impl FileVersion {
    fn from_metadata(metadata: &Metadata) -> Result<Self, &'static str> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            length: metadata.len(),
            modified: metadata.modified().map_err(|_| UNAVAILABLE)?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
    fn at(path: &Path) -> Result<Self, &'static str> {
        let metadata = fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?;
        if !metadata.is_file() {
            return Err(REGULAR_FILE_REQUIRED);
        }
        Self::from_metadata(&metadata)
    }
    fn verify(&self, file: &File) -> Result<(), &'static str> {
        if !self.matches_file(file)? {
            return Err("审批后的文件内容已变化，请重新读取后重试");
        }
        Ok(())
    }
    fn matches_file(&self, file: &File) -> Result<bool, &'static str> {
        Ok(*self == Self::from_metadata(&file.metadata().map_err(|_| UNAVAILABLE)?)?)
    }
}

#[derive(Clone)]
pub(in crate::assistant) struct TextSnapshot {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    version: FileVersion,
}

pub(in crate::assistant) fn read_attachment_text(
    path: &Path,
) -> Result<TextSnapshot, &'static str> {
    let (canonical_path, version) = canonical_file_version(path)?;
    let file = open_regular_file(&canonical_path, false)?;
    version.verify(&file)?;
    let text = read_text(&file);
    if !version.matches_file(&file)?
        || version != FileVersion::at(&canonical_path)?
        || version != FileVersion::at(path)?
        || path.canonicalize().map_err(|_| UNAVAILABLE)? != canonical_path
    {
        return Err(FILE_CHANGED);
    }
    Ok(TextSnapshot {
        path: canonical_path,
        text: text?,
        version,
    })
}

fn canonical_file_version(path: &Path) -> Result<(PathBuf, FileVersion), &'static str> {
    let version = FileVersion::at(path)?;
    let canonical_path = path.canonicalize().map_err(|_| UNAVAILABLE)?;
    if version != FileVersion::at(&canonical_path)? || version != FileVersion::at(path)? {
        return Err(FILE_CHANGED);
    }
    Ok((canonical_path, version))
}

enum PreparedAction {
    Read,
    Search { query: String, max_results: usize },
    Edit { old_text: String, new_text: String },
}

impl PreparedFile {
    fn required_access(&self) -> FileAccess {
        match self.action {
            PreparedAction::Read | PreparedAction::Search { .. } => FileAccess::Read,
            PreparedAction::Edit { .. } => FileAccess::Write,
        }
    }

    fn approval_preview(&self) -> ApprovalPreview {
        match &self.action {
            PreparedAction::Edit { old_text, new_text } => replacement_preview(old_text, new_text),
            _ => ApprovalPreview::None,
        }
    }

    fn execute_file(
        self,
        cancel: &CancellationToken,
        permission_cancel: &CancellationToken,
    ) -> Result<String, &'static str> {
        if cancel.is_cancelled() || permission_cancel.is_cancelled() {
            return Err("工具执行已取消");
        }
        let file = open_regular_file(&self.path, false)?;
        self.version.verify(&file)?;
        match self.action {
            PreparedAction::Read => read_text(&file),
            PreparedAction::Search { query, max_results } => {
                search_text(&read_text(&file)?, &query, max_results)
            }
            PreparedAction::Edit { old_text, new_text } => edit_file_checked(
                &self.path,
                &old_text,
                &new_text,
                EditBaseline::Path(Some(&self.version)),
                cancel,
                permission_cancel,
            )
            .map_err(AttachmentEditError::message),
        }
    }
}

fn replacement_preview(old_text: &str, new_text: &str) -> ApprovalPreview {
    ApprovalPreview::TextReplacement {
        old_text: old_text.into(),
        new_text: new_text.into(),
    }
}

#[derive(Clone, Copy)]
enum FileToolKind {
    Read,
    Edit,
    Search,
}
struct FileTool {
    definition: ToolDefinition,
    kind: FileToolKind,
    home_directory: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
}
fn file_tools() -> [FileTool; 3] {
    file_tools_with_home(Arc::new(dirs::home_dir))
}
fn file_tools_with_home(
    home_directory: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
) -> [FileTool; 3] {
    let [read, edit, search] = definitions();
    [
        FileTool {
            definition: read,
            kind: FileToolKind::Read,
            home_directory: home_directory.clone(),
        },
        FileTool {
            definition: edit,
            kind: FileToolKind::Edit,
            home_directory: home_directory.clone(),
        },
        FileTool {
            definition: search,
            kind: FileToolKind::Search,
            home_directory,
        },
    ]
}
pub(super) fn tools() -> Vec<Box<dyn Tool<PermissionRequirement>>> {
    file_tools()
        .into_iter()
        .map(|tool| Box::new(tool) as Box<dyn Tool<PermissionRequirement>>)
        .collect()
}
impl Tool<PermissionRequirement> for FileTool {
    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }
    fn prepare(
        &self,
        arguments: &str,
    ) -> Result<Box<dyn PreparedOperation<PermissionRequirement>>, String> {
        Ok(Box::new(self.prepare_file(arguments)?))
    }
}
impl PreparedOperation<PermissionRequirement> for PreparedFile {
    fn permission_requirement(&self) -> PermissionRequirement {
        PermissionRequirement::File {
            path: self.path.clone(),
            access: self.required_access(),
        }
    }
    fn preview(&self) -> ApprovalPreview {
        self.approval_preview()
    }
    fn execute(self: Box<Self>, context: ExecutionContext) -> ToolFuture {
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                self.execute_file(&context.cancel, &context.permission_cancel)
            })
            .await
            .map_err(|_| "无法执行文件工具")?
            .map(Into::into)
            .map_err(str::to_owned)
        })
    }
}
#[cfg(test)]
fn prepare(
    name: &str,
    arguments: &str,
    home_directory: Option<&Path>,
) -> Result<PreparedFile, &'static str> {
    let home_directory = home_directory.map(Path::to_path_buf);
    let tool = file_tools_with_home(Arc::new(move || home_directory.clone()))
        .into_iter()
        .find(|tool| tool.definition.name == name)
        .ok_or("此工具未注册")?;
    tool.prepare_file(arguments)
}
#[cfg(test)]
pub(super) fn execute(
    name: &str,
    arguments: &str,
    home_directory: Option<&Path>,
) -> Result<String, &'static str> {
    let cancel = CancellationToken::new();
    prepare(name, arguments, home_directory)?.execute_file(&cancel, &cancel)
}

#[cfg(test)]
pub(super) fn execute_default(name: &str, arguments: &str) -> Result<String, &'static str> {
    let cancel = CancellationToken::new();
    execute_sample(name, arguments, &cancel)
}

pub(super) fn execute_sample(
    name: &str,
    arguments: &str,
    cancel: &CancellationToken,
) -> Result<String, &'static str> {
    let tool = file_tools()
        .into_iter()
        .find(|tool| tool.definition.name == name)
        .ok_or("此工具未注册")?;
    tool.prepare_file(arguments)?.execute_file(cancel, cancel)
}

impl FileTool {
    fn prepare_file(&self, arguments: &str) -> Result<PreparedFile, &'static str> {
        let (raw_path, action) = match self.kind {
            FileToolKind::Read => {
                let arguments = serde_json::from_str::<ReadFileArguments>(arguments)
                    .map_err(|_| USER_PATH_REQUIRED)?;
                (arguments.path, PreparedAction::Read)
            }
            FileToolKind::Edit => {
                let EditFileArguments::Path(arguments) = parse_edit_arguments(arguments)? else {
                    return Err("attachment 只能用于本条用户消息中的文本附件");
                };
                (
                    arguments.path,
                    PreparedAction::Edit {
                        old_text: arguments.old_text,
                        new_text: arguments.new_text,
                    },
                )
            }
            FileToolKind::Search => {
                let arguments = serde_json::from_str::<SearchFileArguments>(arguments)
                    .map_err(|_| SEARCH_ARGUMENTS_REQUIRED)?;
                let max_results = arguments.max_results.unwrap_or(DEFAULT_SEARCH_RESULTS);
                validate_search(&arguments.query, max_results)?;
                (
                    arguments.path,
                    PreparedAction::Search {
                        query: arguments.query,
                        max_results,
                    },
                )
            }
        };
        let home = if raw_path.starts_with("~/") {
            (self.home_directory)()
        } else {
            None
        };
        let resolved = resolve_path(&raw_path, home.as_deref())?;
        let (path, version) = canonical_file_version(&resolved)?;
        Ok(PreparedFile {
            path,
            version,
            action,
        })
    }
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
    edit_file_checked(
        path,
        old_text,
        new_text,
        EditBaseline::Path(None),
        &cancel,
        &cancel,
    )
    .map_err(AttachmentEditError::message)
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::assistant) enum AttachmentEditError {
    Conflict,
    Other(&'static str),
}

impl AttachmentEditError {
    fn message(self) -> &'static str {
        match self {
            Self::Conflict => FILE_CHANGED,
            Self::Other(message) => message,
        }
    }
}

impl From<&'static str> for AttachmentEditError {
    fn from(message: &'static str) -> Self {
        Self::Other(message)
    }
}

pub(in crate::assistant) fn try_edit_attachment(
    snapshot: &TextSnapshot,
    edit: &AttachmentEdit,
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
) -> Result<String, AttachmentEditError> {
    edit_file_checked(
        &snapshot.path,
        &edit.old_text,
        &edit.new_text,
        EditBaseline::Attachment(snapshot),
        cancel,
        permission_cancel,
    )
}

pub(in crate::assistant) fn can_apply_attachment_edit(
    snapshot: &TextSnapshot,
    edit: &AttachmentEdit,
) -> bool {
    exact_replacement_start(&snapshot.text, &edit.old_text, &edit.new_text).is_ok()
}

fn exact_replacement_start(
    content: &str,
    old_text: &str,
    new_text: &str,
) -> Result<usize, &'static str> {
    let first = old_text
        .chars()
        .next()
        .ok_or("old_text 必须非空，请先读取文件并提供要替换的原文")?;
    let start = content
        .find(old_text)
        .ok_or("原文未找到，请重新读取文件后再修改")?;
    let next = start + first.len_utf8();
    if content[next..].contains(old_text) {
        return Err("原文匹配了多处，请提供更多上下文以定位唯一位置");
    }
    let output_len = content.len() - old_text.len() + new_text.len();
    if output_len as u64 > MAX_FILE_BYTES {
        return Err("修改后的文件超过 8 MiB，请缩小修改内容");
    }
    Ok(start)
}

enum EditBaseline<'a> {
    Path(Option<&'a FileVersion>),
    Attachment(&'a TextSnapshot),
}

fn verify_edit_path(
    path: &Path,
    expected: &FileVersion,
    require_canonical: bool,
) -> Result<(), AttachmentEditError> {
    let path_error = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => AttachmentEditError::Conflict,
        _ => AttachmentEditError::Other(UNAVAILABLE),
    };
    let metadata = fs::symlink_metadata(path).map_err(path_error)?;
    if !metadata.is_file()
        || *expected != FileVersion::from_metadata(&metadata)?
        || (require_canonical && path.canonicalize().map_err(path_error)? != path)
    {
        return Err(AttachmentEditError::Conflict);
    }
    Ok(())
}

fn edit_file_checked(
    path: &Path,
    old_text: &str,
    new_text: &str,
    baseline: EditBaseline<'_>,
    cancel: &CancellationToken,
    permission_cancel: &CancellationToken,
) -> Result<String, AttachmentEditError> {
    let _guard = EDIT_LOCK.lock().map_err(|_| "文件修改暂不可用")?;
    if cancel.is_cancelled() || permission_cancel.is_cancelled() {
        return Err("工具执行已取消".into());
    }
    let (expected_version, expected_text) = match baseline {
        EditBaseline::Path(version) => (version, None),
        EditBaseline::Attachment(snapshot) => {
            (Some(&snapshot.version), Some(snapshot.text.as_str()))
        }
    };
    let is_attachment = expected_text.is_some();
    if let Some(version) = expected_version {
        verify_edit_path(path, version, is_attachment)?;
    }
    let parent = path
        .parent()
        .ok_or(WRITE_FAILED)?
        .canonicalize()
        .map_err(|_| WRITE_FAILED)?;
    let resolved = parent.join(path.file_name().ok_or(WRITE_FAILED)?);
    if is_attachment && resolved != path {
        return Err(AttachmentEditError::Conflict);
    }
    let path = resolved;
    let original = match open_regular_file(&path, true) {
        Ok(file) => file,
        Err(message) => {
            if let Some(version) = expected_version {
                verify_edit_path(&path, version, is_attachment)?;
            }
            return Err(message.into());
        }
    };
    let metadata = original.metadata().map_err(|_| UNAVAILABLE)?;
    let version = FileVersion::from_metadata(&metadata)?;
    if expected_version.is_some_and(|expected| *expected != version) {
        return Err(AttachmentEditError::Conflict);
    }
    let content = read_text(&original);
    if !version.matches_file(&original)? {
        return Err(AttachmentEditError::Conflict);
    }
    let content = content?;
    if expected_text.is_some_and(|expected| expected != content) {
        return Err(AttachmentEditError::Conflict);
    }
    let start = exact_replacement_start(&content, old_text, new_text)?;
    if old_text == new_text {
        with_file_commit(cancel, permission_cancel, || {
            Ok(verify_edit_path(&path, &version, is_attachment))
        })??;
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
            return Err(WRITE_FAILED.into());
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
            return Err(WRITE_FAILED.into());
        }
    }
    temporary.as_file().sync_all().map_err(|_| WRITE_FAILED)?;

    // Recheck the current target before committing the completed replacement.
    verify_edit_path(&path, &version, is_attachment)?;
    let current = match open_regular_file(&path, false) {
        Ok(file) => file,
        Err(message) => {
            verify_edit_path(&path, &version, is_attachment)?;
            return Err(message.into());
        }
    };
    if !version.matches_file(&current)? {
        return Err(AttachmentEditError::Conflict);
    }
    let current_content = read_text(&current);
    if !version.matches_file(&current)? || current_content? != content {
        return Err(AttachmentEditError::Conflict);
    }

    with_file_commit(cancel, permission_cancel, || {
        Ok(
            verify_edit_path(&path, &version, is_attachment).and_then(|()| {
                temporary.persist(&path).map_err(|_| WRITE_FAILED)?;
                Ok(())
            }),
        )
    })??;
    Ok(json!({"path":path,"changed":true,"replacements":1}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn attachment_edit_accepts_only_a_positive_attachment_number_or_a_path() {
        let call = |arguments: &str| crate::model::ToolCall {
            id: "edit_attachment".into(),
            name: EDIT_FILE.into(),
            arguments: arguments.into(),
        };
        let edit = attachment_edit(&call(
            r#"{"attachment":2,"old_text":"before","new_text":"after"}"#,
        ))
        .unwrap()
        .unwrap();
        assert_eq!(edit.attachment, 2);
        assert_eq!(edit.old_text, "before");
        assert_eq!(edit.new_text, "after");
        assert!(attachment_edit(&call(
            r#"{"path":"/notes.txt","old_text":"before","new_text":""}"#,
        ))
        .unwrap()
        .is_none());
        for args in [
            r#"{"attachment":0,"old_text":"before","new_text":"after"}"#,
            r#"{"attachment":"2","old_text":"before","new_text":"after"}"#,
            r#"{"attachment":1.5,"old_text":"before","new_text":"after"}"#,
            r#"{"attachment":2,"path":"/notes.txt","old_text":"before","new_text":"after"}"#,
            r#"{"attachment":2,"path":null,"old_text":"before","new_text":"after"}"#,
            r#"{"attachment":2,"old_text":"","new_text":"after"}"#,
            r#"{"attachment":2,"old_text":"before"}"#,
            r#"{"old_text":"before","new_text":"after"}"#,
            r#"[2,"before","after"]"#,
        ] {
            assert!(attachment_edit(&call(args)).is_err(), "{args}");
        }
    }

    #[test]
    fn attachment_edit_compares_the_sent_snapshot_and_can_apply_to_a_fresh_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "original header\nold body\n").unwrap();
        let sent = read_attachment_text(&path).unwrap();
        assert_eq!(sent.path, path.canonicalize().unwrap());
        assert_eq!(sent.text, "original header\nold body\n");
        let edit = AttachmentEdit {
            attachment: 1,
            old_text: "old body".into(),
            new_text: "new body".into(),
        };
        let token = CancellationToken::new();
        fs::write(&path, "edited header\nold body\n").unwrap();
        assert!(matches!(
            try_edit_attachment(&sent, &edit, &token, &token),
            Err(AttachmentEditError::Conflict)
        ));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "edited header\nold body\n"
        );

        let latest = read_attachment_text(&sent.path).unwrap();
        assert!(can_apply_attachment_edit(&latest, &edit));
        try_edit_attachment(&latest, &edit, &token, &token).unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "edited header\nnew body\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn attachment_edit_catches_identity_replacement_even_with_identical_contents() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let replacement = directory.path().join("replacement.txt");
        fs::write(&path, "old text").unwrap();
        let sent = read_attachment_text(&path).unwrap();
        fs::write(&replacement, "old text").unwrap();
        fs::rename(replacement, &path).unwrap();

        let token = CancellationToken::new();
        let edit = AttachmentEdit {
            attachment: 1,
            old_text: "old text".into(),
            new_text: "new text".into(),
        };
        assert!(matches!(
            try_edit_attachment(&sent, &edit, &token, &token),
            Err(AttachmentEditError::Conflict)
        ));
        assert_eq!(fs::read_to_string(path).unwrap(), "old text");
    }

    #[cfg(unix)]
    #[test]
    fn attachment_edits_and_snapshot_reads_never_follow_a_terminal_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let other = directory.path().join("other.txt");
        fs::write(&path, "old").unwrap();
        fs::write(&other, "old").unwrap();
        let sent = read_attachment_text(&path).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();

        let token = CancellationToken::new();
        let edit = AttachmentEdit {
            attachment: 1,
            old_text: "old".into(),
            new_text: "new".into(),
        };
        assert!(matches!(
            try_edit_attachment(&sent, &edit, &token, &token),
            Err(AttachmentEditError::Conflict)
        ));
        assert_eq!(
            read_attachment_text(&path).err(),
            Some(REGULAR_FILE_REQUIRED)
        );
        assert_eq!(fs::read_to_string(other).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn attachment_edit_rejects_a_redirected_parent_even_if_the_file_identity_matches() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("original");
        let redirected = directory.path().join("redirected");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&redirected).unwrap();
        let path = parent.join("notes.txt");
        let other = redirected.join("notes.txt");
        fs::write(&path, "old").unwrap();
        fs::hard_link(&path, &other).unwrap();
        let sent = read_attachment_text(&path).unwrap();
        fs::rename(&parent, directory.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(redirected, &parent).unwrap();

        let token = CancellationToken::new();
        let edit = AttachmentEdit {
            attachment: 1,
            old_text: "old".into(),
            new_text: "new".into(),
        };
        assert_eq!(FileVersion::at(&path).unwrap(), sent.version);
        assert_eq!(
            try_edit_attachment(&sent, &edit, &token, &token),
            Err(AttachmentEditError::Conflict)
        );
        assert_eq!(fs::read_to_string(other).unwrap(), "old");
    }

    #[test]
    fn file_tool_owns_home_resolution_and_only_uses_it_for_tilde_paths() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old").unwrap();
        let queried = Arc::new(AtomicUsize::new(0));
        let observed = queried.clone();
        let home = directory.path().to_path_buf();
        let tools = file_tools_with_home(Arc::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Some(home.clone())
        }));
        let tool = &tools[0];
        let absolute = tool
            .prepare_file(&json!({"path":path}).to_string())
            .unwrap();
        assert_eq!(absolute.path, path.canonicalize().unwrap());
        assert_eq!(queried.load(Ordering::SeqCst), 0);
        let relative = tool
            .prepare_file(&json!({"path":"~/notes.txt"}).to_string())
            .unwrap();
        assert_eq!(relative.path, path.canonicalize().unwrap());
        assert_eq!(queried.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn preparing_all_tools_does_not_open_or_read_the_file_body() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.bin");
        fs::write(&path, [0xff, 0xfe]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        for (name, args) in [
            (READ_FILE, json!({"path":path})),
            (SEARCH_FILE, json!({"path":path,"query":"old"})),
            (
                EDIT_FILE,
                json!({"path":path,"old_text":"old","new_text":"new"}),
            ),
        ] {
            assert!(
                prepare(name, &args.to_string(), None).is_ok(),
                "{name} touched the body before authorization"
            );
        }
    }

    #[test]
    fn invalid_text_is_only_rejected_when_an_authorized_tool_executes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.bin");
        fs::write(&path, [0xff, 0xfe]).unwrap();
        let args = json!({"path":path,"old_text":"old","new_text":"new"}).to_string();
        let prepared = prepare(EDIT_FILE, &args, None).expect("preparation must not read text");
        assert_eq!(
            prepared.preview(),
            ApprovalPreview::TextReplacement {
                old_text: "old".into(),
                new_text: "new".into()
            }
        );
        let cancel = CancellationToken::new();
        assert_eq!(
            prepared.execute_file(&cancel, &cancel).unwrap_err(),
            "文件不是 UTF-8 文本"
        );
    }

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
            cancel_execution(&cancel);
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

    #[cfg(unix)]
    #[test]
    fn approval_detects_same_size_edits_even_when_modified_time_is_restored() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old one").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let prepared = prepare(
            EDIT_FILE,
            &json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
            None,
        )
        .unwrap();
        fs::write(&path, "old two").unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        let cancel = CancellationToken::new();
        assert!(prepared
            .execute_file(&cancel, &cancel)
            .unwrap_err()
            .contains("文件内容已变化"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old two");
    }

    #[test]
    fn approved_edits_are_bound_to_the_previewed_file_contents() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        fs::write(&path, "old\nother").unwrap();
        let arguments = json!({"path":path,"old_text":"old","new_text":"new"}).to_string();
        let prepared = prepare(EDIT_FILE, &arguments, None).unwrap();
        assert_eq!(
            prepared.preview(),
            ApprovalPreview::TextReplacement {
                old_text: "old".into(),
                new_text: "new".into()
            }
        );
        fs::write(&path, "old\nchanged outside the preview").unwrap();
        let cancel = CancellationToken::new();
        assert!(prepared
            .execute_file(&cancel, &cancel)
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
        assert!(prepared.execute_file(&cancel, &revoked).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        let read = prepare(READ_FILE, &json!({"path":path}).to_string(), None).unwrap();
        let next = directory.path().join("next.txt");
        fs::write(&next, "replacement").unwrap();
        fs::rename(next, &path).unwrap();
        assert!(read.execute_file(&cancel, &cancel).is_err());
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
