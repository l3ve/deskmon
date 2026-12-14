pub(crate) mod desktop;
mod storage;

use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const LOCAL_MINUTE: &str = "%Y-%m-%d %H:%M";

#[derive(Clone, Copy)]
pub(crate) struct Clock {
    pub(crate) local: NaiveDateTime,
    pub(crate) utc: DateTime<Utc>,
}

impl Clock {
    pub(crate) fn now() -> Self {
        let local = Local::now();
        Self {
            local: local.naive_local(),
            utc: local.to_utc(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Create {
    at_local: Option<String>,
    after_minutes: Option<u64>,
    message: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Deadline {
    Local(NaiveDateTime),
    Duration {
        ends_at: DateTime<Utc>,
        minutes: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Task {
    id: u64,
    deadline: Deadline,
    original_at: NaiveDateTime,
    message: Option<String>,
}

impl Task {
    fn remaining(&self, now: Clock) -> TimeDelta {
        match self.deadline {
            Deadline::Local(at) => at - now.local,
            Deadline::Duration { ends_at, .. } => ends_at - now.utc,
        }
    }

    fn subject(&self) -> String {
        self.message.clone().unwrap_or_else(|| match self.deadline {
            Deadline::Local(_) => "倒计时".into(),
            Deadline::Duration { minutes, .. } => format!("{minutes} 分钟倒计时"),
        })
    }

    fn view(&self, now: Clock) -> TaskView {
        TaskView {
            id: self.id,
            message: self.subject(),
            at_local: self.original_at.format(LOCAL_MINUTE).to_string(),
            remaining_seconds: self
                .remaining(now)
                .num_milliseconds()
                .max(0)
                .cast_unsigned()
                .div_ceil(1000),
            is_duration: matches!(self.deadline, Deadline::Duration { .. }),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TaskView {
    pub(crate) id: u64,
    pub(crate) message: String,
    pub(crate) at_local: String,
    pub(crate) remaining_seconds: u64,
    #[serde(skip)]
    pub(crate) is_duration: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Delivery {
    task: Task,
    expired: bool,
}

impl Delivery {
    pub(crate) fn id(&self) -> u64 {
        self.task.id
    }

    pub(crate) fn content(&self, now: Clock) -> (&'static str, String) {
        if self.expired {
            let at = self.task.original_at;
            let pattern = if at.year() == now.local.year() {
                "%-m 月 %-d 日 %H:%M"
            } else {
                "%Y 年 %-m 月 %-d 日 %H:%M"
            };
            let text = format!(
                "原定时间：{}\n事项：{}",
                at.format(pattern),
                self.task.subject()
            );
            return ("任务已过期", text);
        }
        let text = match self.task.message.as_ref() {
            Some(message) => message.clone(),
            None => format!("{}结束", self.task.subject()),
        };
        ("倒计时提醒", text)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Data {
    next_id: u64,
    waiting: Vec<Task>,
    deliveries: Vec<Delivery>,
}

pub(crate) struct Schedule {
    path: PathBuf,
    data: Data,
}

impl Schedule {
    pub(crate) fn open(path: PathBuf, now: Clock) -> Result<Self, String> {
        let mut data = storage::read(&path)?;
        for delivery in &mut data.deliveries {
            delivery.expired = true;
        }
        let mut schedule = Self { path, data };
        schedule.advance(now, Some(now))?;
        Ok(schedule)
    }

    fn save(&mut self, data: Data) -> Result<(), String> {
        storage::save(&self.path, &data)?;
        self.data = data;
        Ok(())
    }

    pub(crate) fn create(&mut self, request: Create, now: Clock) -> Result<TaskView, String> {
        let (deadline, original_at) = match (request.at_local, request.after_minutes) {
            (Some(input), None) => {
                let at = NaiveDateTime::parse_from_str(&input, LOCAL_MINUTE)
                    .ok()
                    .filter(|at| at.format(LOCAL_MINUTE).to_string() == input)
                    .ok_or("请提供有效的本地日期时间，格式为 YYYY-MM-DD HH:mm")?;
                if at <= now.local {
                    return Err("到点时间已过，请提供一个未来的时间".into());
                }
                (Deadline::Local(at), at)
            }
            (None, Some(minutes)) if minutes > 0 => {
                let duration = i64::try_from(minutes)
                    .ok()
                    .and_then(TimeDelta::try_minutes)
                    .ok_or("倒计时时长超出范围")?;
                let ends_at = now
                    .utc
                    .checked_add_signed(duration)
                    .ok_or("倒计时时长超出范围")?;
                let original_at = now
                    .local
                    .checked_add_signed(duration)
                    .ok_or("倒计时时长超出范围")?;
                (Deadline::Duration { ends_at, minutes }, original_at)
            }
            (None, Some(_)) => return Err("倒计时时长须为正整数分钟".into()),
            _ => return Err("请在本地到点时间和持续分钟数中选择一项".into()),
        };
        let mut data = self.data.clone();
        data.next_id = data.next_id.checked_add(1).ok_or("倒计时任务编号已用尽")?;
        let task = Task {
            id: data.next_id,
            deadline,
            original_at,
            message: request
                .message
                .map(|message| message.trim().to_owned())
                .filter(|message| !message.is_empty()),
        };
        let view = task.view(now);
        data.waiting.push(task);
        self.save(data)?;
        Ok(view)
    }

    pub(crate) fn cancel(&mut self, id: u64, now: Clock) -> Result<(), String> {
        let mut data = self.data.clone();
        let index = data
            .waiting
            .iter()
            .position(|task| task.id == id && task.remaining(now) > TimeDelta::zero())
            .ok_or("这项提醒已结束或不存在")?;
        data.waiting.remove(index);
        self.save(data)
    }

    pub(crate) fn list(&self, now: Clock) -> Vec<TaskView> {
        let mut tasks: Vec<_> = self
            .data
            .waiting
            .iter()
            .filter(|task| task.remaining(now) > TimeDelta::zero())
            .collect();
        tasks.sort_by_key(|task| (task.remaining(now), task.id));
        tasks.into_iter().map(|task| task.view(now)).collect()
    }

    pub(crate) fn advance(
        &mut self,
        now: Clock,
        missed_until: Option<Clock>,
    ) -> Result<(), String> {
        if self
            .data
            .waiting
            .iter()
            .all(|task| task.remaining(now) > TimeDelta::zero())
        {
            return Ok(());
        }
        let mut data = self.data.clone();
        let mut due = Vec::new();
        data.waiting.retain(|task| {
            if task.remaining(now) > TimeDelta::zero() {
                return true;
            }
            due.push(Delivery {
                task: task.clone(),
                expired: missed_until.is_some_and(|wake| task.remaining(wake) <= TimeDelta::zero()),
            });
            false
        });
        due.sort_by_key(|delivery| (delivery.task.remaining(now), delivery.id()));
        data.deliveries.extend(due);
        self.save(data)
    }

    pub(crate) fn next_delivery(&self) -> Option<Delivery> {
        self.data.deliveries.first().cloned()
    }

    pub(crate) fn mark_delivered(&mut self, id: u64) -> Result<(), String> {
        let mut data = self.data.clone();
        data.deliveries.retain(|delivery| delivery.id() != id);
        self.save(data)
    }
}
