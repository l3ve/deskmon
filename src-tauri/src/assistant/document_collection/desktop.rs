use super::{
    runtime::{ChatState, Status},
    CollectionRoot, Preferences, Runtime,
};
use crate::{
    assistant::desktop::{require_window, with_state, WINDOW},
    platform::{
        dialogs::{confirm_dialog, pick_folder},
        on_main_thread,
    },
    settings::{window::WINDOW as SETTINGS_WINDOW, PreferencesState},
};
use std::thread;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_opener::OpenerExt;

const STATE_EVENT: &str = "deskmon-document-collection-state";

fn preferences(app: &AppHandle) -> Result<Preferences, String> {
    app.state::<PreferencesState>()
        .read_assistant(|assistant| assistant.document_collection.clone())
}

pub(in crate::assistant) fn enabled_by_default(app: &AppHandle) -> Result<bool, String> {
    Ok(preferences(app)?.enabled_by_default())
}

pub(crate) fn initialize(app: &AppHandle) -> Result<(), String> {
    let model_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let data = model_app
            .path()
            .app_data_dir()
            .map_err(|_| "无法打开 Deskmon 的模型数据目录".to_owned());
        model_app
            .state::<Runtime>()
            .semantic_model()
            .restore(data.as_deref().map_err(Clone::clone));
        semantic_model_changed(&model_app);
    });
    reconfigure(app, preferences(app)?, true)
}

fn semantic_model_changed(app: &AppHandle) {
    let _ = app.emit(STATE_EVENT, ());
    let _ = schedule_semantic(app, false);
}

fn schedule_semantic(app: &AppHandle, retry: bool) -> Result<(), String> {
    let notifier = app.clone();
    app.state::<Runtime>().schedule_semantic(retry, move || {
        let _ = notifier.emit(STATE_EVENT, ());
    })
}

fn reconfigure(
    app: &AppHandle,
    preferences: Preferences,
    restore_cache: bool,
) -> Result<(), String> {
    let refresh = app
        .state::<Runtime>()
        .reconfigure(preferences, restore_cache)?;
    let _ = app.emit(STATE_EVENT, ());
    if let Some(refresh) = refresh {
        let worker_app = app.clone();
        let worker_refresh = refresh.clone();
        if let Err(error) = thread::Builder::new()
            .name("deskmon-document-collection".into())
            .spawn(move || {
                let runtime = worker_app.state::<Runtime>();
                match worker_app.path().app_data_dir() {
                    Ok(data) => {
                        let notifier = worker_app.clone();
                        runtime.watch(worker_refresh, &data, move || {
                            let _ = notifier.emit(STATE_EVENT, ());
                        });
                    }
                    Err(_) => {
                        if runtime.fail(
                            &worker_refresh,
                            "无法打开 Deskmon 的应用数据目录".into(),
                            false,
                        ) {
                            let _ = worker_app.emit(STATE_EVENT, ());
                        }
                    }
                }
            })
        {
            if app
                .state::<Runtime>()
                .fail(&refresh, format!("无法启动资料集更新：{error}"), false)
            {
                let _ = app.emit(STATE_EVENT, ());
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn document_collection_status(window: WebviewWindow) -> Result<Status, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    window.state::<Runtime>().status()
}

#[tauri::command]
pub(crate) fn document_collection_download_model(window: WebviewWindow) -> Result<(), String> {
    start_model_download(window, false)
}

#[tauri::command]
pub(crate) fn document_collection_update_model(window: WebviewWindow) -> Result<(), String> {
    start_model_download(window, true)
}

fn start_model_download(window: WebviewWindow, upgrade: bool) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    let data = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法打开 Deskmon 的模型数据目录")?;
    let runtime = app.state::<Runtime>();
    let model = runtime.semantic_model();
    let download = if upgrade {
        model.begin_update()?
    } else {
        model.begin_download()?
    };
    if let Some(download) = download {
        semantic_model_changed(&app);
        tauri::async_runtime::spawn(async move {
            download
                .install(&data, || semantic_model_changed(&app))
                .await;
        });
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn document_collection_chat_state(window: WebviewWindow) -> Result<ChatState, String> {
    require_window(&window, WINDOW)?;
    window.state::<Runtime>().chat_state()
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
        reconfigure(&app, preferences, false)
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
pub(crate) fn document_collection_retry_semantic_index(
    window: WebviewWindow,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    schedule_semantic(window.app_handle(), true)
}

#[tauri::command]
pub(crate) async fn document_collection_set_semantic_enabled(
    window: WebviewWindow,
    enabled: bool,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    on_main_thread(window.app_handle().clone(), move |app| {
        app.state::<PreferencesState>()
            .update_assistant(&app, |settings| {
                settings.document_collection.set_semantic_enabled(enabled);
                Ok(())
            })?;
        app.state::<Runtime>().set_semantic_enabled(enabled)?;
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
