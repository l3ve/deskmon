pub(crate) mod desktop;
pub(super) mod evolution;
#[cfg(test)]
mod tests;
mod turn;

pub(super) use turn::{TurnSkills, LOAD_SKILL};

use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

const SKILL_FILE: &str = "SKILL.md";
const MAX_SKILL_BYTES: usize = 256 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct SkillRegistry(Vec<Registration>);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Registration {
    id: String,
    path: PathBuf,
    enabled: bool,
    #[serde(skip)]
    validation: Arc<Mutex<Option<MetadataValidation>>>,
}

struct SkillImport {
    path: PathBuf,
    validation: MetadataValidation,
}

#[derive(Debug)]
struct MetadataValidation {
    version: FileVersion,
    result: Result<Metadata, String>,
}

#[derive(Debug, PartialEq, Eq)]
struct FileVersion {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

struct Manifest {
    file: File,
    path: PathBuf,
    version: FileVersion,
}

#[derive(Serialize)]
pub(crate) struct SkillEntry {
    id: String,
    name: String,
    description: String,
    path: PathBuf,
    enabled: bool,
    unavailable: Option<String>,
    evolution: evolution::SkillEvolution,
}

#[derive(Clone, Debug, Deserialize)]
struct Metadata {
    name: String,
    description: String,
}

#[derive(Serialize)]
struct LoadedSkill {
    id: String,
    path: PathBuf,
    name: String,
    instructions: String,
    #[serde(skip)]
    revision: String,
}

impl SkillRegistry {
    fn inspect_import(path: &Path) -> Result<SkillImport, String> {
        let path = path.canonicalize().map_err(|_| "找不到所选 Skill 文件夹")?;
        let manifest = open_manifest(&path)?;
        let (metadata, _) = parse_document(manifest.read_bytes()?)?;
        Ok(SkillImport {
            path,
            validation: MetadataValidation {
                version: manifest.version,
                result: Ok(metadata),
            },
        })
    }

    fn register(&mut self, import: SkillImport) -> String {
        if let Some(entry) = self.0.iter().find(|entry| entry.path == import.path) {
            return entry.id.clone();
        }
        let id = loop {
            let id = format!("{:032x}", rand::random::<u128>());
            if !self.0.iter().any(|entry| entry.id == id) {
                break id;
            }
        };
        self.0.push(Registration {
            id: id.clone(),
            path: import.path,
            enabled: true,
            validation: Arc::new(Mutex::new(Some(import.validation))),
        });
        id
    }

    fn list(&self) -> Vec<SkillEntry> {
        self.0
            .iter()
            .map(|entry| {
                let (name, description, unavailable) = match entry.validated_metadata() {
                    Ok(metadata) => (metadata.name, metadata.description, None),
                    Err(error) => (entry.folder_name(), String::new(), Some(error)),
                };
                SkillEntry {
                    id: entry.id.clone(),
                    name,
                    description,
                    unavailable,
                    path: entry.path.clone(),
                    enabled: entry.enabled,
                    evolution: Default::default(),
                }
            })
            .collect()
    }

    fn find(&self, id: &str) -> Result<&Registration, String> {
        self.0
            .iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| "所选 Skill 已移除，请更新引用".into())
    }

    fn active(&self, id: &str) -> Result<&Registration, String> {
        let entry = self.find(id)?;
        if !entry.enabled {
            return Err(format!("Skill「{}」已停用", entry.folder_name()));
        }
        Ok(entry)
    }

    fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let entry = self
            .0
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or("此 Skill 已移除")?;
        entry.enabled = enabled;
        Ok(())
    }

    fn remove(&mut self, id: &str) -> Result<(), String> {
        let index = self
            .0
            .iter()
            .position(|entry| entry.id == id)
            .ok_or("此 Skill 已移除")?;
        self.0.remove(index);
        Ok(())
    }

    fn load(&self, id: &str) -> Result<LoadedSkill, String> {
        let entry = self.active(id)?;
        let bytes = open_manifest(&entry.path)?.read_bytes()?;
        let revision = evolution::manifest_revision(&bytes);
        let (metadata, instructions) = parse_document(bytes)
            .map_err(|error| format!("Skill「{}」：{error}", entry.folder_name()))?;
        Ok(LoadedSkill {
            id: entry.id.clone(),
            path: entry.path.clone(),
            name: metadata.name,
            instructions,
            revision,
        })
    }
}

impl Registration {
    fn validated_metadata(&self) -> Result<Metadata, String> {
        let manifest = open_manifest(&self.path)?;
        let mut validation = self
            .validation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = validation.as_ref() {
            if cached.version == manifest.version {
                return cached.result.clone();
            }
        }

        // A stable source shares only the validation and metadata across views.
        let result = parse_document(manifest.read_bytes()?).map(|(metadata, _)| metadata);
        *validation = Some(MetadataValidation {
            version: manifest.version,
            result: result.clone(),
        });
        result
    }

    fn folder_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Skill")
            .to_owned()
    }
}

fn inspect_directory(path: &Path) -> Result<(), String> {
    if !path.is_dir() || path.canonicalize().ok().as_deref() != Some(path) {
        return Err("找不到原 Skill 文件夹，或该路径已指向其他位置".into());
    }
    if path.to_str().is_none() {
        return Err("Skill 路径含有无法识别的字符".into());
    }
    Ok(())
}

fn open_manifest(path: &Path) -> Result<Manifest, String> {
    inspect_directory(path)?;
    let path = path.join(SKILL_FILE);
    let open_error = || "无法读取根目录中的 SKILL.md，请检查文件和权限";
    let entry = path.symlink_metadata().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "根目录缺少 SKILL.md"
        } else {
            open_error()
        }
    })?;
    if !entry.is_file() {
        return Err("SKILL.md 需要是根目录中的普通文件".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&path).map_err(|_| open_error())?;
    let metadata = file.metadata().map_err(|_| open_error())?;
    if !metadata.is_file() || !opened_at(&file, &path) {
        return Err("SKILL.md 的来源已变化，请重新读取".into());
    }
    if metadata.len() > MAX_SKILL_BYTES as u64 {
        return Err("SKILL.md 超过 256 KiB，请缩短 Skill 正文".into());
    }
    Ok(Manifest {
        version: FileVersion::from_metadata(&metadata)?,
        file,
        path,
    })
}

impl FileVersion {
    fn from_metadata(metadata: &std::fs::Metadata) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        Ok(Self {
            length: metadata.len(),
            modified: metadata
                .modified()
                .map_err(|_| "无法检查 SKILL.md 的修改时间")?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

impl Manifest {
    fn read_bytes(&self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        (&self.file)
            .take((MAX_SKILL_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "无法读取根目录中的 SKILL.md，请检查文件和权限")?;
        let metadata = self
            .file
            .metadata()
            .map_err(|_| "SKILL.md 的来源已变化，请重新读取")?;
        if FileVersion::from_metadata(&metadata)? != self.version
            || !opened_at(&self.file, &self.path)
        {
            return Err("SKILL.md 的来源已变化，请重新读取".into());
        }
        if bytes.len() > MAX_SKILL_BYTES {
            return Err("SKILL.md 超过 256 KiB，请缩短 Skill 正文".into());
        }
        Ok(bytes)
    }
}

#[cfg(target_os = "macos")]
fn opened_at(file: &File, expected: &Path) -> bool {
    use std::{
        ffi::{CStr, OsStr},
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    let mut actual = [0u8; libc::MAXPATHLEN as usize];
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, actual.as_mut_ptr()) } == -1 {
        return false;
    }
    CStr::from_bytes_until_nul(&actual)
        .is_ok_and(|actual| Path::new(OsStr::from_bytes(actual.to_bytes())) == expected)
}

#[cfg(not(target_os = "macos"))]
fn opened_at(_: &File, path: &Path) -> bool {
    path.canonicalize().ok().as_deref() == Some(path)
}

fn parse_metadata(reader: &mut impl BufRead) -> Result<(Metadata, usize), String> {
    let mut line = String::new();
    let read_error = |_| "SKILL.md 需要可读取的 UTF-8 文本";
    let mut bytes = reader.read_line(&mut line).map_err(read_error)?;
    if line
        .trim_end_matches(['\r', '\n'])
        .trim_start_matches('\u{feff}')
        != "---"
    {
        return Err("SKILL.md 必须以 --- 分隔的 YAML 元数据开头".into());
    }
    let mut header = String::new();
    loop {
        line.clear();
        let size = reader.read_line(&mut line).map_err(read_error)?;
        if size == 0 {
            return Err("SKILL.md 的 YAML 元数据缺少结束分隔线 ---".into());
        }
        bytes += size;
        if bytes > MAX_METADATA_BYTES {
            return Err("SKILL.md 的 YAML 元数据超过 16 KiB".into());
        }
        if line.trim_end_matches(['\r', '\n']) == "---" {
            break;
        }
        header.push_str(&line);
    }
    let mut metadata: Metadata = serde_yaml_ng::from_str(&header)
        .map_err(|_| "SKILL.md 的 YAML 元数据中需要有效的 name 和 description")?;
    metadata.name = metadata.name.trim().to_owned();
    metadata.description = metadata.description.trim().to_owned();
    if metadata.name.is_empty() || metadata.description.is_empty() {
        return Err("SKILL.md 的 name 和 description 不能为空".into());
    }
    if metadata.name.contains(char::is_control) || metadata.name.len() > 256 {
        return Err("SKILL.md 的 name 需要是 256 字节以内的单行文字".into());
    }
    Ok((metadata, bytes))
}

fn parse_document(bytes: Vec<u8>) -> Result<(Metadata, String), String> {
    let mut contents = String::from_utf8(bytes).map_err(|_| "SKILL.md 需要可读取的 UTF-8 文本")?;
    let (metadata, header_bytes) = parse_metadata(&mut contents.as_bytes())?;
    contents.drain(..header_bytes);
    if contents.contains('\0') {
        return Err("SKILL.md 的正文必须是文本".into());
    }
    Ok((metadata, contents))
}

fn render_document(
    original: Option<&str>,
    name: Option<String>,
    description: Option<String>,
    instructions: Option<String>,
) -> Result<String, String> {
    let (header, original_body) = match original {
        Some(text) => {
            let (_, end) = parse_metadata(&mut text.as_bytes())?;
            text.split_at(end)
        }
        None => ("", ""),
    };
    let body = instructions.as_deref().unwrap_or(original_body);
    let document = if original.is_some() && name.is_none() && description.is_none() {
        format!("{header}{body}")
    } else {
        let mut values = if original.is_some() {
            let lines: Vec<_> = header
                .lines()
                .skip(1)
                .take_while(|line| *line != "---")
                .collect();
            serde_yaml_ng::from_str::<serde_yaml_ng::Mapping>(&lines.join("\n"))
                .map_err(|_| "无法读取 Skill 现有元数据")?
        } else {
            serde_yaml_ng::Mapping::new()
        };
        for (key, value) in [("name", name), ("description", description)] {
            if let Some(value) = value {
                values.insert(
                    serde_yaml_ng::Value::String(key.into()),
                    serde_yaml_ng::Value::String(value),
                );
            }
        }
        let yaml = serde_yaml_ng::to_string(&values).map_err(|_| "无法保存 Skill 元数据")?;
        format!("---\n{yaml}---\n{body}")
    };
    if document.len() > MAX_SKILL_BYTES || body.trim().is_empty() {
        return Err("生成的 Skill 正文为空或超出容量限制".into());
    }
    parse_document(document.as_bytes().to_vec())?;
    Ok(document)
}

pub(super) fn parse_instructions(bytes: Vec<u8>) -> Result<String, String> {
    parse_document(bytes).map(|(_, instructions)| instructions)
}

pub(super) fn read_optional_instructions(directory: &Path) -> Result<Option<String>, String> {
    match directory.join(SKILL_FILE).symlink_metadata() {
        Ok(_) => parse_instructions(open_manifest(directory)?.read_bytes()?).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取根目录中的 SKILL.md，请检查文件和权限".into()),
    }
}
