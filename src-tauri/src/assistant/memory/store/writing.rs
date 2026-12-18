use super::{
    bounded, folded, ApplyResult, Database, Evidence, Receipt, Source, Store, Topic, AUTO_WEIGHT,
    MAX_BATCH_ENTRIES, MAX_EVIDENCE_KEY_BYTES, MAX_TERM, MAX_TEXT,
};
use crate::assistant::memory::writing::{Change, EntryContent};
use std::collections::HashSet;

impl Store {
    pub(in crate::assistant) fn apply_writes(
        &self,
        changes: Vec<Change>,
        evidence: Evidence,
        revision: u64,
    ) -> Result<ApplyResult, String> {
        if evidence.source != Source::Auto
            || evidence.key.is_empty()
            || evidence.key.len() > MAX_EVIDENCE_KEY_BYTES
            || changes.len() > MAX_BATCH_ENTRIES
        {
            return Err("个性记忆提交超出允许范围".into());
        }
        let mut state = self.lock()?;
        if let Some(receipt) = state
            .database
            .receipts
            .iter()
            .find(|entry| entry.source == evidence.source && entry.key == evidence.key)
        {
            return Ok(ApplyResult {
                saved: state.database.saved_entries(&receipt.candidate_ids),
                snapshot: state.snapshot(),
            });
        }
        state.database.check_revision(revision)?;
        let mut next = state.database.clone();
        let mut ids = Vec::new();
        let mut modified = false;
        for change in changes {
            match change {
                Change::New(entry) => {
                    if let Some(id) = next.insert_entry(entry)? {
                        ids.push(id);
                        modified = true;
                    }
                }
                Change::Update { id, entry } => {
                    if next.update_entry(id, entry)? {
                        ids.push(id);
                        modified = true;
                    }
                }
                Change::Merge {
                    id,
                    sources,
                    entry,
                    remainders,
                } => {
                    if next.merge_entries(id, sources, entry, remainders, &mut ids)? {
                        modified = true;
                    }
                }
            }
        }
        if modified {
            next.receipts.push(Receipt {
                source: evidence.source,
                key: evidence.key,
                candidate_ids: ids.clone(),
            });
            self.commit(&mut state, next)?;
        }
        Ok(ApplyResult {
            saved: state.database.saved_entries(&ids),
            snapshot: state.snapshot(),
        })
    }
}

impl Database {
    fn insert_entry(&mut self, entry: EntryContent) -> Result<Option<u64>, String> {
        let text = bounded(&entry.text, MAX_TEXT, "记忆内容")?;
        let key = folded(&text);
        if self.topics.iter().any(|topic| {
            topic.project.is_none()
                && topic.condition.is_none()
                && topic
                    .candidates
                    .iter()
                    .any(|candidate| candidate.weight > 0.0 && folded(&candidate.text) == key)
        }) {
            return Ok(None);
        }
        let id = self.id();
        // Older readers still present a list of topics. Each new entry gets its own
        // projection, so its identity and write rules never depend on a topic name.
        let mut topic = Topic::new(self.id(), None, entry_title(&text).to_owned(), None);
        let time = self.timestamp();
        let mut candidate = topic.take_or_create(id, text, Source::Auto, time);
        candidate.weight = AUTO_WEIGHT;
        candidate.memory_type = Some(entry.memory_type);
        topic.candidates.push(candidate);
        self.topics.push(topic);
        Ok(Some(id))
    }

    fn update_entry(&mut self, id: u64, entry: EntryContent) -> Result<bool, String> {
        let text = bounded(&entry.text, MAX_TEXT, "记忆内容")?;
        let (topic, index) = self.location(id)?;
        let existing = &self.topics[topic].candidates[index];
        if existing.weight <= 0.0 {
            return Err("个性记忆已停用".into());
        }
        if folded(&existing.text) == folded(&text) {
            return Ok(false);
        }
        let time = self.timestamp();
        let topic = &mut self.topics[topic];
        let projected_title = topic.candidates[index].memory_type.is_some()
            && topic.project.is_none()
            && topic.condition.is_none()
            && topic.candidates.len() == 1
            && topic.revoked.is_empty()
            && topic.title == entry_title(&topic.candidates[index].text);
        let candidate = &mut topic.candidates[index];
        candidate.text = text.clone();
        candidate.memory_type = Some(entry.memory_type);
        candidate.updated_at = time;
        candidate.source = Source::Auto;
        if projected_title {
            topic.title = entry_title(&text).to_owned();
        }
        Ok(true)
    }

    fn merge_entries(
        &mut self,
        id: u64,
        sources: Vec<u64>,
        entry: EntryContent,
        remainders: Vec<EntryContent>,
        saved: &mut Vec<u64>,
    ) -> Result<bool, String> {
        if (sources.is_empty() && remainders.is_empty())
            || sources.iter().any(|source| *source == id)
            || sources.iter().copied().collect::<HashSet<_>>().len() != sources.len()
        {
            return Err("个性记忆合并引用无效".into());
        }
        for &source in &sources {
            let (topic, index) = self.location(source)?;
            if self.topics[topic].candidates[index].weight <= 0.0 {
                return Err("个性记忆已停用".into());
            }
        }
        let mut modified = self.update_entry(id, entry)?;
        for source in sources {
            let (topic, index) = self.location(source)?;
            // Keep legacy revoked entries even when their last active occurrence merges.
            let group = &mut self.topics[topic];
            if group.candidates.len() == 1 && !group.revoked.is_empty() {
                group.candidates.remove(index);
                group.latest = None;
                group.paused_total = None;
            } else {
                self.remove_candidate(topic, index);
            }
            self.candidate_redirects.insert(source, id);
            modified = true;
        }
        for remainder in remainders {
            if let Some(remainder_id) = self.insert_entry(remainder)? {
                saved.push(remainder_id);
                modified = true;
            }
        }
        if modified {
            saved.push(id);
        }
        Ok(modified)
    }
}

fn entry_title(text: &str) -> &str {
    let mut end = MAX_TERM.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
