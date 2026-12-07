use rustix::fs::{self as fd, Dir, FileType, Mode, OFlags, CWD};
use serde::{Deserialize, Serialize};
use std::{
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
        let mut dir = self.open()?;
        let mut components = relative.components().peekable();
        while let Some(Component::Normal(name)) = components.next() {
            if components.peek().is_none() {
                open_regular_file(&dir, Path::new(name))?;
                return Ok(self.path.join(relative));
            }
            dir = File::from(fd::openat(&dir, name, DIRECTORY, Mode::empty())?);
        }
        Err(io::Error::other("无效的资料相对路径"))
    }

    pub(super) fn visit(
        &self,
        cancel: &CancellationToken,
        supports: impl Fn(&Path) -> bool,
        mut visit: impl FnMut(&Path, io::Result<File>) -> Result<(), String>,
    ) -> Result<(), String> {
        let dir = self.open().map_err(|error| error.to_string())?;
        visit_tree(&dir, Path::new(""), cancel, &supports, &mut visit)?;
        self.open().map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn visit_tree(
    dir: &File,
    relative: &Path,
    cancel: &CancellationToken,
    supports: &impl Fn(&Path) -> bool,
    visit: &mut impl FnMut(&Path, io::Result<File>) -> Result<(), String>,
) -> Result<(), String> {
    let entries = Dir::read_from(dir).map_err(|error| error.to_string())?;
    for entry in entries {
        if cancel.is_cancelled() {
            return Err("资料集索引更新已取消".into());
        }
        let entry = entry.map_err(|error| error.to_string())?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if matches!(name, "." | "..") {
            continue;
        }
        let path = relative.join(name);
        // Inspect relative to the held directory and hold each child open during traversal.
        // NOFOLLOW also rejects links swapped in after this metadata read.
        match fd::statat(dir, name, fd::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => match fd::openat(dir, name, DIRECTORY, Mode::empty()) {
                    Ok(child) => visit_tree(&File::from(child), &path, cancel, supports, visit)?,
                    Err(error) => visit(&path, Err(error.into()))?,
                },
                FileType::RegularFile if supports(&path) => {
                    visit(&path, open_regular_file(dir, Path::new(name)))?;
                }
                _ => {}
            },
            Err(error) if supports(&path) => visit(&path, Err(error.into()))?,
            Err(_) => {}
        }
    }
    Ok(())
}

fn open_regular_file(dir: &File, name: &Path) -> io::Result<File> {
    let file = File::from(fd::openat(dir, name, FILE, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("目标已经不是普通文件"));
    }
    Ok(file)
}
