use crate::platform::show_window_in_front;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

pub(crate) const WINDOW: &str = "settings";

pub(crate) fn open_settings_window(app: AppHandle) -> Result<(), String> {
    open_settings_window_at(app, "index.html#settings")
}

pub(crate) fn open_settings_window_at(app: AppHandle, route: &str) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        return show_window_in_front(&window);
    }

    let window = WebviewWindowBuilder::new(&app, WINDOW, WebviewUrl::App(route.into()))
        .title("Deskmon 设置")
        .inner_size(920.0, 720.0)
        .min_inner_size(620.0, 520.0)
        .center()
        .resizable(true)
        .build()
        .map_err(|err| err.to_string())?;
    show_window_in_front(&window)
}
