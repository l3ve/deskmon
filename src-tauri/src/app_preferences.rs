use crate::{
    assistant, menus,
    model::ModelPreferences,
    pet::{
        self,
        geometry::{
            collect_monitors, default_activity_area, normalize_activity_area,
            pet_physical_dimensions,
        },
    },
    platform::{self, show_window_in_front},
    screenshot::{
        desktop::effective_screenshot_directory,
        shortcut::{self, ScreenshotShortcutStatus},
    },
    settings::{apply_preferences_patch, save_settings, Settings, UserPreferencesPatch},
};
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub(crate) const WINDOW: &str = "settings";

#[derive(Default)]
pub(crate) struct PreferencesState {
    pub(crate) settings: Mutex<Settings>,
}

pub(crate) fn model_preferences(app: &AppHandle) -> Result<ModelPreferences, String> {
    app.state::<PreferencesState>()
        .settings
        .lock()
        .map(|settings| settings.model.clone())
        .map_err(|_| "无法读取模型服务设置".into())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreferencesSavePayload {
    settings: Settings,
    screenshot_directory: String,
    screenshot_shortcut_status: ScreenshotShortcutStatus,
}

#[tauri::command]
pub(crate) async fn save_user_preferences(
    app: AppHandle,
    preferences: UserPreferencesPatch,
) -> Result<PreferencesSavePayload, String> {
    platform::on_main_thread(app, move |app| {
        save_user_preferences_inner(app.clone(), app.state::<PreferencesState>(), preferences)
    })
    .await?
}

fn save_user_preferences_inner(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
    preferences: UserPreferencesPatch,
) -> Result<PreferencesSavePayload, String> {
    let tool_permissions_touched = preferences.assistant_tool_permissions.is_some();
    let shortcut_touched = preferences
        .screenshot
        .as_ref()
        .is_some_and(|patch| patch.shortcut.is_some());
    let current = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    let mut candidate = apply_preferences_patch(&current, preferences)?;
    let monitors = collect_monitors(&app)?;
    let default_area = default_activity_area(&monitors);
    let pet_dimensions = candidate.pet_size.logical_dimensions();
    let pet_window_dimensions = pet_physical_dimensions(pet_dimensions, &monitors, None);
    candidate.custom_activity_area = candidate
        .custom_activity_area
        .and_then(|area| normalize_activity_area(area, default_area, pet_window_dimensions));

    if shortcut_touched {
        candidate.screenshot.shortcut =
            shortcut::validate_screenshot_shortcut(candidate.screenshot.shortcut.as_deref())?
                .map(|key| key.into_string());
    }
    let screenshot_directory = effective_screenshot_directory(&app, &candidate)?
        .to_string_lossy()
        .into_owned();
    let persist = || {
        // Acquire the settings lock before replacing the file, so committing memory
        // cannot subsequently fail after the atomic disk replacement.
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned")?;
        save_settings(&app, &candidate)?;
        *settings = candidate.clone();
        Ok(())
    };
    if shortcut_touched {
        shortcut::update_screenshot_shortcut(
            &app,
            candidate.screenshot.shortcut.as_deref(),
            persist,
        )?;
    } else {
        persist()?;
    }
    if tool_permissions_touched {
        if let Err(error) = assistant::tool_permissions_changed(&app) {
            eprintln!("tool permissions saved; session revocation failed: {error}");
        }
    }

    if let Err(error) = pet::apply_preferences(&app, &candidate) {
        eprintln!("preferences saved; pet projection failed: {error}");
    }
    if let Err(error) = menus::update_tray_menu(&app) {
        eprintln!("preferences saved; tray refresh failed: {error}");
    }
    let _ = app.emit("deskmon-settings-changed", ());
    Ok(PreferencesSavePayload {
        settings: candidate,
        screenshot_directory,
        screenshot_shortcut_status: shortcut::screenshot_shortcut_status(&app),
    })
}

#[tauri::command]
pub(crate) fn get_saved_preferences(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<PreferencesSavePayload, String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .clone();
    let screenshot_directory = effective_screenshot_directory(&app, &settings)?
        .to_string_lossy()
        .into_owned();
    Ok(PreferencesSavePayload {
        settings,
        screenshot_directory,
        screenshot_shortcut_status: shortcut::screenshot_shortcut_status(&app),
    })
}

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
