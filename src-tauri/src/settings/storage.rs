use super::{LegacyFocusTimerPreferences, Settings};
use crate::{
    countdown::{CountdownPreferences, MINUTES_RANGE},
    platform::atomic_file::{self, Access},
};
use std::{fs, io::Write, path::PathBuf};
use tauri::{AppHandle, Manager};

const SETTINGS_FILE: &str = "settings.json";

pub(super) fn load(app: &AppHandle) -> Settings {
    let Ok(path) = settings_path(app) else {
        return Settings::default();
    };
    let mut settings: Settings = fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    if let Some(legacy) = settings.legacy_focus_timer.take() {
        settings.countdown = migrate_legacy_countdown(legacy);
    }
    settings.countdown = settings.countdown.validated().unwrap_or_default();
    settings.screenshot = settings.screenshot.normalized();
    settings
}

pub(super) fn save(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    let path = settings_path(app)?;
    let json = serde_json::to_string_pretty(settings).map_err(|err| err.to_string())?;
    atomic_file::replace(&path, Access::Standard, |file| {
        file.write_all(json.as_bytes())
    })
    .map_err(|err| err.to_string())
}

pub(super) fn migrate_legacy_countdown(
    legacy: LegacyFocusTimerPreferences,
) -> CountdownPreferences {
    let mut valid = legacy
        .focus_minutes
        .into_iter()
        .filter(|minutes| MINUTES_RANGE.contains(*minutes))
        .collect::<Vec<_>>();
    valid.sort_unstable();
    let minutes = valid
        .get(valid.len().saturating_sub(1) / 2)
        .copied()
        .unwrap_or_else(|| CountdownPreferences::default().minutes);
    CountdownPreferences { minutes }
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|err| err.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir.join(SETTINGS_FILE))
}
