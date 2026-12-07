use super::{runtime::Status, CollectionRoot, Preferences, Runtime, Snapshot};
use crate::{
    assistant::desktop::{require_window, with_state, WINDOW},
    platform::{
        dialogs::{confirm_dialog, pick_folder},
        on_main_thread,
    },
    settings::{window::WINDOW as SETTINGS_WINDOW, PreferencesState},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

const STATE_EVENT: &str = "deskmon-document-collection-state";

fn preferences(app: &AppHandle) -> Result<Preferences, String> {
    app.state::<PreferencesState>()
        .read_assistant(|assistant| assistant.document_collection.clone())
}

pub(in crate::assistant) fn enabled_by_default(app: &AppHandle) -> Result<bool, String> {
    Ok(preferences(app)?.enabled_by_default)
}

pub(crate) fn initialize(app: &AppHandle) -> Result<(), String> {
    reconfigure(app, preferences(app)?)
}

fn reconfigure(app: &AppHandle, preferences: Preferences) -> Result<(), String> {
    let refresh = app.state::<Runtime>().reconfigure(preferences)?;
    let _ = app.emit(STATE_EVENT, ());
    if let Some(refresh) = refresh {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let result = app
                .path()
                .app_data_dir()
                .map_err(|_| "无法打开 Deskmon 的应用数据目录".to_owned())
                .and_then(|data| Snapshot::build(refresh.root, &data, &refresh.cancel));
            let runtime = app.state::<Runtime>();
            if runtime.publish(refresh.generation, result).unwrap_or(false) {
                let _ = app.emit(STATE_EVENT, ());
            }
        });
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn document_collection_status(window: WebviewWindow) -> Result<Status, String> {
    if !matches!(window.label(), WINDOW | SETTINGS_WINDOW) {
        return Err("此窗口无法读取资料集状态".into());
    }
    window.state::<Runtime>().status()
}

#[tauri::command]
pub(crate) async fn document_collection_choose_directory(
    window: WebviewWindow,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    if !confirm_dialog(
        app.clone(),
        "选择资料集目录",
        "Deskmon 可在本机后台读取所选目录及其子目录。对话启用资料集时，回答所需的原文片段会交给当前配置的模型服务。",
        "继续选择",
    )
    .await?
    {
        return Ok(());
    }
    let picker_app = app.clone();
    let root = tauri::async_runtime::spawn_blocking(move || {
        pick_folder(&picker_app, "选择资料集目录")?
            .map(|path| {
                CollectionRoot::select(&path)
                    .map_err(|error| format!("无法选用此资料集目录：{error}"))
            })
            .transpose()
    })
    .await
    .map_err(|_| "无法选择资料集目录")??;
    if let Some(root) = root {
        set_root(app, Some(root)).await?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn document_collection_remove_directory(
    window: WebviewWindow,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    set_root(window.app_handle().clone(), None).await
}

async fn set_root(app: AppHandle, root: Option<CollectionRoot>) -> Result<(), String> {
    on_main_thread(app, move |app| {
        let preferences = app
            .state::<PreferencesState>()
            .update_assistant(&app, |settings| {
                settings.document_collection.root = root;
                Ok(settings.document_collection.clone())
            })?;
        reconfigure(&app, preferences)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn document_collection_set_default(
    window: WebviewWindow,
    enabled: bool,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    on_main_thread(window.app_handle().clone(), move |app| {
        app.state::<PreferencesState>()
            .update_assistant(&app, |settings| {
                settings.document_collection.enabled_by_default = enabled;
                Ok(())
            })?;
        app.state::<Runtime>().set_default(enabled)?;
        let _ = app.emit(STATE_EVENT, ());
        Ok(())
    })
    .await?
}

#[tauri::command]
pub(crate) async fn document_collection_open_citation(
    window: WebviewWindow,
    reply_id: u64,
    citation_id: usize,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    let citation = with_state(&app, |state| state.document_citation(reply_id, citation_id))??;
    tauri::async_runtime::spawn_blocking(move || {
        let path = citation.open_path()?;
        app.opener()
            .open_path(path.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|_| "原文件当前无法打开，仍可查看回答使用的原文".to_owned())
    })
    .await
    .map_err(|_| "暂时无法打开文件")?
}
