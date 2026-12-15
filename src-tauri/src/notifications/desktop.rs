use super::{
    inbox::{Inbox, Row},
    message_window,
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
    inbox: Inbox,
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

fn wall_time() -> i64 {
    (platform::now_ms() / 1_000) as i64
}

impl Presentation {
    fn card(&mut self, clock: u64, available: bool) -> Option<Card> {
        let card = self.queue.presentation(clock, available);
        if self.queue.take_elapsed() {
            self.inbox.collect_staged(wall_time());
        }
        card
    }

    fn began(&mut self, id: u64, clock: u64) {
        if let Some(message) = self.queue.starting_message(id) {
            self.inbox.stage(message);
        }
        self.queue.began(id, clock);
    }

    fn close(&mut self, id: u64, clock: u64) -> Result<(), String> {
        if !self.queue.is_current(id) {
            return Ok(());
        }
        self.began(id, clock);
        self.inbox.dismiss_staged()?;
        self.queue.close_from_card(id, clock);
        Ok(())
    }
}

pub(super) fn submit(app: &AppHandle, notice: Notice) -> Result<(), String> {
    update(app, |state| {
        if !notice
            .countdown_id()
            .is_some_and(|id| state.inbox.countdown_presented(id))
        {
            state.queue.submit(notice, now());
        }
    })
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
        if state.queue.synchronize_requests(pending, closed, now()) {
            state.inbox.clear_staged();
        }
        state.inbox.retain_requests(pending);
    })
}

pub(super) fn countdown_presented(app: &AppHandle, id: u64) -> bool {
    update(app, |state| state.inbox.countdown_presented(id)).unwrap_or(false)
}

pub(super) fn countdown_saved(app: &AppHandle, id: u64) {
    let _ = update(app, |state| {
        state.inbox.countdown_saved(id);
        state.queue.countdown_saved(id);
    });
}

pub(super) fn messages(app: &AppHandle) -> Result<Vec<Row>, String> {
    update(app, |state| state.inbox.rows())
}

pub(super) fn read_messages(app: &AppHandle) -> Result<(), String> {
    update(app, |state| state.inbox.mark_read())
}

pub(super) fn delete_message(app: &AppHandle, id: &str) -> Result<(), String> {
    update(app, |state| state.inbox.delete(id))?
}

pub(super) fn message_request(
    app: &AppHandle,
    id: &str,
) -> Result<Option<RequestNotificationTarget>, String> {
    update(app, |state| state.inbox.request(id))
}

pub(super) fn flush_inbox(app: &AppHandle) {
    if let Err(error) = update(app, |state| state.inbox.flush()).and_then(|result| result) {
        eprintln!("无法保存通知消息：{error}");
    }
}

pub(super) fn start(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let inbox = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())
            .and_then(|dir| {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                Inbox::open(dir.join("notification-messages.json"), wall_time())
            });
        match inbox {
            Ok(inbox) => {
                let _ = update(app, |state| state.inbox = inbox);
            }
            Err(error) => eprintln!("无法读取通知消息：{error}"),
        }
        panel::observe_desktop(app);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let mut tick = 70;
            let mut published_revision = None;
            let mut badge = None;
            let mut retry_store_after = 0;
            let mut expire_after = 0;
            loop {
                tokio::time::sleep(Duration::from_millis(tick)).await;
                let needs_projection =
                    update(&app, |state| state.queue.has_work() || state.sent.is_some())
                        .unwrap_or(false);
                let animating = needs_projection
                    && platform::on_main_thread(app.clone(), |app| project(&app))
                        .await
                        .unwrap_or(false);
                tick = if animating { 16 } else { 70 };

                let clock = now();
                let Ok((revision, unread, stored)) = update(&app, |state| {
                    if clock >= expire_after {
                        state.inbox.expire(wall_time());
                        expire_after = clock.saturating_add(1_000);
                    }
                    let stored = (clock >= retry_store_after).then(|| state.inbox.flush());
                    (state.inbox.revision, state.inbox.has_unread(), stored)
                }) else {
                    continue;
                };
                if let Some(Err(error)) = stored {
                    eprintln!("无法保存通知消息：{error}");
                    retry_store_after = clock.saturating_add(1_000);
                }
                if published_revision != Some(revision) {
                    message_window::notify_changed(&app);
                    published_revision = Some(revision);
                }
                if badge != Some(unread) {
                    let result = platform::on_main_thread(app.clone(), move |app| {
                        crate::menus::set_message_badge(&app, unread)
                    })
                    .await;
                    if matches!(result, Ok(Ok(()))) {
                        badge = Some(unread);
                    }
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
        state.card(now(), false);
    })
}

pub(super) fn finish_screenshot(app: &AppHandle) {
    let _ = update(app, |state| state.screenshot = false);
}

#[cfg(target_os = "macos")]
fn project(app: &AppHandle) -> bool {
    let clock = now();
    let has_host = app.get_webview_window(WINDOW).is_some();
    let work_area = if update(app, |state| state.screenshot).unwrap_or(true) {
        None
    } else {
        panel::work_area()
    };
    let mut animating = false;
    let work = update(app, |state| {
        let available = !state.screenshot && work_area.is_some();
        let card = state.card(clock, available);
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
            let Some((visible, hovered, moving)) = panel::present(area, position, measurement)
            else {
                return WindowWork::Rebuild;
            };
            animating = moving;
            state
                .queue
                .set_engaged(id, hovered || state.expanded == Some(id), clock);
            if visible {
                state.began(id, clock);
                state.renderer_deadline = clock.saturating_add(5_000);
            } else {
                // A live AppKit panel can be occluded by a different Space.
                // Wait for visibility instead of tearing down its WebView.
                state.queue.awaiting_presentation(clock);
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
            panel::hide();
            let _ = update(app, |state| {
                state.queue.awaiting_presentation(clock);
                state.ready = false;
                state.renderer_deadline = clock.saturating_add(5_000);
                state.sent = None;
                state.measured = None;
                state.expanded = None;
            });
            if let Some(host) = app.get_webview_window(WINDOW) {
                if panel::exists() {
                    let _ = host.reload();
                } else {
                    let _ = host.destroy();
                }
            }
        }
        WindowWork::Idle => {}
    }
    animating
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
    for_card(&window, |state| state.close(id, now()))?
}

#[tauri::command]
pub(crate) async fn notification_open_request(
    window: WebviewWindow,
    id: u64,
) -> Result<(), String> {
    let target = for_card(&window, |state| {
        let target = state.queue.request_for_action(id);
        if target.is_some() {
            state.began(id, now());
        }
        target
    })?;
    if let Some(target) = target {
        assistant::desktop::open_notification_request(window.app_handle(), target).await?;
        for_card(&window, |state| {
            if state.queue.is_current(id) {
                state.inbox.clear_staged();
            }
            state.queue.request_opened(id);
        })?;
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
    let _ = update(app, |state| state.card(now(), false));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_started_countdowns_survive_restart_and_closing_suppresses_collection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("messages.json");
        let mut state = Presentation {
            inbox: Inbox::open(path.clone(), 100).unwrap(),
            ..Presentation::default()
        };
        state
            .queue
            .submit(Notice::countdown(42, "倒计时结束", "喝水".into()), 0);
        let card = state.card(0, true).unwrap();
        assert!(Inbox::open(path.clone(), 100).unwrap().rows().is_empty());
        state.began(card.id, 1);
        assert!(!state.inbox.countdown_presented(42));
        state.inbox.flush().unwrap();

        let restored = Inbox::open(path.clone(), 100).unwrap();
        assert!(restored.countdown_presented(42));
        assert_eq!(restored.rows().len(), 1);

        state.close(card.id, 2).unwrap();
        let restored = Inbox::open(path, 100).unwrap();
        assert!(restored.countdown_presented(42));
        assert!(restored.rows().is_empty());
        assert!(state.card(3, true).is_none());
    }

    #[test]
    fn a_temporary_hide_waits_until_the_countdown_reaches_its_display_limit() {
        let mut state = Presentation::default();
        state
            .queue
            .submit(Notice::countdown(42, "倒计时结束", "喝水".into()), 0);
        let card = state.card(0, true).unwrap();
        state.began(card.id, 0);
        assert!(state.card(3_000, false).is_none());
        assert!(state.inbox.rows().is_empty());
        assert_eq!(state.card(80_000, true).unwrap().id, card.id);
        state.began(card.id, 80_000);
        assert_eq!(state.card(86_999, true).unwrap().id, card.id);
        assert!(state.inbox.rows().is_empty());
        assert!(state.card(87_000, true).is_none());
        assert_eq!(state.inbox.rows().len(), 1);
        assert!(state.inbox.has_unread());
    }

    #[test]
    fn daily_feedback_does_not_enter_messages() {
        let mut state = Presentation::default();
        state.queue.submit(
            Notice::ordinary(
                super::super::Source::Cli,
                None,
                "完成".into(),
                super::super::Tone::Normal,
            ),
            0,
        );
        let card = state.card(0, true).unwrap();
        state.began(card.id, 0);
        assert!(state.card(10_000, true).is_none());
        assert!(state.inbox.rows().is_empty());
    }
}
