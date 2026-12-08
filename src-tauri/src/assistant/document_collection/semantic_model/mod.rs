mod cache;
mod descriptor;
#[cfg(target_os = "macos")]
mod encoder;
#[cfg(all(test, target_os = "macos"))]
mod tests;

pub(super) use cache::cache_directory;

use super::index::{Committed, Index};
use descriptor::{Descriptor, PROFILES};
use serde::Serialize;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(target_os = "macos")]
use encoder::Encoder;

pub(super) const EMBEDDING_DIM: usize = 512;
pub(super) type Embedding = [f32; EMBEDDING_DIM];

pub(super) trait EmbeddingModel: Send + Sync {
    fn version(&self) -> &str;
    fn encode_query(&self, query: &str) -> Result<Embedding, String>;
    fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String>;
}

const UNAVAILABLE: &str = "本地模型状态暂不可用";

#[derive(Clone)]
pub(super) struct Model {
    profiles: &'static [Descriptor],
    state: Arc<Mutex<State>>,
}

impl Default for Model {
    fn default() -> Self {
        Self::with_profiles(PROFILES)
    }
}

#[derive(Default)]
struct State {
    revision: u64,
    status: Status,
    encoder: Option<Arc<dyn EmbeddingModel>>,
    candidate: Option<Arc<dyn EmbeddingModel>>,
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
        label: String,
        update: Option<Update>,
    },
    Incompatible {
        error: String,
    },
    Failed {
        error: String,
    },
}

#[derive(Clone, Serialize)]
pub(super) struct Update {
    version: &'static str,
    label: &'static str,
    #[serde(flatten)]
    status: UpdateStatus,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum UpdateStatus {
    Available,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Waiting,
    Building {
        completed: usize,
        total: usize,
    },
    Failed {
        error: String,
    },
}

pub(super) struct Download {
    model: Model,
    profile: &'static Descriptor,
    upgrade: bool,
}

impl State {
    fn set_status(&mut self, status: Status) {
        self.revision += 1;
        self.status = status;
    }

    fn ready(&mut self, encoder: Arc<dyn EmbeddingModel>, label: String, update: Option<Update>) {
        self.set_status(Status::Ready {
            version: encoder.version().into(),
            label,
            update,
        });
        self.encoder = Some(encoder);
        self.candidate = None;
    }

    fn set_update(&mut self, status: UpdateStatus) -> bool {
        let Status::Ready {
            update: Some(update),
            ..
        } = &mut self.status
        else {
            return false;
        };
        if update.status == status {
            return false;
        }
        update.status = status;
        self.revision += 1;
        true
    }
}

impl Model {
    fn with_profiles(profiles: &'static [Descriptor]) -> Self {
        Self {
            profiles,
            state: Arc::default(),
        }
    }

    fn preferred(&self) -> &'static Descriptor {
        self.profiles.last().expect("local model registry")
    }

    fn ready(&self, state: &mut State, encoder: Arc<dyn EmbeddingModel>, profile: &Descriptor) {
        let preferred = self.preferred();
        let update = (preferred.version != profile.version).then_some(Update {
            version: preferred.version,
            label: preferred.label,
            status: UpdateStatus::Available,
        });
        state.ready(encoder, profile.label.into(), update);
    }

    pub(super) fn status(&self) -> Result<(u64, Status), String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok((state.revision, state.status.clone()))
    }

    pub(super) fn restore(&self, app_data: Result<&Path, String>) {
        // Perform disk checks and ONNX initialization outside the settings lock.
        let outcome = app_data
            .map_err(|error| Status::Failed { error })
            .and_then(|path| {
                self.restore_from(path)
                    .map_err(|error| Status::Incompatible {
                        error: format!("本地模型不可用。{error}"),
                    })
            });
        if let Ok(mut state) = self.state.lock() {
            match outcome {
                Ok(Some((profile, encoder))) => self.ready(&mut state, encoder, profile),
                Ok(None) => state.set_status(Status::Missing {
                    total_bytes: self.preferred().total_bytes(),
                }),
                Err(status) => state.set_status(status),
            }
        }
    }

    fn restore_from(
        &self,
        app_data: &Path,
    ) -> Result<Option<(&'static Descriptor, Arc<dyn EmbeddingModel>)>, String> {
        let selected = Index::selected_semantic_model(app_data)?;
        let profile = if let Some(version) = selected.as_deref() {
            self.profiles
                .iter()
                .find(|profile| profile.version == version)
                .ok_or("当前 Deskmon 版本不支持已选模型")?
        } else {
            // Older installations used the first pinned profile without a
            // selection record. Unselected candidates must never auto-activate.
            &self.profiles[0]
        };
        match cache::restore(app_data, profile)? {
            Some(artifacts) => Ok(Some((profile, profile.load(artifacts)?))),
            None if selected.is_some() => Err("缺少已选模型文件".into()),
            None => Ok(None),
        }
    }

    pub(super) fn encoder(&self) -> Result<Option<Arc<dyn EmbeddingModel>>, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state.encoder.clone())
    }

    pub(super) fn candidate(&self) -> Result<Option<Arc<dyn EmbeddingModel>>, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state.candidate.clone())
    }

    pub(super) fn candidate_waiting(&self) {
        if let Ok(mut state) = self.state.lock() {
            if state.candidate.is_some() {
                state.set_update(UpdateStatus::Waiting);
            }
        }
    }

    pub(super) fn candidate_progress(
        &self,
        encoder: &Arc<dyn EmbeddingModel>,
        status: UpdateStatus,
    ) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !state
            .candidate
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, encoder))
        {
            return false;
        }
        if matches!(status, UpdateStatus::Failed { .. }) {
            state.candidate = None;
        }
        state.set_update(status)
    }

    pub(super) fn promote<'a>(
        &self,
        encoder: &Arc<dyn EmbeddingModel>,
        commit: impl FnOnce() -> Result<Committed<'a>, String>,
    ) -> Result<Option<Committed<'a>>, String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if !state
            .candidate
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, encoder))
        {
            return Ok(None);
        }
        let committed = commit()?;
        self.ready(&mut state, encoder.clone(), self.preferred());
        Ok(Some(committed))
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
        let version = encoder.version().into();
        self.state.lock().unwrap().ready(encoder, version, None);
    }

    pub(super) fn begin_download(&self) -> Result<Option<Download>, String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        match state.status {
            Status::Checking | Status::Downloading { .. } | Status::Ready { .. } => Ok(None),
            Status::Missing { .. } | Status::Incompatible { .. } | Status::Failed { .. } => {
                let profile = self.preferred();
                state.set_status(Status::Downloading {
                    downloaded_bytes: 0,
                    total_bytes: profile.total_bytes(),
                });
                Ok(Some(Download {
                    model: self.clone(),
                    profile,
                    upgrade: false,
                }))
            }
        }
    }

    pub(super) fn begin_update(&self) -> Result<Option<Download>, String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let Status::Ready {
            update: Some(update),
            ..
        } = &state.status
        else {
            return Ok(None);
        };
        if !matches!(
            update.status,
            UpdateStatus::Available | UpdateStatus::Failed { .. }
        ) {
            return Ok(None);
        }
        let profile = self.preferred();
        state.set_update(UpdateStatus::Downloading {
            downloaded_bytes: 0,
            total_bytes: profile.total_bytes(),
        });
        Ok(Some(Download {
            model: self.clone(),
            profile,
            upgrade: true,
        }))
    }
}

impl Download {
    pub(super) async fn install(self, app_data: &Path, changed: impl Fn()) {
        if self.upgrade {
            let data = app_data.to_path_buf();
            let profile = self.profile;
            let cached = tokio::task::spawn_blocking(move || {
                // A stopped update may already have valid cached weights. A
                // damaged cache can be replaced through the normal download.
                cache::restore(&data, profile)
                    .ok()
                    .flatten()
                    .map(|artifacts| profile.load(artifacts))
            })
            .await;
            match cached {
                Ok(Some(result)) => {
                    self.finish(result, changed);
                    return;
                }
                Err(error) => {
                    self.finish(Err(format!("无法验证已缓存的模型：{error}")), changed);
                    return;
                }
                Ok(None) => {}
            }
        }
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
                let source = self.profile.source;
                self.install_from(app_data, &client, source, changed).await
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
            let profile = self.profile;
            let artifacts = cache::download(profile, client, source, |bytes| {
                if self.progress(bytes) {
                    changed();
                }
            })
            .await?;
            let app_data = app_data.to_path_buf();
            let upgrade = self.upgrade;
            tokio::task::spawn_blocking(move || {
                let staging = cache::Staged::write(&app_data, profile, &artifacts)?;
                let encoder = profile.load(artifacts)?;
                staging.publish()?;
                if !upgrade {
                    Index::remember_first_semantic_model(&app_data, profile.version)?;
                }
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
        let (downloaded, total) = match &state.status {
            Status::Downloading {
                downloaded_bytes,
                total_bytes,
            } => (*downloaded_bytes, *total_bytes),
            Status::Ready {
                update:
                    Some(Update {
                        status:
                            UpdateStatus::Downloading {
                                downloaded_bytes,
                                total_bytes,
                            },
                        ..
                    }),
                ..
            } => (*downloaded_bytes, *total_bytes),
            _ => return false,
        };
        if bytes * 100 / total <= downloaded * 100 / total {
            return false;
        }
        if self.upgrade {
            state.set_update(UpdateStatus::Downloading {
                downloaded_bytes: bytes,
                total_bytes: total,
            });
        } else {
            state.set_status(Status::Downloading {
                downloaded_bytes: bytes,
                total_bytes: total,
            });
        }
        true
    }

    fn finish(self, result: Result<Arc<dyn EmbeddingModel>, String>, changed: impl Fn()) {
        if let Ok(mut state) = self.model.state.lock() {
            match (self.upgrade, result) {
                (false, Ok(encoder)) => self.model.ready(&mut state, encoder, self.profile),
                (false, Err(error)) => state.set_status(Status::Failed { error }),
                (true, Ok(encoder)) => {
                    state.candidate = Some(encoder);
                    state.set_update(UpdateStatus::Waiting);
                }
                (true, Err(error)) => {
                    state.set_update(UpdateStatus::Failed { error });
                }
            }
            drop(state);
            changed();
        }
    }
}

#[cfg(not(target_os = "macos"))]
struct Encoder(&'static str);

#[cfg(not(target_os = "macos"))]
impl Encoder {
    fn load(version: &'static str, _artifacts: cache::Verified) -> Result<Self, String> {
        Self::initialize_runtime()?;
        Ok(Self(version))
    }

    fn initialize_runtime() -> Result<(), String> {
        Err("当前系统不支持本地语义模型".into())
    }
}

#[cfg(not(target_os = "macos"))]
impl EmbeddingModel for Encoder {
    fn version(&self) -> &str {
        self.0
    }

    fn encode_query(&self, _: &str) -> Result<Embedding, String> {
        Err("当前系统不支持本地语义模型".into())
    }

    fn encode_passages(&self, _: &[&str]) -> Result<Vec<Embedding>, String> {
        Err("当前系统不支持本地语义模型".into())
    }
}
