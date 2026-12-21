use rustix::fs::{self as fd, Dir, FileType, Mode, OFlags, CWD};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

use tokio_util::sync::CancellationToken;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RetrievalMode {
    Bm25,
    Vector,
    #[default]
    Hybrid,
}

fn deserialize_retrieval_mode<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<RetrievalMode, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SavedMode {
        Mode(RetrievalMode),
        LegacyEnabled(bool),
    }

    Ok(match SavedMode::deserialize(deserializer)? {
        SavedMode::Mode(mode) => mode,
        SavedMode::LegacyEnabled(false) => RetrievalMode::Bm25,
        SavedMode::LegacyEnabled(true) => RetrievalMode::Hybrid,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Preferences {
    pub(super) root: Option<CollectionRoot>,
    pub(super) enabled_by_default: bool,
    #[serde(
        alias = "semanticEnabled",
        deserialize_with = "deserialize_retrieval_mode"
    )]
    pub(super) retrieval_mode: RetrievalMode,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            root: None,
            enabled_by_default: false,
            retrieval_mode: RetrievalMode::default(),
        }
    }
}

impl Preferences {
    pub(crate) fn enabled_by_default(&self) -> bool {
        self.enabled_by_default
    }

    pub(super) fn set_retrieval_mode(&mut self, mode: RetrievalMode) {
        self.retrieval_mode = mode;
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(in crate::assistant) struct CollectionRoot {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl CollectionRoot {
    pub(in crate::assistant) fn select(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        if path.to_str().is_none() {
            return Err(io::Error::other("目录路径不是 UTF-8"));
        }
        let stat = fd::fstat(fd::openat(CWD, &path, DIRECTORY, Mode::empty())?)?;
        Ok(Self {
            path,
            device: stat.st_dev as u64,
            inode: stat.st_ino,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn open(&self) -> io::Result<File> {
        if self.path.canonicalize()? != self.path {
            return Err(io::Error::other("授权目录的路径已变化"));
        }
        let file = File::from(fd::openat(CWD, &self.path, DIRECTORY, Mode::empty())?);
        let stat = fd::fstat(&file)?;
        if self.device != stat.st_dev as u64 || self.inode != stat.st_ino {
            return Err(io::Error::other("授权目录已被替换，请重新选择"));
        }
        Ok(file)
    }

    pub(super) fn open_path(&self, relative: &Path) -> io::Result<PathBuf> {
        let (dir, name) = self.open_parent(relative)?;
        open_regular_file(&dir, Path::new(name))?;
        Ok(self.path.join(relative))
    }

    fn open_parent<'a>(&self, relative: &'a Path) -> io::Result<(File, &'a OsStr)> {
        let mut dir = self.open()?;
        let mut components = relative.components().peekable();
        while let Some(Component::Normal(name)) = components.next() {
            if components.peek().is_none() {
                return Ok((dir, name));
            }
            dir = File::from(fd::openat(&dir, name, DIRECTORY, Mode::empty())?);
        }
        Err(io::Error::other("无效的资料相对路径"))
    }

    pub(super) fn verify_stamp(&self, relative: &Path, stamp: &str) -> Result<(), String> {
        let (dir, name) = self.open_parent(relative).map_err(scan_error)?;
        let stat = fd::statat(&dir, name, fd::AtFlags::SYMLINK_NOFOLLOW).map_err(scan_error)?;
        if fingerprint(&stat) != stamp {
            return Err("文件在读取期间已更改".into());
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        self.open()
            .map(|_| ())
            .map_err(|error| format!("资料集目录暂不可用：{error}"))
    }

    pub(super) fn visit(
        &self,
        scope: &Path,
        cancel: &CancellationToken,
        supports: impl Fn(&Path) -> bool,
        visit: impl FnMut(&Path, Candidate<'_>) -> Result<(), String>,
    ) -> Result<BTreeMap<PathBuf, String>, String> {
        let dir = self.open().map_err(scan_error)?;
        let mut scan = Scan {
            cancel,
            supports,
            visit,
            inaccessible: BTreeMap::new(),
        };
        scan.scope(dir, scope)?;
        Ok(scan.inaccessible)
    }
}

pub(super) struct Candidate<'a> {
    directory: &'a File,
    name: &'a Path,
    pub(super) stamp: String,
}

impl Candidate<'_> {
    pub(super) fn read<T>(
        self,
        parse: impl FnOnce(File) -> Result<T, String>,
    ) -> Result<Result<T, String>, String> {
        let file = match open_regular_file(self.directory, self.name) {
            Ok(file) => file,
            Err(error) => return Ok(Err(format!("无法打开：{error}"))),
        };
        let stat = fd::fstat(&file).map_err(scan_error)?;
        if fingerprint(&stat) != self.stamp {
            return Err("文件在读取期间已更改".into());
        }
        Ok(parse(file))
    }
}

struct Scan<'a, S, V> {
    cancel: &'a CancellationToken,
    supports: S,
    visit: V,
    inaccessible: BTreeMap<PathBuf, String>,
}

impl<S, V> Scan<'_, S, V>
where
    S: Fn(&Path) -> bool,
    V: FnMut(&Path, Candidate<'_>) -> Result<(), String>,
{
    fn scope(&mut self, mut dir: File, scope: &Path) -> Result<(), String> {
        if scope.as_os_str().is_empty() {
            return self.tree(&dir, scope);
        }
        let mut relative = PathBuf::new();
        let mut components = scope.components().peekable();
        while let Some(Component::Normal(name)) = components.next() {
            relative.push(name);
            if components.peek().is_none() {
                return self.entry(&dir, Path::new(name), &relative);
            }
            match fd::openat(&dir, name, DIRECTORY, Mode::empty()) {
                Ok(child) => dir = File::from(child),
                Err(error) if absent(error) => return Ok(()),
                Err(error) => return self.directory_error(&relative, error),
            }
        }
        Err("无效的资料相对路径".into())
    }

    fn tree(&mut self, dir: &File, relative: &Path) -> Result<(), String> {
        let entries = match Dir::read_from(dir) {
            Ok(entries) => entries,
            Err(error) => return self.directory_error(relative, error),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return self.directory_error(relative, error),
            };
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if !matches!(name, "." | "..") {
                self.entry(dir, Path::new(name), &relative.join(name))?;
            }
        }
        Ok(())
    }

    fn entry(&mut self, dir: &File, name: &Path, relative: &Path) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return Err("资料集索引更新已取消".into());
        }
        let stat = match fd::statat(dir, name, fd::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(error) if absent(error) => return Ok(()),
            Err(error) => {
                return self.directory_error(relative.parent().unwrap_or(Path::new("")), error)
            }
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => match fd::openat(dir, name, DIRECTORY, Mode::empty()) {
                Ok(child) => self.tree(&File::from(child), relative),
                Err(error) if absent(error) => Ok(()),
                Err(error) => self.directory_error(relative, error),
            },
            FileType::RegularFile if (self.supports)(relative) => (self.visit)(
                relative,
                Candidate {
                    directory: dir,
                    name,
                    stamp: fingerprint(&stat),
                },
            ),
            _ => Ok(()),
        }
    }

    fn directory_error(&mut self, relative: &Path, error: rustix::io::Errno) -> Result<(), String> {
        if relative.as_os_str().is_empty()
            || !matches!(error, rustix::io::Errno::ACCESS | rustix::io::Errno::PERM)
        {
            return Err(scan_error(error));
        }
        self.inaccessible
            .entry(relative.to_owned())
            .or_insert_with(|| format!("无法读取目录：{error}"));
        Ok(())
    }
}

fn absent(error: rustix::io::Errno) -> bool {
    matches!(
        error,
        rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP
    )
}

fn fingerprint(stat: &fd::Stat) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        stat.st_dev,
        stat.st_ino,
        stat.st_size,
        stat.st_mtime,
        stat.st_mtime_nsec,
        stat.st_ctime,
        stat.st_ctime_nsec,
    )
}

fn scan_error(error: impl std::fmt::Display) -> String {
    format!("无法核对资料集路径：{error}")
}

fn open_regular_file(dir: &File, name: &Path) -> io::Result<File> {
    let file = File::from(fd::openat(dir, name, FILE, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("目标已经不是普通文件"));
    }
    Ok(file)
}
