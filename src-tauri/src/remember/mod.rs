mod clipboard_monitor;
pub(crate) mod desktop;
#[cfg(target_os = "macos")]
mod paste;
mod recent;
mod storage;

use rand::{rngs::OsRng, RngCore};
use recent::{RecentEntry, RecentHistory, RECENT_LIMIT};
use serde::{Deserialize, Serialize};
use storage::ChainStorage;

const CHAIN_LIMIT: usize = 50;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryChain {
    id: String,
    name: String,
    note: Option<String>,
    values: Vec<String>,
    pinned: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChainSummary {
    id: String,
    name: String,
    note: Option<String>,
    value_count: usize,
    pinned: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RememberSnapshot {
    recent: Vec<RecentEntry>,
    chains: Vec<ChainSummary>,
    error: Option<String>,
    recent_limit: usize,
    chain_limit: usize,
}

struct RememberState {
    recent: RecentHistory,
    chains: Vec<MemoryChain>,
    load_error: Option<String>,
    storage: ChainStorage,
}

fn snapshot(state: &RememberState) -> RememberSnapshot {
    RememberSnapshot {
        recent: state.recent.entries().to_vec(),
        chains: state
            .chains
            .iter()
            .map(|entry| ChainSummary {
                id: entry.id.clone(),
                name: entry.name.clone(),
                note: entry.note.clone(),
                value_count: entry.values.len(),
                pinned: entry.pinned,
            })
            .collect(),
        error: state.load_error.clone(),
        recent_limit: RECENT_LIMIT,
        chain_limit: CHAIN_LIMIT,
    }
}

impl RememberState {
    fn load(storage: ChainStorage) -> Self {
        let (chains, load_error) = match storage.load() {
            Ok(chains) => (chains, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        Self {
            recent: RecentHistory::default(),
            chains,
            load_error,
            storage,
        }
    }

    fn chain_name(&self, id: &str) -> Result<&str, String> {
        self.chains
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.name.as_str())
            .ok_or_else(|| "没有找到这条记忆链".into())
    }

    fn chain_values(&self, id: &str) -> Result<Vec<String>, String> {
        self.chains
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.values.clone())
            .ok_or_else(|| "没有找到这条记忆链".into())
    }

    fn save_chain(
        &mut self,
        id: Option<&str>,
        name: String,
        note: Option<String>,
        values: Vec<String>,
    ) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("请填写记忆链名称".into());
        }
        if values.is_empty() || values.iter().any(|value| value.is_empty()) {
            return Err("请填写每一条内容".into());
        }
        if self
            .chains
            .iter()
            .any(|entry| Some(entry.id.as_str()) != id && entry.name.eq_ignore_ascii_case(name))
        {
            return Err("已有同名记忆链".into());
        }

        let mut chains = self.chains.clone();
        let id = match id {
            Some(id) => {
                self.chain_name(id)?;
                id.to_owned()
            }
            None => {
                if chains.len() >= CHAIN_LIMIT {
                    return Err("记忆链已满，请先删除不需要的记忆链".into());
                }
                new_id("chain")
            }
        };
        let pinned = if let Some(index) = chains.iter().position(|chain| chain.id == id) {
            chains.remove(index).pinned
        } else {
            false
        };
        chains.insert(
            0,
            MemoryChain {
                id: id.clone(),
                name: name.to_owned(),
                note: note
                    .map(|note| note.trim().to_owned())
                    .filter(|note| !note.is_empty()),
                values,
                pinned,
            },
        );
        self.commit(chains)?;
        Ok(id)
    }

    fn set_chain_pinned(&mut self, id: &str, pinned: bool) -> Result<(), String> {
        let mut chains = self.chains.clone();
        let index = chains
            .iter()
            .position(|entry| entry.id == id)
            .ok_or("没有找到这条记忆链")?;
        let mut entry = chains.remove(index);
        entry.pinned = pinned;
        chains.insert(0, entry);
        self.commit(chains)
    }

    fn delete_chain(&mut self, id: &str) -> Result<(), String> {
        self.chain_name(id)?;
        let mut chains = self.chains.clone();
        chains.retain(|entry| entry.id != id);
        self.commit(chains)
    }

    fn reset_chains(&mut self) -> Result<(), String> {
        self.storage.clear_data()?;
        self.chains.clear();
        self.load_error = None;
        self.storage.clear_key()
    }

    fn commit(&mut self, mut chains: Vec<MemoryChain>) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        chains.sort_by_key(|entry| !entry.pinned);
        self.storage.save(&chains)?;
        self.chains = chains;
        Ok(())
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{:016x}", OsRng.next_u64())
}
