use super::{
    recognition::ExtractionError,
    shortcut::{self, ScreenshotShortcutStatus},
    ScreenshotCoordinator,
};
use crate::{
    assistant,
    notifications::{self, Source, Tone},
    platform,
    settings::{model_preferences, window::WINDOW as SETTINGS_WINDOW, PreferencesState},
};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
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
    window_generation: AtomicU64,
    on_text_copied: fn(),
}

impl ScreenshotDesktop {
    pub(crate) fn new(on_text_copied: fn()) -> Self {
        Self {
            screenshot: ScreenshotCoordinator::default(),
            window_generation: AtomicU64::new(0),
            on_text_copied,
        }
    }

    fn owns_window(&self, label: &str) -> bool {
        let generation = self.window_generation.load(Ordering::Acquire);
        label
            .strip_prefix(SCREENSHOT_WINDOW_PREFIX)
            .and_then(|suffix| suffix.split_once('-'))
            .and_then(|(epoch, _)| epoch.parse::<u64>().ok())
            == Some(generation)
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

    if !window.label().starts_with(SCREENSHOT_WINDOW_PREFIX) {
        return;
    }
    if matches!(event, WindowEvent::Focused(true)) {
        let _ = window.set_always_on_top(true);
    }
    if !matches!(
        event,
        WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
    ) {
        return;
    }

    let state = window.state::<ScreenshotDesktop>();
    if state.screenshot.is_active() && state.owns_window(window.label()) {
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
    settings: &super::ScreenshotPreferences,
) -> Result<PathBuf, String> {
    settings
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
    state.update_screenshot(app, |settings| {
        settings.save_directory = directory.map(|path| path.to_string_lossy().into_owned());
        Ok(())
    })?;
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
    if notifications::pause_for_screenshot(app).is_err() {
        state.screenshot.finish();
        show_screenshot_failure_notification(app, "请重试区域截图。");
        return;
    }
    let generation = state.window_generation.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = app.emit("deskmon-screenshot-state-changed", true);
    if let Err(error) = create_screenshot_windows(app, generation) {
        eprintln!("failed to create screenshot overlays: {error}");
        finish_screenshot_task(app, &state.screenshot);
        show_screenshot_failure_notification(app, "请重试区域截图。");
    }
}

fn create_screenshot_windows(app: &AppHandle, generation: u64) -> Result<(), String> {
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
        let label = format!("{SCREENSHOT_WINDOW_PREFIX}{generation}-{index}");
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
        "{SCREENSHOT_WINDOW_PREFIX}{generation}-{}",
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

pub(crate) fn finish_screenshot_task(app: &AppHandle, coordinator: &ScreenshotCoordinator) {
    coordinator.finish();
    close_screenshot_windows(app);
    notifications::finish_screenshot(app);
    let _ = app.emit("deskmon-screenshot-state-changed", false);
}

#[tauri::command]
pub(crate) fn screenshot_claim_selection(
    window_label: String,
    state: tauri::State<'_, ScreenshotDesktop>,
) -> bool {
    state.owns_window(&window_label) && state.screenshot.claim_selection(&window_label)
}

#[tauri::command]
pub(crate) fn screenshot_release_selection(
    window_label: String,
    state: tauri::State<'_, ScreenshotDesktop>,
) {
    state.screenshot.release_selection(&window_label);
}

#[tauri::command]
pub(crate) fn cancel_screenshot_task(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
) {
    if state.screenshot.is_active() && state.owns_window(window.label()) {
        finish_screenshot_task(window.app_handle(), &state.screenshot);
    }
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
    let event_payload = ScreenshotEditingPayload {
        owner_label: window_label.clone(),
    };
    let captured = async {
        let window = app
            .get_webview_window(&window_label)
            .ok_or("截图窗口已关闭")?;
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
        let _ = app.emit("deskmon-screenshot-capturing", &event_payload);
        tauri::async_runtime::spawn_blocking(move || {
            super::capture_region(&cache_directory, region)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.message)
    }
    .await;

    platform::on_main_thread(app, move |app| {
        if !coordinator.is_owner(&window_label) {
            return Err("截图任务已结束".into());
        }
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
                eprintln!("failed to capture screenshot selection: {error}");
                finish_screenshot_task(&app, &coordinator);
                if !super::screen_capture_access_granted() {
                    show_screenshot_permission_prompt(&app);
                } else {
                    show_screenshot_failure_notification(&app, "请重新框选区域并重试。");
                }
                Err(error)
            }
        }
    })
    .await?
}

#[tauri::command]
pub(crate) async fn extract_screenshot_text(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
) -> Result<(), ExtractionError> {
    let app = window.app_handle().clone();
    let coordinator = state.screenshot.clone();
    let recognition = coordinator.begin_operation(window.label(), &capture_id)?;
    if app.get_webview_window(window.label()).is_none() {
        return Err("截图选区已失效".to_owned().into());
    }
    let text = tokio::select! {
        biased;
        _ = recognition.cancellation().cancelled() => return Err("已取消文字提取".to_owned().into()),
        result = async {
            let model = model_preferences(&app)?.screenshot_model()?;
            super::recognition::transcribe(model, &recognition.capture).await
        } => result?,
    };

    let on_text_copied = state.on_text_copied;
    platform::on_main_thread(app, move |app| {
        let result = recognition.commit(|| copy_recognized_text(&text));
        if result.is_ok() {
            on_text_copied();
            finish_screenshot_task(&app, &coordinator);
            let _ = notifications::dispatch(
                &app,
                Source::Screenshot,
                Some("文字已复制".into()),
                "按 ⌘V 粘贴".into(),
                Tone::Normal,
            );
        }
        result
    })
    .await
    .map_err(|_| "无法写入系统剪贴板，请重试".to_owned())?
    .map_err(Into::into)
}

#[tauri::command]
pub(crate) async fn open_screenshot_model_service(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
) -> Result<(), String> {
    state
        .screenshot
        .validate_capture(window.label(), &capture_id)?;
    window
        .set_always_on_top(false)
        .map_err(|error| error.to_string())?;
    let result = assistant::desktop::open_model_service(window.app_handle()).await;
    if result.is_err() {
        let _ = window.set_always_on_top(true);
    }
    result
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

#[tauri::command]
pub(crate) async fn save_screenshot_png(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
    png_base64: String,
) -> Result<ScreenshotSavePayload, ScreenshotSaveError> {
    let app = window.app_handle().clone();
    let capture_error = |message: String| ScreenshotSaveError {
        message,
        directory_unavailable: false,
    };
    let operation = state
        .screenshot
        .begin_operation(window.label(), &capture_id)
        .map_err(capture_error)?;
    let captured_at = operation.capture.captured_at.clone();
    let settings =
        app.state::<PreferencesState>()
            .screenshot()
            .map_err(|_| ScreenshotSaveError {
                message: "无法读取截图设置".into(),
                directory_unavailable: true,
            })?;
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
    platform::on_main_thread(app, move |app| {
        operation.commit(|| Ok(())).map_err(capture_error)?;
        finish_screenshot_task(&app, operation.coordinator());
        let _ = notifications::dispatch(
            &app,
            Source::Screenshot,
            Some("截图已保存".into()),
            filename.clone(),
            Tone::Normal,
        );
        Ok(ScreenshotSavePayload { filename })
    })
    .await
    .map_err(capture_error)?
}

#[tauri::command]
pub(crate) fn screenshot_attachment_scope(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
) -> Result<u64, String> {
    state
        .screenshot
        .validate_capture(window.label(), &capture_id)?;
    assistant::desktop::screenshot_attachment_scope(window.app_handle())
}

#[tauri::command]
pub(crate) async fn add_screenshot_to_conversation(
    window: WebviewWindow,
    state: tauri::State<'_, ScreenshotDesktop>,
    capture_id: String,
    scope_id: u64,
    png_base64: String,
) -> Result<(), String> {
    let operation = state
        .screenshot
        .begin_operation(window.label(), &capture_id)?;
    let dimensions = (
        operation.capture.pixel_width,
        operation.capture.pixel_height,
    );
    let png = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let png = super::decode_png_base64(&png_base64)?;
        if super::png_dimensions(&png)? != dimensions {
            return Err("截图尺寸已变化，请重新截图".into());
        }
        Ok(png)
    })
    .await
    .map_err(|_| "无法生成截图附件")??;
    assistant::desktop::open_screenshot_attachment(window.app_handle(), scope_id, operation, png)
        .await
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
            let settings = state.screenshot()?;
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
        Source::Screenshot,
        Some("区域截图失败".into()),
        message.into(),
        Tone::Error,
    );
}
