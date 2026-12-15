use super::{Clock, Create, Schedule, TaskView};
use crate::{menus, notifications};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};

pub(crate) struct CountdownDesktop {
    schedule: Mutex<Result<Schedule, String>>,
    sleep: Arc<Mutex<Sleep>>,
}

#[derive(Default)]
struct Sleep {
    suspended: bool,
    wake: Option<Clock>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CountdownSnapshot {
    duration_active: bool,
}

impl CountdownDesktop {
    fn with_schedule<T>(
        &self,
        operation: impl FnOnce(&mut Schedule) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut schedule = self.schedule.lock().map_err(|_| "倒计时任务暂不可用")?;
        operation(schedule.as_mut().map_err(|error| error.clone())?)
    }
}

pub(crate) fn initialize(app: &AppHandle) {
    let schedule = (|| {
        let directory = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        Schedule::open(directory.join("countdown-reminders.json"), Clock::now())
    })();
    if let Err(error) = &schedule {
        eprintln!("无法初始化倒计时：{error}");
    }
    let sleep = Arc::new(Mutex::new(Sleep::default()));
    #[cfg(target_os = "macos")]
    observe_sleep(&sleep);
    app.manage(CountdownDesktop {
        schedule: Mutex::new(schedule),
        sleep,
    });
}

pub(crate) fn start_worker(app: AppHandle) {
    thread::spawn(move || {
        let mut published = snapshot(&app);
        let mut menu_tasks: Option<Vec<TaskView>> = None;
        let menu_retry = Arc::new(AtomicBool::new(false));
        let mut submitted = HashSet::new();
        loop {
            thread::sleep(Duration::from_millis(200));
            let state = app.state::<CountdownDesktop>();
            let (now, waiting) = {
                let Ok(mut sleep) = state.sleep.lock() else {
                    break;
                };
                if sleep.suspended {
                    continue;
                }
                let now = Clock::now();
                let result = state.with_schedule(|schedule| {
                    schedule.advance(now, sleep.wake)?;
                    Ok(schedule.list(now))
                });
                if result.is_ok() {
                    sleep.wake = None;
                }
                (now, result)
            };
            let Ok(tasks) = waiting else { continue };
            let next = project(&tasks);
            if next != published && app.emit("deskmon-countdown-changed", next).is_ok() {
                published = next;
            }
            let retry = menu_retry.swap(false, Ordering::AcqRel);
            if retry || menu_tasks.as_ref() != Some(&tasks) {
                let structurally_changed = retry
                    || menu_tasks.as_ref().is_none_or(|previous| {
                        !tasks
                            .iter()
                            .map(|task| task.id)
                            .eq(previous.iter().map(|task| task.id))
                    });
                menu_tasks = Some(tasks.clone());
                let handle = app.clone();
                let retry = menu_retry.clone();
                if app
                    .run_on_main_thread(move || {
                        if menus::refresh_countdown_menu(&handle, &tasks, structurally_changed)
                            .is_err()
                        {
                            retry.store(true, Ordering::Release);
                        }
                    })
                    .is_err()
                {
                    menu_retry.store(true, Ordering::Release);
                }
            }
            while let Ok(Some(pending)) =
                state.with_schedule(|schedule| Ok(schedule.next_delivery()))
            {
                let id = pending.id();
                if !notifications::countdown_presented(&app, id) {
                    break;
                }
                if state
                    .with_schedule(|schedule| schedule.mark_delivered(id))
                    .is_err()
                {
                    break;
                }
                submitted.remove(&id);
                notifications::countdown_saved(&app, id);
            }
            let notices = state.with_schedule(|schedule| {
                Ok(schedule
                    .pending_deliveries()
                    .iter()
                    .filter_map(|delivery| {
                        let id = delivery.id();
                        if submitted.contains(&id) {
                            return None;
                        }
                        let (title, text) = delivery.content(now);
                        Some((id, title, text))
                    })
                    .collect::<Vec<_>>())
            });
            if let Ok(notices) = notices {
                for (id, title, text) in notices {
                    if notifications::dispatch_countdown_finished(&app, id, title, text).is_err() {
                        break;
                    }
                    submitted.insert(id);
                }
            }
        }
    });
}

pub(crate) fn create(app: &AppHandle, request: Create) -> Result<TaskView, String> {
    app.state::<CountdownDesktop>()
        .with_schedule(|schedule| schedule.create(request, Clock::now()))
}

pub(crate) fn cancel(app: &AppHandle, id: u64) -> Result<(), String> {
    app.state::<CountdownDesktop>()
        .with_schedule(|schedule| schedule.cancel(id, Clock::now()))
}

pub(crate) fn list(app: &AppHandle) -> Result<Vec<TaskView>, String> {
    app.state::<CountdownDesktop>()
        .with_schedule(|schedule| Ok(schedule.list(Clock::now())))
}

fn project(tasks: &[TaskView]) -> CountdownSnapshot {
    CountdownSnapshot {
        duration_active: tasks.iter().any(|task| task.is_duration),
    }
}

pub(crate) fn snapshot(app: &AppHandle) -> CountdownSnapshot {
    list(app).map(|tasks| project(&tasks)).unwrap_or_default()
}

#[tauri::command]
pub(crate) fn get_countdown_snapshot(app: AppHandle) -> CountdownSnapshot {
    snapshot(&app)
}

#[cfg(target_os = "macos")]
fn observe_sleep(sleep: &Arc<Mutex<Sleep>>) {
    use block2::RcBlock;
    use objc2_app_kit::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
    };
    use objc2_foundation::NSNotification;
    use std::ptr::NonNull;

    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let state = sleep.clone();
    let will_sleep = RcBlock::new(move |_: NonNull<NSNotification>| {
        if let Ok(mut sleep) = state.lock() {
            sleep.suspended = true;
        }
    });
    let state = sleep.clone();
    let did_wake = RcBlock::new(move |_: NonNull<NSNotification>| {
        if let Ok(mut sleep) = state.lock() {
            sleep.suspended = false;
            sleep.wake = Some(Clock::now());
        }
    });
    // The workspace center retains both observers for the desktop app's lifetime.
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceWillSleepNotification),
            None,
            None,
            &will_sleep,
        );
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            None,
            &did_wake,
        );
    }
}
