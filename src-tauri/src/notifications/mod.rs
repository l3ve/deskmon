mod cli;
pub(crate) mod desktop;
mod inbox;
pub(crate) mod message_window;
mod queue;
mod requests;

use crate::pet;
pub(crate) use cli::{cli_installation_state, run_cli_if_requested, CliInstallationState};
use cli::{ExternalNotificationRequest, NotificationDisposition};
pub(crate) use desktop::Desktop;
pub(crate) use queue::{Source, Tone};
pub(crate) use requests::{RequestNotificationKind, RequestNotificationTarget};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NotificationPosition {
    TopLeft,
    TopCenter,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

pub(crate) fn deserialize_position<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<NotificationPosition, D::Error> {
    let stored = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(stored).unwrap_or_default())
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PetReminder {
    title: Option<String>,
    text: String,
    tone: Tone,
}

pub(crate) fn start(app: &AppHandle) {
    desktop::start(app);
}

pub(crate) fn finish(app: &AppHandle) {
    desktop::flush_inbox(app);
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
    dispatch(app, Source::Cli, request.title, request.text, Tone::Normal)?;
    Ok(NotificationDisposition::Accepted)
}

pub(crate) fn dispatch(
    app: &AppHandle,
    source: Source,
    title: Option<String>,
    text: String,
    tone: Tone,
) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    if source == Source::Pet && pet::is_visible(app)? {
        return app
            .emit_to(
                pet::WINDOW,
                "deskmon-pet-notification",
                PetReminder { title, text, tone },
            )
            .map_err(|error| error.to_string());
    }
    desktop::submit(app, queue::Notice::ordinary(source, title, text, tone))
}

#[tauri::command]
pub(crate) fn forward_pet_reminders(
    window: WebviewWindow,
    reminders: Vec<PetReminder>,
) -> Result<(), String> {
    if window.label() != pet::WINDOW {
        return Err("此操作由桌宠窗口接收".into());
    }
    desktop::forward_pet_reminders(window.app_handle(), reminders)
}

pub(crate) fn synchronize_requests(
    app: &AppHandle,
    pending: &[RequestNotificationTarget],
    both_closed: bool,
) -> Result<(), String> {
    desktop::synchronize_requests(app, pending, both_closed)
}

pub(crate) fn dispatch_countdown_finished(
    app: &AppHandle,
    id: u64,
    title: &str,
    text: String,
) -> Result<(), String> {
    desktop::submit(app, queue::Notice::countdown(id, title, text))
}

pub(crate) fn countdown_presented(app: &AppHandle, id: u64) -> bool {
    desktop::countdown_presented(app, id)
}

pub(crate) fn countdown_saved(app: &AppHandle, id: u64) {
    desktop::countdown_saved(app, id);
}

pub(crate) fn pause_for_screenshot(app: &AppHandle) -> Result<(), String> {
    desktop::pause_for_screenshot(app)
}

pub(crate) fn finish_screenshot(app: &AppHandle) {
    desktop::finish_screenshot(app);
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
        let _ = dispatch(
            &app,
            Source::CliInstallation,
            Some("Deskmon".into()),
            "命令行工具已安装".into(),
            Tone::Normal,
        );
    }
    Ok(cli_installation_state())
}
