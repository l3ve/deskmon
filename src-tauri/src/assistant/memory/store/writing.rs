use super::{
    bounded, folded, write_database, ApplyResult, Candidate, Database, Evidence, Receipt, Source,
    Store, Topic, AUTO_WEIGHT, MAX_BATCH_ENTRIES, MAX_EVIDENCE_KEY_BYTES, MAX_TERM, MAX_TEXT,
};
use crate::assistant::memory::{
    organize::{Fragment, OrganizationInput, OriginalEntry},
    writing::{patched_fact_quotes, replacement_preserves_context, Change, EntryContent},
    MemoryType, Section, SectionSnapshot,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_SECTION_BYTES: usize = 64 * 1024;

impl Store {
    pub(in crate::assistant) fn sections(&self) -> Result<SectionSnapshot, String> {
        Ok(self.lock()?.database.sections())
    }

    pub(in crate::assistant) fn replace_section(
        &self,
        memory_type: MemoryType,
        expected_text: &str,
        text: &str,
    ) -> Result<SectionSnapshot, String> {
        validate_section(text)?;
        let mut state = self.lock()?;
        let current = state.database.section_text(memory_type);
        if current != expected_text {
            return Err("这栏记忆已更新。请核对最新正文后再保存。".into());
        }
        if current != text {
            let mut next = state.database.clone();
            next.replace_section(memory_type, text, Source::Edited, true);
            self.commit(&mut state, next)?;
        }
        Ok(state.database.sections())
    }

    pub(in crate::assistant::memory) fn organization_input(
        &self,
        pending_only: bool,
    ) -> Result<Option<OrganizationInput>, String> {
        let state = self.lock()?;
        let database = &state.database;
        if pending_only && database.organized_sections.as_ref() == Some(&database.section_digest())
        {
            return Ok(None);
        }
        let entries: Vec<_> = database
            .topics
            .iter()
            .flat_map(|topic| &topic.candidates)
            .filter(|entry| entry.weight > 0.0)
            .filter_map(|entry| {
                Some(OriginalEntry {
                    id: entry.id,
                    memory_type: entry.memory_type?,
                    text: entry.text.clone(),
                    fact_quotes: entry.fact_quotes.clone(),
                })
            })
            .collect();
        Ok((!entries.is_empty()).then_some(OrganizationInput {
            revision: database.revision,
            entries,
        }))
    }

    pub(in crate::assistant::memory) fn commit_organized_sections(
        &self,
        revision: u64,
        entries: &[Fragment],
    ) -> Result<bool, String> {
        let mut state = self.lock()?;
        state.database.check_revision(revision)?;
        let mut next = state.database.clone();
        let mut changed = false;
        for memory_type in MemoryType::ALL {
            let fragments: Vec<_> = entries
                .iter()
                .filter(|entry| entry.memory_type == memory_type)
                .collect();
            let text = fragments
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            validate_section(&text)?;
            let same_fragments = next
                .section_candidates(memory_type)
                .map(|entry| entry.text.as_str())
                .eq(fragments.iter().map(|fragment| fragment.text.as_str()));
            if !same_fragments || next.section_text(memory_type) != text {
                next.replace_section(memory_type, &text, Source::Auto, false);
                changed = true;
            }
            for (entry, fragment) in next
                .topics
                .iter_mut()
                .flat_map(|topic| &mut topic.candidates)
                .filter(|entry| in_section(entry, memory_type))
                .zip(fragments)
            {
                if !fragment.fact_quotes.is_empty() && entry.fact_quotes != fragment.fact_quotes {
                    entry.fact_quotes.clone_from(&fragment.fact_quotes);
                    changed = true;
                }
            }
        }
        next.organized_sections = Some(next.section_digest());
        if changed {
            self.commit(&mut state, next)?;
        } else if next.organized_sections != state.database.organized_sections {
            write_database(&self.path, &next)?;
            state.database.organized_sections = next.organized_sections;
        }
        Ok(changed)
    }

    pub(in crate::assistant) fn apply_writes(
        &self,
        changes: Vec<Change>,
        evidence: Evidence,
        revision: u64,
    ) -> Result<ApplyResult, String> {
        let valid_source = match evidence.source {
            Source::Auto => true,
            Source::Manual => changes.iter().all(|change| matches!(change, Change::New(_))),
            Source::Edited => false,
        };
        if !valid_source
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
                    if let Some(id) = next.insert_entry(entry, evidence.source)? {
                        ids.push(id);
                        modified = true;
                    }
                }
                Change::Update {
                    id,
                    entry,
                    target_quote,
                } => {
                    if next.update_entry(id, entry, target_quote.as_deref())? {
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
            for kind in MemoryType::ALL {
                let length = next.section_text(kind).len();
                if length > MAX_SECTION_BYTES && length > state.database.section_text(kind).len() {
                    return Err("个性记忆正文已达到存储上限".into());
                }
            }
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
    fn sections(&self) -> SectionSnapshot {
        SectionSnapshot {
            revision: self.revision,
            sections: MemoryType::ALL.map(|memory_type| Section {
                memory_type,
                text: self.section_text(memory_type),
            }),
        }
    }

    fn section_text(&self, memory_type: MemoryType) -> String {
        let mut text = String::new();
        for candidate in self.section_candidates(memory_type) {
            let separator = if text.is_empty() { "" } else { "\n\n" };
            text.push_str(candidate.section_prefix.as_deref().unwrap_or(separator));
            text.push_str(&candidate.text);
        }
        if let Some(trailing) = self.section_trailing.get(&memory_type) {
            text.push_str(trailing);
        }
        text
    }

    fn section_candidates(&self, memory_type: MemoryType) -> impl Iterator<Item = &Candidate> {
        self.topics
            .iter()
            .flat_map(|topic| &topic.candidates)
            .filter(move |entry| in_section(entry, memory_type))
    }

    fn section_digest(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"background-prose-v2");
        for memory_type in MemoryType::ALL {
            let text = self.section_text(memory_type);
            digest.update((text.len() as u64).to_le_bytes());
            digest.update(text);
        }
        format!("{:x}", digest.finalize())
    }

    fn replace_section(
        &mut self,
        memory_type: MemoryType,
        text: &str,
        source: Source,
        include_paused: bool,
    ) {
        let mut previous = HashMap::<String, VecDeque<Candidate>>::new();
        self.topics.retain_mut(|topic| {
            let old_count = topic.candidates.len();
            let mut kept = Vec::with_capacity(old_count);
            for candidate in std::mem::take(&mut topic.candidates) {
                if candidate.memory_type == Some(memory_type)
                    && (include_paused || candidate.weight > 0.0)
                {
                    previous
                        .entry(candidate.text.clone())
                        .or_default()
                        .push_back(candidate);
                } else {
                    kept.push(candidate);
                }
            }
            topic.candidates = kept;
            if topic.candidates.len() == old_count {
                return true;
            }
            if topic
                .latest
                .is_some_and(|id| !topic.candidates.iter().any(|entry| entry.id == id))
            {
                topic.latest = None;
            }
            !topic.candidates.is_empty() || !topic.revoked.is_empty()
        });

        let mut offset = 0;
        let mut preceding_end = 0;
        for fragment in section_fragments(text) {
            let start = offset + fragment.len() - fragment.trim_start().len();
            let content = fragment.trim();
            offset += fragment.len();
            if content.is_empty() {
                continue;
            }
            let mut candidate = previous
                .get_mut(content)
                .and_then(VecDeque::pop_front)
                .unwrap_or_else(|| {
                    self.new_typed_candidate(content.to_owned(), memory_type, source)
                });
            candidate.section_prefix = Some(text[preceding_end..start].to_owned());
            candidate.weight = AUTO_WEIGHT;
            self.push_typed_candidate(candidate);
            preceding_end = start + content.len();
        }
        self.section_trailing.remove(&memory_type);
        if preceding_end < text.len() {
            self.section_trailing
                .insert(memory_type, text[preceding_end..].to_owned());
        }
    }

    fn insert_entry(&mut self, entry: EntryContent, source: Source) -> Result<Option<u64>, String> {
        let text = bounded(&entry.text, MAX_TEXT, "记忆内容")?;
        let key = folded(&text);
        if self.topics.iter().any(|topic| {
            topic.project.is_none()
                && topic.condition.is_none()
                && topic.candidates.iter().any(|candidate| {
                    candidate.weight > 0.0
                        && candidate.memory_type.is_some()
                        && (folded(&candidate.text) == key
                            || (source == Source::Manual
                                && candidate
                                    .fact_quotes
                                    .iter()
                                    .any(|quote| folded(quote) == key)))
                })
        }) {
            return Ok(None);
        }
        let mut candidate = self.new_typed_candidate(text, entry.memory_type, source);
        if let Some(mut prefix) = self.section_trailing.remove(&entry.memory_type) {
            if !prefix.ends_with("\n\n") {
                prefix.push('\n');
            }
            candidate.section_prefix = Some(prefix);
        }
        let id = candidate.id;
        self.push_typed_candidate(candidate);
        Ok(Some(id))
    }

    fn new_typed_candidate(
        &mut self,
        text: String,
        memory_type: MemoryType,
        source: Source,
    ) -> Candidate {
        Candidate {
            id: self.id(),
            text,
            weight: AUTO_WEIGHT,
            updated_at: self.timestamp(),
            last_evidence: None,
            source,
            memory_type: Some(memory_type),
            section_prefix: None,
            fact_quotes: Vec::new(),
        }
    }

    fn push_typed_candidate(&mut self, candidate: Candidate) {
        // Older readers still present a list of topics. Each new entry gets its own
        // projection, so its identity and write rules never depend on a topic name.
        let mut topic = Topic::new(
            self.id(),
            None,
            entry_title(&candidate.text).to_owned(),
            None,
        );
        topic.candidates.push(candidate);
        self.topics.push(topic);
    }

    fn update_entry(
        &mut self,
        id: u64,
        entry: EntryContent,
        target_quote: Option<&str>,
    ) -> Result<bool, String> {
        let mut replacement = bounded(&entry.text, MAX_TEXT, "记忆内容")?;
        let (topic, index) = self.location(id)?;
        let existing = &self.topics[topic].candidates[index];
        if existing.weight <= 0.0 {
            return Err("个性记忆已停用".into());
        }
        let fact_quotes = if existing.fact_quotes.is_empty() {
            Vec::new()
        } else {
            // Preserve the exact wording outside the replaced fact, including spacing.
            replacement = entry.text.trim().to_owned();
            target_quote
                .and_then(|quote| {
                    patched_fact_quotes(&existing.text, &existing.fact_quotes, quote, &replacement)
                })
                .ok_or("合写的个性记忆只能逐项修改")?
        };
        let memory_type = if let Some(quote) = target_quote {
            if !replacement_preserves_context(&existing.text, quote, &replacement) {
                return Err("个性记忆的修改引用无效".into());
            }
            if quote == existing.text {
                entry.memory_type
            } else {
                existing.memory_type.unwrap_or(entry.memory_type)
            }
        } else {
            entry.memory_type
        };
        if folded(&existing.text) == folded(&replacement)
            && existing.memory_type == Some(memory_type)
        {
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
        if candidate.memory_type != Some(memory_type) {
            candidate.section_prefix = None;
        }
        candidate.text = replacement;
        candidate.fact_quotes = fact_quotes;
        candidate.memory_type = Some(memory_type);
        candidate.updated_at = time;
        if candidate.source != Source::Edited {
            candidate.source = Source::Auto;
        }
        if projected_title {
            topic.title = entry_title(&candidate.text).to_owned();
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
            if !self.topics[topic].candidates[index].fact_quotes.is_empty() {
                return Err("合写的个性记忆只能逐项修改".into());
            }
        }
        let mut modified = self.update_entry(id, entry, None)?;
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
            if let Some(remainder_id) = self.insert_entry(remainder, Source::Auto)? {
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

fn in_section(entry: &Candidate, memory_type: MemoryType) -> bool {
    entry.memory_type == Some(memory_type) && entry.weight > 0.0
}

fn validate_section(text: &str) -> Result<(), String> {
    if text.len() > MAX_SECTION_BYTES
        || text
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return Err("记忆正文过长或包含无效字符".into());
    }
    Ok(())
}

fn section_fragments(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n').flat_map(|mut line| {
        std::iter::from_fn(move || {
            if line.is_empty() {
                return None;
            }
            let mut end = line.len().min(MAX_TEXT);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            if end < line.len() {
                if let Some((index, ch)) = line[..end].char_indices().rfind(|(index, ch)| {
                    *index >= MAX_TEXT / 2
                        && matches!(ch, '。' | '；' | '！' | '？' | ';' | '!' | '?')
                }) {
                    end = index + ch.len_utf8();
                }
            }
            let (fragment, rest) = line.split_at(end);
            line = rest;
            Some(fragment)
        })
    })
}

fn entry_title(text: &str) -> &str {
    let mut end = MAX_TERM.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
