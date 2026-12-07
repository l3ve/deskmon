use super::{index::FileSummary, CollectionRoot, Preferences, Snapshot};
use serde::Serialize;
use std::{path::PathBuf, sync::Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct Runtime(Mutex<State>);

#[derive(Default)]
struct State {
    preferences: Preferences,
    revision: u64,
    generation: u64,
    refreshing: Option<CancellationToken>,
    published: Option<Snapshot>,
    error: Option<String>,
}

pub(super) struct Refresh {
    pub(super) generation: u64,
    pub(super) root: CollectionRoot,
    pub(super) cancel: CancellationToken,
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
}

const UNAVAILABLE: &str = "资料集状态暂不可用";

impl Runtime {
    pub(super) fn status(&self) -> Result<Status, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Ok(Status {
            revision: state.revision,
            directory: state
                .preferences
                .root
                .as_ref()
                .map(|root| root.path().into()),
            enabled_by_default: state.preferences.enabled_by_default,
            updating: state.refreshing.is_some(),
            usable: state.published.is_some(),
            error: state.error.clone(),
            files: state
                .published
                .as_ref()
                .map(|index| index.files().clone())
                .unwrap_or_default(),
        })
    }

    pub(in crate::assistant) fn snapshot(&self) -> Result<Option<Snapshot>, String> {
        let state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        Ok(state.published.clone())
    }

    pub(super) fn reconfigure(&self, preferences: Preferences) -> Result<Option<Refresh>, String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.preferences.root != preferences.root {
            state.published = None;
        }
        state.preferences = preferences;
        state.error = None;
        state.revision += 1;
        state.generation += 1;
        if let Some(old) = state.refreshing.take() {
            old.cancel();
        }
        let Some(root) = state.preferences.root.clone() else {
            return Ok(None);
        };
        let cancel = CancellationToken::new();
        state.refreshing = Some(cancel.clone());
        Ok(Some(Refresh {
            generation: state.generation,
            root,
            cancel,
        }))
    }

    pub(super) fn set_default(&self, enabled: bool) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        state.preferences.enabled_by_default = enabled;
        state.revision += 1;
        Ok(())
    }

    pub(super) fn publish(
        &self,
        generation: u64,
        result: Result<Snapshot, String>,
    ) -> Result<bool, String> {
        let mut state = self.0.lock().map_err(|_| UNAVAILABLE)?;
        if state.generation != generation {
            return Ok(false);
        }
        state.refreshing = None;
        state.revision += 1;
        match result {
            Ok(snapshot) => state.published = Some(snapshot),
            Err(error) => state.error = Some(error),
        }
        Ok(true)
    }
}
