use super::{
    evolution::{Action, ReviewDetails, Store},
    inspect_directory, SkillEntry, SkillRegistry,
};
use crate::{
    assistant::desktop::{require_active_conversation_window, require_window, WINDOW},
    platform::dialogs::pick_folder,
    settings::PreferencesState,
};
use std::{path::Path, process::Command};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const SKILLS_EVENT: &str = "deskmon-assistant-skills";

pub(crate) fn initialize(app: &AppHandle) {
    app.manage(Store::open(
        app.path()
            .app_data_dir()
            .ok()
            .map(|root| root.join("skill-evolution")),
    ));
    if let Ok(registry) = registry(app) {
        if let Err(error) = app.state::<Store>().resume_pending(&registry) {
            eprintln!("Skill 发布恢复：{error}");
        }
    }
}

pub(super) fn notify_changed(app: &AppHandle) {
    let _ = app.emit(SKILLS_EVENT, ());
}

pub(super) fn register_generated(app: &AppHandle, path: &Path) -> Result<String, String> {
    let import = SkillRegistry::inspect_import(path)?;
    let mut id = String::new();
    app.state::<PreferencesState>()
        .update_assistant(app, |settings| {
            id = settings.skills.register(import);
            Ok(())
        })?;
    Ok(id)
}

fn list(app: &AppHandle) -> Result<Vec<SkillEntry>, String> {
    let store = app.state::<Store>();
    let mut entries = registry(app)?.list();
    for entry in &mut entries {
        entry.evolution = store.summary(&entry.id);
    }
    Ok(entries)
}

pub(in crate::assistant) fn registry(app: &AppHandle) -> Result<SkillRegistry, String> {
    app.state::<PreferencesState>()
        .read_assistant(|settings| settings.skills.clone())
        .map_err(|_| "无法读取 Skill 设置".into())
}

#[tauri::command]
pub(crate) async fn assistant_list_skills(
    window: WebviewWindow,
    include_evolution: Option<bool>,
) -> Result<Vec<SkillEntry>, String> {
    let include_evolution = include_evolution.unwrap_or_default();
    if include_evolution {
        require_window(&window, WINDOW)?;
    } else if window.label() != WINDOW {
        require_active_conversation_window(&window)?;
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if include_evolution {
            list(&app)
        } else {
            Ok(registry(&app)?.list())
        }
    })
    .await
    .map_err(|_| "暂时无法读取 Skill 列表".to_owned())?
}

#[tauri::command]
pub(crate) async fn assistant_import_skill(
    window: WebviewWindow,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = pick_folder(&app, "选择包含 SKILL.md 的文件夹")? else {
            return list(&app);
        };
        let path = SkillRegistry::inspect_import(&path)?;
        update(&app, move |skills| {
            skills.register(path);
            Ok(())
        })
    })
    .await
    .map_err(|_| "暂时无法导入 Skill")?
}

#[tauri::command]
pub(crate) async fn assistant_skill_review(
    window: WebviewWindow,
    id: String,
    version: String,
) -> Result<ReviewDetails, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        registry(&app)?.find(&id)?;
        app.state::<Store>().review(&id, &version)
    })
    .await
    .map_err(|_| "暂时无法读取 Skill 改动".to_owned())?
}

#[tauri::command]
pub(crate) async fn assistant_update_skill_version(
    window: WebviewWindow,
    id: String,
    action: Action,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let registry = registry(&app)?;
        let entry = registry.find(&id)?;
        app.state::<Store>().action(&id, &entry.path, action)?;
        notify_changed(&app);
        list(&app)
    })
    .await
    .map_err(|_| "暂时无法更新 Skill 版本".to_owned())?
}

#[tauri::command]
pub(crate) async fn assistant_set_skill_enabled(
    window: WebviewWindow,
    id: String,
    enabled: bool,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        update(&app, |skills| skills.set_enabled(&id, enabled))
    })
    .await
    .map_err(|_| "暂时无法更新 Skill")?
}

#[tauri::command]
pub(crate) async fn assistant_remove_skill(
    window: WebviewWindow,
    id: String,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = update(&app, |skills| skills.remove(&id))?;
        if let Err(error) = app.state::<Store>().forget_registration(&id) {
            eprintln!("Skill 移除后的优化记录处理：{error}");
        }
        Ok(result)
    })
    .await
    .map_err(|_| "暂时无法移除 Skill")?
}

#[tauri::command]
pub(crate) async fn assistant_open_skill_folder(
    window: WebviewWindow,
    id: String,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let entries = registry(window.app_handle())?;
    tauri::async_runtime::spawn_blocking(move || {
        let path = &entries.find(&id)?.path;
        inspect_directory(path)?;
        let opened = Command::new("/usr/bin/open")
            .arg(path)
            .status()
            .map_err(|_| "无法在 Finder 中打开 Skill 文件夹")?;
        if !opened.success() {
            return Err("无法在 Finder 中打开 Skill 文件夹".into());
        }
        Ok(())
    })
    .await
    .map_err(|_| "暂时无法打开 Skill 文件夹")?
}

fn update(
    app: &AppHandle,
    operation: impl FnOnce(&mut SkillRegistry) -> Result<(), String>,
) -> Result<Vec<SkillEntry>, String> {
    app.state::<PreferencesState>()
        .update_assistant(app, |settings| operation(&mut settings.skills))?;
    notify_changed(app);
    list(app)
}
