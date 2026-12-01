mod cli;

use crate::{app_preferences::PreferencesState, pet};
pub(crate) use cli::{cli_installation_state, run_cli_if_requested, CliInstallationState};
use cli::{ExternalNotificationRequest, NotificationDisposition};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

const PET_NOTIFICATION_EVENT: &str = "deskmon-pet-notification";

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PetNotificationTone {
    Normal,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PetNotificationPayload {
    title: Option<String>,
    text: String,
    tone: PetNotificationTone,
}

pub(crate) fn spawn_cli_listener(app: &AppHandle) -> Result<(), String> {
    let app = app.clone();
    cli::spawn_notification_server(move |request| publish_external(&app, request))
}

fn publish_external(
    app: &AppHandle,
    request: ExternalNotificationRequest,
) -> Result<NotificationDisposition, String> {
    if request.text.trim().is_empty() {
        return Ok(NotificationDisposition::Ignored);
    }
    dispatch(
        app,
        request.title,
        request.text,
        PetNotificationTone::Normal,
    )?;
    Ok(NotificationDisposition::Accepted)
}

pub(crate) fn dispatch(
    app: &AppHandle,
    title: Option<String>,
    text: String,
    tone: PetNotificationTone,
) -> Result<(), String> {
    let state = app
        .try_state::<PreferencesState>()
        .ok_or("app state is not available")?;
    let visible = state
        .settings
        .lock()
        .map_err(|_| "settings lock poisoned")?
        .pet_visible;
    if !visible {
        return app
            .notification()
            .builder()
            .title(title.clone().unwrap_or_else(|| "Deskmon".into()))
            .body(text)
            .show()
            .map_err(|error| error.to_string());
    }
    if app.get_webview_window(pet::WINDOW).is_none() {
        return Err("pet window is not available".into());
    }
    app.emit_to(
        pet::WINDOW,
        PET_NOTIFICATION_EVENT,
        PetNotificationPayload { title, text, tone },
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

#[tauri::command]
pub(crate) fn get_cli_installation_state() -> CliInstallationState {
    cli_installation_state()
}

#[tauri::command]
pub(crate) async fn set_cli_installed(
    app: AppHandle,
    installed: bool,
) -> Result<CliInstallationState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if installed {
            cli::install_cli()
        } else {
            cli::uninstall_cli()
        }
    })
    .await
    .map_err(|error| error.to_string())??;

    if installed {
        let _ = publish_external(
            &app,
            ExternalNotificationRequest {
                title: Some("Deskmon".into()),
                text: "命令行工具已安装".into(),
            },
        );
    }
    Ok(cli_installation_state())
}
