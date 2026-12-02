use super::{
    permissions::{ApprovalDecision, PermissionRequest},
    session::{validate_message, KeyStatus, PermissionSnapshot, Session, Snapshot},
    tools,
    trace::TraceStatus,
    turn::{self, TurnContext},
};
use crate::{
    model::{ChatClient, Provider, ToolCall},
    platform::{dialogs::pick_folder, show_window_in_front},
    settings::{
        model_preferences,
        window::{open_settings_window_at, WINDOW as SETTINGS_WINDOW},
        PreferencesState,
    },
};
use std::{path::PathBuf, sync::Mutex};
use tauri::{
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent,
};
use tokio_util::sync::CancellationToken;

const WINDOW: &str = "assistant";
const STATE_EVENT: &str = "deskmon-assistant-state";

#[derive(Default)]
pub(crate) struct Assistant {
    state: Mutex<Session>,
    key_access: Mutex<()>,
    trace_access: Mutex<()>,
}

pub(crate) fn open_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        return show_window_in_front(&window);
    }
    let window =
        WebviewWindowBuilder::new(&app, WINDOW, WebviewUrl::App("index.html#assistant".into()))
            .title("AI 对话")
            .inner_size(820.0, 700.0)
            .min_inner_size(560.0, 480.0)
            .center()
            .resizable(true)
            .build()
            .map_err(|err| err.to_string())?;
    show_window_in_front(&window)
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == WINDOW {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = window.hide();
        }
    }
}

pub(crate) fn tool_permissions_changed(app: &AppHandle) -> Result<(), String> {
    update(app, Session::permissions_changed)
}

fn require_permission_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != WINDOW && window.label() != SETTINGS_WINDOW {
        return Err("此窗口无法管理文件授权".into());
    }
    Ok(())
}
#[tauri::command]
pub(crate) fn assistant_session_permissions(
    window: WebviewWindow,
) -> Result<PermissionSnapshot, String> {
    require_permission_window(&window)?;
    with_state(window.app_handle(), |state| state.permission_snapshot())
}
#[tauri::command]
pub(crate) fn assistant_revoke_permissions(
    window: WebviewWindow,
    grant_id: Option<u64>,
) -> Result<(), String> {
    require_permission_window(&window)?;
    update(window.app_handle(), |state| {
        state.revoke_permissions(grant_id)
    })
}
#[tauri::command]
pub(crate) async fn assistant_choose_permission_directory(
    window: WebviewWindow,
) -> Result<Option<PathBuf>, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || pick_folder(&app, "选择文件工具授权目录"))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn assistant_resolve_approval(
    window: WebviewWindow,
    approval_id: u64,
    decision: ApprovalDecision,
    directory: Option<PathBuf>,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    update(window.app_handle(), |state| {
        state.resolve_approval(approval_id, decision, directory.as_deref())
    })
}

fn require_window(window: &WebviewWindow, label: &str) -> Result<(), String> {
    if window.label() != label {
        return Err("此窗口无法调用该功能".into());
    }
    Ok(())
}

fn with_state<T>(app: &AppHandle, f: impl FnOnce(&Session) -> T) -> Result<T, String> {
    let shared = app.state::<Assistant>();
    let state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
    Ok(f(&state))
}

fn update<T>(
    app: &AppHandle,
    f: impl FnOnce(&mut Session) -> Result<T, String>,
) -> Result<T, String> {
    let (result, snapshot, grants_changed) = {
        let shared = app.state::<Assistant>();
        let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
        state.update(f)?
    };
    if let Some(permissions) = grants_changed {
        let _ = app.emit_to(
            SETTINGS_WINDOW,
            "deskmon-assistant-permissions",
            permissions,
        );
    }
    let _ = app.emit_to(WINDOW, STATE_EVENT, snapshot);
    Ok(result)
}

fn set_key_status(app: &AppHandle, status: KeyStatus) -> Result<(), String> {
    if !with_state(app, |state| state.key_status() == Some(&status))? {
        update(app, |state| {
            state.set_key_status(status);
            Ok(())
        })?;
    }
    Ok(())
}

fn with_key_access<T>(app: &AppHandle, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let shared = app.state::<Assistant>();
    let _guard = shared.key_access.lock().map_err(|_| "暂时无法访问钥匙串")?;
    f()
}

pub(crate) fn configure_trace(app: &AppHandle, enabled: bool) {
    let directory = app
        .path()
        .app_log_dir()
        .ok()
        .map(|path| path.join("assistant"));
    let _ = with_state(app, |state| state.trace().configure(directory, enabled));
}

#[tauri::command]
pub(crate) fn assistant_log_status(window: WebviewWindow) -> Result<TraceStatus, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    with_state(window.app_handle(), |state| state.trace().status())
}

#[tauri::command]
pub(crate) async fn assistant_set_log_enabled(
    window: WebviewWindow,
    enabled: bool,
) -> Result<TraceStatus, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    let trace = with_state(&app, |state| state.trace().clone())?;
    tauri::async_runtime::spawn_blocking(move || {
        let assistant = app.state::<Assistant>();
        let _guard = assistant
            .trace_access
            .lock()
            .map_err(|_| "暂时无法更新 AI 对话日志设置")?;
        if enabled {
            trace.prepare_directory()?;
        }
        app.state::<PreferencesState>()
            .update_assistant(&app, |settings| {
                settings.trace_enabled = enabled;
                Ok(())
            })
            .map_err(|_| "无法保存 AI 对话日志设置")?;
        trace.set_enabled(enabled);
        Ok(trace.status())
    })
    .await
    .map_err(|_| "暂时无法更新 AI 对话日志设置")?
}

#[tauri::command]
pub(crate) async fn assistant_open_log_directory(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let trace = with_state(window.app_handle(), |state| state.trace().clone())?;
    tauri::async_runtime::spawn_blocking(move || {
        let directory = trace.prepare_directory()?;
        let opened = std::process::Command::new("/usr/bin/open")
            .arg(directory)
            .status()
            .map_err(|_| "无法打开日志目录")?;
        if !opened.success() {
            return Err("无法打开日志目录".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "暂时无法打开日志目录")?
}

#[tauri::command]
pub(crate) async fn assistant_key_status(window: WebviewWindow) -> Result<KeyStatus, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            let provider = model_preferences(&app)?.provider()?;
            let status = KeyStatus::new(provider.name().into(), provider.key()?.is_some());
            set_key_status(&app, status.clone())?;
            Ok(status)
        })
    })
    .await
    .map_err(|_| "暂时无法读取钥匙串")?
}

#[tauri::command]
pub(crate) async fn assistant_save_key(window: WebviewWindow, key: String) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            let provider = model_preferences(&app)?.provider()?;
            provider.save_key(&key)?;
            set_key_status(&app, KeyStatus::new(provider.name().into(), true))
        })
    })
    .await
    .map_err(|_| "暂时无法保存 API Key")?
}

#[tauri::command]
pub(crate) async fn assistant_clear_key(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            let provider = model_preferences(&app)?.provider()?;
            provider.clear_key()?;
            update(&app, |state| {
                state.set_key_status(KeyStatus::new(provider.name().into(), false));
                state.cancel_reply();
                Ok(())
            })
        })
    })
    .await
    .map_err(|_| "暂时无法清除 API Key")?
}

#[tauri::command]
pub(crate) async fn assistant_snapshot(window: WebviewWindow) -> Result<Snapshot, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    if with_state(&app, |state| state.key_status().is_none())? {
        let provider = model_preferences(&app)?.provider()?;
        let provider_name = provider.name().to_owned();
        let access_app = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            with_key_access(&access_app, || {
                let configured = provider.key()?.is_some();
                set_key_status(
                    &access_app,
                    KeyStatus::new(provider.name().into(), configured),
                )
            })
        })
        .await;
        let mut snapshot = with_state(&app, Session::snapshot)?;
        snapshot.provider_name.get_or_insert(provider_name);
        return Ok(snapshot);
    }
    with_state(&app, Session::snapshot)
}

#[tauri::command]
pub(crate) fn assistant_open_settings(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    open_settings_window_at(app.clone(), "index.html#settings?assistant")?;
    let _ = app.emit_to(SETTINGS_WINDOW, "deskmon-settings-open-assistant", ());
    Ok(())
}

#[tauri::command]
pub(crate) fn assistant_reset(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    update(window.app_handle(), |state| {
        state.reset_chat();
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn assistant_stop_reply(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    update(window.app_handle(), |state| {
        state.cancel_reply();
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn assistant_send(window: WebviewWindow, text: String) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let text = validate_message(&text)?;
    let app = window.app_handle().clone();
    let system_prompt = app
        .state::<PreferencesState>()
        .read_assistant(|settings| settings.system_prompt.clone())
        .map_err(|_| "无法读取 AI 对话设置")?;
    let context = update(&app, |state| state.begin_reply(text.into(), system_prompt))?;
    tauri::async_runtime::spawn(run_reply(app, context));
    Ok(())
}

async fn run_reply(app: AppHandle, context: TurnContext) {
    let id = context.id;
    let app = &app;
    let result = turn::run(
        context,
        connect_model(app),
        |text| {
            let _ = update(app, |state| state.append_reply(id, text));
        },
        |call, cancel| async move { execute_tool(app, id, &call, &cancel).await },
    )
    .await;
    let _ = update(app, |state| state.finish_reply(id, result));
}

async fn connect_model(app: &AppHandle) -> Result<(ChatClient, String), String> {
    let client = model_preferences(app)?.chat_model()?;
    let key = read_required_key(app, client.provider()).await?;
    Ok((client, key))
}

async fn read_required_key(app: &AppHandle, provider: &Provider) -> Result<String, String> {
    let key_app = app.clone();
    let provider = provider.clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&key_app, || {
            let key = provider.key()?;
            set_key_status(
                &key_app,
                KeyStatus::new(provider.name().into(), key.is_some()),
            )?;
            key.ok_or_else(|| provider.missing_key_message())
        })
    })
    .await
    .map_err(|_| "暂时无法读取钥匙串".to_string())?
}

async fn execute_tool(
    app: &AppHandle,
    turn: u64,
    call: &ToolCall,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let result = tools::execute_call(
        call,
        cancel,
        |invocation, preview| {
            update(app, |state| {
                state.register_approval_preview(turn, invocation, preview)
            })
        },
        |request: PermissionRequest| async move {
            app.state::<PreferencesState>()
                .read_assistant(|settings| {
                    update(app, |state| {
                        state.authorize_tool(turn, request, &settings.tool_permissions)
                    })
                })
                .map_err(|_| "无法读取工具权限")?
        },
    )
    .await;
    let _ = update(app, |state| {
        state.remove_approval_preview(turn, &call.id);
        Ok(())
    });
    result
}
