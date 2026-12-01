use crate::{
    app_preferences::{self, PreferencesState},
    assistant,
    countdown::{
        desktop::{self as countdown, Change},
        CountdownSnapshot,
    },
    pet,
    remember::desktop as remember,
    screenshot,
    settings::save_settings,
};
use std::sync::Mutex;
use tauri::{
    image::Image,
    menu::{Menu, MenuBuilder, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager,
};

const TRAY_ID: &str = "deskmon-tray";
const TRAY_ICON: &[u8] = include_bytes!("../assets/tray-icon.png");
const TRAY_TIMER_STATUS_ID: &str = "tray_timer_status";
const PET_TIMER_STATUS_ID: &str = "pet_timer_status";

#[derive(Default)]
pub(crate) struct Menus(Mutex<MenuItems>);

#[derive(Default)]
struct MenuItems {
    tray_timer_status: Option<MenuItem<tauri::Wry>>,
    pet_timer_status: Option<MenuItem<tauri::Wry>>,
}

#[tauri::command]
pub(crate) fn show_pet_menu(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<(), String> {
    remember::remember_foreground_app();
    let menu = build_pet_menu(&app, &state)?;
    let window = app
        .get_webview_window(pet::WINDOW)
        .ok_or("pet window is not available")?;
    window.popup_menu(&menu).map_err(|err| err.to_string())
}

pub(crate) fn create_tray(app: &tauri::App) -> Result<(), String> {
    let state = app.state::<PreferencesState>();
    let menu = build_tray_menu(app.handle(), &state)?;
    let tray_icon = Image::from_bytes(TRAY_ICON).map_err(|err| err.to_string())?;
    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Deskmon")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .icon(tray_icon)
        .icon_as_template(true);

    builder.build(app).map_err(|err| err.to_string())?;
    Ok(())
}

pub(crate) fn update_tray_menu(app: &AppHandle) -> Result<(), String> {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    let Some(state) = app.try_state::<PreferencesState>() else {
        return Ok(());
    };
    let menu = build_tray_menu(app, &state)?;
    tray.set_menu(Some(menu)).map_err(|err| err.to_string())?;
    tray.set_title(None::<&str>)
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn build_tray_menu(
    app: &AppHandle,
    state: &tauri::State<'_, PreferencesState>,
) -> Result<Menu<tauri::Wry>, String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    let countdown = countdown::snapshot(app);
    let visibility_label = if settings.pet_visible {
        "隐藏宠物"
    } else {
        "显示宠物"
    };
    let pause_label = if settings.movement_paused {
        "恢复移动"
    } else {
        "暂停移动"
    };

    let mut builder = MenuBuilder::new(app)
        .text("toggle_pet", visibility_label)
        .text("toggle_pause", pause_label)
        .text("relocate_pet", "移回活动区域");

    if countdown.is_running {
        let status = MenuItem::with_id(
            app,
            TRAY_TIMER_STATUS_ID,
            timer_status_label(&countdown),
            false,
            None::<&str>,
        )
        .map_err(|err| err.to_string())?;
        remember_tray_timer_status(&app.state::<Menus>(), Some(status.clone()))?;
        builder = builder.item(&status).text("cancel_countdown", "取消倒计时");
    } else {
        remember_tray_timer_status(&app.state::<Menus>(), None)?;
        builder = builder.text(
            "start_countdown",
            format!("{} 分钟倒计时", settings.countdown.minutes),
        );
    }

    builder = builder
        .separator()
        .text("region_screenshot", "区域截图")
        .text("open_assistant", "AI 对话")
        .separator()
        .text("open_remember", "回忆")
        .separator()
        .text("open_settings", "设置")
        .text("quit", "退出");
    builder.build().map_err(|err| err.to_string())
}

fn build_pet_menu(
    app: &AppHandle,
    state: &tauri::State<'_, PreferencesState>,
) -> Result<Menu<tauri::Wry>, String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    let countdown = countdown::snapshot(app);
    let pause_label = if settings.movement_paused {
        "恢复移动"
    } else {
        "暂停移动"
    };

    let mut builder = MenuBuilder::new(app);
    if countdown.is_running {
        let status = MenuItem::with_id(
            app,
            PET_TIMER_STATUS_ID,
            timer_status_label(&countdown),
            false,
            None::<&str>,
        )
        .map_err(|err| err.to_string())?;
        remember_pet_timer_status(&app.state::<Menus>(), Some(status.clone()))?;
        builder = builder
            .item(&status)
            .text("cancel_countdown", "取消倒计时")
            .separator();
    } else {
        remember_pet_timer_status(&app.state::<Menus>(), None)?;
        builder = builder
            .text(
                "start_countdown",
                format!("{} 分钟倒计时", settings.countdown.minutes),
            )
            .separator();
    }

    builder = builder
        .text("region_screenshot", "区域截图")
        .text("open_assistant", "AI 对话")
        .separator();
    let remember_submenu = remember::build_submenu(app)?;
    builder = builder.item(&remember_submenu).separator();
    builder = builder
        .text("toggle_pause", pause_label)
        .text("hide_pet", "隐藏");
    builder.build().map_err(|err| err.to_string())
}

fn timer_status_label(countdown: &CountdownSnapshot) -> String {
    format!("倒计时：{}", format_remaining(countdown.remaining_seconds))
}

fn remember_tray_timer_status(
    state: &Menus,
    item: Option<MenuItem<tauri::Wry>>,
) -> Result<(), String> {
    let mut items = state.0.lock().map_err(|_| "menu items lock poisoned")?;
    items.tray_timer_status = item;
    Ok(())
}

fn remember_pet_timer_status(
    state: &Menus,
    item: Option<MenuItem<tauri::Wry>>,
) -> Result<(), String> {
    let mut items = state.0.lock().map_err(|_| "menu items lock poisoned")?;
    items.pet_timer_status = item;
    Ok(())
}

fn clear_timer_menu_items(state: &Menus) {
    if let Ok(mut items) = state.0.lock() {
        items.tray_timer_status = None;
        items.pet_timer_status = None;
    }
}

fn refresh_countdown_menu(
    app: &AppHandle,
    countdown: &CountdownSnapshot,
    change: Change,
) -> Result<(), String> {
    let state = app.state::<Menus>();
    if matches!(change, Change::Lifecycle) {
        clear_timer_menu_items(&state);
        return update_tray_menu(app);
    }
    let (tray_item, pet_item) = {
        let items = state.0.lock().map_err(|_| "menu items lock poisoned")?;
        (
            items.tray_timer_status.clone(),
            items.pet_timer_status.clone(),
        )
    };
    let label = timer_status_label(countdown);
    if let Some(item) = tray_item {
        item.set_text(&label).map_err(|err| err.to_string())?;
    }
    if let Some(item) = pet_item {
        item.set_text(&label).map_err(|err| err.to_string())?;
    }
    Ok(())
}

pub(crate) fn handle_menu_event(app: &AppHandle, event_id: &str) {
    let Some(state) = app.try_state::<PreferencesState>() else {
        return;
    };
    if remember::handle_menu_event(app, event_id) {
        return;
    }
    match event_id {
        "toggle_pet" => {
            let visible = state
                .settings
                .lock()
                .map(|settings| !settings.pet_visible)
                .unwrap_or(true);
            let _ = set_pet_visible(app, &state, visible);
        }
        "hide_pet" => {
            let _ = set_pet_visible(app, &state, false);
        }
        "toggle_pause" => {
            let paused = state
                .settings
                .lock()
                .map(|settings| !settings.movement_paused)
                .unwrap_or(false);
            {
                if let Ok(mut settings) = state.settings.lock() {
                    settings.movement_paused = paused;
                    let _ = save_settings(app, &settings);
                }
            }
            let _ = update_tray_menu(app);
            let _ = app.emit("deskmon-pause-changed", paused);
        }
        "relocate_pet" => {
            let _ = pet::relocate(app, &state).and_then(|()| {
                publish_visibility_change(app, true)?;
                app.emit("deskmon-settings-changed", ())
                    .map_err(|error| error.to_string())
            });
        }
        "open_settings" => {
            let _ = app_preferences::open_settings_window(app.clone());
        }
        "open_assistant" => {
            let _ = assistant::desktop::open_window(app.clone());
        }
        "open_remember" => {
            let _ = remember::open_remember_window(app.clone());
        }
        "region_screenshot" => {
            screenshot::desktop::start_region_screenshot(app);
        }
        "quit" => {
            remember::cancel_paste();
            app.exit(0);
        }
        "start_countdown" => {
            if let Ok(settings) = state.settings.lock() {
                let minutes = settings.countdown.minutes;
                drop(settings);
                let _ = countdown::start(app, minutes, refresh_countdown_menu);
            }
        }
        "cancel_countdown" => {
            let _ = countdown::cancel(app, refresh_countdown_menu);
        }
        _ => {}
    }
}

fn format_remaining(seconds: u64) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

fn set_pet_visible(app: &AppHandle, state: &PreferencesState, visible: bool) -> Result<(), String> {
    pet::set_visible(app, state, visible)?;
    publish_visibility_change(app, visible)
}

fn publish_visibility_change(app: &AppHandle, visible: bool) -> Result<(), String> {
    update_tray_menu(app)?;
    app.emit("deskmon-visibility-changed", visible)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_status_label_matches_countdown_format() {
        let countdown = CountdownSnapshot {
            is_running: true,
            minutes: Some(30),
            duration_seconds: 1500,
            remaining_seconds: 754,
            ends_at_ms: Some(1),
        };
        assert_eq!(timer_status_label(&countdown), "倒计时：12:34");
    }
}
