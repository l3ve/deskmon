use std::path::PathBuf;
use tauri::{AppHandle, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

pub(crate) fn pick_folder(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, String> {
    app.dialog()
        .file()
        .set_title(title)
        .blocking_pick_folder()
        .map(|path| path.into_path().map_err(|error| error.to_string()))
        .transpose()
}

pub(crate) fn pick_files(
    app: &AppHandle,
    title: &str,
    parent: Option<&WebviewWindow>,
) -> Result<Vec<PathBuf>, String> {
    let mut dialog = app.dialog().file().set_title(title);
    if let Some(parent) = parent {
        dialog = dialog.set_parent(parent);
    }
    dialog
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .map(|path| path.into_path().map_err(|error| error.to_string()))
        .collect()
}

pub(crate) async fn confirm_dialog(
    app: AppHandle,
    title: impl Into<String>,
    message: impl Into<String>,
    confirm_label: impl Into<String>,
) -> Result<bool, String> {
    let title = title.into();
    let message = message.into();
    let confirm_label = confirm_label.into();
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .message(message)
            .title(title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                confirm_label,
                "取消".into(),
            ))
            .blocking_show()
    })
    .await
    .map_err(|err| err.to_string())
}
