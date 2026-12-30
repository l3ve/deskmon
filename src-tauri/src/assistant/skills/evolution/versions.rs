use super::super::{inspect_directory, parse_document, SKILL_FILE};
use rustix::{
    fs::{self as fd, AtFlags, Mode, OFlags, CWD},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const MAX_FILE: usize = 256 * 1024;
const MAX_CHANGED_FILES: usize = 24;
const HISTORY_LIMIT: usize = 3;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Bundle(pub(super) BTreeMap<String, Option<Vec<u8>>>);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Version {
    pub(super) id: String,
    pub(super) at: i64,
    pub(super) reason: String,
    pub(super) bundle: Bundle,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct FileChange {
    pub(super) path: String,
    pub(super) content: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct PendingWrite {
    pub(super) source: PathBuf,
    pub(super) previous: Bundle,
    pub(super) next: Version,
    pub(super) past: Vec<Version>,
    pub(super) candidate_id: Option<String>,
}

impl Version {
    pub(super) fn new(bundle: Bundle, reason: String) -> Self {
        Self {
            id: format!("{:032x}", rand::random::<u128>()),
            at: chrono::Utc::now().timestamp(),
            reason,
            bundle,
        }
    }
}

impl Bundle {
    pub(super) fn manifest(&self) -> Result<&str, String> {
        self.0
            .get(SKILL_FILE)
            .and_then(Option::as_deref)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .ok_or_else(|| "Skill 版本缺少有效的 SKILL.md".into())
    }

    pub(super) fn valid(&self) -> Result<(), String> {
        parse_document(self.manifest()?.as_bytes().to_vec()).map(|_| ())
    }

    pub(super) fn baseline(
        source: &Path,
        known: Option<&Bundle>,
        paths: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        inspect_directory(source)?;
        let mut names = BTreeSet::from([SKILL_FILE.to_owned()]);
        names.extend(
            known
                .into_iter()
                .flat_map(|bundle| bundle.0.keys().cloned()),
        );
        names.extend(paths);
        if names.len() > MAX_CHANGED_FILES {
            return Err("Skill 版本涉及的配套文件过多".into());
        }
        let files = names
            .into_iter()
            .map(|name| {
                let bytes = read_file(source, &name)?;
                Ok((name, bytes))
            })
            .collect::<Result<_, String>>()?;
        let bundle = Self(files);
        bundle.valid()?;
        Ok(bundle)
    }

    pub(super) fn changed(&self, changes: Vec<FileChange>) -> Result<Self, String> {
        let mut output = self.clone();
        let mut seen = BTreeSet::new();
        for change in changes {
            checked_relative(&change.path)?;
            if !seen.insert(change.path.clone()) || !self.0.contains_key(&change.path) {
                return Err("生成的 Skill 改动含重复文件或缺少基线".into());
            }
            if change
                .content
                .as_ref()
                .is_some_and(|text| text.len() > MAX_FILE)
            {
                return Err("生成的 Skill 文件过大".into());
            }
            output
                .0
                .insert(change.path, change.content.map(String::into_bytes));
        }
        output.valid()?;
        if output == *self {
            return Err("Skill 内容没有变化".into());
        }
        Ok(output)
    }

    pub(super) fn proposal_inputs(&self) -> BTreeMap<&str, Option<&str>> {
        self.0
            .iter()
            .map(|(path, value)| {
                (
                    path.as_str(),
                    value
                        .as_deref()
                        .and_then(|bytes| std::str::from_utf8(bytes).ok()),
                )
            })
            .collect()
    }

    pub(super) fn changes_from(&self, before: &Self) -> Vec<Diff> {
        self.0
            .keys()
            .chain(before.0.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|path| {
                let previous = before.0.get(path).and_then(Option::as_deref);
                let after = self.0.get(path).and_then(Option::as_deref);
                (previous != after).then(|| Diff {
                    path: path.clone(),
                    before: preview(previous),
                    after: preview(after),
                })
            })
            .collect()
    }

    pub(super) fn matches(&self, source: &Path) -> Result<bool, String> {
        inspect_directory(source)?;
        for (name, expected) in &self.0 {
            if read_file(source, name)? != *expected {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn install(&self, source: &Path, previous: &Bundle) -> Result<(), String> {
        self.valid()?;
        if !previous.matches(source)? {
            return Err("Skill 源文件已修改，请重新查看改动".into());
        }
        // Write the manifest last so new load requests see the new instructions after assets.
        let mut completed = Vec::new();
        for (name, next) in self
            .0
            .iter()
            .filter(|(name, _)| name.as_str() != SKILL_FILE)
            .chain(self.0.get_key_value(SKILL_FILE))
        {
            let before = previous.0.get(name).and_then(Option::as_deref);
            if before == next.as_deref() {
                continue;
            }
            let outcome = read_file(source, name).and_then(|current| {
                if current.as_deref() != before {
                    return Err("Skill 文件在发布时发生变化".into());
                }
                write_file(source, name, next.as_deref())
            });
            if let Err(error) = outcome {
                for (name, before, installed) in completed.into_iter().rev() {
                    if read_file(source, name)?.as_deref() == installed {
                        write_file(source, name, before)?;
                    }
                }
                return Err(error);
            }
            completed.push((name.as_str(), before, next.as_deref()));
        }
        Ok(())
    }

    pub(super) fn restore_interrupted(&self, source: &Path, staged: &Bundle) -> Result<(), String> {
        let mut actual = BTreeMap::new();
        for (path, before) in &self.0 {
            let live = read_file(source, path)?;
            if live != *before && staged.0.get(path) != Some(&live) {
                return Err("Skill 在恢复期间被外部修改，请检查源目录".into());
            }
            actual.insert(path.clone(), live);
        }
        self.install(source, &Self(actual))
    }
}

#[derive(Serialize)]
pub(super) struct Diff {
    path: String,
    before: Option<String>,
    after: Option<String>,
}

fn preview(content: Option<&[u8]>) -> Option<String> {
    content.map(|bytes| {
        std::str::from_utf8(bytes)
            .unwrap_or("二进制文件")
            .to_owned()
    })
}

pub(super) fn revision(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn preceding(
    current: &Version,
    previous: &[Version],
    target_id: &str,
    baseline: &Bundle,
) -> Vec<Version> {
    let mut versions = Vec::new();
    for version in std::iter::once(current).chain(previous) {
        if version.id == target_id || versions.iter().any(|item: &Version| item.id == version.id) {
            continue;
        }
        let mut version = version.clone();
        for (path, bytes) in &baseline.0 {
            version
                .bundle
                .0
                .entry(path.clone())
                .or_insert_with(|| bytes.clone());
        }
        versions.push(version);
        if versions.len() == HISTORY_LIMIT {
            break;
        }
    }
    versions
}

fn checked_relative(name: &str) -> Result<&Path, String> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\\')
        || name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("Skill 配套文件必须是源目录内的普通相对路径".into());
    }
    Ok(path)
}

// Open each component relative to the authorized directory, refusing links at
// every step. A concurrent path replacement cannot redirect the final write.
fn parent(source: &Path, name: &str, create: bool) -> Result<Option<(File, OsString)>, String> {
    inspect_directory(source)?;
    let path = checked_relative(name)?;
    if name.eq_ignore_ascii_case(SKILL_FILE) && name != SKILL_FILE {
        return Err("Skill 正文文件名必须是 SKILL.md".into());
    }
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut opened = File::from(
        fd::openat(CWD, source, directory_flags, Mode::empty())
            .map_err(|_| "无法打开已登记的 Skill 源目录")?,
    );
    for component in path.parent().ok_or("Skill 配套文件路径无效")?.components() {
        let next = component.as_os_str();
        let child = match fd::openat(&opened, next, directory_flags, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match fd::mkdirat(&opened, next, Mode::from_bits_truncate(0o755)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    _ => return Err("无法创建 Skill 配套目录".into()),
                }
                fd::openat(&opened, next, directory_flags, Mode::empty())
            }
            Err(Errno::NOENT) => return Ok(None),
            result => result,
        };
        opened = File::from(child.map_err(|_| "Skill 配套目录已替换或不可用")?);
    }
    Ok(Some((
        opened,
        path.file_name().ok_or("Skill 文件名无效")?.to_owned(),
    )))
}

fn open_regular(directory: &File, name: &std::ffi::OsStr) -> Result<Option<File>, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match fd::openat(directory, name, flags, Mode::empty()) {
        Ok(file) => File::from(file),
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err("Skill 文件已替换或不可读".into()),
    };
    if !file
        .metadata()
        .map_err(|_| "无法检查 Skill 文件")?
        .is_file()
    {
        return Err("Skill 配套文件需要是普通文件".into());
    }
    Ok(Some(file))
}

fn read_file(source: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    let Some((directory, name)) = parent(source, name, false)? else {
        return Ok(None);
    };
    let Some(file) = open_regular(&directory, &name)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取 Skill 文件")?;
    if bytes.len() > MAX_FILE {
        return Err("Skill 文件过大，无法保存版本".into());
    }
    Ok(Some(bytes))
}

fn write_file(source: &Path, name: &str, value: Option<&[u8]>) -> Result<(), String> {
    let Some((directory, name)) = parent(source, name, value.is_some())? else {
        return Ok(());
    };
    let original = open_regular(&directory, &name)?;
    let Some(bytes) = value else {
        return match fd::unlinkat(&directory, &name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(_) => Err("无法移除 Skill 配套文件".into()),
        };
    };
    let permissions = original
        .map(|file| file.metadata().map(|meta| meta.permissions()))
        .transpose()
        .map_err(|_| "无法检查 Skill 文件权限")?;
    let temporary = format!(".deskmon-{:032x}.tmp", rand::random::<u128>());
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = File::from(
        fd::openat(
            &directory,
            temporary.as_str(),
            flags,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(|_| "无法准备 Skill 文件变更")?,
    );
    let result = (|| -> Result<(), String> {
        file.write_all(bytes).map_err(|_| "无法写入 Skill 文件")?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)
                .map_err(|_| "无法保留 Skill 文件权限")?;
        }
        file.sync_all().map_err(|_| "无法保存 Skill 文件")?;
        fd::renameat(&directory, temporary.as_str(), &directory, &name)
            .map_err(|_| "无法发布 Skill 文件")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fd::unlinkat(&directory, temporary.as_str(), AtFlags::empty());
    }
    result
}
