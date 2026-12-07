use super::{
    index::{index_error, FileSummary, Index, Staged},
    semantic_model,
    watch::{Batch, Watch},
    CollectionRoot, Preferences, Snapshot,
};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub(crate) struct Runtime(Arc<Mutex<State>>, semantic_model::Model);

#[derive(Default)]
struct State {
    preferences: Preferences,
    revision: u64,
    chat_revision: u64,
    generation: u64,
    cancel: Option<CancellationToken>,
    updating: bool,
    published: Option<Snapshot>,
    error: Option<String>,
    semantic_build: Option<SemanticBuild>,
    semantic_index: SemanticStatus,
}

impl State {
    fn invalidate_semantic(&mut self) {
        if let Some(build) = self.semantic_build.take() {
            build.cancel.cancel();
        }
        self.semantic_index = SemanticStatus::Waiting;
    }

    fn index_changed(&mut self) {
        self.revision += 1;
        self.chat_revision += 1;
    }
}

#[derive(Clone)]
struct SemanticBuild {
    revision: i64,
    encoder: Arc<dyn semantic_model::EmbeddingModel>,
    cancel: CancellationToken,
}

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum SemanticStatus {
    #[default]
    Waiting,
    Building {
        completed: usize,
        total: usize,
    },
    Ready,
    Failed {
        error: String,
    },
}

#[derive(Clone)]
pub(super) struct Refresh {
    generation: u64,
    root: CollectionRoot,
    restore_cache: bool,
    cancel: CancellationToken,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    revision: u64,
    directory: Option<PathBuf>,
    enabled_by_default: bool,
    updating: bool,
    usable: bool,
    error: Option<String>,
    files: FileSummary,
    semantic_model: semantic_model::Status,
    semantic_enabled: bool,
    semantic_index: SemanticStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChatState {
    revision: u64,
    configured: bool,
    availability: ChatAvailability,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ChatAvailability {
    Idle,
    Updating,
    Unavailable,
}

const UNAVAILABLE: &str = "资料集状态暂不可用";

impl Runtime {
    pub(super) fn chat_state(&self) -> Result<ChatState, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let availability = if state.updating {
            ChatAvailability::Updating
        } else if state.error.is_some() && state.published.is_none() {
            ChatAvailability::Unavailable
        } else {
            ChatAvailability::Idle
        };
        Ok(ChatState {
            revision: state.chat_revision,
            configured: state.preferences.root.is_some(),
            availability,
        })
    }

    pub(super) fn status(&self) -> Result<Status, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let (model_revision, semantic_model) = self.semantic_model().status()?;
        Ok(Status {
            revision: state.revision + model_revision,
            directory: state
                .preferences
                .root
                .as_ref()
                .map(|root| root.path().into()),
            enabled_by_default: state.preferences.enabled_by_default(),
            updating: state.updating,
            usable: state.published.is_some(),
            error: state.error.clone(),
            files: state
                .published
                .as_ref()
                .map(|index| index.files().clone())
                .unwrap_or_default(),
            semantic_model,
            semantic_enabled: state.preferences.semantic_enabled(),
            semantic_index: state.semantic_index.clone(),
        })
    }

    pub(super) fn semantic_model(&self) -> &semantic_model::Model {
        &self.1
    }

    pub(in crate::assistant) fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let Some(snapshot) = state.published.clone() else {
            return Ok(None);
        };
        if state.preferences.semantic_enabled() {
            if let Ok(Some(encoder)) = self.semantic_model().encoder() {
                return Ok(Some(snapshot.with_semantic(encoder)));
            }
        }
        Ok(Some(snapshot))
    }

    pub(super) fn reconfigure(
        &self,
        preferences: Preferences,
        restore_cache: bool,
    ) -> Result<Option<Refresh>, String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.preferences.root != preferences.root {
            state.published = None;
        }
        state.preferences = preferences;
        state.invalidate_semantic();
        state.error = None;
        state.index_changed();
        state.generation += 1;
        if let Some(old) = state.cancel.take() {
            old.cancel();
        }
        state.updating = state.preferences.root.is_some();
        let Some(root) = state.preferences.root.clone() else {
            return Ok(None);
        };
        let cancel = CancellationToken::new();
        state.cancel = Some(cancel.clone());
        Ok(Some(Refresh {
            generation: state.generation,
            root,
            restore_cache,
            cancel,
        }))
    }

    pub(super) fn set_default(&self, enabled: bool) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        state.preferences.enabled_by_default = enabled;
        state.revision += 1;
        Ok(())
    }

    pub(super) fn set_semantic_enabled(&self, enabled: bool) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        state.preferences.set_semantic_enabled(enabled);
        state.revision += 1;
        Ok(())
    }

    pub(super) fn schedule_semantic(
        &self,
        retry: bool,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        let Some(encoder) = self.semantic_model().encoder()? else {
            return Ok(());
        };
        let Some(snapshot) = state.published.clone() else {
            return Ok(());
        };
        if snapshot.has_semantic(encoder.version()) {
            if state.semantic_index != SemanticStatus::Ready {
                state.invalidate_semantic();
                state.semantic_index = SemanticStatus::Ready;
                state.revision += 1;
                drop(state);
                changed();
            }
            return Ok(());
        }
        if state.updating {
            if retry && matches!(state.semantic_index, SemanticStatus::Failed { .. }) {
                state.invalidate_semantic();
                state.revision += 1;
                drop(state);
                changed();
            }
            return Ok(());
        }
        if state.semantic_build.as_ref().is_some_and(|build| {
            build.revision == snapshot.revision() && Arc::ptr_eq(&build.encoder, &encoder)
        }) && !(retry && matches!(state.semantic_index, SemanticStatus::Failed { .. }))
        {
            return Ok(());
        }
        state.invalidate_semantic();
        let build = SemanticBuild {
            revision: snapshot.revision(),
            encoder,
            cancel: CancellationToken::new(),
        };
        state.semantic_build = Some(build.clone());
        state.revision += 1;
        drop(state);

        let runtime = self.clone();
        let worker_build = build.clone();
        let worker_changed = Arc::new(changed);
        let notify = worker_changed.clone();
        if let Err(error) = thread::Builder::new()
            .name("deskmon-document-vectors".into())
            .spawn(move || runtime.build_semantic(snapshot, worker_build, notify.as_ref()))
        {
            self.semantic_status(
                &build,
                SemanticStatus::Failed {
                    error: format!("无法启动资料集语义索引：{error}"),
                },
                worker_changed.as_ref(),
            );
        }
        Ok(())
    }

    fn build_semantic(&self, snapshot: Snapshot, build: SemanticBuild, changed: &impl Fn()) {
        let result = snapshot.build_semantic(
            build.encoder.as_ref(),
            &build.cancel,
            |completed, total| {
                self.semantic_status(
                    &build,
                    SemanticStatus::Building { completed, total },
                    changed,
                )
            },
            |staged| {
                let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
                if build.cancel.is_cancelled() {
                    return Ok(());
                }
                let Some(snapshot) = self
                    .semantic_model()
                    .with_current(&build.encoder, || staged.commit())?
                    .transpose()?
                else {
                    return Ok(());
                };
                state.published = Some(snapshot);
                state.semantic_index = SemanticStatus::Ready;
                state.semantic_build = None;
                state.revision += 1;
                drop(state);
                changed();
                Ok(())
            },
        );
        if let Err(error) = result {
            self.semantic_status(&build, SemanticStatus::Failed { error }, changed);
        }
    }

    fn semantic_status(&self, build: &SemanticBuild, status: SemanticStatus, changed: &impl Fn()) {
        let Ok(mut state) = self.0.lock() else {
            return;
        };
        if build.cancel.is_cancelled() || state.semantic_index == status {
            return;
        }
        state.semantic_index = status;
        state.revision += 1;
        drop(state);
        changed();
    }

    pub(super) fn watch(
        &self,
        refresh: Refresh,
        app_data: &Path,
        changed: impl Fn() + Send + Sync + 'static,
    ) {
        let changed = Arc::new(changed);
        let notify = || {
            changed();
            let changed = changed.clone();
            let _ = self.schedule_semantic(false, move || changed());
        };
        while !refresh.cancel.is_cancelled() {
            match self.watch_once(&refresh, app_data, &notify) {
                Ok(()) => continue,
                Err(error) => {
                    let root_unavailable = refresh.root.validate().is_err();
                    if self.fail(&refresh, error, root_unavailable) {
                        changed();
                    }
                    for _ in 0..8 {
                        if refresh.cancel.is_cancelled() {
                            return;
                        }
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            }
        }
    }

    fn watch_once(
        &self,
        refresh: &Refresh,
        app_data: &Path,
        changed: &impl Fn(),
    ) -> Result<(), String> {
        refresh.root.validate()?;
        fs::create_dir_all(app_data).map_err(index_error)?;
        let app_data = app_data.canonicalize().map_err(index_error)?;
        let watch = Watch::start(
            &refresh.root,
            Index::watch_exclusions(&refresh.root, &app_data),
        )?;
        refresh.root.validate()?;
        let index = Index::open(refresh.root.clone(), &app_data)?;
        let cached = if refresh.restore_cache {
            index.snapshot()?
        } else {
            None
        };
        self.begin(refresh, cached, changed)?;

        // Start the stream before reconciling so changes during startup remain queued.
        self.update(refresh, &index, &[PathBuf::new()], changed)?;
        while !refresh.cancel.is_cancelled() {
            let Some(batch) = watch.next() else { continue };
            let scopes = match batch {
                Batch::Restart => return Ok(()),
                Batch::Full => vec![PathBuf::new()],
                Batch::Paths(scopes) => scopes,
            };
            self.begin(refresh, None, changed)?;
            self.update(refresh, &index, &scopes, changed)?;
        }
        Ok(())
    }

    fn begin(
        &self,
        refresh: &Refresh,
        cached: Option<Snapshot>,
        changed: &impl Fn(),
    ) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.generation != refresh.generation {
            return Err("资料集索引更新已取消".into());
        }
        let load_cache = state.published.is_none() && cached.is_some();
        if load_cache {
            state.published = cached;
        }
        if load_cache || !state.updating || state.error.is_some() {
            // Reconciliation should be able to publish a new keyword snapshot
            // even while embeddings for the previous publication are in flight.
            if state.semantic_build.is_some()
                && !matches!(state.semantic_index, SemanticStatus::Failed { .. })
            {
                state.invalidate_semantic();
            }
            state.updating = true;
            state.error = None;
            state.index_changed();
            drop(state);
            changed();
        }
        Ok(())
    }

    fn update(
        &self,
        refresh: &Refresh,
        index: &Index,
        scopes: &[PathBuf],
        changed: &impl Fn(),
    ) -> Result<(), String> {
        let previous = {
            let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
            if state.generation != refresh.generation {
                return Ok(());
            }
            state.published.clone()
        };
        index.refresh(previous.as_ref(), scopes, &refresh.cancel, |staged| {
            if self.publish(refresh, staged)? {
                changed();
            }
            Ok(())
        })
    }

    fn publish(&self, refresh: &Refresh, staged: Option<Staged<'_>>) -> Result<bool, String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.generation != refresh.generation {
            return Ok(false);
        }
        if let Some(staged) = staged {
            // Configuration changes and publication share this guard. A superseded
            // transaction rolls back instead of touching the on-disk publication.
            state.published = Some(staged.commit()?);
            state.invalidate_semantic();
        }
        state.updating = false;
        state.error = None;
        state.index_changed();
        Ok(true)
    }

    pub(super) fn fail(&self, refresh: &Refresh, error: String, root_unavailable: bool) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if state.generation != refresh.generation {
            return false;
        }
        if root_unavailable {
            state.published = None;
            state.invalidate_semantic();
        }
        if !state.updating && state.error.as_ref() == Some(&error) {
            return false;
        }
        state.updating = false;
        state.error = Some(error);
        state.index_changed();
        true
    }
}
