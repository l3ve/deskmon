use crate::{
    menus, notifications,
    pet::{self, geometry::Dimensions},
    platform,
    screenshot::{
        desktop::effective_screenshot_directory,
        shortcut::{self, ScreenshotShortcutStatus},
    },
    settings::{apply_preferences_patch, PreferencesState, Settings, UserPreferencesPatch},
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreferencesSavePayload {
    settings: Settings,
    screenshot_directory: String,
    screenshot_shortcut_status: ScreenshotShortcutStatus,
    pet_window_dimensions: Dimensions,
    activity_area_minimum_dimensions: Dimensions,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopSnapshot {
    settings: Settings,
    #[serde(flatten)]
    layout: pet::DesktopLayout,
    screenshot_directory: String,
    screenshot_shortcut_status: ScreenshotShortcutStatus,
    cli_installation_state: notifications::CliInstallationState,
}

#[tauri::command]
pub(crate) fn get_desktop_snapshot(
    window: WebviewWindow,
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<DesktopSnapshot, String> {
    require_settings_window(&window)?;
    let mut settings = state.read(Clone::clone)?;
    let layout = pet::layout(&app, &settings.pet)?;
    settings.pet.apply_layout(&layout);
    let screenshot_directory = effective_screenshot_directory(&app, &settings.screenshot)?
        .to_string_lossy()
        .into_owned();
    Ok(DesktopSnapshot {
        settings,
        layout,
        screenshot_directory,
        screenshot_shortcut_status: shortcut::screenshot_shortcut_status(&app),
        cli_installation_state: notifications::cli_installation_state(),
    })
}

#[tauri::command]
pub(crate) async fn save_user_preferences(
    window: WebviewWindow,
    app: AppHandle,
    preferences: UserPreferencesPatch,
) -> Result<PreferencesSavePayload, String> {
    require_settings_window(&window)?;
    if preferences.assistant_system_prompt.is_some()
        || preferences.assistant_tool_permissions.is_some()
    {
        return Err("请在 AI 对话的 Agent 设置中修改此项".into());
    }
    platform::on_main_thread(app, move |app| {
        save_user_preferences_inner(&app, preferences)
    })
    .await?
}

fn save_user_preferences_inner(
    app: &AppHandle,
    preferences: UserPreferencesPatch,
) -> Result<PreferencesSavePayload, String> {
    let state = app.state::<PreferencesState>();
    let pet_layout_touched =
        preferences.pet_size.is_some() || preferences.custom_activity_area.is_some();
    let pet_projection_touched = pet_layout_touched || preferences.always_on_top.is_some();
    let shortcut = preferences
        .screenshot
        .as_ref()
        .and_then(|patch| patch.shortcut.as_ref())
        .map(|value| shortcut::validate_screenshot_shortcut(value.as_deref()))
        .transpose()?;
    let monitors = pet::geometry::collect_monitors(app)?;
    let saved_shortcut = shortcut.map(|value| value.map(|key| key.into_string()));
    let persist = || {
        state.update(app, |settings| {
            apply_preferences_patch(settings, preferences)?;
            if let Some(saved_shortcut) = saved_shortcut {
                settings.screenshot.shortcut = saved_shortcut;
            }
            let layout = settings.pet.layout(monitors);
            if pet_layout_touched {
                settings.pet.apply_layout(&layout);
            }
            let screenshot_directory = effective_screenshot_directory(app, &settings.screenshot)?
                .to_string_lossy()
                .into_owned();
            Ok((settings.clone(), layout, screenshot_directory))
        })
    };

    let (settings, layout, screenshot_directory) = if let Some(shortcut) = shortcut {
        // The shortcut adapter restores the previous binding if saving fails.
        // The settings lock is acquired only inside the persistence callback.
        shortcut::update_screenshot_shortcut(app, shortcut, persist)?
    } else {
        persist()?
    };

    if pet_projection_touched {
        if let Err(error) = pet::apply_preferences(app, &settings.pet, &layout) {
            eprintln!("preferences saved; pet projection failed: {error}");
        }
    }
    if let Err(error) = menus::update_tray_menu(app) {
        eprintln!("preferences saved; tray refresh failed: {error}");
    }
    let _ = app.emit("deskmon-settings-changed", ());
    Ok(preferences_payload(
        app,
        settings,
        layout,
        screenshot_directory,
    ))
}

#[tauri::command]
pub(crate) fn get_saved_preferences(
    window: WebviewWindow,
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<PreferencesSavePayload, String> {
    require_settings_window(&window)?;
    let settings = state.read(Clone::clone)?;
    let layout = pet::layout(&app, &settings.pet)?;
    let screenshot_directory = effective_screenshot_directory(&app, &settings.screenshot)?
        .to_string_lossy()
        .into_owned();
    Ok(preferences_payload(
        &app,
        settings,
        layout,
        screenshot_directory,
    ))
}

fn require_settings_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == crate::settings::window::WINDOW {
        Ok(())
    } else {
        Err("此窗口无法调用该功能".into())
    }
}

fn preferences_payload(
    app: &AppHandle,
    mut settings: Settings,
    layout: pet::DesktopLayout,
    screenshot_directory: String,
) -> PreferencesSavePayload {
    settings.pet.apply_layout(&layout);
    PreferencesSavePayload {
        settings,
        screenshot_directory,
        screenshot_shortcut_status: shortcut::screenshot_shortcut_status(app),
        pet_window_dimensions: layout.pet_window_dimensions,
        activity_area_minimum_dimensions: layout.activity_area_minimum_dimensions,
    }
}
