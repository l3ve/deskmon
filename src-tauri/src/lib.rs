mod app_preferences;
mod assistant;
mod content_comparison;
mod countdown;
mod menus;
mod model;
mod notifications;
mod pet;
mod platform;
mod remember;
mod screenshot;
mod settings;

use settings::PreferencesState;
use tauri::Manager;

pub fn run_cli_if_requested() -> Option<i32> {
    notifications::run_cli_if_requested()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(screenshot::desktop::ScreenshotDesktop::new(
            remember::desktop::cancel_paste,
        ))
        .manage(screenshot::shortcut::ScreenshotShortcut::default())
        .manage(assistant::document_collection::Runtime::default())
        .manage(assistant::memory::desktop::Runtime::default())
        .manage(pet::PetDesktop::default())
        .manage(notifications::Desktop::default())
        .manage(menus::Menus::default())
        .manage(content_comparison::desktop::Drops::default())
        .setup(|app| {
            let preferences = PreferencesState::load(app.handle());
            let (trace_enabled, screenshot_shortcut, document_collection_enabled) = preferences
                .read(|settings| {
                    (
                        settings.assistant.trace_enabled,
                        settings.screenshot.shortcut.clone(),
                        settings.assistant.document_collection.enabled_by_default(),
                    )
                })?;
            app.manage(preferences);
            assistant::skills::desktop::initialize(app.handle());
            app.manage(assistant::Assistant::new(
                app.handle(),
                document_collection_enabled,
            ));
            assistant::desktop::start_archive_maintenance(app.handle().clone());
            assistant::configure_trace(app.handle(), trace_enabled);
            assistant::document_collection::desktop::initialize(app.handle())?;
            remember::desktop::initialize(app.handle());
            screenshot::desktop::initialize(app.handle(), screenshot_shortcut.as_deref());

            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            countdown::desktop::initialize(app.handle());
            pet::create_window(app)?;
            menus::create_tray(app)?;
            notifications::start(app.handle());
            countdown::desktop::start_worker(app.handle().clone());

            notifications::spawn_cli_listener(app.handle())?;
            app.on_menu_event(|app, event| {
                menus::handle_menu_event(app, event.id().0.as_str());
            });
            remember::desktop::spawn_clipboard_worker(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            screenshot::desktop::handle_window_event(window, event);
            assistant::desktop::handle_window_event(window, event);
            notifications::message_window::handle_window_event(window, event);
            content_comparison::desktop::handle_window_event(window, event);
        })
        .invoke_handler(tauri::generate_handler![
            content_comparison::desktop::content_comparison_compare,
            content_comparison::desktop::content_comparison_import,
            assistant::desktop::assistant_snapshot,
            assistant::desktop::assistant_set_presentation,
            assistant::desktop::assistant_complete_presentation_handoff,
            assistant::desktop::assistant_save_draft,
            assistant::desktop::assistant_set_document_collection_enabled,
            assistant::document_collection::desktop::document_collection_chat_state,
            assistant::document_collection::desktop::document_collection_status,
            assistant::document_collection::desktop::document_collection_download_model,
            assistant::document_collection::desktop::document_collection_update_model,
            assistant::document_collection::desktop::document_collection_retry_semantic_index,
            assistant::document_collection::desktop::document_collection_set_retrieval_mode,
            assistant::document_collection::desktop::document_collection_choose_directory,
            assistant::document_collection::desktop::document_collection_remove_directory,
            assistant::document_collection::desktop::document_collection_set_default,
            assistant::document_collection::desktop::document_collection_open_citation,
            assistant::desktop::assistant_copy_reply_code,
            assistant::memory::desktop::assistant_memory_sections,
            assistant::memory::desktop::assistant_memory_organize_sections,
            assistant::memory::desktop::assistant_memory_replace_section,
            assistant::memory::desktop::assistant_memory_save_selection,
            assistant::memory::desktop::assistant_memory_cancel_summarize,
            assistant::skills::desktop::assistant_list_skills,
            assistant::skills::desktop::assistant_import_skill,
            assistant::skills::desktop::assistant_set_skill_enabled,
            assistant::skills::desktop::assistant_remove_skill,
            assistant::skills::desktop::assistant_skill_review,
            assistant::skills::desktop::assistant_update_skill_version,
            assistant::skills::desktop::assistant_open_skill_folder,
            assistant::desktop::assistant_choose_attachments,
            assistant::desktop::assistant_add_attachments,
            assistant::desktop::assistant_remove_attachment,
            assistant::desktop::assistant_check_draft,
            assistant::desktop::assistant_compact,
            assistant::desktop::assistant_compaction_view,
            assistant::desktop::assistant_compaction_view_tool,
            assistant::desktop::assistant_send,
            assistant::desktop::assistant_resolve_attachment_conflict,
            assistant::desktop::assistant_stop_reply,
            assistant::desktop::assistant_reset,
            assistant::desktop::assistant_archives,
            assistant::desktop::assistant_delete_archive,
            assistant::desktop::assistant_retry_archive,
            assistant::desktop::assistant_remove_archive_reference,
            assistant::desktop::assistant_resolve_approval,
            assistant::desktop::assistant_revoke_permissions,
            assistant::desktop::assistant_session_permissions,
            assistant::desktop::assistant_choose_permission_directory,
            assistant::desktop::assistant_open_settings,
            assistant::desktop::assistant_preferences,
            assistant::desktop::assistant_save_preferences,
            screenshot::desktop::open_screenshot_model_service,
            assistant::desktop::assistant_key_status,
            assistant::desktop::assistant_save_key,
            assistant::desktop::assistant_clear_key,
            assistant::desktop::assistant_log_status,
            assistant::desktop::assistant_set_log_enabled,
            assistant::desktop::assistant_open_log_directory,
            pet::get_bootstrap,
            countdown::desktop::get_countdown_snapshot,
            app_preferences::get_desktop_snapshot,
            pet::get_pet_window_frame,
            pet::conversation_desktop::get_pet_conversation_frame,
            pet::move_pet_window,
            pet::set_pet_temporary_presentation,
            pet::persist_pet_position,
            app_preferences::save_user_preferences,
            app_preferences::get_saved_preferences,
            screenshot::desktop::set_screenshot_shortcut_recording,
            notifications::get_cli_installation_state,
            notifications::set_cli_installed,
            notifications::forward_pet_reminders,
            notifications::desktop::notification_ready,
            notifications::desktop::notification_layout,
            notifications::desktop::notification_engaged,
            notifications::desktop::notification_close,
            notifications::desktop::notification_open_request,
            notifications::desktop::preview_global_notification,
            notifications::message_window::notification_messages,
            notifications::message_window::notification_delete_message,
            notifications::message_window::notification_open_message,
            notifications::message_window::notification_hide_messages,
            screenshot::desktop::choose_screenshot_directory,
            screenshot::desktop::screenshot_claim_selection,
            screenshot::desktop::screenshot_release_selection,
            screenshot::desktop::capture_screenshot_selection,
            screenshot::desktop::extract_screenshot_text,
            screenshot::desktop::save_screenshot_png,
            screenshot::desktop::screenshot_attachment_scope,
            screenshot::desktop::add_screenshot_to_conversation,
            screenshot::desktop::repair_screenshot_directory,
            screenshot::desktop::cancel_screenshot_task,
            menus::show_pet_menu,
            remember::desktop::get_remember_snapshot,
            remember::desktop::remember_copy_recent,
            remember::desktop::remember_forget_recent,
            remember::desktop::remember_save_chain,
            remember::desktop::remember_set_chain_pinned,
            remember::desktop::remember_delete_chain,
            remember::desktop::remember_reset_chains,
            remember::desktop::remember_use_chain,
            remember::desktop::remember_chain_values
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    app.run(|app, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            assistant::desktop::release_session_attachments(app);
            notifications::finish(app);
        }
    });
}
