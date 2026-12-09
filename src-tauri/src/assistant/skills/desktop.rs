use super::{inspect_directory, SkillEntry, SkillRegistry};
use crate::{
    assistant::desktop::{require_active_conversation_window, require_window, WINDOW},
    platform::dialogs::pick_folder,
    settings::{window::WINDOW as SETTINGS_WINDOW, PreferencesState},
};
use std::process::Command;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const SKILLS_EVENT: &str = "deskmon-assistant-skills";

pub(in crate::assistant) fn registry(app: &AppHandle) -> Result<SkillRegistry, String> {
    app.state::<PreferencesState>()
        .read_assistant(|settings| settings.skills.clone())
        .map_err(|_| "无法读取 Skill 设置".into())
}

#[tauri::command]
pub(crate) async fn assistant_list_skills(
    window: WebviewWindow,
) -> Result<Vec<SkillEntry>, String> {
    if !matches!(window.label(), SETTINGS_WINDOW | WINDOW) {
        require_active_conversation_window(&window)?;
    }
    let entries = registry(window.app_handle())?;
    tauri::async_runtime::spawn_blocking(move || entries.list())
        .await
        .map_err(|_| "暂时无法读取 Skill 列表".into())
}

#[tauri::command]
pub(crate) async fn assistant_import_skill(
    window: WebviewWindow,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = pick_folder(&app, "选择包含 SKILL.md 的文件夹")? else {
            return Ok(registry(&app)?.list());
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
pub(crate) async fn assistant_set_skill_enabled(
    window: WebviewWindow,
    id: String,
    enabled: bool,
) -> Result<Vec<SkillEntry>, String> {
    require_window(&window, SETTINGS_WINDOW)?;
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
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || update(&app, |skills| skills.remove(&id)))
        .await
        .map_err(|_| "暂时无法移除 Skill")?
}

#[tauri::command]
pub(crate) async fn assistant_open_skill_folder(
    window: WebviewWindow,
    id: String,
) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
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
    let _ = app.emit(SKILLS_EVENT, ());
    Ok(registry(app)?.list())
}
