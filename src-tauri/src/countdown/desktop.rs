use super::{Clock, Schedule, TaskView};
use crate::{menus, notifications, pet};
use serde::Serialize;
use std::{
    fs,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

pub(crate) struct CountdownDesktop {
    schedule: Mutex<Result<Schedule, String>>,
    pet_generation: AtomicU64,
    pet_presented: AtomicU64,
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
        pet_generation: AtomicU64::new(0),
        pet_presented: AtomicU64::new(0),
        sleep,
    });
}

pub(crate) fn start_worker(app: AppHandle) {
    thread::spawn(move || {
        let mut published = snapshot(&app);
        let mut menu_tasks: Option<Vec<TaskView>> = None;
        let mut submitted = None;
        let mut delivered = None;
        loop {
            thread::sleep(Duration::from_millis(200));
            let state = app.state::<CountdownDesktop>();
            let now = Clock::now();
            let waiting = {
                let Ok(mut sleep) = state.sleep.lock() else {
                    break;
                };
                if sleep.suspended {
                    continue;
                }
                let result = state.with_schedule(|schedule| {
                    schedule.advance(now, sleep.wake)?;
                    Ok(schedule.list(now))
                });
                if result.is_ok() {
                    sleep.wake = None;
                }
                result
            };
            let Ok(tasks) = waiting else { continue };
            let next = project(&tasks);
            if next != published && app.emit("deskmon-countdown-changed", next).is_ok() {
                published = next;
            }
            if menu_tasks.as_ref() != Some(&tasks) {
                let structurally_changed = menu_tasks.as_ref().is_none_or(|previous| {
                    !tasks
                        .iter()
                        .map(|task| task.id)
                        .eq(previous.iter().map(|task| task.id))
                });
                menu_tasks = Some(tasks.clone());
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    let _ = menus::refresh_countdown_menu(&handle, &tasks, structurally_changed);
                });
            }
            while let Ok(Some(pending)) =
                state.with_schedule(|schedule| Ok(schedule.next_delivery()))
            {
                let id = pending.id();
                if delivered != Some(id) {
                    if state.pet_presented.load(Ordering::Acquire) != id {
                        let generation = state.pet_generation.load(Ordering::Acquire);
                        if submitted == Some((id, generation)) && pet::is_visible(&app) != Ok(false)
                        {
                            break;
                        }
                        let (title, text) = pending.content(now);
                        match notifications::dispatch_countdown_finished(
                            &app,
                            id,
                            title,
                            text,
                            generation != 0,
                        ) {
                            Ok(notifications::DeliveryRoute::Desktop) => {
                                submitted = Some((id, generation));
                                break;
                            }
                            Ok(notifications::DeliveryRoute::System) => {}
                            Ok(notifications::DeliveryRoute::Waiting) | Err(_) => break,
                        }
                    }
                    delivered = Some(id);
                }
                if state
                    .with_schedule(|schedule| schedule.mark_delivered(id))
                    .is_err()
                {
                    break;
                }
                submitted = None;
                delivered = None;
            }
        }
    });
}

pub(crate) fn with_schedule<T>(
    app: &AppHandle,
    operation: impl FnOnce(&mut Schedule) -> Result<T, String>,
) -> Result<T, String> {
    app.state::<CountdownDesktop>().with_schedule(operation)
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
pub(crate) fn countdown_presentation_ready(
    window: WebviewWindow,
) -> Result<CountdownSnapshot, String> {
    if window.label() != pet::WINDOW {
        return Err("倒计时提示由桌宠窗口接收".into());
    }
    let app = window.app_handle();
    app.state::<CountdownDesktop>()
        .pet_generation
        .fetch_add(1, Ordering::AcqRel);
    Ok(snapshot(app))
}

#[tauri::command]
pub(crate) fn countdown_presented(window: WebviewWindow, id: u64) -> Result<(), String> {
    if window.label() != pet::WINDOW {
        return Err("倒计时提示由桌宠窗口接收".into());
    }
    let state = window.state::<CountdownDesktop>();
    state.with_schedule(|schedule| {
        if schedule
            .next_delivery()
            .is_some_and(|pending| pending.id() == id)
        {
            state.pet_presented.store(id, Ordering::Release);
        }
        Ok(())
    })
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
