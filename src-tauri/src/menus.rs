use crate::{
    assistant,
    content_comparison,
    countdown::{desktop as countdown, TaskView},
    notifications::message_window,
    pet,
    remember::desktop as remember,
    screenshot,
    settings::window::open_settings_window,
};
use std::sync::Mutex;
use tauri::{
    image::Image,
    menu::{Menu, MenuBuilder, MenuItem, PredefinedMenuItem, Submenu, SubmenuBuilder},
    tray::TrayIconBuilder,
    AppHandle, Manager,
};

const TRAY_ID: &str = "deskmon-tray";
const TRAY_ICON: &[u8] = include_bytes!("../assets/tray-icon.png");
const CANCEL_COUNTDOWN: &str = "cancel_countdown:";
type TimerItems = Vec<(u64, MenuItem<tauri::Wry>)>;

#[derive(Default)]
pub(crate) struct Menus(Mutex<MenuItems>);

#[derive(Default)]
struct MenuItems {
    tray_timers: TimerItems,
    pet_timers: TimerItems,
    pet_countdown_menu: Option<Submenu<tauri::Wry>>,
}

#[tauri::command]
pub(crate) fn show_pet_menu(app: AppHandle) -> Result<(), String> {
    remember::remember_foreground_app();
    let menu = build_pet_menu(&app)?;
    let window = app
        .get_webview_window(pet::WINDOW)
        .ok_or("pet window is not available")?;
    window.popup_menu(&menu).map_err(|err| err.to_string())
}

pub(crate) fn create_tray(app: &tauri::App) -> Result<(), String> {
    let menu = build_tray_menu(app.handle())?;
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
    let menu = build_tray_menu(app)?;
    tray.set_menu(Some(menu)).map_err(|err| err.to_string())?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn tray_frame(app: &AppHandle) -> Option<objc2_foundation::NSRect> {
    app.tray_by_id(TRAY_ID)?
        .with_inner_tray_icon(|tray| {
            let mtm = objc2::MainThreadMarker::new()?;
            Some(tray.ns_status_item()?.button(mtm)?.window()?.frame())
        })
        .ok()
        .flatten()
}

pub(crate) fn set_message_badge(app: &AppHandle, unread: bool) -> Result<(), String> {
    let tray = app.tray_by_id(TRAY_ID).ok_or("Deskmon 菜单栏尚未就绪")?;
    let icon = Image::from_bytes(TRAY_ICON).map_err(|e| e.to_string())?;
    let icon = if unread {
        with_message_dot(&icon)
    } else {
        icon
    };
    tray.set_icon_with_as_template(Some(icon), !unread)
        .map_err(|e| e.to_string())?;
    let tooltip = if unread {
        "Deskmon · 有新消息"
    } else {
        "Deskmon"
    };
    tray.set_tooltip(Some(tooltip)).map_err(|e| e.to_string())
}

fn with_message_dot(icon: &Image<'_>) -> Image<'static> {
    let width = icon.width() as usize;
    let height = icon.height() as usize;
    let original = |x: usize, y: usize| icon.rgba()[(y * width + x) * 4 + 3];
    let mut rgba = icon.rgba().to_vec();
    let center_x = width.saturating_sub(6) as f64;
    for y in 0..height {
        for x in 0..width {
            let at = (y * width + x) * 4;
            let alpha = original(x, y);
            let near = [
                original(x.saturating_sub(1), y),
                original((x + 1).min(width - 1), y),
                original(x, y.saturating_sub(1)),
                original(x, (y + 1).min(height - 1)),
            ]
            .into_iter()
            .max()
            .unwrap_or(0);
            let distance = (x as f64 - center_x).hypot(y as f64 - 6.0);
            let pixel = if distance <= 4.3 {
                [146, 79, 233, 255]
            } else if distance <= 5.3 {
                [246, 235, 255, 255]
            } else if alpha > 0 {
                [53, 37, 74, alpha]
            } else {
                [235, 226, 249, near]
            };
            rgba[at..at + 4].copy_from_slice(&pixel);
        }
    }
    Image::new_owned(rgba, icon.width(), icon.height())
}

fn build_tray_menu(app: &AppHandle) -> Result<Menu<tauri::Wry>, String> {
    let (visible, paused) = pet::presentation_state(app)?;
    let visibility_label = if visible {
        "隐藏宠物"
    } else {
        "显示宠物"
    };
    let pause_label = if paused {
        "恢复移动"
    } else {
        "暂停移动"
    };

    let mut builder = MenuBuilder::new(app)
        .text("toggle_pet", visibility_label)
        .text("toggle_pause", pause_label)
        .text("relocate_pet", "移回活动区域");

    let (submenu, timers) = build_countdown_submenu(app)?;
    app.state::<Menus>()
        .0
        .lock()
        .map_err(|_| "menu items lock poisoned")?
        .tray_timers = timers;
    if let Some(submenu) = submenu {
        builder = builder.item(&submenu);
    }

    let assistant_menu = SubmenuBuilder::new(app, "AI 对话")
        .text("open_assistant", "打开 AI 对话")
        .text("open_remember", "回忆")
        .build()
        .map_err(|error| error.to_string())?;
    builder = builder
        .separator()
        .text("open_messages", "消息")
        .text("region_screenshot", "区域截图")
        .text("open_content_comparison", "内容对比")
        .item(&assistant_menu)
        .separator()
        .text("open_settings", "设置")
        .text("quit", "退出");
    builder.build().map_err(|err| err.to_string())
}

fn build_pet_menu(app: &AppHandle) -> Result<Menu<tauri::Wry>, String> {
    let (_, paused) = pet::presentation_state(app)?;
    let pause_label = if paused {
        "恢复移动"
    } else {
        "暂停移动"
    };

    let mut builder = MenuBuilder::new(app);
    let (submenu, timers) = build_countdown_submenu(app)?;
    {
        let state = app.state::<Menus>();
        let mut items = state.0.lock().map_err(|_| "menu items lock poisoned")?;
        items.pet_countdown_menu = submenu.clone();
        items.pet_timers = timers;
    }
    if let Some(submenu) = submenu {
        builder = builder.item(&submenu).separator();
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

fn build_countdown_submenu(
    app: &AppHandle,
) -> Result<(Option<Submenu<tauri::Wry>>, TimerItems), String> {
    let tasks = countdown::list(app).unwrap_or_default();
    if tasks.is_empty() {
        return Ok((None, Vec::new()));
    }
    let submenu = SubmenuBuilder::new(app, "倒计时")
        .build()
        .map_err(|error| error.to_string())?;
    let statuses = set_countdown_submenu_items(app, &submenu, &tasks)?;
    Ok((Some(submenu), statuses))
}

fn set_countdown_submenu_items(
    app: &AppHandle,
    menu: &Submenu<tauri::Wry>,
    tasks: &[TaskView],
) -> Result<TimerItems, String> {
    for item in menu.items().map_err(|error| error.to_string())? {
        menu.remove(&item).map_err(|error| error.to_string())?;
    }
    menu.set_enabled(!tasks.is_empty())
        .map_err(|error| error.to_string())?;
    let mut statuses = Vec::with_capacity(tasks.len());
    for (index, task) in tasks.iter().enumerate() {
        if index > 0 {
            let separator =
                PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
            menu.append(&separator).map_err(|error| error.to_string())?;
        }
        let status = MenuItem::new(app, timer_status_label(task), false, None::<&str>)
            .map_err(|error| error.to_string())?;
        let label = task.message.replace(['\n', '\r'], " ");
        let cancel = MenuItem::with_id(
            app,
            format!("{CANCEL_COUNTDOWN}{}", task.id),
            format!("取消 {label}"),
            true,
            None::<&str>,
        )
        .map_err(|error| error.to_string())?;
        menu.append_items(&[&status, &cancel])
            .map_err(|error| error.to_string())?;
        statuses.push((task.id, status));
    }
    Ok(statuses)
}

fn timer_status_label(task: &TaskView) -> String {
    format!(
        "{} · {} · 剩余 {}",
        task.message.replace(['\n', '\r'], " "),
        task.at_local,
        format_remaining(task.remaining_seconds)
    )
}

pub(crate) fn refresh_countdown_menu(
    app: &AppHandle,
    tasks: &[TaskView],
    structurally_changed: bool,
) -> Result<(), String> {
    let state = app.state::<Menus>();
    if structurally_changed {
        update_tray_menu(app)?;
        let submenu = state
            .0
            .lock()
            .map_err(|_| "menu items lock poisoned")?
            .pet_countdown_menu
            .clone();
        if let Some(submenu) = submenu {
            let timers = set_countdown_submenu_items(app, &submenu, tasks)?;
            state
                .0
                .lock()
                .map_err(|_| "menu items lock poisoned")?
                .pet_timers = timers;
        }
    }
    let items: Vec<_> = {
        let items = state.0.lock().map_err(|_| "menu items lock poisoned")?;
        items
            .tray_timers
            .iter()
            .chain(&items.pet_timers)
            .cloned()
            .collect()
    };
    for (id, item) in items {
        if let Some(task) = tasks.iter().find(|task| task.id == id) {
            item.set_text(timer_status_label(task))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn handle_menu_event(app: &AppHandle, event_id: &str) {
    if remember::handle_menu_event(app, event_id) {
        return;
    }
    if let Some(id) = event_id
        .strip_prefix(CANCEL_COUNTDOWN)
        .and_then(|value| value.parse().ok())
    {
        if let Err(error) = countdown::cancel(app, id) {
            let _ = crate::notifications::dispatch(
                app,
                crate::notifications::Source::Menu,
                None,
                error,
                crate::notifications::Tone::Error,
            );
        }
        return;
    }
    match event_id {
        "toggle_pet" => {
            let _ = pet::toggle_visible(app).and_then(|()| update_tray_menu(app));
        }
        "hide_pet" => {
            let _ = pet::set_visible(app, false).and_then(|()| update_tray_menu(app));
        }
        "toggle_pause" => {
            let _ = pet::toggle_movement_paused(app).and_then(|()| update_tray_menu(app));
        }
        "relocate_pet" => {
            let _ = pet::relocate(app).and_then(|()| update_tray_menu(app));
        }
        "open_settings" => {
            let _ = open_settings_window(app.clone());
        }
        "open_assistant" => {
            let _ = assistant::desktop::open_window(app.clone());
        }
        "open_content_comparison" => {
            if let Err(error) = content_comparison::desktop::open(app) {
                let _ = crate::notifications::dispatch(
                    app,
                    crate::notifications::Source::Menu,
                    Some("无法打开内容对比".into()),
                    error,
                    crate::notifications::Tone::Error,
                );
            }
        }
        "open_remember" => {
            let _ = remember::open_remember_window(app.clone());
        }
        "open_messages" => {
            if let Err(error) = message_window::open(app) {
                let _ = crate::notifications::dispatch(
                    app,
                    crate::notifications::Source::Menu,
                    Some("无法打开消息".into()),
                    error,
                    crate::notifications::Tone::Error,
                );
            }
        }
        "region_screenshot" => {
            screenshot::desktop::start_region_screenshot(app);
        }
        "quit" => {
            remember::cancel_paste();
            app.exit(0);
        }
        _ => {}
    }
}

fn format_remaining(seconds: u64) -> String {
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3600;
    let days = seconds / DAY;
    let hours = seconds % DAY / HOUR;
    let minutes = seconds % HOUR / 60;
    let seconds = seconds % 60;
    if days > 0 {
        format!("{days} 天 {hours:02}:{minutes:02}:{seconds:02}")
    } else if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}
