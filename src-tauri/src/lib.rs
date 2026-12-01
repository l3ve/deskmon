mod app_preferences;
mod assistant;
mod countdown;
mod menus;
mod model;
mod notifications;
mod pet;
mod platform;
mod remember;
mod screenshot;
mod settings;

use app_preferences::PreferencesState;
use countdown::CountdownSnapshot;
use notifications::CliInstallationState;
use screenshot::shortcut::ScreenshotShortcutStatus;
use serde::Serialize;
use settings::{load_settings, save_settings, Settings};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapPayload {
    settings: Settings,
    #[serde(flatten)]
    layout: pet::DesktopLayout,
    countdown: CountdownSnapshot,
    countdown_minutes_range: countdown::MinutesRange,
    screenshot_directory: String,
    screenshot_shortcut_status: ScreenshotShortcutStatus,
    cli_installation_state: CliInstallationState,
}

#[tauri::command]
fn get_bootstrap(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<BootstrapPayload, String> {
    bootstrap_snapshot(app, state)
}

fn bootstrap_snapshot(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<BootstrapPayload, String> {
    let mut settings = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?;
    let layout = pet::normalize_layout(&app, &mut settings)?;
    let screenshot_directory =
        screenshot::desktop::effective_screenshot_directory(&app, &settings)?;
    let settings_snapshot = settings.clone();
    drop(settings);

    let countdown = countdown::desktop::snapshot(&app);
    pet::project_layout(&app, &layout)?;
    save_settings(&app, &settings_snapshot)?;

    Ok(BootstrapPayload {
        settings: settings_snapshot,
        layout,
        countdown,
        countdown_minutes_range: countdown::MINUTES_RANGE,
        screenshot_directory: screenshot_directory.to_string_lossy().into_owned(),
        screenshot_shortcut_status: screenshot::shortcut::screenshot_shortcut_status(&app),
        cli_installation_state: notifications::cli_installation_state(),
    })
}

#[tauri::command]
fn get_desktop_snapshot(
    app: AppHandle,
    state: tauri::State<'_, PreferencesState>,
) -> Result<BootstrapPayload, String> {
    get_bootstrap(app, state)
}

pub fn run_cli_if_requested() -> Option<i32> {
    notifications::run_cli_if_requested()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(screenshot::desktop::ScreenshotDesktop::new(
            remember::desktop::cancel_paste,
        ))
        .manage(screenshot::shortcut::ScreenshotShortcut::default())
        .manage(assistant::Assistant::default())
        .manage(PreferencesState::default())
        .manage(countdown::desktop::CountdownDesktop::default())
        .manage(pet::PetDesktop::default())
        .manage(menus::Menus::default())
        .setup(|app| {
            let loaded_settings = load_settings(app.handle());
            assistant::configure_trace(app.handle(), loaded_settings.assistant_trace_enabled);
            let screenshot_shortcut = loaded_settings.screenshot.shortcut.clone();
            *app.state::<PreferencesState>()
                .settings
                .lock()
                .expect("settings lock poisoned") = loaded_settings;
            remember::desktop::initialize(app.handle());
            screenshot::desktop::initialize(app.handle(), screenshot_shortcut.as_deref());

            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            pet::create_window(app)?;
            menus::create_tray(app)?;

            notifications::spawn_cli_listener(app.handle())?;
            app.on_menu_event(|app, event| {
                menus::handle_menu_event(app, event.id().0.as_str());
            });
            remember::desktop::spawn_clipboard_worker(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            screenshot::desktop::handle_window_event(window, event);
            assistant::desktop::handle_window_event(window, event);
        })
        .invoke_handler(tauri::generate_handler![
            assistant::assistant_snapshot,
            assistant::assistant_send,
            assistant::assistant_stop_reply,
            assistant::assistant_reset,
            assistant::assistant_resolve_approval,
            assistant::assistant_revoke_permissions,
            assistant::assistant_session_permissions,
            assistant::assistant_choose_permission_directory,
            assistant::assistant_open_settings,
            assistant::assistant_key_status,
            assistant::assistant_save_key,
            assistant::assistant_clear_key,
            assistant::assistant_log_status,
            assistant::assistant_set_log_enabled,
            assistant::assistant_open_log_directory,
            get_bootstrap,
            get_desktop_snapshot,
            pet::get_pet_window_frame,
            pet::move_pet_window,
            pet::set_pet_temporary_presentation,
            pet::persist_pet_position,
            app_preferences::save_user_preferences,
            app_preferences::get_saved_preferences,
            screenshot::desktop::set_screenshot_shortcut_recording,
            notifications::get_cli_installation_state,
            notifications::set_cli_installed,
            screenshot::desktop::choose_screenshot_directory,
            screenshot::desktop::screenshot_claim_selection,
            screenshot::desktop::screenshot_release_selection,
            screenshot::desktop::capture_screenshot_selection,
            screenshot::desktop::extract_screenshot_text,
            screenshot::desktop::save_screenshot_png,
            screenshot::desktop::repair_screenshot_directory,
            screenshot::desktop::cancel_screenshot_task,
            menus::show_pet_menu,
            remember::desktop::get_remember_snapshot,
            remember::desktop::remember_copy_recent,
            remember::desktop::remember_forget_recent,
            remember::desktop::remember_save_chain,
            remember::desktop::remember_set_chain_pinned,
            remember::desktop::remember_delete_chain,
            remember::desktop::remember_reset_chains,
            remember::desktop::remember_use_chain,
            remember::desktop::remember_chain_values
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
