use super::{
    index::{index_error, FileSummary, Index, Staged},
    semantic_model,
    watch::{Batch, Watch},
    CollectionRoot, Preferences, RetrievalMode, Snapshot,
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
pub(crate) struct Runtime {
    state: Arc<Mutex<State>>,
    model: semantic_model::Model,
}

pub(super) enum ModelInstall {
    Download,
    Update,
}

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
    fn cancel_semantic_build(&mut self, model: &semantic_model::Model) {
        if let Some(build) = self.semantic_build.take() {
            build.cancel.cancel();
            if build.upgrade {
                model.candidate_waiting();
            }
        }
    }

    fn invalidate_semantic(&mut self, model: &semantic_model::Model) {
        self.cancel_semantic_build(model);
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
    upgrade: bool,
    cancel: CancellationToken,
}

type SemanticNotifier = Arc<dyn Fn() + Send + Sync>;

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
    retrieval_mode: RetrievalMode,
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
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn with_model(model: semantic_model::Model) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }

    pub(super) fn chat_state(&self) -> Result<ChatState, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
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
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let (model_revision, semantic_model) = self.model.status()?;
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
            retrieval_mode: state.preferences.retrieval_mode,
            semantic_index: state.semantic_index.clone(),
        })
    }

    pub(super) fn restore_model(
        &self,
        app_data: Result<&Path, String>,
        changed: impl Fn() + Send + Sync + 'static,
    ) {
        self.model.restore(app_data);
        changed();
        let _ = self.schedule_semantic(false, changed);
    }

    pub(super) fn start_model_install(
        &self,
        action: ModelInstall,
        app_data: PathBuf,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), String> {
        let download = match action {
            ModelInstall::Download => self.model.begin_download()?,
            ModelInstall::Update => self.model.begin_update()?,
        };
        if let Some(download) = download {
            changed();
            let runtime = self.clone();
            tauri::async_runtime::spawn(async move {
                download.install(&app_data, &changed).await;
                let _ = runtime.schedule_semantic(false, changed);
            });
        }
        Ok(())
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn semantic_model(&self) -> &semantic_model::Model {
        &self.model
    }

    pub(in crate::assistant) fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let Some(snapshot) = state.published.clone() else {
            return Ok(None);
        };
        let mode = state.preferences.retrieval_mode;
        let encoder = match mode {
            RetrievalMode::Bm25 => None,
            RetrievalMode::Vector | RetrievalMode::Hybrid => self.model.encoder().ok().flatten(),
        };
        Ok(Some(snapshot.with_retrieval(mode, encoder)))
    }

    pub(super) fn reconfigure(
        &self,
        preferences: Preferences,
        restore_cache: bool,
    ) -> Result<Option<Refresh>, String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if state.preferences.root != preferences.root {
            state.published = None;
        }
        state.preferences = preferences;
        state.invalidate_semantic(&self.model);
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
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        state.preferences.enabled_by_default = enabled;
        state.revision += 1;
        Ok(())
    }

    pub(super) fn set_retrieval_mode(&self, mode: RetrievalMode) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        state.preferences.set_retrieval_mode(mode);
        state.revision += 1;
        Ok(())
    }

    pub(super) fn schedule_semantic(
        &self,
        retry: bool,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), String> {
        self.schedule_semantic_with(retry, Arc::new(changed))
    }

    fn schedule_semantic_with(&self, retry: bool, changed: SemanticNotifier) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let model = &self.model;
        let Some(active) = model.encoder()? else {
            return Ok(());
        };
        let Some(snapshot) = state.published.clone() else {
            return Ok(());
        };
        let active_matches = snapshot.has_semantic(active.version());
        let ready_changed = active_matches && state.semantic_index != SemanticStatus::Ready;
        if ready_changed {
            state.semantic_index = SemanticStatus::Ready;
            state.revision += 1;
        }
        let reset_failed = retry && matches!(state.semantic_index, SemanticStatus::Failed { .. });
        if reset_failed {
            state.semantic_index = SemanticStatus::Waiting;
            state.revision += 1;
        }
        let status_changed = ready_changed || reset_failed;
        if state.updating || state.semantic_build.is_some() {
            drop(state);
            if status_changed {
                changed();
            }
            return Ok(());
        }
        // Keep the currently selected model usable on the new document
        // revision while an explicit model update is waiting to build.
        let build_active =
            !active_matches && !matches!(state.semantic_index, SemanticStatus::Failed { .. });
        let (encoder, upgrade) = if build_active {
            (active, false)
        } else if let Some(candidate) = model.candidate()? {
            (candidate, true)
        } else {
            drop(state);
            if status_changed {
                changed();
            }
            return Ok(());
        };
        let build = SemanticBuild {
            revision: snapshot.revision(),
            encoder,
            upgrade,
            cancel: CancellationToken::new(),
        };
        state.semantic_build = Some(build.clone());
        state.revision += 1;
        drop(state);

        if status_changed {
            changed();
        }
        let runtime = self.clone();
        let worker_build = build.clone();
        let notifier = changed.clone();
        if let Err(error) = thread::Builder::new()
            .name("deskmon-document-vectors".into())
            .spawn(move || runtime.build_semantic(snapshot, worker_build, notifier))
        {
            self.semantic_status(
                &build,
                SemanticStatus::Failed {
                    error: format!("无法启动资料集语义索引：{error}"),
                },
                &changed,
            );
        }
        Ok(())
    }

    fn build_semantic(&self, snapshot: Snapshot, build: SemanticBuild, changed: SemanticNotifier) {
        let result = snapshot.build_semantic(
            build.encoder.as_ref(),
            &build.cancel,
            |completed, total| {
                self.semantic_status(
                    &build,
                    SemanticStatus::Building { completed, total },
                    &changed,
                )
            },
            |staged| self.publish_semantic(&build, staged, &changed),
        );
        if let Err(error) = result {
            self.semantic_status(&build, SemanticStatus::Failed { error }, &changed);
        }
        let _ = self.schedule_semantic_with(false, changed);
    }

    fn publish_semantic(
        &self,
        build: &SemanticBuild,
        staged: Staged<'_>,
        changed: &SemanticNotifier,
    ) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if build.cancel.is_cancelled()
            || !state
                .published
                .as_ref()
                .is_some_and(|current| current.revision() == build.revision)
        {
            return Ok(());
        }
        let model = &self.model;
        // Readers pin both the SQLite snapshot and encoder under this same
        // Runtime guard. SQLite also commits the selection with its vectors,
        // so restart can observe either complete pair.
        let committed = if build.upgrade {
            model.promote(&build.encoder, || {
                staged.commit_model(build.encoder.version())
            })?
        } else {
            model
                .with_current(&build.encoder, || staged.commit())?
                .transpose()?
        };
        if let Some(committed) = committed {
            state.semantic_index = match committed.open() {
                Ok(snapshot) => {
                    state.published = Some(snapshot);
                    SemanticStatus::Ready
                }
                // A model-only commit keeps the document revision intact.
                // A new turn can use the previous keyword view while the
                // settings retry reopens the selected model's index.
                Err(error) => SemanticStatus::Failed { error },
            };
        }
        state.semantic_build = None;
        state.revision += 1;
        drop(state);
        changed();
        Ok(())
    }

    fn semantic_status(
        &self,
        build: &SemanticBuild,
        status: SemanticStatus,
        changed: &SemanticNotifier,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if build.cancel.is_cancelled() {
            return;
        }
        let terminal = matches!(status, SemanticStatus::Failed { .. });
        let did_change = if build.upgrade {
            let update = match status {
                SemanticStatus::Building { completed, total } => {
                    semantic_model::UpdateStatus::Building { completed, total }
                }
                SemanticStatus::Failed { error } => semantic_model::UpdateStatus::Failed { error },
                _ => return,
            };
            self.model.candidate_progress(&build.encoder, update)
        } else if state.semantic_index != status {
            state.semantic_index = status;
            state.revision += 1;
            true
        } else {
            false
        };
        if terminal {
            state.semantic_build = None;
        }
        drop(state);
        if did_change {
            changed();
        }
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
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if state.generation != refresh.generation {
            return Err("资料集索引更新已取消".into());
        }
        let load_cache = state.published.is_none() && cached.is_some();
        if load_cache {
            state.published = cached;
        }
        if load_cache || !state.updating || state.error.is_some() {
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
            let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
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
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if state.generation != refresh.generation {
            return Ok(false);
        }
        if let Some(staged) = staged {
            // Configuration changes and publication share this guard. A superseded
            // transaction rolls back instead of touching the on-disk publication.
            let committed = staged.commit()?;
            state.invalidate_semantic(&self.model);
            match committed.open() {
                Ok(snapshot) => state.published = Some(snapshot),
                Err(error) => {
                    state.published = None;
                    return Err(error);
                }
            }
        }
        state.updating = false;
        state.error = None;
        state.index_changed();
        Ok(true)
    }

    pub(super) fn fail(&self, refresh: &Refresh, error: String, root_unavailable: bool) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.generation != refresh.generation {
            return false;
        }
        if root_unavailable {
            state.published = None;
            state.invalidate_semantic(&self.model);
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
