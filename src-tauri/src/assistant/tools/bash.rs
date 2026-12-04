use super::{paths::resolve_path, ExecutionContext, PreparedOperation, Tool, ToolFuture};
use crate::{
    assistant::{
        approval::ApprovalPreview,
        execution,
        permissions::{BashDirectory, BashPermissions, FileAccess, PermissionRequirement},
    },
    model::ToolDefinition,
    platform::bash::{self, Access, DirectoryAccess},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAX_DIRECTORIES: usize = 16;
const INVALID_DIRECTORY: &str = "Bash 工作目录和权限目录必须是可访问的本地目录";
const CHANGED_DIRECTORY: &str = "Bash 目录已变化，请重新发起命令";

struct BashTool {
    definition: ToolDefinition,
}

pub(super) fn tool() -> Box<dyn Tool<PermissionRequirement>> {
    Box::new(BashTool {
        definition: ToolDefinition {
            name: "run_bash",
            description: "在指定的本地工作目录运行 Bash 命令，返回 stdout、stderr、exitCode 和截断或超时状态。命令、实际目录及能力会交由 Deskmon 授权。声明命令涉及的每个目录及最小读写权限，只有确实需要联网时才申请。运行 Skill 脚本可使用加载 Skill 时提供的源目录，同时声明需要访问的项目目录。",
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "完整的 Bash 命令。"},
                    "cwd": {"type": "string", "description": "工作目录的绝对路径或 ~/ 路径，只决定启动位置。"},
                    "directories": {
                        "type": "array", "maxItems": MAX_DIRECTORIES,
                        "description": "命令需要读取或写入的本地目录及其子目录，可包含工作目录、Skill 目录等。",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "目录的绝对路径或 ~/ 路径。"},
                                "access": {"type": "string", "enum": ["read", "write"],
                                           "description": "read 表示只读，write 表示读写。"}
                            },
                            "required": ["path", "access"], "additionalProperties": false
                        }
                    },
                    "network": {"type": "boolean", "description": "是否申请本次命令使用网络，默认 false。"}
                },
                "required": ["command", "cwd"],
                "additionalProperties": false
            }),
        },
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    command: String,
    cwd: String,
    #[serde(default)]
    directories: Vec<DirectoryArgument>,
    #[serde(default)]
    network: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryArgument {
    path: String,
    access: AccessArgument,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AccessArgument {
    Read,
    Write,
}

struct VerifiedDirectory {
    path: PathBuf,
    identity: (u64, u64),
}

impl VerifiedDirectory {
    fn prepare(raw: &str, home: Option<&Path>) -> Result<Self, &'static str> {
        let actual = resolve_path(raw, home)?;
        let path = actual.canonicalize().map_err(|_| INVALID_DIRECTORY)?;
        if path.to_str().is_none() {
            return Err(INVALID_DIRECTORY);
        }
        let identity = Self::read_identity(&path).map_err(|_| INVALID_DIRECTORY)?;
        Ok(Self { path, identity })
    }

    fn read_identity(path: &Path) -> Result<(u64, u64), &'static str> {
        let metadata = fs::symlink_metadata(path).map_err(|_| CHANGED_DIRECTORY)?;
        if !metadata.is_dir() {
            return Err(CHANGED_DIRECTORY);
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    fn verify(&self) -> Result<(), &'static str> {
        if self.path.canonicalize().map_err(|_| CHANGED_DIRECTORY)? != self.path
            || Self::read_identity(&self.path)? != self.identity
        {
            return Err(CHANGED_DIRECTORY);
        }
        Ok(())
    }
}

struct BashOperation {
    command: String,
    cwd: VerifiedDirectory,
    directories: Vec<(VerifiedDirectory, FileAccess)>,
    network: bool,
}

impl Tool<PermissionRequirement> for BashTool {
    fn definition(&self) -> &ToolDefinition {
        &self.definition
    }

    fn prepare(
        &self,
        arguments: &str,
    ) -> Result<Box<dyn PreparedOperation<PermissionRequirement>>, String> {
        let args: Arguments =
            serde_json::from_str(arguments).map_err(|_| "Bash 命令或权限参数无效")?;
        if args.command.trim().is_empty() || args.command.contains('\0') {
            return Err("Bash 命令不能为空或包含空字符".into());
        }
        if args.directories.len() > MAX_DIRECTORIES {
            return Err("一次 Bash 调用最多可申请 16 个目录".into());
        }
        let home = dirs::home_dir();
        let cwd = VerifiedDirectory::prepare(&args.cwd, home.as_deref())?;
        let mut directories = args
            .directories
            .into_iter()
            .map(|dir| {
                let target = VerifiedDirectory::prepare(&dir.path, home.as_deref())?;
                let access = match dir.access {
                    AccessArgument::Read => FileAccess::Read,
                    AccessArgument::Write => FileAccess::Write,
                };
                Ok((target, access))
            })
            .collect::<Result<Vec<_>, &'static str>>()?;
        directories.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        if directories
            .windows(2)
            .any(|pair| pair[0].0.path == pair[1].0.path)
        {
            return Err("同一实际目录只能申请一次 Bash 权限".into());
        }
        Ok(Box::new(BashOperation {
            command: args.command,
            cwd,
            directories,
            network: args.network,
        }))
    }
}

impl PreparedOperation<PermissionRequirement> for BashOperation {
    fn permission_requirement(&self) -> PermissionRequirement {
        PermissionRequirement::Bash(BashPermissions {
            directories: self
                .directories
                .iter()
                .map(|(dir, access)| BashDirectory {
                    path: dir.path.clone(),
                    access: *access,
                })
                .collect(),
            network: self.network,
        })
    }

    fn preview(&self) -> ApprovalPreview {
        ApprovalPreview::Bash {
            command: self.command.clone(),
            cwd: self.cwd.path.clone(),
        }
    }

    fn waits_for_cleanup(&self) -> bool {
        true
    }

    fn execute(self: Box<Self>, context: ExecutionContext) -> ToolFuture {
        Box::pin(async move {
            let BashOperation {
                command,
                cwd,
                directories,
                network,
            } = *self;
            let scopes: Vec<_> = directories
                .iter()
                .map(|(directory, access)| DirectoryAccess {
                    path: directory.path.clone(),
                    write: *access == FileAccess::Write,
                })
                .collect();
            let access = if context.full_access {
                Access::Full
            } else {
                Access::Restricted {
                    directories: &scopes,
                    network,
                }
            };
            let workdir = cwd.path.clone();
            let cancel = context.cancel.clone();
            let permission_cancel = context.permission_cancel.clone();
            let output = bash::run(
                command,
                workdir,
                access,
                context.cancel,
                context.permission_cancel,
                move |process| {
                    execution::with_commit(&cancel, &permission_cancel, || {
                        cwd.verify()?;
                        for (directory, _) in directories {
                            directory.verify()?;
                        }
                        Ok(process.spawn())
                    })
                    .map_err(io::Error::other)?
                },
            )
            .await?;
            serde_json::to_string(&output)
                .map(Into::into)
                .map_err(|_| "无法生成 Bash 运行结果".into())
        })
    }
}
