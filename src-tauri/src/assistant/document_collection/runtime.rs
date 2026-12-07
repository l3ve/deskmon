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
    sync::Mutex,
    thread,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct Runtime(Mutex<State>, semantic_model::Model);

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
}

impl State {
    fn index_changed(&mut self) {
        self.revision += 1;
        self.chat_revision += 1;
    }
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
        })
    }

    pub(super) fn semantic_model(&self) -> &semantic_model::Model {
        &self.1
    }

    pub(in crate::assistant) fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state.published.clone())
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

    pub(super) fn watch(&self, refresh: Refresh, app_data: &Path, changed: impl Fn()) {
        while !refresh.cancel.is_cancelled() {
            match self.watch_once(&refresh, app_data, &changed) {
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
