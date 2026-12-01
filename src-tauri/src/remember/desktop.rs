use crate::{
    notifications::{self, PetNotificationTone},
    platform::{clipboard, dialogs::confirm_dialog, show_window_in_front},
};
use std::{sync::Mutex, thread, time::Duration};
use tauri::{
    menu::{Submenu, SubmenuBuilder},
    AppHandle, Emitter, LogicalSize, Manager, Size, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

const REMEMBER_WINDOW: &str = "remember";
const REMEMBER_WINDOW_WIDTH: f64 = 920.0;
const REMEMBER_WINDOW_HEIGHT: f64 = 620.0;
const REMEMBER_WINDOW_MIN_WIDTH: f64 = 780.0;
const REMEMBER_WINDOW_MIN_HEIGHT: f64 = 520.0;
const CLIPBOARD_POLL_INTERVAL_MS: u64 = 500;

pub(crate) struct RememberDesktop {
    remember: Mutex<super::RememberState>,
}

pub(crate) fn initialize(app: &AppHandle) {
    app.manage(RememberDesktop {
        remember: Mutex::new(super::load(app)),
    });
}

pub(crate) fn remember_foreground_app() {
    #[cfg(target_os = "macos")]
    super::paste::remember_foreground_app();
}

pub(crate) fn cancel_paste() {
    #[cfg(target_os = "macos")]
    super::paste::cancel(None);
}

pub(crate) fn handle_menu_event(app: &AppHandle, event_id: &str) -> bool {
    if !event_id.starts_with("remember_") {
        return false;
    }
    let state = app.state::<RememberDesktop>();
    if let Some(id) = event_id.strip_prefix("remember_recent_") {
        let _ = remember_copy_recent_inner(app, &state, id);
        return true;
    }
    if let Some(id) = event_id.strip_prefix("remember_chain_") {
        if let Err(error) = remember_use_chain(app.clone(), state, id.to_owned()) {
            let _ = notifications::dispatch(
                app,
                Some("记忆链".into()),
                error,
                PetNotificationTone::Error,
            );
        }
        return true;
    }
    false
}

pub(crate) fn open_remember_window(app: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        super::paste::remember_foreground_app();
        super::paste::cancel(None);
    }
    if let Some(window) = app.get_webview_window(REMEMBER_WINDOW) {
        ensure_remember_window_size(&window)?;
        return show_window_in_front(&window);
    }

    let window = WebviewWindowBuilder::new(
        &app,
        REMEMBER_WINDOW,
        WebviewUrl::App("index.html#remember".into()),
    )
    .title("回忆")
    .inner_size(REMEMBER_WINDOW_WIDTH, REMEMBER_WINDOW_HEIGHT)
    .min_inner_size(REMEMBER_WINDOW_MIN_WIDTH, REMEMBER_WINDOW_MIN_HEIGHT)
    .center()
    .resizable(true)
    .build()
    .map_err(|err| err.to_string())?;
    show_window_in_front(&window)
}

fn ensure_remember_window_size(window: &WebviewWindow) -> Result<(), String> {
    window
        .set_min_size(Some(Size::Logical(LogicalSize::new(
            REMEMBER_WINDOW_MIN_WIDTH,
            REMEMBER_WINDOW_MIN_HEIGHT,
        ))))
        .map_err(|err| err.to_string())?;

    let size = window.inner_size().map_err(|err| err.to_string())?;
    let scale = window.scale_factor().map_err(|err| err.to_string())?;
    let width = size.width as f64 / scale;
    let height = size.height as f64 / scale;

    if width < REMEMBER_WINDOW_MIN_WIDTH
        || height < REMEMBER_WINDOW_MIN_HEIGHT
        || width > REMEMBER_WINDOW_WIDTH
        || height > REMEMBER_WINDOW_HEIGHT
    {
        window
            .set_size(Size::Logical(LogicalSize::new(
                REMEMBER_WINDOW_WIDTH,
                REMEMBER_WINDOW_HEIGHT,
            )))
            .map_err(|err| err.to_string())?;
    }

    Ok(())
}

#[tauri::command]
pub(crate) fn get_remember_snapshot(
    state: tauri::State<'_, RememberDesktop>,
) -> Result<super::RememberSnapshot, String> {
    let remember_state = state
        .remember
        .lock()
        .map_err(|_| "remember lock poisoned")?;
    Ok(super::snapshot(&remember_state))
}

#[tauri::command]
pub(crate) fn remember_copy_recent(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<super::RememberSnapshot, String> {
    remember_copy_recent_inner(&app, &state, &id)
}

#[tauri::command]
pub(crate) fn remember_forget_recent(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<super::RememberSnapshot, String> {
    let snapshot = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        remember.forget_recent(&id);
        super::snapshot(&remember)
    };
    emit_remember_changed(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub(crate) fn remember_save_chain(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: Option<String>,
    name: String,
    note: Option<String>,
    values: Vec<String>,
) -> Result<super::RememberSnapshot, String> {
    let (saved_id, snapshot) = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        let saved_id = remember.save_chain(&app, id.as_deref(), name, note, values)?;
        (saved_id, super::snapshot(&remember))
    };
    #[cfg(target_os = "macos")]
    super::paste::cancel(Some(&saved_id));
    emit_remember_changed(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub(crate) fn remember_set_chain_pinned(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: String,
    pinned: bool,
) -> Result<super::RememberSnapshot, String> {
    let snapshot = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        remember.set_chain_pinned(&app, &id, pinned)?;
        super::snapshot(&remember)
    };
    emit_remember_changed(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub(crate) async fn remember_delete_chain(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<super::RememberSnapshot, String> {
    let name = state
        .remember
        .lock()
        .map_err(|_| "remember lock poisoned")?
        .chain_name(&id)?
        .to_owned();
    let confirmed = confirm_dialog(
        app.clone(),
        "删除记忆链",
        format!("要删除“{name}”吗？"),
        "删除",
    )
    .await?;
    restore_remember_window_focus(&app);
    if !confirmed {
        return get_remember_snapshot(state);
    }

    let snapshot = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        remember.delete_chain(&app, &id)?;
        super::snapshot(&remember)
    };
    #[cfg(target_os = "macos")]
    let _ = app.run_on_main_thread(move || super::paste::cancel(Some(&id)));
    emit_remember_changed(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub(crate) async fn remember_reset_chains(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
) -> Result<super::RememberSnapshot, String> {
    let confirmed =
        confirm_dialog(app.clone(), "重置记忆链", "所有记忆链都会被清空。", "重置").await?;
    restore_remember_window_focus(&app);
    if !confirmed {
        return get_remember_snapshot(state);
    }
    let snapshot = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        remember.reset_chains(&app)?;
        super::snapshot(&remember)
    };
    #[cfg(target_os = "macos")]
    let _ = app.run_on_main_thread(|| super::paste::cancel(None));
    emit_remember_changed(&app, &snapshot);
    Ok(snapshot)
}

#[tauri::command]
pub(crate) fn remember_use_chain(
    app: AppHandle,
    state: tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<(), String> {
    remember_use_chain_inner(&app, &state, id)?;
    if let Some(window) = app.get_webview_window(REMEMBER_WINDOW) {
        if let Err(error) = window.hide() {
            #[cfg(target_os = "macos")]
            super::paste::cancel(None);
            return Err(error.to_string());
        }
    }
    #[cfg(target_os = "macos")]
    super::paste::restore_foreground_app();
    Ok(())
}

#[tauri::command]
pub(crate) fn remember_chain_values(
    state: tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<Vec<String>, String> {
    state
        .remember
        .lock()
        .map_err(|_| "remember lock poisoned")?
        .chain_values(&id)
}

fn restore_remember_window_focus(app: &AppHandle) {
    let Some(window) = app.get_webview_window(REMEMBER_WINDOW) else {
        return;
    };

    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();

    #[cfg(target_os = "macos")]
    {
        let window = window.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(90));
            let _ = window.set_focus();
        });
    }
}

pub(crate) fn spawn_clipboard_worker(app: AppHandle) {
    #[cfg(target_os = "macos")]
    {
        poll_remember_clipboard(&app);
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis(CLIPBOARD_POLL_INTERVAL_MS));
            let poll_app = app.clone();
            if app
                .run_on_main_thread(move || poll_remember_clipboard(&poll_app))
                .is_err()
            {
                break;
            }
        });
    }

    #[cfg(not(target_os = "macos"))]
    thread::spawn(move || {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            return;
        };
        let mut initialized = false;
        loop {
            let Some(state) = app.try_state::<RememberDesktop>() else {
                break;
            };
            let text = clipboard.get_text().ok();
            let snapshot = {
                let Ok(mut remember) = state.remember.lock() else {
                    break;
                };
                observe_remember_clipboard(&mut remember, text, initialized)
            };
            if let Some(snapshot) = snapshot {
                emit_remember_changed(&app, &snapshot);
            }
            initialized = true;
            thread::sleep(Duration::from_millis(CLIPBOARD_POLL_INTERVAL_MS));
        }
    });
}

#[cfg(target_os = "macos")]
fn poll_remember_clipboard(app: &AppHandle) {
    use objc2_app_kit::NSPasteboard;

    let board = NSPasteboard::generalPasteboard();
    if super::paste::poll_clipboard(&board) {
        return;
    }
    let Some(state) = app.try_state::<RememberDesktop>() else {
        return;
    };
    let snapshot = {
        let Ok(mut remember) = state.remember.lock() else {
            return;
        };
        let revision = board.changeCount();
        if remember.clipboard_revision == Some(revision) {
            return;
        }
        let text = clipboard::macos::read_text(&board);
        if board.changeCount() != revision {
            return;
        }
        let initialized = remember.clipboard_revision.replace(revision).is_some();
        observe_remember_clipboard(&mut remember, text, initialized)
    };
    if let Some(snapshot) = snapshot {
        emit_remember_changed(app, &snapshot);
    }
}

fn observe_remember_clipboard(
    remember: &mut super::RememberState,
    text: Option<String>,
    initialized: bool,
) -> Option<super::RememberSnapshot> {
    let Some((text, truncated)) = text.as_deref().and_then(super::normalize_text) else {
        remember.last_clipboard_text = None;
        return None;
    };
    if remember.last_clipboard_text.as_deref() == Some(text.as_str()) {
        return None;
    }
    remember.last_clipboard_text = Some(text.clone());
    if !initialized {
        return None;
    }
    remember.push_recent(text, truncated);
    Some(super::snapshot(remember))
}

fn remember_copy_recent_inner(
    app: &AppHandle,
    state: &tauri::State<'_, RememberDesktop>,
    id: &str,
) -> Result<super::RememberSnapshot, String> {
    #[cfg(target_os = "macos")]
    super::paste::cancel(None);
    let snapshot = {
        let mut remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        let entry = remember
            .recent
            .iter()
            .find(|entry| entry.id == id)
            .ok_or("没有找到这条记忆")?;
        let (text, truncated) = (entry.text.clone(), entry.truncated);
        clipboard::copy_text(&text).map_err(|error| error.to_string())?;
        remember.last_clipboard_text = Some(text.clone());
        remember.push_recent(text, truncated);
        super::snapshot(&remember)
    };
    emit_remember_changed(app, &snapshot);
    Ok(snapshot)
}

fn remember_use_chain_inner(
    app: &AppHandle,
    state: &tauri::State<'_, RememberDesktop>,
    id: String,
) -> Result<(), String> {
    let values = state
        .remember
        .lock()
        .map_err(|_| "remember lock poisoned")?
        .chain_values(&id)?;
    #[cfg(target_os = "macos")]
    {
        super::paste::start(app.clone(), id, values)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, id, values);
        Err("此平台暂不支持顺序粘贴".into())
    }
}

fn emit_remember_changed(app: &AppHandle, snapshot: &super::RememberSnapshot) {
    let _ = app.emit("deskmon-remember-changed", snapshot);
}

pub(crate) fn build_submenu(app: &AppHandle) -> Result<Submenu<tauri::Wry>, String> {
    let state = app.state::<RememberDesktop>();
    let snapshot = {
        let remember = state
            .remember
            .lock()
            .map_err(|_| "remember lock poisoned")?;
        super::snapshot(&remember)
    };
    let mut builder = SubmenuBuilder::new(app, "回忆");
    for chain in snapshot.chains {
        let pinned = if chain.pinned { "↑ " } else { "" };
        builder = builder.text(
            format!("remember_chain_{}", chain.id),
            format!("{pinned}{}", chain.name),
        );
    }
    if !snapshot.recent.is_empty() {
        let mut recent = SubmenuBuilder::new(app, "记忆中");
        for entry in snapshot.recent {
            recent = recent.text(format!("remember_recent_{}", entry.id), entry.preview);
        }
        let recent = recent.build().map_err(|error| error.to_string())?;
        builder = builder.separator().item(&recent);
    }
    builder
        .text("open_remember", "打开回忆…")
        .build()
        .map_err(|error| error.to_string())
}
