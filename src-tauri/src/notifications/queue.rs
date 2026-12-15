#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_enqueued_countdown_is_confirmed_only_after_its_card_starts_presenting() {
        let mut queue = Queue::default();
        let notice = Notice::countdown(42, "倒计时提醒", "休息一下".into());
        queue.submit(notice.clone(), 0);
        queue.submit(notice, 1);

        assert!(queue.presentation(1, false).is_none());
        let card = queue.presentation(2, true).unwrap();
        assert_eq!(card.text, "休息一下");
        assert_eq!(queue.began(card.id, 3), Some(42));
        assert_eq!(queue.began(card.id, 4), None);
        assert!(queue.presentation(10_004, true).is_none());
    }

    #[test]
    fn a_batch_keeps_its_countdowns_and_discards_the_oldest_ordinary_notices() {
        let mut queue = Queue::default();
        queue.submit(Notice::countdown(42, "倒计时提醒", "喝水".into()), 1);
        for index in 0..=20 {
            queue.submit(
                Notice::ordinary(Source::Cli, None, index.to_string(), Tone::Normal),
                1,
            );
        }
        let first = queue.presentation(2, true).unwrap();
        assert_eq!(first.text, "喝水");
        queue.dismiss(first.id);
        assert_eq!(queue.presentation(3, true).unwrap().text, "1");
        assert!(queue.presentation(60_001, false).is_none());
        assert!(queue.presentation(60_002, true).is_none());
    }

    #[test]
    fn duplicates_keep_their_timer_and_a_paused_error_resumes_where_it_stopped() {
        let mut queue = Queue::default();
        let error = Notice::ordinary(Source::Screenshot, None, "请重试".into(), Tone::Error);
        queue.submit(error.clone(), 0);
        let card = queue.presentation(0, true).unwrap();
        queue.began(card.id, 0);
        queue.submit(error, 3_000);
        assert_eq!(queue.presentation(4_000, true).unwrap().count, 2);
        queue.set_engaged(card.id, true, 4_000);
        assert!(queue.presentation(10_000, false).is_none());
        assert_eq!(queue.presentation(70_000, true).unwrap().id, card.id);
        queue.began(card.id, 70_000);
        queue.set_engaged(card.id, false, 71_000);
        assert_eq!(queue.presentation(81_999, true).unwrap().id, card.id);
        assert!(queue.presentation(82_000, true).is_none());
    }

    #[test]
    fn deferred_requests_are_revalidated_and_a_retry_does_not_repeat_a_shown_request() {
        use super::super::RequestNotificationKind;
        let mut queue = Queue::default();
        let request = RequestNotificationTarget {
            scope_id: 1,
            kind: RequestNotificationKind::Approval,
            id: 4,
        };
        queue.synchronize_requests(&[request], true, 0);
        assert!(queue.presentation(1, false).is_none());
        queue.synchronize_requests(&[request], false, 2);
        assert!(queue.presentation(3, true).is_none());
        queue.synchronize_requests(&[request], true, 4);
        let card = queue.presentation(5, true).unwrap();
        queue.began(card.id, 6);
        queue.synchronize_requests(&[request], false, 7);
        assert_eq!(queue.request_for_action(card.id), Some(request));
        queue.synchronize_requests(&[request], true, 8);
        assert!(queue.presentation(9, true).is_none());
    }

    #[test]
    fn a_card_waiting_for_its_window_still_counts_toward_capacity() {
        let mut queue = Queue::default();
        queue.submit(
            Notice::ordinary(Source::Cli, None, "first".into(), Tone::Normal),
            0,
        );
        assert_eq!(queue.presentation(1, true).unwrap().text, "first");
        for index in 1..=20 {
            queue.submit(
                Notice::ordinary(Source::Cli, None, index.to_string(), Tone::Normal),
                2,
            );
        }
        assert_eq!(queue.presentation(3, true).unwrap().text, "1");
    }

    #[test]
    fn a_failed_window_and_failed_save_leave_the_countdown_recoverable() {
        use crate::countdown::{Clock, Create, Schedule};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("countdowns.json");
        let start = Clock::fixed(
            "2026-12-15T13:00:00".parse().unwrap(),
            "2026-12-15T05:00:00Z".parse().unwrap(),
        );
        let due = Clock::fixed(
            "2026-12-15T13:02:00".parse().unwrap(),
            "2026-12-15T05:02:00Z".parse().unwrap(),
        );
        let mut schedule = Schedule::open(path.clone(), start).unwrap();
        let request: Create =
            serde_json::from_value(serde_json::json!({ "after_minutes": 1, "message": "喝水" }))
                .unwrap();
        let task = schedule.create(request, start).unwrap();
        schedule.advance(due, None).unwrap();
        let (title, body) = schedule.next_delivery().unwrap().content(due);
        let mut queue = Queue::default();
        queue.submit(Notice::countdown(task.id, title, body), 0);
        let card = queue.presentation(1, true).unwrap();
        queue.awaiting_presentation(2);
        assert!(!queue.countdown_presented(task.id));

        let backup = directory.path().join("saved-delivery.json");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(queue.presentation(501, true).unwrap().id, card.id);
        queue.close_from_card(card.id, 502);
        assert!(queue.countdown_presented(task.id));
        assert!(schedule.mark_delivered(task.id).is_err());
        assert!(queue.presentation(503, true).is_none());

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(backup, &path).unwrap();
        let mut restarted = Schedule::open(path.clone(), due).unwrap();
        assert_eq!(
            restarted.next_delivery().unwrap().content(due),
            ("倒计时提醒", "喝水".into())
        );
        restarted.mark_delivered(task.id).unwrap();
        assert!(Schedule::open(path, due).unwrap().next_delivery().is_none());
    }
}
use super::{
    inbox::{Key, Message},
    RequestNotificationTarget,
};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};

const DUPLICATE_WINDOW_MS: u64 = 10_000;
const WAIT_LIMIT_MS: u64 = 60_000;
const MAX_WAITING: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Screenshot,
    Cli,
    CliInstallation,
    MemoryChain,
    Menu,
    Preview,
    Pet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Tone {
    Normal,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ordinary(Source),
    Countdown(u64),
    Request(RequestNotificationTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notice {
    kind: Kind,
    title: Option<String>,
    text: String,
    tone: Tone,
}

impl Notice {
    pub(super) fn countdown_id(&self) -> Option<u64> {
        match self.kind {
            Kind::Countdown(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn ordinary(
        source: Source,
        title: Option<String>,
        text: String,
        tone: Tone,
    ) -> Self {
        Self {
            kind: Kind::Ordinary(source),
            title: title.filter(|title| !title.trim().is_empty()),
            text,
            tone,
        }
    }

    pub(super) fn countdown(id: u64, title: &str, text: String) -> Self {
        Self {
            kind: Kind::Countdown(id),
            title: Some(title.into()),
            text,
            tone: Tone::Normal,
        }
    }

    fn request(target: RequestNotificationTarget) -> Self {
        Self {
            kind: Kind::Request(target),
            title: Some("Deskmon".into()),
            text: "Deskmon 有操作需要确认".into(),
            tone: Tone::Normal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Card {
    pub(super) id: u64,
    title: Option<String>,
    text: String,
    tone: Tone,
    count: u32,
    has_request: bool,
}

struct Entry {
    id: u64,
    notice: Notice,
    last_received: u64,
    count: u32,
    remaining: u64,
    started: bool,
    engaged: bool,
}

impl Entry {
    fn ordinary(&self) -> bool {
        matches!(self.notice.kind, Kind::Ordinary(_))
    }

    fn card(&self) -> Card {
        Card {
            id: self.id,
            title: self.notice.title.clone(),
            text: self.notice.text.clone(),
            tone: self.notice.tone,
            count: self.count,
            has_request: matches!(self.notice.kind, Kind::Request(_)),
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    waiting: VecDeque<Entry>,
    current: Option<Entry>,
    next_id: u64,
    running_since: Option<u64>,
    displayable: bool,
    rendered: bool,
    shown_countdowns: HashSet<u64>,
    shown_requests: HashSet<RequestNotificationTarget>,
    last_request: Option<(u64, RequestNotificationTarget)>,
    elapsed: bool,
}

impl Queue {
    pub(super) fn submit(&mut self, notice: Notice, now: u64) {
        if notice.text.trim().is_empty() {
            return;
        }
        self.expire_waiting(now);
        if matches!(notice.kind, Kind::Countdown(id) if self.shown_countdowns.contains(&id))
            || matches!(notice.kind, Kind::Request(target) if self.shown_requests.contains(&target))
        {
            return;
        }
        let ordinary = matches!(notice.kind, Kind::Ordinary(_));
        let duplicate = self
            .current
            .iter_mut()
            .chain(&mut self.waiting)
            .find(|entry| {
                if ordinary {
                    entry.notice == notice
                        && now.saturating_sub(entry.last_received) <= DUPLICATE_WINDOW_MS
                } else {
                    entry.notice.kind == notice.kind
                }
            });
        if let Some(entry) = duplicate {
            if ordinary {
                entry.last_received = now;
                entry.count = entry.count.saturating_add(1);
            }
            return;
        }
        let unseen_current = self
            .current
            .as_ref()
            .is_some_and(|entry| entry.ordinary() && !entry.started);
        if ordinary
            && self.waiting.iter().filter(|entry| entry.ordinary()).count()
                + usize::from(unseen_current)
                >= MAX_WAITING
        {
            if unseen_current {
                self.finish();
            } else if let Some(index) = self.waiting.iter().position(Entry::ordinary) {
                self.waiting.remove(index);
            }
        }
        self.next_id += 1;
        let remaining = if notice.tone == Tone::Error {
            15_000
        } else {
            10_000
        };
        self.waiting.push_back(Entry {
            id: self.next_id,
            notice,
            last_received: now,
            count: 1,
            remaining,
            started: false,
            engaged: false,
        });
    }

    pub(super) fn synchronize_requests(
        &mut self,
        pending: &[RequestNotificationTarget],
        both_closed: bool,
        now: u64,
    ) -> bool {
        self.shown_requests
            .retain(|target| pending.contains(target));
        let obsolete = |entry: &Entry| matches!(entry.notice.kind, Kind::Request(target) if !both_closed || !pending.contains(&target));
        self.waiting.retain(|entry| !obsolete(entry));
        let withdrawn = self.current.as_ref().is_some_and(obsolete);
        if withdrawn {
            self.finish();
        }
        if both_closed {
            for target in pending {
                self.submit(Notice::request(*target), now);
            }
        }
        withdrawn
    }

    pub(super) fn presentation(&mut self, now: u64, available: bool) -> Option<Card> {
        self.consume_elapsed(now);
        self.displayable = available;
        self.expire_waiting(now);
        if self.current.as_ref().is_some_and(|entry| {
            entry.remaining == 0
                || (entry.ordinary()
                    && !entry.started
                    && now.saturating_sub(entry.last_received) >= WAIT_LIMIT_MS)
        }) {
            self.elapsed = self.current.as_ref().is_some_and(|entry| entry.started);
            self.finish();
        }
        if !available {
            self.rendered = false;
            return None;
        }
        if self.current.is_none() {
            self.current = self.waiting.pop_front();
        }
        self.resume_clock(now);
        self.current.as_ref().map(Entry::card)
    }

    pub(super) fn take_elapsed(&mut self) -> bool {
        std::mem::take(&mut self.elapsed)
    }

    pub(super) fn is_current(&self, id: u64) -> bool {
        self.current.as_ref().is_some_and(|entry| entry.id == id)
    }

    pub(super) fn starting_message(&self, id: u64) -> Option<Message> {
        let entry = self
            .current
            .as_ref()
            .filter(|entry| self.displayable && entry.id == id && !entry.started)?;
        let (key, title) = match entry.notice.kind {
            Kind::Countdown(id) => (Key::Countdown(id), entry.notice.title.clone()?),
            Kind::Request(target) => (Key::Request(target), "待处理请求".into()),
            Kind::Ordinary(_) => return None,
        };
        Some(Message {
            key,
            title,
            text: entry.notice.text.clone(),
        })
    }

    pub(super) fn began(&mut self, id: u64, now: u64) -> Option<u64> {
        if !self.displayable {
            return None;
        }
        self.consume_elapsed(now);
        let entry = self.current.as_mut().filter(|entry| entry.id == id)?;
        self.rendered = true;
        let first = !entry.started;
        entry.started = true;
        let kind = entry.notice.kind;
        self.resume_clock(now);
        if !first {
            return None;
        }
        match kind {
            Kind::Countdown(id) => {
                self.shown_countdowns.insert(id);
                Some(id)
            }
            Kind::Request(target) => {
                self.shown_requests.insert(target);
                self.last_request = Some((id, target));
                None
            }
            Kind::Ordinary(_) => None,
        }
    }

    pub(super) fn awaiting_presentation(&mut self, now: u64) {
        self.consume_elapsed(now);
        self.rendered = false;
    }

    pub(super) fn set_engaged(&mut self, id: u64, engaged: bool, now: u64) {
        self.consume_elapsed(now);
        if let Some(entry) = self.current.as_mut().filter(|entry| entry.id == id) {
            entry.engaged = engaged;
        }
        self.resume_clock(now);
    }

    pub(super) fn dismiss(&mut self, id: u64) {
        if self.current.as_ref().is_some_and(|entry| entry.id == id) {
            self.finish();
        }
    }

    pub(super) fn close_from_card(&mut self, id: u64, now: u64) {
        // A click can arrive between orderFront and the next visibility poll.
        self.began(id, now);
        if self.current.as_ref().is_some_and(|entry| {
            entry.id == id && !entry.started && matches!(entry.notice.kind, Kind::Countdown(_))
        }) {
            return;
        }
        self.dismiss(id);
    }

    pub(super) fn request_for_action(&self, id: u64) -> Option<RequestNotificationTarget> {
        let current = self
            .current
            .as_ref()
            .filter(|entry| entry.id == id)
            .and_then(|entry| match entry.notice.kind {
                Kind::Request(target) => Some(target),
                _ => None,
            });
        current.or_else(|| {
            self.last_request
                .filter(|(card_id, _)| *card_id == id)
                .map(|(_, target)| target)
        })
    }

    pub(super) fn request_opened(&mut self, id: u64) {
        self.dismiss(id);
        if self.last_request.is_some_and(|(card_id, _)| card_id == id) {
            self.last_request = None;
        }
    }

    #[cfg(test)]
    fn countdown_presented(&self, id: u64) -> bool {
        self.shown_countdowns.contains(&id)
    }

    pub(super) fn countdown_saved(&mut self, id: u64) {
        self.shown_countdowns.remove(&id);
    }

    pub(super) fn has_work(&self) -> bool {
        self.current.is_some() || !self.waiting.is_empty()
    }

    fn finish(&mut self) {
        self.current = None;
        self.running_since = None;
        self.rendered = false;
    }

    fn expire_waiting(&mut self, now: u64) {
        self.waiting.retain(|entry| {
            !entry.ordinary() || now.saturating_sub(entry.last_received) < WAIT_LIMIT_MS
        });
    }

    fn consume_elapsed(&mut self, now: u64) {
        if let (Some(since), Some(entry)) = (self.running_since.take(), self.current.as_mut()) {
            entry.remaining = entry.remaining.saturating_sub(now.saturating_sub(since));
        }
    }

    fn resume_clock(&mut self, now: u64) {
        if self.displayable
            && self.rendered
            && self.current.as_ref().is_some_and(|entry| !entry.engaged)
        {
            self.running_since = Some(now);
        }
    }
}
