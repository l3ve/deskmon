mod storage;
pub(crate) mod window;

use crate::{
    assistant::{AssistantPreferences, ToolPermissionsPatch},
    countdown::CountdownPreferences,
    model::ModelPreferences,
    pet::{
        geometry::{Point, Rect},
        ActivityLevel, PetPreferences, PetSize,
    },
    screenshot::ScreenshotPreferences,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub(crate) struct PreferencesState(Mutex<Settings>);

impl PreferencesState {
    pub(crate) fn load(app: &AppHandle) -> Self {
        Self(Mutex::new(storage::load(app)))
    }

    pub(crate) fn read<T>(&self, read: impl FnOnce(&Settings) -> T) -> Result<T, String> {
        let current = self.0.lock().map_err(|_| "settings lock poisoned")?;
        Ok(read(&current))
    }

    pub(crate) fn update<T>(
        &self,
        app: &AppHandle,
        update: impl FnOnce(&mut Settings) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut current = self.0.lock().map_err(|_| "settings lock poisoned")?;
        let mut candidate = current.clone();
        let result = update(&mut candidate)?;
        storage::save(app, &candidate)?;
        *current = candidate;
        Ok(result)
    }

    pub(crate) fn read_pet<T>(&self, read: impl FnOnce(&PetPreferences) -> T) -> Result<T, String> {
        self.read(|current| read(&current.pet))
    }

    pub(crate) fn update_pet<T>(
        &self,
        app: &AppHandle,
        update: impl FnOnce(&mut PetPreferences) -> Result<T, String>,
    ) -> Result<T, String> {
        self.update(app, |candidate| update(&mut candidate.pet))
    }

    pub(crate) fn read_assistant<T>(
        &self,
        read: impl FnOnce(&AssistantPreferences) -> T,
    ) -> Result<T, String> {
        self.read(|current| read(&current.assistant))
    }

    pub(crate) fn update_assistant<T>(
        &self,
        app: &AppHandle,
        update: impl FnOnce(&mut AssistantPreferences) -> Result<T, String>,
    ) -> Result<T, String> {
        self.update(app, |candidate| update(&mut candidate.assistant))
    }

    pub(crate) fn screenshot(&self) -> Result<ScreenshotPreferences, String> {
        self.read(|current| current.screenshot.clone())
    }

    pub(crate) fn update_screenshot<T>(
        &self,
        app: &AppHandle,
        update: impl FnOnce(&mut ScreenshotPreferences) -> Result<T, String>,
    ) -> Result<T, String> {
        self.update(app, |candidate| update(&mut candidate.screenshot))
    }

    // The pet can move every animation frame. Its last position is kept in memory
    // between the pet module's explicitly scheduled saves.
    pub(crate) fn track_pet_position(&self, position: Point) -> Result<(), String> {
        let mut current = self.0.lock().map_err(|_| "settings lock poisoned")?;
        current.pet.last_position = Some(position);
        Ok(())
    }

    pub(crate) fn persist_tracked_position(&self, app: &AppHandle) -> Result<(), String> {
        self.read(|settings| storage::save(app, settings))?
    }
}

pub(crate) fn model_preferences(app: &AppHandle) -> Result<ModelPreferences, String> {
    app.state::<PreferencesState>()
        .read(|settings| settings.model.clone())
        .map_err(|_| "无法读取模型服务设置".into())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyFocusTimerPreferences {
    #[serde(default)]
    focus_minutes: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Settings {
    #[serde(flatten)]
    pub(crate) pet: PetPreferences,
    #[serde(default)]
    pub(crate) countdown: CountdownPreferences,
    #[serde(default, rename = "focusTimer", skip_serializing)]
    legacy_focus_timer: Option<LegacyFocusTimerPreferences>,
    #[serde(default)]
    pub(crate) screenshot: ScreenshotPreferences,
    #[serde(default)]
    pub(crate) model: ModelPreferences,
    #[serde(flatten)]
    pub(crate) assistant: AssistantPreferences,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            pet: PetPreferences::default(),
            countdown: CountdownPreferences::default(),
            legacy_focus_timer: None,
            screenshot: ScreenshotPreferences::default(),
            model: ModelPreferences::default(),
            assistant: AssistantPreferences::default(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UserPreferencesPatch {
    #[serde(default, deserialize_with = "nullable_patch")]
    pub(crate) assistant_system_prompt: Option<Option<String>>,
    pub(crate) assistant_tool_permissions: Option<ToolPermissionsPatch>,
    pub(crate) pet_size: Option<PetSize>,
    pub(crate) activity_level: Option<ActivityLevel>,
    pub(crate) always_on_top: Option<bool>,
    pub(crate) countdown: Option<CountdownPreferences>,
    pub(crate) screenshot: Option<ScreenshotPreferencesPatch>,
    #[serde(default, deserialize_with = "nullable_patch")]
    pub(crate) custom_activity_area: Option<Option<Rect>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScreenshotPreferencesPatch {
    #[serde(default, deserialize_with = "nullable_patch")]
    pub(crate) save_directory: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable_patch")]
    pub(crate) shortcut: Option<Option<String>>,
}

fn nullable_patch<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

pub(crate) fn apply_preferences_patch(
    updated: &mut Settings,
    patch: UserPreferencesPatch,
) -> Result<(), String> {
    if let Some(patch) = patch.assistant_tool_permissions {
        patch.apply(&mut updated.assistant.tool_permissions)?;
    }
    if let Some(value) = patch.assistant_system_prompt {
        updated.assistant.set_system_prompt(value);
    }
    if let Some(value) = patch.pet_size {
        updated.pet.pet_size = value;
    }
    if let Some(value) = patch.activity_level {
        updated.pet.activity_level = value;
    }
    if let Some(value) = patch.always_on_top {
        updated.pet.always_on_top = value;
    }
    if let Some(value) = patch.countdown {
        updated.countdown = value.validated()?;
    }
    if let Some(value) = patch.custom_activity_area {
        updated.pet.custom_activity_area = value;
    }
    if let Some(screenshot) = patch.screenshot {
        if let Some(value) = screenshot.save_directory {
            updated.screenshot.save_directory = value;
        }
        if let Some(value) = screenshot.shortcut {
            updated.screenshot.shortcut = value;
        }
        updated.screenshot = std::mem::take(&mut updated.screenshot).normalized();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::storage::migrate_legacy_countdown;
    use super::*;
    use crate::{
        assistant::DEFAULT_SYSTEM_PROMPT,
        platform::atomic_file::{self, Access},
    };
    use std::{fs, path::PathBuf};

    fn apply_preferences_patch(
        current: &Settings,
        patch: UserPreferencesPatch,
    ) -> Result<Settings, String> {
        let mut updated = current.clone();
        super::apply_preferences_patch(&mut updated, patch)?;
        Ok(updated)
    }

    #[test]
    fn file_permission_levels_persist_partial_changes_and_normalize_directory_paths() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("child");
        std::fs::create_dir(&path).unwrap();
        let patch = serde_json::from_value(serde_json::json!({"assistantToolPermissions":{
            "directories":[{"path":path.join(".."),"level":2}]
        }}))
        .unwrap();
        let current = apply_preferences_patch(&Settings::default(), patch).unwrap();
        let patch = serde_json::from_value(
            serde_json::json!({"assistantToolPermissions":{"defaultLevel":1}}),
        )
        .unwrap();
        let saved = apply_preferences_patch(&current, patch).unwrap();
        let stored: Settings =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        let value = serde_json::to_value(stored.assistant.tool_permissions).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"defaultLevel":1,"directories":[{"path":directory.path().canonicalize().unwrap(),"level":2}]})
        );
    }
    #[test]
    fn file_permission_patch_rejects_missing_relative_and_duplicate_directories() {
        let dir = tempfile::tempdir().unwrap();
        for paths in [
            vec![PathBuf::from("relative")],
            vec![dir.path().join("missing")],
            vec![dir.path().to_owned(), dir.path().join(".")],
        ] {
            let patch=serde_json::from_value(serde_json::json!({"assistantToolPermissions":{"directories":paths.iter().map(|path|serde_json::json!({"path":path,"level":1})).collect::<Vec<_>>()}})).unwrap();
            assert!(apply_preferences_patch(&Settings::default(), patch).is_err());
        }
    }
    #[cfg(unix)]
    #[test]
    fn saving_other_rules_never_retargets_existing_authorized_directories() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let trusted = base.join("trusted");
        let outside = base.join("outside");
        let extra = base.join("extra");
        for path in [&trusted, &outside, &extra] {
            std::fs::create_dir(path).unwrap();
        }
        let patch=serde_json::from_value(serde_json::json!({"assistantToolPermissions":{"directories":[{"path":trusted,"level":2}]}})).unwrap();
        let current = apply_preferences_patch(&Settings::default(), patch).unwrap();
        std::fs::rename(&trusted, base.join("moved")).unwrap();
        symlink(&outside, &trusted).unwrap();
        let patch=serde_json::from_value(serde_json::json!({"assistantToolPermissions":{"directories":[{"path":trusted,"level":1},{"path":extra,"level":2}]}})).unwrap();
        let saved = apply_preferences_patch(&current, patch).unwrap();
        assert_eq!(
            saved.assistant.tool_permissions.directories[0].path,
            trusted
        );
        assert_ne!(
            saved.assistant.tool_permissions.directories[0].path,
            outside
        );
    }
    #[test]
    fn removing_one_missing_directory_is_not_blocked_by_another_missing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let a = base.join("a");
        let b = base.join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let patch=serde_json::from_value(serde_json::json!({"assistantToolPermissions":{"directories":[{"path":a,"level":1},{"path":b,"level":2}]}})).unwrap();
        let current = apply_preferences_patch(&Settings::default(), patch).unwrap();
        std::fs::remove_dir(&a).unwrap();
        std::fs::remove_dir(&b).unwrap();
        let patch = serde_json::from_value(
            serde_json::json!({"assistantToolPermissions":{"directories":[{"path":b,"level":2}]}}),
        )
        .unwrap();
        assert!(apply_preferences_patch(&current, patch).is_ok());
    }
    #[test]
    fn full_access_is_persisted_only_after_explicit_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let patch = serde_json::from_value(serde_json::json!({
            "assistantToolPermissions": {
                "defaultLevel": 3,
                "directories": [{"path": path, "level": 1}]
            }
        }))
        .unwrap();
        let saved = apply_preferences_patch(&Settings::default(), patch).unwrap();
        let wire = serde_json::to_value(saved).unwrap();
        assert_eq!(
            wire["assistantToolPermissions"]["fullAccessConfirmed"],
            true
        );

        let loaded: Settings = serde_json::from_value(wire).unwrap();
        let patch = serde_json::from_value(
            serde_json::json!({"assistantToolPermissions":{"defaultLevel":2}}),
        )
        .unwrap();
        let reset = apply_preferences_patch(&loaded, patch).unwrap();
        assert_eq!(
            serde_json::to_value(reset.assistant.tool_permissions).unwrap(),
            serde_json::json!({"defaultLevel":2,"directories":[{"path":path,"level":1}]})
        );
    }

    #[test]
    fn malformed_stored_permissions_fall_back_to_ask_without_resetting_other_settings() {
        for permissions in [
            serde_json::json!({"defaultLevel":3}),
            serde_json::json!({"defaultLevel":0,"directories":[{"path":"","level":2}]}),
            serde_json::json!({"defaultLevel":0,"directories":[{"path":"relative","level":2}]}),
        ] {
            let mut value = serde_json::to_value(Settings::default()).unwrap();
            value["assistantSystemPrompt"] = serde_json::json!("Keep this prompt");
            value["screenshot"] =
                serde_json::json!({"saveDirectory":"/my/screenshots","shortcut":"Alt+F2"});
            value["assistantToolPermissions"] = permissions;
            let stored: Settings = serde_json::from_value(value).unwrap();
            assert_eq!(stored.assistant.system_prompt, "Keep this prompt");
            assert_eq!(stored.screenshot.shortcut.as_deref(), Some("Alt+F2"));
            assert_eq!(
                serde_json::to_value(stored.assistant.tool_permissions).unwrap(),
                serde_json::json!({"defaultLevel":0,"directories":[]})
            );
        }
    }
    use std::io::Write;

    #[test]
    fn partial_screenshot_saves_merge_against_latest_settings_and_null_clears() {
        let mut current = Settings::default();
        current.screenshot = ScreenshotPreferences {
            save_directory: Some("/tmp/repaired".into()),
            shortcut: Some("Super+KeyA".into()),
        };
        let patch =
            serde_json::from_value(serde_json::json!({"screenshot": {"shortcut": "Alt+F2"}}))
                .unwrap();
        let changed = apply_preferences_patch(&current, patch).unwrap();
        assert_eq!(
            changed.screenshot.save_directory.as_deref(),
            Some("/tmp/repaired")
        );
        assert_eq!(changed.screenshot.shortcut.as_deref(), Some("Alt+F2"));
        let patch =
            serde_json::from_value(serde_json::json!({"screenshot": {"saveDirectory": null}}))
                .unwrap();
        let cleared = apply_preferences_patch(&changed, patch).unwrap();
        assert_eq!(cleared.screenshot.save_directory, None);
        assert_eq!(cleared.screenshot.shortcut.as_deref(), Some("Alt+F2"));
    }

    #[test]
    fn interrupted_settings_write_preserves_previous_file() {
        let directory = std::env::temp_dir().join(format!(
            "deskmon-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("settings.json");
        fs::write(&path, "previous settings").unwrap();
        assert!(atomic_file::replace(&path, Access::Standard, |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::other("disk full"))
        })
        .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "previous settings");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn countdown_defaults_to_thirty_minutes() {
        assert_eq!(CountdownPreferences::default().minutes, 30);
    }

    #[test]
    fn screenshot_legacy_directory_has_no_shortcut_and_new_binding_round_trips() {
        let legacy: ScreenshotPreferences = serde_json::from_value(serde_json::json!({
            "saveDirectory": "/tmp/captures"
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&legacy).unwrap()["shortcut"],
            serde_json::Value::Null
        );
        let configured: ScreenshotPreferences = serde_json::from_value(serde_json::json!({
            "saveDirectory": "/tmp/captures", "shortcut": "Super+Shift+KeyA"
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(configured.normalized()).unwrap(),
            serde_json::json!({"saveDirectory": "/tmp/captures", "shortcut": "Super+Shift+KeyA"})
        );
    }

    #[test]
    fn screenshot_preferences_default_to_desktop_and_normalize_empty_paths() {
        assert_eq!(ScreenshotPreferences::default().save_directory, None);
        assert_eq!(
            ScreenshotPreferences {
                save_directory: Some("   ".into()),
                ..Default::default()
            }
            .normalized()
            .save_directory,
            None
        );
        assert_eq!(
            ScreenshotPreferences {
                save_directory: Some(" /tmp/captures ".into()),
                ..Default::default()
            }
            .normalized()
            .save_directory
            .as_deref(),
            Some("/tmp/captures")
        );
    }

    #[test]
    fn legacy_settings_without_screenshot_preferences_still_load() {
        let legacy = serde_json::json!({
            "petSize": "medium",
            "activityLevel": "standard",
            "alwaysOnTop": true,
            "countdown": CountdownPreferences::default(),
            "petVisible": true,
            "movementPaused": false,
            "customActivityArea": null,
            "lastPosition": null
        });

        let settings: Settings =
            serde_json::from_value(legacy).expect("legacy settings should load");
        assert_eq!(settings.screenshot, ScreenshotPreferences::default());
        assert!(!settings.assistant.trace_enabled);
        assert_eq!(settings.assistant.system_prompt, DEFAULT_SYSTEM_PROMPT);
    }

    #[test]
    fn countdown_limits_sent_to_settings_match_accepted_values() {
        let limits = serde_json::to_value(crate::countdown::MINUTES_RANGE).unwrap();
        assert_eq!(limits, serde_json::json!({"min": 1, "max": 180}));
        let min = limits["min"].as_u64().unwrap();
        let max = limits["max"].as_u64().unwrap();
        let current = Settings::default();
        let save_minutes = |minutes| {
            let patch = UserPreferencesPatch {
                countdown: Some(CountdownPreferences { minutes }),
                ..Default::default()
            };
            apply_preferences_patch(&current, patch)
        };
        assert_eq!(save_minutes(min).unwrap().countdown.minutes, min);
        assert_eq!(save_minutes(max).unwrap().countdown.minutes, max);
        assert!(save_minutes(min - 1).is_err());
        assert!(save_minutes(max + 1).is_err());
    }

    #[test]
    fn legacy_focus_timer_uses_the_sorted_middle_value() {
        let legacy = serde_json::json!({
            "petSize": "medium",
            "activityLevel": "standard",
            "alwaysOnTop": true,
            "focusTimer": {
                "focusMinutes": [45, 10, 25],
                "breakMinutes": 5,
                "focusFinishedMessage": "ignored",
                "breakFinishedMessage": "ignored",
                "breakSoundEnabled": true
            },
            "petVisible": true,
            "movementPaused": false,
            "customActivityArea": null,
            "lastPosition": null
        });
        let mut settings: Settings =
            serde_json::from_value(legacy).expect("legacy settings should load");
        settings.countdown = migrate_legacy_countdown(
            settings
                .legacy_focus_timer
                .take()
                .expect("legacy timer should be present"),
        );

        assert_eq!(settings.countdown.minutes, 25);
        let serialized = serde_json::to_value(&settings).expect("settings should serialize");
        assert!(serialized.get("focusTimer").is_none());
        assert_eq!(serialized["countdown"]["minutes"], 25);
    }

    #[test]
    fn invalid_legacy_values_fall_back_to_thirty_minutes() {
        let migrated = migrate_legacy_countdown(LegacyFocusTimerPreferences {
            focus_minutes: vec![0, 181],
        });
        assert_eq!(migrated.minutes, 30);
    }

    #[test]
    fn assistant_prompt_is_saved_and_reset_without_overwriting_other_preferences() {
        let current = Settings::default();
        let custom = "请用简洁的中文回答。";
        let patch = serde_json::from_value(serde_json::json!({
            "assistantSystemPrompt":custom
        }))
        .unwrap();
        let saved = apply_preferences_patch(&current, patch).unwrap();
        assert_eq!(saved.assistant.system_prompt, custom);
        let stored: Settings =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(stored.assistant.system_prompt, custom);
        let unchanged = apply_preferences_patch(&stored, UserPreferencesPatch::default()).unwrap();
        assert_eq!(unchanged.assistant.system_prompt, custom);
        let reset = apply_preferences_patch(
            &unchanged,
            serde_json::from_value(serde_json::json!({"assistantSystemPrompt":null})).unwrap(),
        )
        .unwrap();
        assert_eq!(reset.assistant.system_prompt, DEFAULT_SYSTEM_PROMPT);
        assert_eq!(reset.pet.always_on_top, current.pet.always_on_top);
    }
}
