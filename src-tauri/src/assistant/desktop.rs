use crate::platform::show_window_in_front;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, Window, WindowEvent};

pub(crate) fn open_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(super::WINDOW) {
        return show_window_in_front(&window);
    }
    let window = WebviewWindowBuilder::new(
        &app,
        super::WINDOW,
        WebviewUrl::App("index.html#assistant".into()),
    )
    .title("AI 对话")
    .inner_size(820.0, 700.0)
    .min_inner_size(560.0, 480.0)
    .center()
    .resizable(true)
    .build()
    .map_err(|err| err.to_string())?;
    show_window_in_front(&window)
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == super::WINDOW {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = window.hide();
        }
    }
}
