mod cli;
#[cfg(target_os = "macos")]
mod macos;
mod requests;

use crate::pet;
pub(crate) use cli::{cli_installation_state, run_cli_if_requested, CliInstallationState};
use cli::{ExternalNotificationRequest, NotificationDisposition};
pub(crate) use requests::{
    RequestNotificationKind, RequestNotificationPolicy, RequestNotificationTarget,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

const PET_NOTIFICATION_EVENT: &str = "deskmon-pet-notification";

type OpenNotificationRequest =
    fn(AppHandle, Option<RequestNotificationTarget>) -> Result<(), String>;

pub(crate) fn init_pending_request_notifications(
    app: &AppHandle,
    open_request: OpenNotificationRequest,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    macos::register(app, open_request)?;
    #[cfg(not(target_os = "macos"))]
    let _ = (app, open_request);
    Ok(())
}

pub(crate) fn notify_pending_request(
    app: &AppHandle,
    target: RequestNotificationTarget,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    app.run_on_main_thread(move || macos::post(target))
        .map_err(|error| error.to_string())?;
    #[cfg(not(target_os = "macos"))]
    let _ = (app, target);
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PetNotificationTone {
    Normal,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum PetNotificationSource {
    CountdownFinished,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PetNotificationPayload {
    title: Option<String>,
    text: String,
    tone: PetNotificationTone,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<PetNotificationSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    countdown_id: Option<u64>,
}

impl PetNotificationPayload {
    fn ordinary(title: Option<String>, text: String, tone: PetNotificationTone) -> Self {
        Self {
            title,
            text,
            tone,
            source: None,
            countdown_id: None,
        }
    }

    fn countdown_finished(id: u64, title: &str, text: String) -> Self {
        Self {
            title: Some(title.into()),
            text,
            tone: PetNotificationTone::Normal,
            source: Some(PetNotificationSource::CountdownFinished),
            countdown_id: Some(id),
        }
    }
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
    dispatch_payload(app, PetNotificationPayload::ordinary(title, text, tone))
}

pub(crate) enum DeliveryRoute {
    Desktop,
    System,
    Waiting,
}

pub(crate) fn dispatch_countdown_finished(
    app: &AppHandle,
    id: u64,
    title: &str,
    text: String,
    pet_ready: bool,
) -> Result<DeliveryRoute, String> {
    let payload = PetNotificationPayload::countdown_finished(id, title, text);
    dispatch_when_ready(app, payload, pet_ready)
}

fn dispatch_payload(app: &AppHandle, payload: PetNotificationPayload) -> Result<(), String> {
    dispatch_when_ready(app, payload, true).map(|_| ())
}

fn dispatch_when_ready(
    app: &AppHandle,
    payload: PetNotificationPayload,
    pet_ready: bool,
) -> Result<DeliveryRoute, String> {
    if !pet::is_visible(app)? {
        #[cfg(target_os = "macos")]
        if let Some(id) = payload.countdown_id {
            macos::post_countdown(id, payload.title.as_deref().unwrap_or("Deskmon"), &payload.text)?;
            return Ok(DeliveryRoute::System);
        }
        return app
            .notification()
            .builder()
            .title(payload.title.unwrap_or_else(|| "Deskmon".into()))
            .body(payload.text)
            .show()
            .map(|_| DeliveryRoute::System)
            .map_err(|error| error.to_string());
    }
    if !pet_ready {
        return Ok(DeliveryRoute::Waiting);
    }
    if app.get_webview_window(pet::WINDOW).is_none() {
        return Err("pet window is not available".into());
    }
    app.emit_to(pet::WINDOW, PET_NOTIFICATION_EVENT, payload)
        .map_err(|error| error.to_string())?;
    Ok(DeliveryRoute::Desktop)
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

#[cfg(test)]
mod tests {
    use super::{PetNotificationPayload, PetNotificationTone};
    use serde_json::{json, to_value};

    #[test]
    fn pet_notification_event_distinguishes_countdown_completion_from_matching_text() {
        let text = "1 分钟倒计时结束啦".to_string();
        let countdown = PetNotificationPayload::countdown_finished(42, "Deskmon", text.clone());
        let ordinary = PetNotificationPayload::ordinary(
            Some("Deskmon".into()),
            text,
            PetNotificationTone::Normal,
        );

        assert_eq!(
            to_value(countdown).unwrap(),
            json!({
                "title": "Deskmon",
                "text": "1 分钟倒计时结束啦",
                "tone": "normal",
                "source": "countdownFinished",
                "countdownId": 42,
            })
        );
        assert_eq!(
            to_value(ordinary).unwrap(),
            json!({
                "title": "Deskmon",
                "text": "1 分钟倒计时结束啦",
                "tone": "normal",
            })
        );
    }
}
