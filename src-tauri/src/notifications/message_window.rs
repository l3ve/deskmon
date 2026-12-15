use super::{desktop, inbox::Row};
use crate::assistant;
use tauri::{
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent,
};

pub(crate) const WINDOW: &str = "notification-messages";
const CHANGED: &str = "deskmon-notification-messages-changed";
const WIDTH: f64 = 340.0;

pub(crate) fn open(app: &AppHandle) -> Result<(), String> {
    let height = preferred_height(desktop::messages(app)?.len());
    let window = match app.get_webview_window(WINDOW) {
        Some(window) => window,
        None => WebviewWindowBuilder::new(
            app,
            WINDOW,
            WebviewUrl::App(format!("index.html#{WINDOW}").into()),
        )
        .title("Deskmon 消息")
        .inner_size(WIDTH, height)
        .visible(false)
        .decorations(false)
        .resizable(false)
        .transparent(true)
        .shadow(true)
        .skip_taskbar(true)
        .always_on_top(true)
        .accept_first_mouse(true)
        .build()
        .map_err(|e| e.to_string())?,
    };
    place(&window, height)?;
    crate::platform::show_window_in_front(&window)?;
    desktop::read_messages(app)
}

fn preferred_height(rows: usize) -> f64 {
    (62.0 + rows as f64 * 79.0).clamp(115.0, 360.0)
}

#[cfg(target_os = "macos")]
fn place(window: &WebviewWindow, height: f64) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSScreen, NSWindow};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let mtm = MainThreadMarker::new().ok_or("消息窗口须在主线程定位")?;
    let anchor = crate::menus::tray_frame(window.app_handle());
    let screens = NSScreen::screens(mtm);
    let screen = anchor
        .and_then(|anchor| {
            screens.iter().find(|screen| {
                let frame = screen.frame();
                let center_x = anchor.origin.x + anchor.size.width / 2.0;
                let center_y = anchor.origin.y + anchor.size.height / 2.0;
                (frame.origin.x..=frame.origin.x + frame.size.width).contains(&center_x)
                    && (frame.origin.y..=frame.origin.y + frame.size.height).contains(&center_y)
            })
        })
        .or_else(|| screens.firstObject())
        .ok_or("没有可用的消息窗口工作区")?;
    let area = screen.visibleFrame();
    let width = WIDTH.min(area.size.width);
    let height = height.min(area.size.height);
    let centered_x = anchor.map_or(area.origin.x + area.size.width - width - 8.0, |anchor| {
        anchor.origin.x + (anchor.size.width - width) / 2.0
    });
    let top = area.origin.y + area.size.height;
    let x = centered_x.clamp(area.origin.x, area.origin.x + area.size.width - width);
    let y = anchor.map_or(top, |anchor| top.min(anchor.origin.y)) - height - 6.0;
    let frame = NSRect::new(
        NSPoint::new(x, y.max(area.origin.y)),
        NSSize::new(width, height),
    );
    let pointer = window.ns_window().map_err(|e| e.to_string())?;
    // This callback runs on the main thread and the WebviewWindow retains its NSWindow.
    let native = unsafe { &*pointer.cast::<NSWindow>() };
    native.setFrame_display(frame, true);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn place(window: &WebviewWindow, height: f64) -> Result<(), String> {
    window
        .set_size(tauri::LogicalSize::new(WIDTH, height))
        .map_err(|e| e.to_string())?;
    window.center().map_err(|e| e.to_string())
}

pub(super) fn notify_changed(app: &AppHandle) {
    if app.get_webview_window(WINDOW).is_some() {
        let _ = app.emit_to(WINDOW, CHANGED, ());
    }
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == WINDOW && matches!(event, WindowEvent::Focused(false)) {
        let _ = window.hide();
    }
}

fn require_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != WINDOW {
        return Err("此操作由消息窗口接收".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn notification_messages(window: WebviewWindow) -> Result<Vec<Row>, String> {
    require_window(&window)?;
    desktop::messages(window.app_handle())
}

#[tauri::command]
pub(crate) fn notification_delete_message(window: WebviewWindow, id: String) -> Result<(), String> {
    require_window(&window)?;
    desktop::delete_message(window.app_handle(), &id)
}

#[tauri::command]
pub(crate) async fn notification_open_message(
    window: WebviewWindow,
    id: String,
) -> Result<(), String> {
    require_window(&window)?;
    let app = window.app_handle();
    let target = desktop::message_request(app, &id)?.ok_or("该请求已结束")?;
    assistant::desktop::open_notification_request(app, target).await?;
    window.hide().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn notification_hide_messages(window: WebviewWindow) -> Result<(), String> {
    require_window(&window)?;
    window.hide().map_err(|e| e.to_string())
}
