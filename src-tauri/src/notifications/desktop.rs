use super::{
    queue::{Card, Notice, Queue},
    NotificationPosition, RequestNotificationTarget,
};
use crate::{assistant, platform, settings::PreferencesState};
use serde::Serialize;
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[cfg(target_os = "macos")]
#[path = "panel.rs"]
mod panel;

pub(super) const WINDOW: &str = "global-notification";
const EVENT: &str = "deskmon-global-notification";

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Projection {
    card: Card,
    max_width: f64,
    max_height: f64,
}

#[derive(Default)]
pub(crate) struct Desktop(Mutex<Presentation>);

#[derive(Default)]
struct Presentation {
    queue: Queue,
    screenshot: bool,
    ready: bool,
    sent: Option<Projection>,
    measured: Option<Measurement>,
    expanded: Option<u64>,
    retry_window_after: u64,
    renderer_deadline: u64,
}

struct Measurement {
    id: u64,
    width: f64,
    height: f64,
    outline: Vec<[f64; 2]>,
}

#[cfg(target_os = "macos")]
enum WindowWork {
    Idle,
    Create,
    Rebuild,
}

fn now() -> u64 {
    if let Some(ms) = platform::continuous_time_ms().and_then(|ms| u64::try_from(ms).ok()) {
        return ms;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn update<T>(app: &AppHandle, f: impl FnOnce(&mut Presentation) -> T) -> Result<T, String> {
    let desktop = app.state::<Desktop>();
    let mut state = desktop.0.lock().map_err(|_| "全局通知暂不可用")?;
    Ok(f(&mut state))
}

pub(super) fn submit(app: &AppHandle, notice: Notice) -> Result<(), String> {
    update(app, |state| state.queue.submit(notice, now()))
}

pub(super) fn forward_pet_reminders(
    app: &AppHandle,
    reminders: Vec<super::PetReminder>,
) -> Result<(), String> {
    update(app, |state| {
        let clock = now();
        for reminder in reminders.into_iter().take(20) {
            state.queue.submit(
                Notice::ordinary(
                    super::Source::Pet,
                    reminder.title,
                    reminder.text,
                    reminder.tone,
                ),
                clock,
            );
        }
    })
}

pub(super) fn synchronize_requests(
    app: &AppHandle,
    pending: &[RequestNotificationTarget],
    closed: bool,
) -> Result<(), String> {
    update(app, |state| {
        state.queue.synchronize_requests(pending, closed, now())
    })
}

pub(super) fn countdown_presented(app: &AppHandle, id: u64) -> bool {
    update(app, |state| state.queue.countdown_presented(id)).unwrap_or(false)
}

pub(super) fn countdown_saved(app: &AppHandle, id: u64) {
    let _ = update(app, |state| state.queue.countdown_saved(id));
}

pub(super) fn start(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        panel::observe_desktop(app);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(70)).await;
                let needs_projection =
                    update(&app, |state| state.queue.has_work() || state.sent.is_some())
                        .unwrap_or(false);
                if needs_projection {
                    let _ = platform::on_main_thread(app.clone(), |app| project(&app)).await;
                }
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub(super) fn pause_for_screenshot(app: &AppHandle) -> Result<(), String> {
    // Callers begin the screenshot on the main thread. Hiding is synchronous so
    // the capture process cannot collect a frame with the notification in it.
    #[cfg(target_os = "macos")]
    panel::hide_for_capture()?;
    update(app, |state| {
        state.screenshot = true;
        state.queue.presentation(now(), false);
    })
}

pub(super) fn finish_screenshot(app: &AppHandle) {
    let _ = update(app, |state| state.screenshot = false);
}

#[cfg(target_os = "macos")]
fn project(app: &AppHandle) {
    let clock = now();
    let has_host = app.get_webview_window(WINDOW).is_some();
    let work_area = if update(app, |state| state.screenshot).unwrap_or(true) {
        None
    } else {
        panel::work_area()
    };
    let work = update(app, |state| {
        let available = !state.screenshot && work_area.is_some();
        let card = state.queue.presentation(clock, available);
        let Some((card, area)) = card.zip(work_area) else {
            panel::hide();
            state.renderer_deadline = clock.saturating_add(5_000);
            if !state.queue.has_work() {
                state.sent = None;
                state.measured = None;
            }
            return WindowWork::Idle;
        };

        if !has_host {
            state.ready = false;
            state.sent = None;
            state.measured = None;
            state.queue.awaiting_presentation(clock);
            if clock >= state.retry_window_after {
                state.retry_window_after = clock.saturating_add(1_000);
                state.renderer_deadline = clock.saturating_add(5_000);
                return WindowWork::Create;
            }
            return WindowWork::Idle;
        }
        if !state.ready {
            return if clock >= state.renderer_deadline {
                WindowWork::Rebuild
            } else {
                WindowWork::Idle
            };
        }
        let id = card.id;
        let (max_width, max_height) = area.limits();
        let projection = Projection {
            card,
            max_width,
            max_height,
        };
        if let Some(sent) = &state.sent {
            if sent.card.id != id {
                panel::hide();
                state.measured = None;
            }
        }
        if state.sent.as_ref() != Some(&projection)
            && app.emit_to(WINDOW, EVENT, &projection).is_ok()
        {
            if state
                .sent
                .as_ref()
                .is_none_or(|previous| previous.card.id != id)
            {
                state.renderer_deadline = clock.saturating_add(5_000);
                if state.expanded != Some(id) {
                    state.expanded = None;
                }
            }
            state.sent = Some(projection);
        }

        if let Some(measurement) = state.measured.as_ref().filter(|measured| measured.id == id) {
            let position = app
                .state::<PreferencesState>()
                .read(|settings| settings.notification_position)
                .unwrap_or_default();
            let (visible, hovered) = panel::present(area, position, measurement);
            state
                .queue
                .set_engaged(id, hovered || state.expanded == Some(id), clock);
            if visible {
                state.queue.began(id, clock);
                state.renderer_deadline = clock.saturating_add(5_000);
            } else {
                state.queue.awaiting_presentation(clock);
                if clock >= state.renderer_deadline {
                    return WindowWork::Rebuild;
                }
            }
        } else if clock >= state.renderer_deadline {
            return WindowWork::Rebuild;
        }
        WindowWork::Idle
    })
    .unwrap_or(WindowWork::Idle);
    match work {
        WindowWork::Create => {
            if let Err(error) = panel::create(app) {
                eprintln!("无法创建全局通知浮窗：{error}");
            }
        }
        WindowWork::Rebuild => {
            panel::discard();
            let _ = update(app, |state| {
                state.queue.awaiting_presentation(clock);
                state.ready = false;
                state.renderer_deadline = clock.saturating_add(5_000);
                state.sent = None;
                state.measured = None;
                state.expanded = None;
            });
            if let Some(host) = app.get_webview_window(WINDOW) {
                let _ = host.destroy();
            }
        }
        WindowWork::Idle => {}
    }
}

fn for_card<T>(
    window: &WebviewWindow,
    f: impl FnOnce(&mut Presentation) -> T,
) -> Result<T, String> {
    if window.label() != WINDOW {
        return Err("此操作由全局通知窗口接收".into());
    }
    update(window.app_handle(), f)
}

#[tauri::command]
pub(crate) fn notification_ready(window: WebviewWindow) -> Result<(), String> {
    for_card(&window, |state| {
        state.queue.awaiting_presentation(now());
        state.ready = true;
        state.sent = None;
        state.measured = None;
    })
}

#[tauri::command]
pub(crate) fn notification_layout(
    window: WebviewWindow,
    id: u64,
    width: f64,
    height: f64,
    outline: Vec<[f64; 2]>,
) -> Result<(), String> {
    for_card(&window, |state| {
        if state.sent.as_ref().is_some_and(|sent| sent.card.id == id)
            && width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0
            && (3..=24).contains(&outline.len())
            && outline
                .iter()
                .all(|[x, y]| (0.0..=width).contains(x) && (0.0..=height).contains(y))
        {
            state.measured = Some(Measurement {
                id,
                width: width.ceil(),
                height: height.ceil(),
                outline,
            });
        }
    })
}

#[tauri::command]
pub(crate) fn notification_engaged(
    window: WebviewWindow,
    id: u64,
    engaged: bool,
) -> Result<(), String> {
    for_card(&window, |state| {
        if state.sent.as_ref().is_some_and(|sent| sent.card.id == id) {
            state.expanded = engaged.then_some(id);
            if engaged {
                state.queue.set_engaged(id, true, now());
            }
        }
    })
}

#[tauri::command]
pub(crate) fn notification_close(window: WebviewWindow, id: u64) -> Result<(), String> {
    for_card(&window, |state| state.queue.close_from_card(id, now()))
}

#[tauri::command]
pub(crate) async fn notification_open_request(
    window: WebviewWindow,
    id: u64,
) -> Result<(), String> {
    let target = for_card(&window, |state| {
        let target = state.queue.request_for_action(id);
        if target.is_some() {
            state.queue.began(id, now());
        }
        target
    })?;
    if let Some(target) = target {
        assistant::desktop::open_notification_request(window.app_handle(), target).await?;
        for_card(&window, |state| state.queue.request_opened(id))?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn preview_global_notification(app: AppHandle) -> Result<(), String> {
    super::dispatch(
        &app,
        super::Source::Preview,
        Some("Deskmon".into()),
        "这是一条试发通知。".into(),
        super::Tone::Normal,
    )
}

#[cfg(target_os = "macos")]
fn desktop_became_unavailable(app: &AppHandle) {
    panel::hide();
    let _ = update(app, |state| state.queue.presentation(now(), false));
}
