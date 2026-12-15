use super::RequestNotificationTarget;
use crate::platform::atomic_file::{self, Access};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, io::Write, path::PathBuf};

const RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) enum Key {
    Countdown(u64),
    Request(RequestNotificationTarget),
}

impl Key {
    fn row_id(self) -> String {
        match self {
            Self::Countdown(id) => format!("countdown-{id}"),
            Self::Request(target) => {
                format!(
                    "request-{}-{:?}-{}",
                    target.scope_id, target.kind, target.id
                )
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Message {
    pub(super) key: Key,
    pub(super) title: String,
    pub(super) text: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Record {
    message: Message,
    collected_at: i64,
    unread: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Data {
    staged: Option<Message>,
    records: Vec<Record>,
    unconfirmed_countdowns: HashSet<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    id: String,
    title: String,
    text: String,
    has_request: bool,
}

#[derive(Default)]
pub(super) struct Inbox {
    data: Data,
    path: Option<PathBuf>,
    dirty: bool,
    durable_countdowns: HashSet<u64>,
    pub(super) revision: u64,
}

impl Inbox {
    pub(super) fn open(path: PathBuf, now: i64) -> Result<Self, String> {
        let data: Data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(error) => return Err(error.to_string()),
        };
        let mut inbox = Self {
            durable_countdowns: data.unconfirmed_countdowns.clone(),
            data,
            path: Some(path),
            ..Self::default()
        };
        // Assistant requests belong to the process-local conversation. Start
        // with the fresh session's empty request set before exposing any rows.
        inbox.retain_requests(&[]);
        inbox.collect_staged(now);
        inbox.expire(now);
        Ok(inbox)
    }

    pub(super) fn stage(&mut self, message: Message) {
        if let Key::Countdown(id) = message.key {
            self.data.unconfirmed_countdowns.insert(id);
        }
        self.data.staged = Some(message);
        self.dirty = true;
    }

    pub(super) fn collect_staged(&mut self, now: i64) {
        let Some(message) = self.data.staged.take() else {
            return;
        };
        self.dirty = true;
        if self
            .data
            .records
            .iter()
            .any(|record| record.message.key == message.key)
        {
            return;
        }
        self.data.records.push(Record {
            message,
            collected_at: now,
            unread: true,
        });
        self.revision += 1;
    }

    pub(super) fn clear_staged(&mut self) -> Option<Message> {
        let staged = self.data.staged.take();
        self.dirty |= staged.is_some();
        staged
    }

    pub(super) fn dismiss_staged(&mut self) -> Result<(), String> {
        if let Some(staged) = self.clear_staged() {
            if let Err(error) = self.flush() {
                self.data.staged = Some(staged);
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn retain_requests(&mut self, pending: &[RequestNotificationTarget]) {
        let valid = |message: &Message| match message.key {
            Key::Request(target) => pending.contains(&target),
            Key::Countdown(_) => true,
        };
        if self
            .data
            .staged
            .as_ref()
            .is_some_and(|message| !valid(message))
        {
            self.clear_staged();
        }
        self.retain_records(|record| valid(&record.message));
    }

    pub(super) fn expire(&mut self, now: i64) {
        self.retain_records(|record| {
            !matches!(record.message.key, Key::Countdown(_))
                || now.saturating_sub(record.collected_at) < RETENTION_SECONDS
        });
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        self.data
            .records
            .iter()
            .rev()
            .map(|record| Row {
                id: record.message.key.row_id(),
                title: record.message.title.clone(),
                text: record.message.text.clone(),
                has_request: matches!(record.message.key, Key::Request(_)),
            })
            .collect()
    }

    pub(super) fn has_unread(&self) -> bool {
        self.data.records.iter().any(|record| record.unread)
    }

    pub(super) fn mark_read(&mut self) {
        if self.has_unread() {
            for record in &mut self.data.records {
                record.unread = false;
            }
            self.dirty = true;
            self.revision += 1;
        }
    }

    pub(super) fn delete(&mut self, id: &str) -> Result<(), String> {
        let Some(index) = self
            .data
            .records
            .iter()
            .position(|record| record.message.key.row_id() == id)
        else {
            return Ok(());
        };
        let removed = self.data.records.remove(index);
        self.dirty = true;
        if let Err(error) = self.flush() {
            self.data.records.insert(index, removed);
            return Err(error);
        }
        self.revision += 1;
        Ok(())
    }

    pub(super) fn request(&self, id: &str) -> Option<RequestNotificationTarget> {
        self.data
            .records
            .iter()
            .find_map(|record| match record.message.key {
                Key::Request(target) if record.message.key.row_id() == id => Some(target),
                _ => None,
            })
    }

    pub(super) fn countdown_presented(&self, id: u64) -> bool {
        self.durable_countdowns.contains(&id)
    }

    pub(super) fn countdown_saved(&mut self, id: u64) {
        self.dirty |= self.data.unconfirmed_countdowns.remove(&id);
    }

    pub(super) fn flush(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let bytes = serde_json::to_vec(&self.data).map_err(|e| e.to_string())?;
            atomic_file::replace(path, Access::Private, |file| file.write_all(&bytes))
                .map_err(|e| format!("无法保存通知消息：{e}"))?;
        }
        self.durable_countdowns
            .clone_from(&self.data.unconfirmed_countdowns);
        self.dirty = false;
        Ok(())
    }

    fn retain_records(&mut self, keep: impl FnMut(&Record) -> bool) {
        let before = self.data.records.len();
        self.data.records.retain(keep);
        if self.data.records.len() != before {
            self.dirty = true;
            self.revision += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::RequestNotificationKind;

    fn countdown(id: u64) -> Message {
        Message {
            key: Key::Countdown(id),
            title: "倒计时结束".into(),
            text: "喝水".into(),
        }
    }

    #[test]
    fn read_delete_and_retention_survive_restart_independently_of_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("messages.json");
        let mut inbox = Inbox::open(path.clone(), 0).unwrap();
        inbox.stage(countdown(1));
        inbox.collect_staged(1);
        inbox.stage(countdown(2));
        inbox.collect_staged(2);
        inbox.mark_read();
        inbox.delete("countdown-2").unwrap();
        let mut restored = Inbox::open(path.clone(), RETENTION_SECONDS).unwrap();
        assert_eq!(restored.rows()[0].id, "countdown-1");
        assert!(!restored.has_unread());
        assert!(restored.countdown_presented(2));
        restored.countdown_saved(2);
        restored.flush().unwrap();
        let restored = Inbox::open(path, RETENTION_SECONDS + 1).unwrap();
        assert!(restored.rows().is_empty());
        assert!(!restored.countdown_presented(2));
    }

    #[test]
    fn failed_delete_and_dismiss_leave_the_original_message_available() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("messages.json");
        let mut inbox = Inbox::open(path.clone(), 0).unwrap();
        inbox.stage(countdown(1));
        inbox.collect_staged(1);
        inbox.stage(countdown(2));
        std::fs::create_dir(&path).unwrap();
        assert!(inbox.delete("countdown-1").is_err());
        assert!(inbox.dismiss_staged().is_err());
        std::fs::remove_dir(&path).unwrap();
        inbox.flush().unwrap();
        let restored = Inbox::open(path, 2).unwrap();
        assert_eq!(restored.rows().len(), 2);
    }

    #[test]
    fn pending_request_rows_open_by_target_and_are_removed_on_invalidation() {
        let mut inbox = Inbox::default();
        let target = RequestNotificationTarget {
            scope_id: 1,
            kind: RequestNotificationKind::Approval,
            id: 7,
        };
        let key = Key::Request(target);
        inbox.stage(Message {
            key,
            title: "待处理请求".into(),
            text: "Deskmon 有操作需要确认".into(),
        });
        inbox.collect_staged(1);
        assert_eq!(inbox.request(&key.row_id()), Some(target));
        inbox.retain_requests(&[target]);
        assert_eq!(inbox.rows().len(), 1);
        inbox.retain_requests(&[]);
        assert!(inbox.rows().is_empty());
        assert!(!inbox.has_unread());
    }
}
