use rustix::fs::{self as fd, Dir, FileType, Mode, OFlags, CWD};
use serde::{Deserialize, Serialize};
use std::{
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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Preferences {
    pub(super) root: Option<CollectionRoot>,
    pub(super) enabled_by_default: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            root: None,
            enabled_by_default: true,
        }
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
        mut visit: impl FnMut(&Path, Candidate<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut dir = self.open().map_err(scan_error)?;
        if scope.as_os_str().is_empty() {
            return visit_tree(&dir, scope, cancel, &supports, &mut visit);
        }

        let mut components = scope.components().peekable();
        while let Some(Component::Normal(name)) = components.next() {
            if components.peek().is_none() {
                return visit_entry(&dir, Path::new(name), scope, cancel, &supports, &mut visit);
            }
            match fd::openat(&dir, name, DIRECTORY, Mode::empty()) {
                Ok(child) => dir = File::from(child),
                Err(error) if absent(error) => return Ok(()),
                Err(error) => return Err(scan_error(error)),
            }
        }
        Err("无效的资料相对路径".into())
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

fn visit_tree(
    dir: &File,
    relative: &Path,
    cancel: &CancellationToken,
    supports: &impl Fn(&Path) -> bool,
    visit: &mut impl FnMut(&Path, Candidate<'_>) -> Result<(), String>,
) -> Result<(), String> {
    for entry in Dir::read_from(dir).map_err(scan_error)? {
        let entry = entry.map_err(scan_error)?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if matches!(name, "." | "..") {
            continue;
        }
        visit_entry(
            dir,
            Path::new(name),
            &relative.join(name),
            cancel,
            supports,
            visit,
        )?;
    }
    Ok(())
}

fn visit_entry(
    dir: &File,
    name: &Path,
    relative: &Path,
    cancel: &CancellationToken,
    supports: &impl Fn(&Path) -> bool,
    visit: &mut impl FnMut(&Path, Candidate<'_>) -> Result<(), String>,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("资料集索引更新已取消".into());
    }
    let stat = match fd::statat(dir, name, fd::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(error) if absent(error) => return Ok(()),
        Err(error) => return Err(scan_error(error)),
    };
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => match fd::openat(dir, name, DIRECTORY, Mode::empty()) {
            Ok(child) => visit_tree(&File::from(child), relative, cancel, supports, visit),
            Err(error) if absent(error) => Ok(()),
            Err(error) => Err(scan_error(error)),
        },
        FileType::RegularFile if supports(relative) => visit(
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
