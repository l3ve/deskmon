use super::descriptor::{Artifact, Descriptor};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) struct Verified {
    pub(super) weights: Vec<u8>,
    pub(super) tokenizer: Vec<u8>,
}

pub(in super::super) fn cache_directory(app_data: &Path) -> PathBuf {
    app_data
        .join(super::super::STORAGE_DIRECTORY)
        .join("semantic-models")
}

pub(super) fn installation_path(app_data: &Path, model: &Descriptor) -> PathBuf {
    model_directory(app_data, model).join(model.revision)
}

fn model_directory(app_data: &Path, model: &Descriptor) -> PathBuf {
    cache_directory(app_data).join(model.name)
}

pub(super) fn restore(app_data: &Path, model: &Descriptor) -> Result<Option<Verified>, String> {
    let directory = installation_path(app_data, model);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(Verified {
            weights: model.weights.read(&directory)?,
            tokenizer: model.tokenizer.read(&directory)?,
        })),
        Ok(_) => Err("本地模型的安装目录无效".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法检查本地模型目录：{error}")),
    }
}

pub(super) async fn download(
    model: &Descriptor,
    client: &reqwest::Client,
    source: &str,
    report: impl Fn(u64),
) -> Result<Verified, String> {
    let tokenizer = model
        .tokenizer
        .download(client, source, model.revision, &report)
        .await?;
    let weights = model
        .weights
        .download(client, source, model.revision, |bytes| {
            report(model.tokenizer.bytes + bytes)
        })
        .await?;
    Ok(Verified { weights, tokenizer })
}

// Validate and load the graph before calling publish. The staging folder is
// removed on failure and never appears as an installed version.
pub(super) struct Staged {
    staging: tempfile::TempDir,
    destination: PathBuf,
}

impl Staged {
    pub(super) fn write(
        app_data: &Path,
        model: &Descriptor,
        verified: &Verified,
    ) -> Result<Self, String> {
        let parent = model_directory(app_data, model);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)
            .map_err(cache_error)?;
        let staging = tempfile::Builder::new()
            .prefix(".download-")
            .tempdir_in(&parent)
            .map_err(cache_error)?;
        model
            .tokenizer
            .write(staging.path(), &verified.tokenizer)
            .map_err(cache_error)?;
        model
            .weights
            .write(staging.path(), &verified.weights)
            .map_err(cache_error)?;
        Ok(Self {
            staging,
            destination: installation_path(app_data, model),
        })
    }

    pub(super) fn publish(self) -> Result<(), String> {
        match fs::rename(self.staging.path(), &self.destination) {
            Ok(()) => Ok(()),
            #[cfg(target_os = "macos")]
            Err(_) if fs::symlink_metadata(&self.destination).is_ok() => {
                // Swap the staged directory with the invalid installation. Both
                // files stay together and the old directory is removed on drop.
                rustix::fs::renameat_with(
                    rustix::fs::CWD,
                    self.staging.path(),
                    rustix::fs::CWD,
                    self.destination,
                    rustix::fs::RenameFlags::EXCHANGE,
                )
                .map_err(|error| cache_error(error.into()))
            }
            Err(error) => Err(cache_error(error)),
        }
    }
}

fn cache_error(error: io::Error) -> String {
    format!("无法保存本地模型：{error}")
}

impl Artifact {
    async fn download(
        &self,
        client: &reqwest::Client,
        source: &str,
        revision: &str,
        report: impl Fn(u64),
    ) -> Result<Vec<u8>, String> {
        let url = format!("{source}/{revision}/{}?download=true", self.remote_path);
        let name = self.name;
        let download_error =
            |error: reqwest::Error| format!("无法下载模型文件 {name}：{}", error.without_url());
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(download_error)?;
        if response
            .content_length()
            .is_some_and(|length| length != self.bytes)
        {
            return Err(format!("下载的模型文件 {name} 大小不符"));
        }
        let mut bytes = Vec::with_capacity(self.bytes as usize);
        let read_error = |error: reqwest::Error| {
            if error.is_timeout() {
                format!("下载模型文件 {name} 超时")
            } else {
                format!("模型文件 {name} 下载中断。{}", error.without_url())
            }
        };
        while let Some(chunk) = response.chunk().await.map_err(read_error)? {
            if bytes.len() as u64 + chunk.len() as u64 > self.bytes {
                return Err(format!("下载的模型文件 {name} 超出预期大小"));
            }
            bytes.extend_from_slice(&chunk);
            report(bytes.len() as u64);
        }
        self.verify(&bytes)?;
        Ok(bytes)
    }

    fn read(&self, directory: &Path) -> Result<Vec<u8>, String> {
        let name = self.name;
        let read_error = |error: io::Error| format!("无法读取本地模型文件 {name}：{error}");
        let path = directory.join(name);
        let metadata = fs::symlink_metadata(&path).map_err(read_error)?;
        if !metadata.is_file() || metadata.len() != self.bytes {
            return Err(format!("本地模型文件 {name} 的大小不符"));
        }
        let mut bytes = Vec::with_capacity(self.bytes as usize);
        File::open(path)
            .map_err(read_error)?
            .take(self.bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        self.verify(&bytes)?;
        Ok(bytes)
    }

    fn verify(&self, bytes: &[u8]) -> Result<(), String> {
        let name = self.name;
        if bytes.len() as u64 != self.bytes {
            return Err(format!("本地模型文件 {name} 不完整"));
        }
        if format!("{:x}", Sha256::digest(bytes)) != self.sha256 {
            return Err(format!("本地模型文件 {name} 校验失败"));
        }
        Ok(())
    }

    fn write(&self, directory: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(self.name))?;
        file.write_all(bytes)?;
        file.sync_all()
    }
}
