use super::{
    session::MAX_MESSAGE_BYTES,
    tools::{self, TextSnapshot},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_ENCODED_IMAGES: usize = 32 * 1024 * 1024;
pub(super) const IMAGE_UNSUPPORTED: &str = "当前对话模型不支持图片";
pub(super) const HISTORY_ATTACHMENT_METADATA: &str =
    "\n\n附件来源（编号仅用于这条消息，路径可用于后续文件操作）\n";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    Text,
    Image,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Attachment {
    pub(super) id: u64,
    pub(super) name: String,
    path: PathBuf,
    kind: Kind,
    sent: bool,
    unavailable: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum DraftPart {
    Text { text: String },
    Attachment { id: u64 },
    Skill { id: String },
    Archive { id: u64 },
}

impl DraftPart {
    pub(super) fn skill_ids(parts: &[Self]) -> Vec<String> {
        parts
            .iter()
            .filter_map(|part| match part {
                Self::Skill { id } => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn archive_ids(parts: &[Self]) -> impl Iterator<Item = u64> + '_ {
        parts.iter().filter_map(|part| match part {
            Self::Archive { id } => Some(*id),
            _ => None,
        })
    }
}

#[derive(Default)]
pub(super) struct Shelf {
    next_id: u64,
    attachments: Vec<Attachment>,
    screenshots: HashMap<u64, tempfile::TempPath>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct SavedShelf {
    next_id: u64,
    attachments: Vec<Attachment>,
    screenshots: Vec<u64>,
}

impl SavedShelf {
    pub(super) fn discard_unsent(&mut self) -> Vec<u64> {
        self.attachments.retain(|item| item.sent);
        let mut removed = Vec::new();
        self.screenshots.retain(|id| {
            let keep = self.attachments.iter().any(|item| item.id == *id);
            if !keep {
                removed.push(*id);
            }
            keep
        });
        removed
    }
}

pub(super) struct ScreenshotAttachment {
    file: tempfile::TempPath,
    path: PathBuf,
}

impl ScreenshotAttachment {
    pub(super) fn prepare(
        directory: &Path,
        png: &[u8],
        supports_images: bool,
    ) -> Result<Self, String> {
        if !supports_images {
            return Err(IMAGE_UNSUPPORTED.into());
        }
        if png.len() as u64 > MAX_IMAGE_BYTES {
            return Err("图片附件超过大小限制".into());
        }
        let write_error = |error| format!("无法生成截图附件：{error}");
        fs::create_dir_all(directory).map_err(write_error)?;
        let mut file = tempfile::Builder::new()
            .prefix("deskmon-attachment-")
            .suffix(".png")
            .tempfile_in(directory)
            .map_err(write_error)?;
        file.write_all(png).map_err(write_error)?;
        let (path, _) = inspect_new(file.path(), supports_images).map_err(str::to_owned)?;
        Ok(Self {
            file: file.into_temp_path(),
            path,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct AddedAttachments {
    pub(super) attachments: Vec<Attachment>,
    pub(super) errors: Vec<String>,
}

pub(super) struct DropPreflight {
    items: Vec<(PathBuf, String, Kind)>,
    errors: Vec<String>,
}

impl DropPreflight {
    pub(super) fn inspect(paths: Vec<PathBuf>, supports_images: bool) -> Self {
        let mut result = Self {
            items: Vec::new(),
            errors: Vec::new(),
        };
        for path in paths {
            let name = file_name(&path);
            match inspect_new(&path, supports_images) {
                Ok((path, kind)) => result.items.push((path, name, kind)),
                Err(error) => result.errors.push(format!("{name}：{error}")),
            }
        }
        result
    }
}

impl Shelf {
    pub(super) fn saved(&self) -> SavedShelf {
        let mut screenshots: Vec<_> = self.screenshots.keys().copied().collect();
        screenshots.sort_unstable();
        SavedShelf {
            next_id: self.next_id,
            attachments: self.attachments.clone(),
            screenshots,
        }
    }

    pub(super) fn screenshot_files(&self) -> impl Iterator<Item = (u64, PathBuf)> + '_ {
        self.screenshots
            .iter()
            .map(|(&id, path)| (id, path.to_path_buf()))
    }

    pub(super) fn restore(
        saved: SavedShelf,
        png: impl Fn(u64) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let mut shelf = Self {
            next_id: saved.next_id,
            attachments: saved.attachments,
            screenshots: HashMap::new(),
        };
        for id in saved.screenshots {
            let item = shelf
                .attachments
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or("对话截图引用已损坏")?;
            let screenshot = ScreenshotAttachment::prepare(&std::env::temp_dir(), &png(id)?, true)?;
            item.path = screenshot.path;
            shelf.screenshots.insert(id, screenshot.file);
        }
        Ok(shelf)
    }

    #[cfg(test)]
    pub(super) fn add(&mut self, paths: Vec<PathBuf>, supports_images: bool) -> AddedAttachments {
        self.accept(DropPreflight::inspect(paths, supports_images))
    }

    pub(super) fn accept(&mut self, preflight: DropPreflight) -> AddedAttachments {
        let mut result = AddedAttachments {
            attachments: Vec::new(),
            errors: preflight.errors,
        };
        for (path, name, kind) in preflight.items {
            if let Some(existing) = self.attachments.iter_mut().find(|item| item.path == path) {
                existing.name = name;
                existing.kind = kind;
                existing.unavailable = false;
                if !result.attachments.iter().any(|item| item.id == existing.id) {
                    result.attachments.push(existing.clone());
                }
                continue;
            }
            result.attachments.push(self.push(path, name, kind));
        }
        result
    }

    fn push(&mut self, path: PathBuf, name: String, kind: Kind) -> Attachment {
        self.next_id += 1;
        let item = Attachment {
            id: self.next_id,
            name,
            path,
            kind,
            sent: false,
            unavailable: false,
        };
        self.attachments.push(item.clone());
        item
    }

    pub(super) fn accept_screenshot(&mut self, screenshot: ScreenshotAttachment) -> u64 {
        let name = format!("截图 {}.png", self.next_id + 1);
        let id = self.push(screenshot.path, name, Kind::Image).id;
        self.screenshots.insert(id, screenshot.file);
        id
    }

    pub(super) fn all(&self) -> Vec<Attachment> {
        self.attachments.clone()
    }

    pub(super) fn clear(&mut self) {
        self.attachments.clear();
        self.screenshots.clear();
    }

    pub(super) fn remove(&mut self, id: u64, only_unsent: bool) {
        self.attachments
            .retain(|item| item.id != id || (only_unsent && item.sent));
        if !self.contains_id(id) {
            self.screenshots.remove(&id);
        }
    }

    pub(super) fn remove_unreferenced_screenshots(&mut self, parts: &[DraftPart]) {
        if self.screenshots.is_empty() {
            return;
        }
        self.attachments.retain(|item| {
            item.sent
                || !self.screenshots.contains_key(&item.id)
                || parts
                    .iter()
                    .any(|part| matches!(part, DraftPart::Attachment { id } if *id == item.id))
        });
        self.screenshots
            .retain(|id, _| self.attachments.iter().any(|item| item.id == *id));
    }

    pub(super) fn contains_id(&self, id: u64) -> bool {
        self.attachments.iter().any(|item| item.id == id)
    }

    pub(super) fn failure(&mut self, error: &DraftFailure) -> bool {
        let Some(id) = error.id else { return false };
        let Some(item) = self.attachments.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        if error.unavailable && item.sent {
            item.unavailable = true;
        } else if error.remove_unsent && !item.sent {
            self.remove(id, true);
            return true;
        }
        false
    }

    pub(super) fn mark_sent(&mut self, items: &[Attachment]) {
        for item in &mut self.attachments {
            if items.iter().any(|sent| sent.id == item.id) {
                item.sent = true;
                item.unavailable = false;
            }
        }
    }

    pub(super) fn contains(&self, items: &[Attachment]) -> bool {
        items.iter().all(|item| {
            self.attachments.iter().any(|current| {
                current.id == item.id && current.path == item.path && current.kind == item.kind
            })
        })
    }

    #[cfg(test)]
    pub(super) fn resolve(&self, parts: Vec<DraftPart>) -> Result<Draft, String> {
        self.resolve_references(
            parts,
            |_| Err("所选 Skill 已不可用，请更新引用".into()),
            |_| Err(super::archive::UNAVAILABLE.into()),
        )
    }

    pub(super) fn resolve_references<'a>(
        &self,
        parts: Vec<DraftPart>,
        skill_name: impl Fn(&str) -> Result<&'a str, String>,
        archive_title: impl Fn(u64) -> Result<&'a str, String>,
    ) -> Result<Draft, String> {
        let mut items = Vec::<Attachment>::new();
        let mut numbers = HashMap::new();
        let mut display = String::new();
        let mut text_bytes = 0usize;
        for part in parts {
            match part {
                DraftPart::Text { text } => {
                    text_bytes = text_bytes.saturating_add(text.len());
                    if text_bytes > MAX_MESSAGE_BYTES {
                        return Err("请缩短消息后再发送".into());
                    }
                    display.push_str(&text);
                }
                DraftPart::Attachment { id } => {
                    let number = if let Some(&number) = numbers.get(&id) {
                        number
                    } else {
                        let item = self
                            .attachments
                            .iter()
                            .find(|item| item.id == id)
                            .ok_or("有附件已移除，请更新草稿")?;
                        items.push(item.clone());
                        let number = items.len();
                        numbers.insert(id, number);
                        number
                    };
                    display.push_str(&label(number, &items[number - 1].name));
                }
                DraftPart::Skill { id } => {
                    display.push_str(&format!("[Skill：{}]", skill_name(&id)?));
                }
                DraftPart::Archive { id } => {
                    display.push_str(&format!("[对话归档：{}]", archive_title(id)?));
                }
            }
        }
        Ok(Draft {
            display: display.trim().into(),
            items,
        })
    }
}

pub(super) struct Draft {
    display: String,
    pub(super) items: Vec<Attachment>,
}

pub(super) struct DraftSize {
    pub(super) reference: String,
    pub(super) attachment_text_bytes: usize,
    pub(super) image_count: usize,
}

pub(super) struct LoadedDraft {
    pub(super) display: String,
    pub(super) reference: String,
    pub(super) prompt: String,
    pub(super) text_edits: BTreeMap<usize, TextSnapshot>,
    pub(super) images: Vec<LoadedImage>,
}

pub(super) struct LoadedImage {
    pub(super) item: Attachment,
    pub(super) label: String,
    pub(super) bytes: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct DraftFailure {
    id: Option<u64>,
    pub(super) message: String,
    unavailable: bool,
    remove_unsent: bool,
}

impl DraftFailure {
    fn global(message: impl Into<String>) -> Self {
        Self {
            id: None,
            message: message.into(),
            unavailable: false,
            remove_unsent: false,
        }
    }

    fn item(
        item: &Attachment,
        message: impl AsRef<str>,
        unavailable: bool,
        remove_unsent: bool,
    ) -> Self {
        Self {
            id: Some(item.id),
            message: format!("{}：{}", item.name, message.as_ref()),
            unavailable,
            remove_unsent,
        }
    }

    pub(super) fn image_total() -> Self {
        Self::global("图片附件总大小超过发送限制，请移除部分图片")
    }
}

impl Draft {
    fn reference(&self) -> String {
        if self.items.is_empty() {
            return self.display.clone();
        }
        let files: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                serde_json::json!({
                    "attachment": offset + 1,
                    "name": item.name,
                    "path": item.path,
                    "kind": item.kind,
                })
            })
            .collect();
        format!(
            "{}{HISTORY_ATTACHMENT_METADATA}{}",
            self.display,
            serde_json::to_string(&files).expect("attachment metadata serializes")
        )
    }

    pub(super) fn check(
        &self,
        supports_images: bool,
        text_budget: usize,
    ) -> Result<(), DraftFailure> {
        self.measure(supports_images, text_budget).map(|_| ())
    }

    pub(super) fn measure(
        &self,
        supports_images: bool,
        text_budget: usize,
    ) -> Result<DraftSize, DraftFailure> {
        let reference = self.reference();
        let mut text_size = reference.len();
        let mut image_count = 0;
        if !self.items.is_empty() && text_size > text_budget {
            return Err(DraftFailure::global(
                "本轮消息超过附件可用的上下文预算，请缩短对话",
            ));
        }
        let mut image_size = 0u64;
        for (offset, item) in self.items.iter().enumerate() {
            if item.kind == Kind::Image && !supports_images {
                return Err(DraftFailure::item(item, IMAGE_UNSUPPORTED, false, false));
            }
            let metadata = metadata(&item.path).map_err(|error| {
                let missing = error.kind() == std::io::ErrorKind::NotFound;
                let reason = if missing {
                    "找不到原文件"
                } else {
                    "无法读取原文件，请检查路径和文件权限"
                };
                DraftFailure::item(item, reason, missing, true)
            })?;
            match item.kind {
                Kind::Text => {
                    text_size = text_size
                        .saturating_add(label(offset + 1, &item.name).len() + 4)
                        .saturating_add(usize::try_from(metadata.len()).unwrap_or(usize::MAX));
                    if text_size > text_budget {
                        return Err(DraftFailure::item(
                            item,
                            "文本附件超过本轮可用的上下文预算，请减小附件或缩短对话",
                            false,
                            false,
                        ));
                    }
                }
                Kind::Image => {
                    image_count += 1;
                    if metadata.len() > MAX_IMAGE_BYTES {
                        return Err(DraftFailure::item(
                            item,
                            "图片附件过大，请换一张较小的图片",
                            false,
                            false,
                        ));
                    }
                    image_size = image_size.saturating_add(metadata.len());
                    if image_size > MAX_TOTAL_IMAGE_BYTES {
                        return Err(DraftFailure::image_total());
                    }
                }
            }
        }
        Ok(DraftSize {
            attachment_text_bytes: text_size - reference.len(),
            reference,
            image_count,
        })
    }

    pub(super) fn load(
        self,
        supports_images: bool,
        text_budget: usize,
    ) -> Result<LoadedDraft, DraftFailure> {
        self.check(supports_images, text_budget)?;
        if self.display.is_empty() {
            return Err(DraftFailure::global("请输入消息或添加附件后再发送"));
        }
        let reference = self.reference();
        let mut prompt = reference.clone();
        let mut text_edits = BTreeMap::new();
        let mut images = Vec::new();
        let mut total_image_bytes = 0usize;
        for (offset, item) in self.items.into_iter().enumerate() {
            let number = offset + 1;
            let label = label(number, &item.name);
            match item.kind {
                Kind::Text => {
                    let snapshot = tools::read_attachment_text(&item.path).map_err(|reason| {
                        let missing = !item.path.exists();
                        DraftFailure::item(
                            &item,
                            if missing {
                                "找不到原文件"
                            } else {
                                reason
                            },
                            missing,
                            true,
                        )
                    })?;
                    if snapshot.path != item.path {
                        return Err(DraftFailure::item(
                            &item,
                            "原文件路径已变化，请重新添加",
                            true,
                            true,
                        ));
                    }
                    if snapshot.text.contains('\0') {
                        return Err(DraftFailure::item(
                            &item,
                            "此文件不是支持的文本格式",
                            false,
                            true,
                        ));
                    }
                    if prompt
                        .len()
                        .saturating_add(label.len())
                        .saturating_add(snapshot.text.len())
                        .saturating_add(3)
                        > text_budget
                    {
                        return Err(DraftFailure::item(
                            &item,
                            "文本附件超过本轮可用的上下文预算，请减小附件或缩短对话",
                            false,
                            false,
                        ));
                    }
                    prompt.push_str(&format!("\n\n{label}\n{}", snapshot.text));
                    text_edits.insert(number, snapshot);
                }
                Kind::Image => {
                    let bytes = read_image(&item)?;
                    total_image_bytes = total_image_bytes.saturating_add(bytes.len());
                    if total_image_bytes as u64 > MAX_TOTAL_IMAGE_BYTES {
                        return Err(DraftFailure::image_total());
                    }
                    images.push(LoadedImage { item, label, bytes });
                }
            }
        }
        Ok(LoadedDraft {
            display: self.display,
            reference,
            prompt,
            text_edits,
            images,
        })
    }

    pub(super) fn has_attachments(&self) -> bool {
        !self.items.is_empty()
    }
}

pub(super) async fn encode_images(
    client: &crate::model::ChatClient,
    images: Vec<LoadedImage>,
) -> Result<Vec<crate::model::ChatImage>, DraftFailure> {
    let mut prepared = Vec::with_capacity(images.len());
    let mut size = 0usize;
    let count = images.len();
    for LoadedImage { item, label, bytes } in images {
        let data_url = client
            .prepare_attachment_image(bytes, count)
            .await
            .map_err(|error| DraftFailure::item(&item, error.message, false, error.invalid_file))?;
        size = size.saturating_add(data_url.len());
        if size > MAX_ENCODED_IMAGES {
            return Err(DraftFailure::image_total());
        }
        prepared.push(crate::model::ChatImage { label, data_url });
    }
    Ok(prepared)
}

fn label(number: usize, name: &str) -> String {
    format!("[附件 {number}：{name}]")
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| {
            name.to_string_lossy()
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect()
        })
        .unwrap_or_else(|| "文件".into())
}

fn inspect_new(path: &Path, supports_images: bool) -> Result<(PathBuf, Kind), &'static str> {
    if !path.is_absolute() || path.to_str().is_none() {
        return Err("请拖入有效的本地文件");
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let kind = match extension.as_str() {
        "png" | "jpg" | "jpeg" => Kind::Image,
        "pdf" | "xls" | "xlsx" | "doc" | "docx" | "ppt" | "pptx" | "gif" | "webp" | "heic"
        | "avif" | "tiff" | "tif" | "bmp" | "mp3" | "mp4" | "mov" | "zip" | "gz" | "dmg"
        | "exe" | "bin" => {
            return Err("附件仅支持 UTF-8 文本、PNG 和 JPEG 图片");
        }
        _ => Kind::Text,
    };
    if kind == Kind::Image && !supports_images {
        return Err(IMAGE_UNSUPPORTED);
    }
    if !fs::symlink_metadata(path)
        .map_err(|_| "找不到原文件")?
        .is_file()
    {
        return Err("请拖入可以读取的普通文件");
    }
    let path = path.canonicalize().map_err(|_| "找不到原文件")?;
    if path.to_str().is_none() {
        return Err("文件路径含有无法识别的字符");
    }
    metadata(&path).map_err(|_| "请拖入可以读取的普通文件")?;
    Ok((path, kind))
}

fn metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || path.canonicalize()? != path {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular attachment",
        ));
    }
    Ok(metadata)
}

fn read_image(item: &Attachment) -> Result<Vec<u8>, DraftFailure> {
    let failure = || {
        DraftFailure::item(
            item,
            "无法读取原图片，请重新添加",
            !item.path.exists(),
            true,
        )
    };
    let expected = metadata(&item.path).map_err(|_| failure())?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&item.path).map_err(|_| failure())?;
    let before = file.metadata().map_err(|_| failure())?;
    if !same_file(&expected, &before) {
        return Err(failure());
    }
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failure())?;
    let after = file.metadata().map_err(|_| failure())?;
    let current = metadata(&item.path).map_err(|_| failure())?;
    if !same_file(&before, &after) || !same_file(&before, &current) {
        return Err(failure());
    }
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(DraftFailure::item(
            item,
            "图片附件过大，请换一张较小的图片",
            false,
            false,
        ));
    }
    Ok(bytes)
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    let matches = left.is_file()
        && right.is_file()
        && left.len() == right.len()
        && left
            .modified()
            .ok()
            .zip(right.modified().ok())
            .is_some_and(|(left, right)| left == right);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches
            && left.dev() == right.dev()
            && left.ino() == right.ino()
            && left.ctime() == right.ctime()
            && left.ctime_nsec() == right.ctime_nsec()
    }
    #[cfg(not(unix))]
    matches
}
