use super::{
    shortcut::{self, ScreenshotShortcutStatus},
    ScreenshotCoordinator,
};
use crate::{
    app_preferences::{model_preferences, PreferencesState, WINDOW as SETTINGS_WINDOW},
    notifications::{self, PetNotificationTone},
    platform,
    settings::{save_settings, Settings},
};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, Window, WindowEvent,
};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};

const SCREENSHOT_WINDOW_PREFIX: &str = "screenshot-";

pub(crate) struct ScreenshotDesktop {
    screenshot: ScreenshotCoordinator,
    on_text_copied: fn(),
}

impl ScreenshotDesktop {
    pub(crate) fn new(on_text_copied: fn()) -> Self {
        Self {
            screenshot: ScreenshotCoordinator::default(),
            on_text_copied,
        }
    }
}

pub(crate) fn initialize(app: &AppHandle, shortcut: Option<&str>) {
    if let Ok(cache_directory) = app.path().app_cache_dir() {
        super::cleanup_cache(&cache_directory);
    }
    self::shortcut::restore_screenshot_shortcut(app, shortcut);
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == SETTINGS_WINDOW
        && matches!(event, WindowEvent::Destroyed | WindowEvent::Focused(false))
    {
        if let Err(error) = shortcut::set_screenshot_shortcut_recording(window.app_handle(), false)
        {
            eprintln!("failed to restore screenshot shortcut: {error}");
        }
    }

    if !window.label().starts_with(SCREENSHOT_WINDOW_PREFIX)
        || !matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        )
    {
        return;
    }

    let state = window.state::<ScreenshotDesktop>();
    if state.screenshot.is_recognizing_owner(window.label()) {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
        }
        finish_screenshot_task(window.app_handle(), &state.screenshot);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScreenshotCapturePayload {
    capture_id: String,
    data_url: String,
    pixel_width: u32,
    pixel_height: u32,
    provider_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScreenshotEditingPayload {
    owner_label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScreenshotSavePayload {
    filename: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScreenshotSaveError {
    message: String,
    directory_unavailable: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScreenshotSelectionRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[tauri::command]
pub(crate) async fn set_screenshot_shortcut_recording(
    app: AppHandle,
    window: WebviewWindow,
    recording: bool,
) -> Result<ScreenshotShortcutStatus, String> {
    if window.label() != SETTINGS_WINDOW {
        return Err("仅可在设置窗口录入快捷键".into());
    }
    platform::on_main_thread(app, move |app| {
        if recording
            && (!window.is_focused().unwrap_or(false)
                || app.get_webview_window(SETTINGS_WINDOW).is_none())
        {
            return Err("设置窗口已失去焦点，请重新录入".into());
        }
        shortcut::set_screenshot_shortcut_recording(&app, recording)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn choose_screenshot_directory(app: AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = pick_screenshot_directory(&app)? else {
            return Ok(None);
        };
        super::ensure_save_directory(&path)?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) fn effective_screenshot_directory(
    app: &AppHandle,
    settings: &Settings,
) -> Result<PathBuf, String> {
    settings
        .screenshot
        .save_directory
        .as_ref()
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| app.path().desktop_dir().map_err(|error| error.to_string()))
}

fn pick_screenshot_directory(app: &AppHandle) -> Result<Option<PathBuf>, String> {
    platform::dialogs::pick_folder(app, "选择截图保存文件夹")
}

fn update_screenshot_directory(app: &AppHandle, directory: Option<&Path>) -> Result<(), String> {
    let state = app
        .try_state::<PreferencesState>()
        .ok_or("app state is not available")?;
    let mut settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?;
    let mut candidate = settings.clone();
    candidate.screenshot.save_directory = directory.map(|path| path.to_string_lossy().into_owned());
    save_settings(app, &candidate)?;
    *settings = candidate;
    drop(settings);
    let _ = app.emit("deskmon-settings-changed", ());
    Ok(())
}

pub(crate) fn start_region_screenshot(app: &AppHandle) {
    let state = app.state::<ScreenshotDesktop>();
    if !super::screen_capture_access_granted() {
        show_screenshot_permission_prompt(app);
        return;
    }
    if !state.screenshot.try_begin() {
        return;
    }
    let _ = app.emit("deskmon-screenshot-state-changed", true);
    if let Err(error) = create_screenshot_windows(app) {
        eprintln!("failed to create screenshot overlays: {error}");
        state.screenshot.finish();
        let _ = app.emit("deskmon-screenshot-state-changed", false);
        close_screenshot_windows(app);
        show_screenshot_failure_notification(app, &error);
    }
}

fn create_screenshot_windows(app: &AppHandle) -> Result<(), String> {
    let monitors = app
        .available_monitors()
        .map_err(|error| error.to_string())?;
    if monitors.is_empty() {
        return Err("没有可用于截图的显示器".into());
    }
    let cursor = app.cursor_position().ok();
    let focus_index = cursor.and_then(|cursor| {
        monitors.iter().position(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            cursor.x >= position.x as f64
                && cursor.x < (position.x as f64 + size.width as f64)
                && cursor.y >= position.y as f64
                && cursor.y < (position.y as f64 + size.height as f64)
        })
    });

    for (index, monitor) in monitors.iter().enumerate() {
        let label = format!("{SCREENSHOT_WINDOW_PREFIX}{index}");
        let position = monitor.position();
        let size = monitor.size();
        let scale_factor = monitor.scale_factor();
        let logical_width = size.width as f64 / scale_factor;
        let logical_height = size.height as f64 / scale_factor;
        let window = WebviewWindowBuilder::new(
            app,
            &label,
            WebviewUrl::App(format!("index.html#screenshot?monitor={index}").into()),
        )
        .title("Deskmon 截图")
        .inner_size(logical_width, logical_height)
        .transparent(true)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .shadow(false)
        .focused(false)
        .accept_first_mouse(true)
        .content_protected(true)
        .visible(false)
        .build()
        .map_err(|error| error.to_string())?;
        window
            .set_position(Position::Physical(PhysicalPosition::new(
                position.x, position.y,
            )))
            .map_err(|error| error.to_string())?;
        window
            .set_size(Size::Physical(PhysicalSize::new(size.width, size.height)))
            .map_err(|error| error.to_string())?;
        window.show().map_err(|error| error.to_string())?;
    }

    let focus_label = format!(
        "{SCREENSHOT_WINDOW_PREFIX}{}",
        focus_index.unwrap_or_default()
    );
    if let Some(window) = app.get_webview_window(&focus_label) {
        let _ = window.set_focus();
    }
    Ok(())
}

fn close_screenshot_windows(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(SCREENSHOT_WINDOW_PREFIX) {
            let _ = window.close();
        }
    }
}

fn finish_screenshot_task(app: &AppHandle, coordinator: &ScreenshotCoordinator) {
    coordinator.finish();
    close_screenshot_windows(app);
    let _ = app.emit("deskmon-screenshot-state-changed", false);
}

#[tauri::command]
pub(crate) fn screenshot_claim_selection(
    window_label: String,
    state: tauri::State<'_, ScreenshotDesktop>,
) -> bool {
    window_label.starts_with(SCREENSHOT_WINDOW_PREFIX)
        && state.screenshot.claim_selection(&window_label)
}

#[tauri::command]
pub(crate) fn screenshot_release_selection(
    window_label: String,
    state: tauri::State<'_, ScreenshotDesktop>,
) {
    state.screenshot.release_selection(&window_label);
}

#[tauri::command]
pub(crate) fn cancel_screenshot_task(app: AppHandle, state: tauri::State<'_, ScreenshotDesktop>) {
    finish_screenshot_task(&app, &state.screenshot);
}

#[tauri::command]
pub(crate) async fn capture_screenshot_selection(
    app: AppHandle,
    state: tauri::State<'_, ScreenshotDesktop>,
    window_label: String,
    rect: ScreenshotSelectionRect,
) -> Result<ScreenshotCapturePayload, String> {
    let coordinator = state.screenshot.clone();
    if !coordinator.is_owner(&window_label) {
        return Err("截图选区已失效".into());
    }
    let window = app
        .get_webview_window(&window_label)
        .ok_or_else(|| "截图窗口已关闭".to_string())?;
    let position = window.outer_position().map_err(|error| error.to_string())?;
    let scale_factor = window.scale_factor().map_err(|error| error.to_string())?;
    let region = super::logical_capture_region(
        position.x,
        position.y,
        scale_factor,
        rect.x,
        rect.y,
        rect.width,
        rect.height,
    )?;
    let cache_directory = app
        .path()
        .app_cache_dir()
        .map_err(|error| error.to_string())?;
    let event_payload = ScreenshotEditingPayload {
        owner_label: window_label.clone(),
    };
    let _ = app.emit("deskmon-screenshot-capturing", &event_payload);

    let captured = tauri::async_runtime::spawn_blocking(move || {
        super::capture_region(&cache_directory, region)
    })
    .await
    .map_err(|error| error.to_string())?;

    match captured {
        Ok(captured) => {
            let captured = Arc::new(captured);
            coordinator.mark_captured(&window_label, Arc::clone(&captured))?;
            let payload = ScreenshotCapturePayload {
                capture_id: captured.id.clone(),
                data_url: captured.data_url(),
                pixel_width: captured.pixel_width,
                pixel_height: captured.pixel_height,
                provider_name: model_preferences(&app)
                    .and_then(|settings| settings.provider())
                    .map(|provider| provider.name().into())
                    .unwrap_or_else(|_| "模型服务".into()),
            };
            let _ = app.emit("deskmon-screenshot-editing", event_payload);
            Ok(payload)
        }
        Err(error) => {
            eprintln!("failed to capture screenshot selection: {}", error.message);
            finish_screenshot_task(&app, &coordinator);
            if !super::screen_capture_access_granted() {
                show_screenshot_permission_prompt(&app);
            } else {
                show_screenshot_failure_notification(&app, &error.message);
            }
            Err(error.message)
        }
    }
}

#[tauri::command]
pub(crate) async fn extract_screenshot_text(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
) -> Result<(), String> {
    let app = window.app_handle().clone();
    let coordinator = state.screenshot.clone();
    let recognition = coordinator.begin_recognition(window.label(), &capture_id)?;
    if app.get_webview_window(window.label()).is_none() {
        return Err("截图选区已失效".into());
    }
    let capture = Arc::clone(&recognition.capture);
    let text = tokio::select! {
        biased;
        _ = recognition.cancellation().cancelled() => return Err("已取消文字提取".into()),
        result = async {
            let model = model_preferences(&app)?.screenshot_model()?;
            let limits = model.image_limits();
            let provider_name = model.provider_name().to_owned();
            let image_url = tauri::async_runtime::spawn_blocking(move || {
                capture.recognition_data_url(
                    limits.max_side,
                    limits.max_bytes,
                    limits.allow_webp,
                    &provider_name,
                )
            })
            .await
            .map_err(|_| "无法处理截图，请重试")??;
            model.extract_screenshot_text(image_url).await
        } => result?,
    }
    .ok_or("未识别到文字，可重试或丢弃后重新框选")?;

    let on_text_copied = state.on_text_copied;
    platform::on_main_thread(app, move |app| {
        let result = recognition.commit(|| copy_recognized_text(&text));
        if result.is_ok() {
            on_text_copied();
            finish_screenshot_task(&app, &coordinator);
            let _ = notifications::dispatch(
                &app,
                Some("文字已复制".into()),
                screenshot_success_message(&text),
                PetNotificationTone::Normal,
            );
        }
        result
    })
    .await
    .map_err(|_| "无法写入系统剪贴板，请重试")?
}

#[cfg(target_os = "macos")]
fn copy_recognized_text(text: &str) -> Result<(), String> {
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    if platform::clipboard::macos::replace_text(&board, text) {
        Ok(())
    } else {
        Err("剪贴板已被其他应用更新，请重试".into())
    }
}

#[cfg(not(target_os = "macos"))]
fn copy_recognized_text(text: &str) -> Result<(), String> {
    platform::clipboard::copy_text(text).map_err(|_| "无法写入系统剪贴板，请重试".into())
}

fn screenshot_success_message(text: &str) -> String {
    const PREVIEW_CHARACTERS: usize = 80;
    match text.char_indices().nth(PREVIEW_CHARACTERS) {
        Some((end, _)) => format!("{}…\n按 ⌘V 粘贴", &text[..end]),
        None => format!("{text}\n按 ⌘V 粘贴"),
    }
}

#[tauri::command]
pub(crate) async fn save_screenshot_png(
    app: AppHandle,
    state: tauri::State<'_, ScreenshotDesktop>,
    png_base64: String,
) -> Result<ScreenshotSavePayload, ScreenshotSaveError> {
    let coordinator = state.screenshot.clone();
    let captured_at = coordinator
        .captured_at()
        .ok_or_else(|| ScreenshotSaveError {
            message: "截图编辑会话已失效".into(),
            directory_unavailable: false,
        })?;
    let settings = app
        .state::<PreferencesState>()
        .settings
        .lock()
        .map_err(|_| ScreenshotSaveError {
            message: "无法读取截图设置".into(),
            directory_unavailable: true,
        })?
        .clone();
    let directory =
        effective_screenshot_directory(&app, &settings).map_err(|message| ScreenshotSaveError {
            message,
            directory_unavailable: true,
        })?;

    let saved_path = tauri::async_runtime::spawn_blocking(move || {
        let bytes =
            super::decode_png_base64(&png_base64).map_err(|message| ScreenshotSaveError {
                message,
                directory_unavailable: false,
            })?;
        super::ensure_save_directory(&directory).map_err(|message| ScreenshotSaveError {
            message,
            directory_unavailable: true,
        })?;
        super::write_screenshot_png(&directory, &captured_at, &bytes).map_err(|message| {
            ScreenshotSaveError {
                message,
                directory_unavailable: true,
            }
        })
    })
    .await
    .map_err(|error| ScreenshotSaveError {
        message: error.to_string(),
        directory_unavailable: false,
    })??;

    let filename = saved_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "PNG 图片".into());
    finish_screenshot_task(&app, &coordinator);
    let _ = notifications::dispatch(
        &app,
        Some("截图已保存".into()),
        filename.clone(),
        PetNotificationTone::Normal,
    );
    Ok(ScreenshotSavePayload { filename })
}

#[tauri::command]
pub(crate) async fn repair_screenshot_directory(
    app: AppHandle,
    state: tauri::State<'_, ScreenshotDesktop>,
    action: String,
) -> Result<Option<String>, String> {
    if !state.screenshot.is_active() {
        return Err("截图编辑会话已失效".into());
    }
    tauri::async_runtime::spawn_blocking(move || match action.as_str() {
        "choose" => {
            let Some(directory) = pick_screenshot_directory(&app)? else {
                return Ok(None);
            };
            super::ensure_save_directory(&directory)?;
            update_screenshot_directory(&app, Some(&directory))?;
            Ok(Some(directory.to_string_lossy().into_owned()))
        }
        "desktop" => {
            update_screenshot_directory(&app, None)?;
            let state = app
                .try_state::<PreferencesState>()
                .ok_or("app state is not available")?;
            let settings = state
                .settings
                .lock()
                .map_err(|_| "settings lock poisoned")?
                .clone();
            let directory = effective_screenshot_directory(&app, &settings)?;
            super::ensure_save_directory(&directory)?;
            Ok(Some(directory.to_string_lossy().into_owned()))
        }
        _ => Err("未知的截图目录修复动作".into()),
    })
    .await
    .map_err(|error| error.to_string())?
}

fn show_screenshot_permission_prompt(app: &AppHandle) {
    let result = app
        .dialog()
        .message("Deskmon 需要屏幕录制权限才能进行区域截图。")
        .title("需要屏幕录制权限")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "打开系统设置".into(),
            "取消".into(),
        ))
        .blocking_show_with_result();
    if matches!(result, MessageDialogResult::Custom(label) if label == "打开系统设置") {
        #[cfg(target_os = "macos")]
        let _ = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn();
    }
}

fn show_screenshot_failure_notification(app: &AppHandle, message: &str) {
    let _ = notifications::dispatch(
        app,
        Some("区域截图失败".into()),
        message.into(),
        PetNotificationTone::Error,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_success_notification_shows_text_and_truncates_after_80_characters() {
        assert_eq!(
            screenshot_success_message("第一行\n第二行"),
            "第一行\n第二行\n按 ⌘V 粘贴"
        );
        let preview = "字".repeat(80);
        assert_eq!(
            screenshot_success_message(&preview),
            format!("{preview}\n按 ⌘V 粘贴")
        );
        assert_eq!(
            screenshot_success_message(&format!("{preview}尾")),
            format!("{preview}…\n按 ⌘V 粘贴")
        );
    }
}
