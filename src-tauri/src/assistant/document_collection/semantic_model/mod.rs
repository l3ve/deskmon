mod cache;
#[cfg(target_os = "macos")]
mod encoder;
#[cfg(all(test, target_os = "macos"))]
mod tests;

pub(super) use cache::cache_directory;

use serde::Serialize;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(target_os = "macos")]
pub(super) use encoder::Encoder;

pub(super) const EMBEDDING_DIM: usize = 512;
pub(super) type Embedding = [f32; EMBEDDING_DIM];

pub(super) trait EmbeddingModel: Send + Sync {
    fn version(&self) -> &str;
    fn encode_query(&self, query: &str) -> Result<Embedding, String>;
    fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String>;
}

const UNAVAILABLE: &str = "本地模型状态暂不可用";

#[derive(Clone, Default)]
pub(super) struct Model {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    revision: u64,
    status: Status,
    encoder: Option<Arc<dyn EmbeddingModel>>,
}

#[derive(Clone, Default, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Status {
    #[default]
    Checking,
    Missing {
        total_bytes: u64,
    },
    Downloading {
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Ready {
        version: String,
    },
    Incompatible {
        error: String,
    },
    Failed {
        error: String,
    },
}

pub(super) struct Download {
    model: Model,
}

impl State {
    fn set_status(&mut self, status: Status) {
        self.revision += 1;
        self.status = status;
    }

    fn ready(&mut self, encoder: Arc<dyn EmbeddingModel>) {
        self.set_status(Status::Ready {
            version: encoder.version().into(),
        });
        self.encoder = Some(encoder);
    }
}

impl Model {
    pub(super) fn status(&self) -> Result<(u64, Status), String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok((state.revision, state.status.clone()))
    }

    pub(super) fn restore(&self, app_data: Result<&Path, String>) {
        // Perform disk checks and ONNX initialization outside the settings lock.
        let outcome = app_data
            .map_err(|error| Status::Failed { error })
            .and_then(|path| {
                cache::restore(path)
                    .and_then(|artifacts| artifacts.map(Encoder::load).transpose())
                    .map_err(|error| Status::Incompatible {
                        error: format!("本地模型不可用。{error}"),
                    })
            });
        if let Ok(mut state) = self.state.lock() {
            match outcome {
                Ok(Some(encoder)) => state.ready(Arc::new(encoder)),
                Ok(None) => state.set_status(Status::Missing {
                    total_bytes: cache::TOTAL_BYTES,
                }),
                Err(status) => state.set_status(status),
            }
        }
    }

    pub(super) fn encoder(&self) -> Result<Option<Arc<dyn EmbeddingModel>>, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state.encoder.clone())
    }

    pub(super) fn with_current<T>(
        &self,
        candidate: &Arc<dyn EmbeddingModel>,
        publish: impl FnOnce() -> T,
    ) -> Result<Option<T>, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state
            .encoder
            .as_ref()
            .filter(|current| Arc::ptr_eq(current, candidate))
            .map(|_| publish()))
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn install_fixture(&self, encoder: Arc<dyn EmbeddingModel>) {
        self.state.lock().unwrap().ready(encoder);
    }

    pub(super) fn begin_download(&self) -> Result<Option<Download>, String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        match state.status {
            Status::Checking | Status::Downloading { .. } | Status::Ready { .. } => Ok(None),
            Status::Missing { .. } | Status::Incompatible { .. } | Status::Failed { .. } => {
                state.set_status(Status::Downloading {
                    downloaded_bytes: 0,
                    total_bytes: cache::TOTAL_BYTES,
                });
                Ok(Some(Download {
                    model: self.clone(),
                }))
            }
        }
    }
}

impl Download {
    pub(super) async fn install(self, app_data: &Path, changed: impl Fn()) {
        let result = tokio::task::spawn_blocking(Encoder::initialize_runtime)
            .await
            .map_err(|error| format!("无法准备本地推理运行库：{error}"))
            .and_then(|result| result)
            .and_then(|()| {
                reqwest::Client::builder()
                    .https_only(true)
                    .connect_timeout(Duration::from_secs(15))
                    .read_timeout(Duration::from_secs(30))
                    .timeout(Duration::from_secs(300))
                    .build()
                    .map_err(|error| format!("无法建立模型下载连接：{error}"))
            });
        match result {
            Ok(client) => {
                self.install_from(app_data, &client, cache::MODEL_SOURCE, changed)
                    .await
            }
            Err(error) => self.finish(Err(error), changed),
        }
    }

    async fn install_from(
        self,
        app_data: &Path,
        client: &reqwest::Client,
        source: &str,
        changed: impl Fn(),
    ) {
        let result = async {
            let artifacts = cache::download(client, source, |bytes| {
                if self.progress(bytes) {
                    changed();
                }
            })
            .await?;
            let app_data = app_data.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let staging = cache::Staged::write(&app_data, &artifacts)?;
                let encoder = Encoder::load(artifacts)?;
                staging.publish()?;
                Ok(encoder)
            })
            .await
            .map_err(|error| format!("无法验证本地模型：{error}"))?
        }
        .await;
        self.finish(result, changed);
    }

    fn progress(&self, bytes: u64) -> bool {
        let Ok(mut state) = self.model.state.lock() else {
            return false;
        };
        let Status::Downloading {
            downloaded_bytes,
            total_bytes,
        } = state.status
        else {
            return false;
        };
        if bytes * 100 / total_bytes <= downloaded_bytes * 100 / total_bytes {
            return false;
        }
        state.set_status(Status::Downloading {
            downloaded_bytes: bytes,
            total_bytes,
        });
        true
    }

    fn finish(self, result: Result<Encoder, String>, changed: impl Fn()) {
        if let Ok(mut state) = self.model.state.lock() {
            match result {
                Ok(encoder) => state.ready(Arc::new(encoder)),
                Err(error) => state.set_status(Status::Failed { error }),
            }
            drop(state);
            changed();
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) struct Encoder;

#[cfg(not(target_os = "macos"))]
impl Encoder {
    fn load(_artifacts: cache::Verified) -> Result<Self, String> {
        Self::initialize_runtime()?;
        Ok(Self)
    }

    fn initialize_runtime() -> Result<(), String> {
        Err("当前系统不支持本地语义模型".into())
    }
}

#[cfg(not(target_os = "macos"))]
impl EmbeddingModel for Encoder {
    fn version(&self) -> &str {
        ""
    }

    fn encode_query(&self, _: &str) -> Result<Embedding, String> {
        Err("当前系统不支持本地语义模型".into())
    }

    fn encode_passages(&self, _: &[&str]) -> Result<Vec<Embedding>, String> {
        Err("当前系统不支持本地语义模型".into())
    }
}
