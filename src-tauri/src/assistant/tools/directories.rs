use super::{paths::resolve_path, ExecutionContext, PreparedOperation, Tool, ToolFuture};
use crate::{assistant::permissions::PermissionRequirement, model::ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    path::PathBuf,
    time::SystemTime,
};

const MAX_ENTRIES: usize = 200;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const UNAVAILABLE: &str = "无法读取目录，请检查路径、目录权限和目录是否存在";
const CHANGED: &str = "目录已变化，请重新请求读取目录";

struct DirectoryTool {
    definition: ToolDefinition,
}

pub(super) fn tool() -> Box<dyn Tool<PermissionRequirement>> {
    Box::new(DirectoryTool {
        definition: ToolDefinition {
            name: "read_dir",
            description: "列出本地目录当前层的文件和子目录，包含隐藏项，返回名称、完整路径和类型。最多 200 项及 64 KiB，超过限制会标记 truncated。符号链接只列出链接类型。需要读取权限，Deskmon 会在执行前检查授权。查看子目录时再次调用 read_dir，读取文件内容时调用 read_file。",
            parameters: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"目标目录的绝对路径或 ~/ 路径。"}
                },
                "required":["path"],
                "additionalProperties":false
            }),
        },
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: String,
}

#[derive(PartialEq, Eq)]
struct DirectoryVersion {
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

impl DirectoryVersion {
    fn from_metadata(metadata: &Metadata) -> Result<Self, &'static str> {
        if !metadata.is_dir() {
            return Err("read_dir 需要目录路径");
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            modified: metadata.modified().map_err(|_| UNAVAILABLE)?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    fn verify(&self, file: &File) -> Result<(), &'static str> {
        let current = Self::from_metadata(&file.metadata().map_err(|_| CHANGED)?)?;
        if *self != current {
            return Err(CHANGED);
        }
        Ok(())
    }
}

struct PreparedDirectory {
    path: PathBuf,
    version: DirectoryVersion,
}

impl Tool<PermissionRequirement> for DirectoryTool {
    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    fn prepare(
        &self,
        arguments: &str,
    ) -> Result<Box<dyn PreparedOperation<PermissionRequirement>>, String> {
        let args: Arguments =
            serde_json::from_str(arguments).map_err(|_| "read_dir 需要字符串参数 path")?;
        let home = if args.path.starts_with("~/") {
            dirs::home_dir()
        } else {
            None
        };
        let resolved = resolve_path(&args.path, home.as_deref())?;
        // Preparation uses only the directory's own metadata. Enumerating entries
        // and opening the directory happen after the common authorization gate.
        let version =
            DirectoryVersion::from_metadata(&fs::metadata(&resolved).map_err(|_| UNAVAILABLE)?)?;
        let path = resolved.canonicalize().map_err(|_| UNAVAILABLE)?;
        if version
            != DirectoryVersion::from_metadata(&fs::symlink_metadata(&path).map_err(|_| CHANGED)?)?
        {
            return Err(CHANGED.into());
        }
        Ok(Box::new(PreparedDirectory { path, version }))
    }
}

impl PreparedOperation<PermissionRequirement> for PreparedDirectory {
    fn permission_requirement(&self) -> PermissionRequirement {
        PermissionRequirement::Directory {
            path: self.path.clone(),
        }
    }

    fn execute(self: Box<Self>, context: ExecutionContext) -> ToolFuture {
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || self.list(&context))
                .await
                .map_err(|_| "无法执行目录读取")?
                .map(Into::into)
                .map_err(str::to_owned)
        })
    }
}

#[derive(Serialize)]
struct Entry {
    name: String,
    path: PathBuf,
    #[serde(rename = "type")]
    kind: &'static str,
}

impl PreparedDirectory {
    fn list(&self, context: &ExecutionContext) -> Result<String, &'static str> {
        check_cancel(context)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
        }
        let file = options.open(&self.path).map_err(|_| UNAVAILABLE)?;
        self.version.verify(&file)?;
        let mut reader = DirectoryEntries::open(&file, &self.path)?;
        let mut entries = Vec::new();
        let mut bytes = 0;
        let overhead = serde_json::to_vec(&self.path)
            .map_err(|_| UNAVAILABLE)?
            .len()
            + 128;
        let mut truncated = false;
        while let Some((name, kind)) = reader.next()? {
            check_cancel(context)?;
            if entries.len() == MAX_ENTRIES {
                truncated = true;
                break;
            }
            let name = name
                .into_string()
                .map_err(|_| "目录含非 UTF-8 文件名，无法提供准确路径")?;
            let entry = Entry {
                path: self.path.join(&name),
                name,
                kind,
            };
            bytes += serde_json::to_vec(&entry).map_err(|_| UNAVAILABLE)?.len() + 1;
            if bytes + overhead > MAX_RESULT_BYTES {
                truncated = true;
                break;
            }
            entries.push(entry);
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        self.version.verify(&file)?;
        // A renamed directory handle still refers to its original inode. Reject
        // a different target now occupying the approved path before returning.
        let current = DirectoryVersion::from_metadata(
            &fs::symlink_metadata(&self.path).map_err(|_| CHANGED)?,
        )?;
        if self.version != current {
            return Err(CHANGED);
        }
        check_cancel(context)?;
        Ok(json!({"path":self.path,"entries":entries,"truncated":truncated}).to_string())
    }
}

fn check_cancel(context: &ExecutionContext) -> Result<(), &'static str> {
    if context.cancel.is_cancelled() || context.permission_cancel.is_cancelled() {
        return Err("工具执行已取消");
    }
    Ok(())
}

// Read the approved open directory on macOS so a concurrent path substitution
// cannot redirect enumeration to another directory after the identity check.
#[cfg(target_os = "macos")]
struct DirectoryEntries(*mut libc::DIR);

#[cfg(target_os = "macos")]
impl DirectoryEntries {
    fn open(file: &File, _: &std::path::Path) -> Result<Self, &'static str> {
        use std::os::fd::IntoRawFd;
        let fd = file.try_clone().map_err(|_| UNAVAILABLE)?.into_raw_fd();
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err(UNAVAILABLE);
        }
        Ok(Self(dir))
    }

    fn next(&mut self) -> Result<Option<(std::ffi::OsString, &'static str)>, &'static str> {
        use std::{ffi::CStr, os::unix::ffi::OsStrExt};
        loop {
            unsafe {
                *libc::__error() = 0;
            }
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                if unsafe { *libc::__error() } != 0 {
                    return Err(UNAVAILABLE);
                }
                return Ok(None);
            }
            let entry = unsafe { &*entry };
            let name = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) }.to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            let kind = match entry.d_type {
                libc::DT_DIR => "directory",
                libc::DT_REG => "file",
                libc::DT_LNK => "symlink",
                libc::DT_UNKNOWN => {
                    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
                    let result = unsafe {
                        libc::fstatat(
                            libc::dirfd(self.0),
                            entry.d_name.as_ptr(),
                            metadata.as_mut_ptr(),
                            libc::AT_SYMLINK_NOFOLLOW,
                        )
                    };
                    if result != 0 {
                        return Err(UNAVAILABLE);
                    }
                    let metadata = unsafe { metadata.assume_init() };
                    match metadata.st_mode & libc::S_IFMT {
                        libc::S_IFDIR => "directory",
                        libc::S_IFREG => "file",
                        libc::S_IFLNK => "symlink",
                        _ => "other",
                    }
                }
                _ => "other",
            };
            return Ok(Some((std::ffi::OsStr::from_bytes(name).to_owned(), kind)));
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for DirectoryEntries {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
struct DirectoryEntries(fs::ReadDir);

#[cfg(not(target_os = "macos"))]
impl DirectoryEntries {
    fn open(_: &File, path: &std::path::Path) -> Result<Self, &'static str> {
        fs::read_dir(path).map(Self).map_err(|_| UNAVAILABLE)
    }

    fn next(&mut self) -> Result<Option<(std::ffi::OsString, &'static str)>, &'static str> {
        let Some(entry) = self.0.next() else {
            return Ok(None);
        };
        let entry = entry.map_err(|_| UNAVAILABLE)?;
        let kind = entry.file_type().map_err(|_| UNAVAILABLE)?;
        let kind = if kind.is_dir() {
            "directory"
        } else if kind.is_file() {
            "file"
        } else if kind.is_symlink() {
            "symlink"
        } else {
            "other"
        };
        Ok(Some((entry.file_name(), kind)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tokio_util::sync::CancellationToken;

    async fn list(path: &Path) -> String {
        let operation = tool().prepare(&json!({"path": path}).to_string()).unwrap();
        operation
            .execute(ExecutionContext {
                cancel: CancellationToken::new(),
                full_access: false,
                permission_cancel: CancellationToken::new(),
            })
            .await
            .unwrap()
            .model
    }

    #[tokio::test]
    async fn read_dir_limits_entries_and_encoded_result_bytes() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..205 {
            fs::write(dir.path().join(format!("{index:03}")), "").unwrap();
        }
        let result: serde_json::Value = serde_json::from_str(&list(dir.path()).await).unwrap();
        assert_eq!(result["entries"].as_array().unwrap().len(), MAX_ENTRIES);
        assert_eq!(result["truncated"], true);
        let long = tempfile::tempdir().unwrap();
        for index in 0..200 {
            fs::write(
                long.path().join(format!("{index:03}{}", "中".repeat(75))),
                "",
            )
            .unwrap();
        }
        let raw = list(long.path()).await;
        let result: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(raw.len() <= MAX_RESULT_BYTES);
        assert!(result["entries"].as_array().unwrap().len() < MAX_ENTRIES);
        assert_eq!(result["truncated"], true);
    }

    #[tokio::test]
    async fn read_dir_handles_empty_directories_and_rejects_file_and_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let result: serde_json::Value = serde_json::from_str(&list(dir.path()).await).unwrap();
        assert_eq!(result["entries"], json!([]));
        assert_eq!(result["truncated"], false);
        fs::write(dir.path().join("file"), "").unwrap();
        for path in [
            PathBuf::from("relative"),
            dir.path().join("missing"),
            dir.path().join("file"),
        ] {
            assert!(tool().prepare(&json!({"path":path}).to_string()).is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_dir_lists_symlinks_without_following_their_targets() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("private"), "secret").unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        let result: serde_json::Value = serde_json::from_str(&list(dir.path()).await).unwrap();
        assert_eq!(
            result["entries"],
            json!([{"name":"link", "path":dir.path().canonicalize().unwrap().join("link"), "type":"symlink"}])
        );
    }
}
