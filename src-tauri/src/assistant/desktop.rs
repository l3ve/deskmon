use super::{
    approval::{ApprovalPreview, ArchiveApproval},
    archive,
    attachment_edit::{ConflictDecision, EditModel, TurnEdits},
    attachments::{
        self, AddedAttachments, Draft, DraftFailure, DraftPart, DropPreflight, ScreenshotAttachment,
    },
    context::{self, LimitReason, Usage},
    document_collection,
    memory::desktop as memory,
    permissions::{ApprovalDecision, PermissionRequest, PermissionRequirement},
    preferences::{EditablePreferences, PreferencesPatch},
    session::{
        ConversationTarget, DraftSelection, KeyStatus, PermissionSnapshot, Presentation, Session,
        SharedDraft, Snapshot, Submission, TargetKind,
    },
    skills::{desktop as skill_desktop, evolution, SkillRegistry, TurnSkills},
    tool_history, tools,
    trace::TraceStatus,
    turn::{self, TurnContext},
};
use crate::{
    model::{ChatClient, ChatMessage, Provider, ToolCall},
    notifications::{synchronize_requests, RequestNotificationKind, RequestNotificationTarget},
    pet,
    platform::{
        clipboard,
        dialogs::{confirm_dialog, pick_files, pick_folder},
        on_main_thread, show_window_in_front,
    },
    screenshot::{desktop::finish_screenshot_task, ScreenshotOperation},
    settings::{model_preferences, PreferencesState},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent,
};
use tokio::sync::{oneshot, Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

pub(super) const WINDOW: &str = "assistant";
const STATE_EVENT: &str = "deskmon-assistant-state";
const ARCHIVES_EVENT: &str = "deskmon-assistant-archives";
const HANDOFF_EVENT: &str = "deskmon-assistant-presentation-request";
const RESUME_EVENT: &str = "deskmon-assistant-presentation-resume";

#[tauri::command]
pub(crate) fn assistant_copy_reply_code(window: WebviewWindow, text: String) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    clipboard::copy_text(&text).map_err(|_| "无法写入系统剪贴板，请重试".into())
}

pub(crate) struct Assistant {
    state: Mutex<DesktopState>,
    key_access: Mutex<()>,
    trace_access: Mutex<()>,
    presentation_access: AsyncMutex<()>,
    handoff: Mutex<Handoff>,
    archive_ready: Notify,
}

struct DesktopState {
    session: Session,
    active_archive: Option<(u64, CancellationToken)>,
}

impl Assistant {
    pub(crate) fn new(app: &AppHandle, document_collection_enabled: bool) -> Self {
        let session = app
            .path()
            .app_data_dir()
            .map_err(|error| format!("无法打开对话存储：{error}"))
            .and_then(|directory| {
                Session::open(
                    document_collection_enabled,
                    &directory.join("conversations"),
                )
            })
            .unwrap_or_else(|error| Session::unavailable(document_collection_enabled, error));
        Self {
            state: Mutex::new(DesktopState {
                session,
                active_archive: None,
            }),
            key_access: Mutex::default(),
            trace_access: Mutex::default(),
            presentation_access: AsyncMutex::default(),
            handoff: Mutex::default(),
            archive_ready: Notify::new(),
        }
    }
}

#[derive(Default)]
struct Handoff {
    pet_ready: bool,
    full_ready: bool,
    next_id: u64,
    awaiting: Option<(u64, Presentation, oneshot::Sender<bool>)>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct HandoffRequest {
    id: u64,
    presentation_revision: u64,
    presentation: Presentation,
}

fn window_presentation(label: &str) -> Result<Presentation, String> {
    match label {
        WINDOW => Ok(Presentation::Full),
        pet::WINDOW => Ok(Presentation::Pet),
        _ => Err("此窗口无法调用该功能".into()),
    }
}

fn presentation_label(presentation: Presentation) -> Option<&'static str> {
    match presentation {
        Presentation::Closed => None,
        Presentation::Pet => Some(pet::WINDOW),
        Presentation::Full => Some(WINDOW),
    }
}

fn full_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    if let Some(window) = app.get_webview_window(WINDOW) {
        return Ok(window);
    }
    WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("index.html#assistant".into()))
        .title("AI 对话")
        .inner_size(820.0, 700.0)
        .min_inner_size(560.0, 480.0)
        .center()
        .resizable(true)
        .visible(false)
        .build()
        .map_err(|err| err.to_string())
}

enum Reveal {
    Simple(Option<ConversationTarget>),
    Request {
        kind: RequestKind,
        id: u64,
        scope: u64,
    },
    Screenshot {
        scope: u64,
        attachment: ScreenshotAttachment,
        operation: ScreenshotOperation,
    },
}

#[derive(Clone, Copy)]
enum RequestKind {
    Approval,
    Conflict,
}

impl Reveal {
    fn target(self, state: &Session) -> Option<ConversationTarget> {
        let (kind, id) = match self {
            Self::Simple(target) => return target,
            Self::Screenshot { .. } => return None,
            Self::Request { kind, id, scope } => {
                let snapshot = state.snapshot();
                let request = match kind {
                    RequestKind::Approval => snapshot
                        .approval
                        .map(|card| (TargetKind::Approval, card.id)),
                    RequestKind::Conflict => snapshot
                        .attachment_conflict
                        .map(|card| (TargetKind::Conflict, card.id)),
                };
                match request {
                    Some((kind, pending_id)) if scope == snapshot.scope_id && id == pending_id => {
                        (kind, Some(id))
                    }
                    _ => (TargetKind::ExpiredRequest, None),
                }
            }
        };
        Some(ConversationTarget { kind, id })
    }
}

fn route_later(app: AppHandle, reveal: Reveal) {
    tauri::async_runtime::spawn(async move {
        let _ = route(&app, Presentation::Full, reveal, None, None).await;
    });
}

pub(crate) fn open_window(app: AppHandle) -> Result<(), String> {
    route_later(app, Reveal::Simple(None));
    Ok(())
}

pub(crate) fn screenshot_attachment_scope(app: &AppHandle) -> Result<u64, String> {
    with_state(app, Session::scope_id)
}

pub(crate) async fn open_screenshot_attachment(
    app: &AppHandle,
    scope: u64,
    operation: ScreenshotOperation,
    png: Vec<u8>,
) -> Result<(), String> {
    let supports_images = model_preferences(app)?
        .chat_model()?
        .supports_attachment_images();
    let directory = app
        .path()
        .app_cache_dir()
        .map_err(|_| "无法打开附件缓存目录")?;
    let attachment = tauri::async_runtime::spawn_blocking(move || {
        ScreenshotAttachment::prepare(&directory, &png, supports_images)
    })
    .await
    .map_err(|_| "暂时无法生成截图附件")??;
    route(
        app,
        Presentation::Full,
        Reveal::Screenshot {
            scope,
            attachment,
            operation,
        },
        None,
        None,
    )
    .await
}

pub(crate) fn release_session_attachments(app: &AppHandle) {
    if let Some(assistant) = app.try_state::<Assistant>() {
        if let Ok(mut state) = assistant.state.lock() {
            state.session.checkpoint();
            state.session.cancel_reply();
            state.session.attachments.clear();
        }
    }
}

pub(crate) fn start_archive_maintenance(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let shared = app.state::<Assistant>();
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    match with_state(&app, |state| state.clean_archives(super::persistence::now())).and_then(|result| result) {
                        Ok(true) => { let _ = app.emit(ARCHIVES_EVENT, ()); }
                        Ok(false) => {}
                        Err(error) => eprintln!("无法清理对话归档：{error}"),
                    }
                },
                _ = shared.archive_ready.notified() => {},
            }
            loop {
                match prepare_next_archive(&app).await {
                    Ok(true) => {
                        let _ = app.emit(ARCHIVES_EVENT, ());
                    }
                    Ok(false) => break,
                    Err(error) => {
                        eprintln!("无法保存归档压缩结果：{error}");
                        break;
                    }
                }
            }
        }
    });
}

async fn prepare_next_archive(app: &AppHandle) -> Result<bool, String> {
    let shared = app.state::<Assistant>();
    let pending = {
        let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
        let pending = state.session.next_archive_job(super::persistence::now())?;
        state.active_archive = pending
            .as_ref()
            .and_then(|(id, result)| result.as_ref().ok().map(|job| (*id, job.cancel.clone())));
        pending
    };
    let Some((id, job)) = pending else {
        return Ok(false);
    };
    let result = async {
        let mut job = job?;
        let client = model_preferences(app)?.chat_model()?;
        let directory = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        job.limits = super::compaction::Limits::load(&directory.join("context-compaction.json"))?;
        job.record_start(&client);
        job.run_archive(&client, read_required_key(app, client.provider()).await)
            .await
    }
    .await;
    let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
    state.active_archive = None;
    state
        .session
        .finish_archive_job(id, super::persistence::now(), result)?;
    Ok(true)
}

fn archive_changed(app: &AppHandle) {
    let _ = app.emit(ARCHIVES_EVENT, ());
    app.state::<Assistant>().archive_ready.notify_one();
}

pub(crate) async fn open_notification_request(
    app: &AppHandle,
    target: RequestNotificationTarget,
) -> Result<(), String> {
    let kind = match target.kind {
        RequestNotificationKind::Approval => RequestKind::Approval,
        RequestNotificationKind::AttachmentConflict => RequestKind::Conflict,
    };
    route(
        app,
        Presentation::Full,
        Reveal::Request {
            kind,
            id: target.id,
            scope: target.scope_id,
        },
        None,
        None,
    )
    .await
}

pub(crate) fn handle_window_event(window: &Window, event: &WindowEvent) {
    if window.label() == WINDOW {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let app = window.app_handle().clone();
            let Ok(epoch) = with_state(&app, Session::presentation_revision) else {
                return;
            };
            tauri::async_runtime::spawn(async move {
                let _ = route(
                    &app,
                    Presentation::Closed,
                    Reveal::Simple(None),
                    Some(Presentation::Full),
                    Some(epoch),
                )
                .await;
            });
        }
    }
}

async fn ask_handoff(
    app: &AppHandle,
    current: Presentation,
    epoch: u64,
    next: Presentation,
) -> Result<(), String> {
    let Some(label) = presentation_label(current) else {
        return Ok(());
    };
    let assistant = app.state::<Assistant>();
    let (id, receiver) = {
        let mut handoff = assistant.handoff.lock().map_err(|_| "无法切换对话界面")?;
        let ready = match current {
            Presentation::Pet => handoff.pet_ready,
            Presentation::Full => handoff.full_ready,
            Presentation::Closed => false,
        };
        if !ready {
            return Ok(());
        }
        handoff.next_id += 1;
        let id = handoff.next_id;
        let (sender, receiver) = oneshot::channel();
        handoff.awaiting = Some((id, current, sender));
        (id, receiver)
    };
    let sent = app.emit_to(
        label,
        HANDOFF_EVENT,
        HandoffRequest {
            id,
            presentation_revision: epoch,
            presentation: next,
        },
    );
    let ready = sent.is_ok()
        && matches!(
            tokio::time::timeout(Duration::from_secs(3), receiver).await,
            Ok(Ok(true))
        );
    assistant
        .handoff
        .lock()
        .map_err(|_| "无法切换对话界面")?
        .awaiting = None;
    if !ready {
        let _ = app.emit_to(label, RESUME_EVENT, epoch);
        return Err("草稿暂未交接，请重试".into());
    }
    Ok(())
}

async fn route(
    app: &AppHandle,
    next: Presentation,
    reveal: Reveal,
    source: Option<Presentation>,
    expected_epoch: Option<u64>,
) -> Result<(), String> {
    let assistant = app.state::<Assistant>();
    let _guard = assistant.presentation_access.lock().await;
    let (current, epoch) = with_state(app, |state| {
        (state.presentation(), state.presentation_revision())
    })?;
    if expected_epoch.is_some_and(|expected| expected != epoch)
        || (next == Presentation::Closed && source != Some(current))
    {
        return Ok(());
    }
    let screenshot_handoff = matches!(&reveal, Reveal::Screenshot { .. });
    if let Reveal::Screenshot {
        scope, operation, ..
    } = &reveal
    {
        operation.commit(|| with_state(app, |state| require_scope(state, *scope))?)?;
    }
    if next == Presentation::Full {
        on_main_thread(app.clone(), |app| full_window(&app)).await??;
    }
    if current != next || screenshot_handoff {
        ask_handoff(app, current, epoch, next).await?;
    }

    let result = on_main_thread(app.clone(), move |app| {
        let reveal = match reveal {
            Reveal::Screenshot {
                scope,
                attachment,
                operation,
            } => {
                operation.commit(|| {
                    update(&app, |state| {
                        state.open_screenshot_draft(scope, attachment, || {
                            let window = full_window(&app)?;
                            let shown = show_window_in_front(&window);
                            if shown.is_err() && current != Presentation::Full {
                                let _ = window.hide();
                            }
                            shown
                        })
                    })
                })?;
                finish_screenshot_task(&app, operation.coordinator());
                return Ok(());
            }
            reveal => reveal,
        };
        if current == Presentation::Full && next != current {
            if let Some(window) = app.get_webview_window(WINDOW) {
                window.hide().map_err(|error| error.to_string())?;
            }
        }
        if next == Presentation::Full {
            let window = full_window(&app)?;
            show_window_in_front(&window)?;
        }
        update(&app, |state| {
            let target = reveal.target(state);
            state.set_presentation(next, target);
            Ok(())
        })
    })
    .await
    .and_then(|result| result);
    if result.is_err() {
        if let Some(label) = presentation_label(current) {
            let _ = app.emit_to(label, RESUME_EVENT, epoch);
        }
    }
    result
}

#[tauri::command]
pub(crate) async fn assistant_set_presentation(
    window: WebviewWindow,
    presentation: Presentation,
    target: Option<ConversationTarget>,
    presentation_revision: Option<u64>,
) -> Result<(), String> {
    let source = window_presentation(window.label())?;
    route(
        window.app_handle(),
        presentation,
        Reveal::Simple(target),
        Some(source),
        presentation_revision,
    )
    .await
}

#[tauri::command]
pub(crate) fn assistant_complete_presentation_handoff(
    window: WebviewWindow,
    id: u64,
    presentation_revision: u64,
    ready: bool,
) -> Result<(), String> {
    let source = window_presentation(window.label())?;
    let app = window.app_handle();
    if with_state(app, Session::presentation_revision)? != presentation_revision {
        return Ok(());
    }
    let assistant = app.state::<Assistant>();
    let mut handoff = assistant.handoff.lock().map_err(|_| "无法切换对话界面")?;
    if handoff
        .awaiting
        .as_ref()
        .is_some_and(|(pending, owner, _)| *pending == id && *owner == source)
    {
        if let Some((_, _, sender)) = handoff.awaiting.take() {
            let _ = sender.send(ready);
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn assistant_save_draft(
    window: WebviewWindow,
    scope_id: u64,
    presentation_revision: u64,
    revision: u64,
    parts: Vec<DraftPart>,
    selection: DraftSelection,
) -> Result<SharedDraft, String> {
    let owner = window_presentation(window.label())?;
    let shared = window.app_handle().state::<Assistant>();
    let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
    // Draft edits return their revision directly. The other view receives the
    // draft with its next session snapshot, including the ownership transition.
    let draft = state.session.save_draft(
        owner,
        scope_id,
        presentation_revision,
        revision,
        parts,
        selection,
    )?;
    if state.session.storage_error() {
        let snapshot = state.session.snapshot();
        drop(state);
        let _ = window.app_handle().emit_to(WINDOW, STATE_EVENT, &snapshot);
        let _ = window
            .app_handle()
            .emit_to(pet::WINDOW, STATE_EVENT, &snapshot);
    }
    Ok(draft)
}

#[tauri::command]
pub(crate) fn assistant_set_document_collection_enabled(
    window: WebviewWindow,
    scope_id: u64,
    enabled: bool,
) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    update(window.app_handle(), |state| {
        state.require_presentation(owner)?;
        if state.scope_id() != scope_id {
            return Err("对话已切换，请重试".into());
        }
        state.set_document_collection_enabled(enabled);
        Ok(())
    })
}

pub(crate) fn tool_permissions_changed(app: &AppHandle) -> Result<(), String> {
    update(app, Session::permissions_changed)
}

#[tauri::command]
pub(crate) fn assistant_session_permissions(
    window: WebviewWindow,
) -> Result<PermissionSnapshot, String> {
    require_window(&window, WINDOW)?;
    with_state(window.app_handle(), |state| state.permission_snapshot())
}
#[tauri::command]
pub(crate) fn assistant_revoke_permissions(
    window: WebviewWindow,
    grant_id: Option<u64>,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    update(window.app_handle(), |state| {
        state.revoke_permissions(grant_id)
    })
}
#[tauri::command]
pub(crate) async fn assistant_choose_permission_directory(
    window: WebviewWindow,
) -> Result<Option<PathBuf>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || pick_folder(&app, "选择文件工具授权目录"))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn assistant_resolve_approval(
    window: WebviewWindow,
    approval_id: u64,
    presentation_revision: u64,
    decision: ApprovalDecision,
    directory: Option<PathBuf>,
) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    let app = window.app_handle();
    let assistant = app.state::<Assistant>();
    let _guard = assistant.presentation_access.lock().await;
    update(app, |state| {
        state.resolve_approval_from(
            owner,
            presentation_revision,
            approval_id,
            decision,
            directory.as_deref(),
        )
    })
}

#[tauri::command]
pub(crate) fn assistant_resolve_attachment_conflict(
    window: WebviewWindow,
    id: u64,
    decision: ConflictDecision,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    update(window.app_handle(), |state| {
        state.require_presentation(Presentation::Full)?;
        state.resolve_attachment_conflict(id, decision)
    })
}

pub(super) fn require_active_conversation_window(window: &WebviewWindow) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    with_state(window.app_handle(), |state| {
        state.require_presentation(owner)
    })?
}

pub(super) fn require_window(window: &WebviewWindow, label: &str) -> Result<(), String> {
    if window.label() != label {
        return Err("此窗口无法调用该功能".into());
    }
    Ok(())
}

pub(super) fn with_state<T>(app: &AppHandle, f: impl FnOnce(&Session) -> T) -> Result<T, String> {
    let shared = app.state::<Assistant>();
    let state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
    Ok(f(&state.session))
}

fn update<T>(
    app: &AppHandle,
    f: impl FnOnce(&mut Session) -> Result<T, String>,
) -> Result<T, String> {
    let (result, snapshot, grants_changed) = {
        let shared = app.state::<Assistant>();
        let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
        let (result, snapshot, grants_changed) = state.session.update(f)?;
        let pending: Vec<_> = [
            snapshot
                .approval
                .as_ref()
                .map(|card| (RequestNotificationKind::Approval, card.id)),
            snapshot
                .attachment_conflict
                .as_ref()
                .map(|card| (RequestNotificationKind::AttachmentConflict, card.id)),
        ]
        .into_iter()
        .flatten()
        .map(|(kind, id)| RequestNotificationTarget {
            scope_id: snapshot.scope_id,
            kind,
            id,
        })
        .collect();
        if let Err(error) =
            synchronize_requests(app, &pending, snapshot.presentation == Presentation::Closed)
        {
            eprintln!("无法更新待处理请求的全局通知：{error}");
        }
        (result, snapshot, grants_changed)
    };
    if let Some(permissions) = grants_changed {
        let _ = app.emit_to(WINDOW, "deskmon-assistant-permissions", permissions);
    }
    let _ = app.emit_to(WINDOW, STATE_EVENT, &snapshot);
    let _ = app.emit_to(pet::WINDOW, STATE_EVENT, &snapshot);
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
    require_window(&window, WINDOW)?;
    with_state(window.app_handle(), |state| state.trace().status())
}

#[tauri::command]
pub(crate) async fn assistant_set_log_enabled(
    window: WebviewWindow,
    enabled: bool,
) -> Result<TraceStatus, String> {
    require_window(&window, WINDOW)?;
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
    require_window(&window, WINDOW)?;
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
    require_window(&window, WINDOW)?;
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
    require_window(&window, WINDOW)?;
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
    require_window(&window, WINDOW)?;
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
pub(crate) async fn assistant_snapshot(
    window: WebviewWindow,
    load_key: Option<bool>,
) -> Result<Snapshot, String> {
    let owner = window_presentation(window.label())?;
    let app = window.app_handle().clone();
    {
        let assistant = app.state::<Assistant>();
        let mut handoff = assistant
            .handoff
            .lock()
            .map_err(|_| "AI 对话状态暂不可用")?;
        match owner {
            Presentation::Pet => handoff.pet_ready = true,
            Presentation::Full => handoff.full_ready = true,
            Presentation::Closed => unreachable!(),
        }
    }
    if load_key.unwrap_or(true) && with_state(&app, |state| state.key_status().is_none())? {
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

pub(crate) async fn open_model_service(app: &AppHandle) -> Result<(), String> {
    route(
        app,
        Presentation::Full,
        Reveal::Simple(Some(ConversationTarget {
            kind: TargetKind::ModelService,
            id: None,
        })),
        None,
        None,
    )
    .await
}

#[tauri::command]
pub(crate) async fn assistant_open_settings(window: WebviewWindow) -> Result<(), String> {
    require_active_conversation_window(&window)?;
    open_model_service(window.app_handle()).await
}

#[tauri::command]
pub(crate) fn assistant_preferences(window: WebviewWindow) -> Result<EditablePreferences, String> {
    require_window(&window, WINDOW)?;
    window
        .state::<PreferencesState>()
        .read_assistant(EditablePreferences::from_preferences)
}

#[tauri::command]
pub(crate) async fn assistant_save_preferences(
    window: WebviewWindow,
    preferences: PreferencesPatch,
) -> Result<EditablePreferences, String> {
    require_window(&window, WINDOW)?;
    on_main_thread(window.app_handle().clone(), move |app| {
        let permissions_changed = preferences.tool_permissions.is_some();
        let saved = app.state::<PreferencesState>().update(&app, |settings| {
            preferences.apply(&mut settings.assistant)?;
            Ok(EditablePreferences::from_preferences(&settings.assistant))
        })?;
        if permissions_changed {
            if let Err(error) = tool_permissions_changed(&app) {
                eprintln!("tool permissions saved; session update failed: {error}");
            }
        }
        Ok(saved)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn assistant_reset(
    window: WebviewWindow,
    confirm_draft: bool,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let epoch = with_state(app, Session::presentation_revision)?;
    if confirm_draft
        && !confirm_dialog(
            app.clone(),
            "新建对话",
            "新建对话会清空当前草稿。",
            "新建对话",
        )
        .await?
    {
        return Ok(());
    }
    let collection_default = document_collection::desktop::enabled_by_default(app)?;
    let archived = update(app, |state| {
        state.require_presentation(Presentation::Full)?;
        if state.presentation_revision() != epoch {
            return Err("对话已切换，请重试".into());
        }
        let archived = state.start_new_chat(collection_default, super::persistence::now())?;
        memory::cancel_selections(app);
        Ok(archived)
    })?;
    if archived {
        archive_changed(app);
        memory::organize_after_conversation(app);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn assistant_archives(
    window: WebviewWindow,
) -> Result<Vec<super::archive::Entry>, String> {
    window_presentation(window.label())?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_state(&app, |state| {
            state.archive_entries(super::persistence::now())
        })?
    })
    .await
    .map_err(|_| "暂时无法读取对话归档")?
}

#[tauri::command]
pub(crate) fn assistant_delete_archive(window: WebviewWindow, id: u64) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    {
        let shared = app.state::<Assistant>();
        let state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
        state.session.delete_archive(id)?;
        if let Some((_, cancel)) = state
            .active_archive
            .as_ref()
            .filter(|(active, _)| *active == id)
        {
            cancel.cancel();
        }
    }
    archive_changed(app);
    Ok(())
}

#[tauri::command]
pub(crate) fn assistant_retry_archive(window: WebviewWindow, id: u64) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    with_state(app, |state| {
        state.retry_archive(id, super::persistence::now())
    })??;
    archive_changed(app);
    Ok(())
}

#[tauri::command]
pub(crate) fn assistant_remove_archive_reference(
    window: WebviewWindow,
    scope_id: u64,
    id: u64,
) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    update(window.app_handle(), |state| {
        state.require_presentation(owner)?;
        require_scope(state, scope_id)?;
        state.remove_archive_reference(id)
    })
}

#[tauri::command]
pub(crate) fn assistant_stop_reply(window: WebviewWindow) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    update(window.app_handle(), |state| {
        state.require_presentation(owner)?;
        state.cancel_reply();
        Ok(())
    })
}

#[tauri::command]
pub(crate) async fn assistant_compaction_view(
    window: WebviewWindow,
    source: super::compaction::viewer::Source,
) -> Result<Option<super::compaction::viewer::View>, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_state(&app, |state| {
            state.compaction_view(source, super::persistence::now())
        })?
    })
    .await
    .map_err(|_| "暂时无法查看压缩结果")?
}

#[tauri::command]
pub(crate) async fn assistant_compaction_view_tool(
    window: WebviewWindow,
    source: super::compaction::viewer::Source,
    position: super::compaction::viewer::ToolPosition,
) -> Result<tool_history::InspectionDetails, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_state(&app, |state| {
            state.compaction_view_tool(source, position, super::persistence::now())
        })?
    })
    .await
    .map_err(|_| "暂时无法查看工具记录")?
}

#[tauri::command]
pub(crate) fn assistant_compact(
    window: WebviewWindow,
    estimated_limit: bool,
) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle().clone();
    let client = model_preferences(&app)?.chat_model()?;
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let limits = super::compaction::Limits::load(&data_dir.join("context-compaction.json"))?;
    let job = update(&app, |state| {
        state.require_presentation(Presentation::Full)?;
        let mut job = state.begin_compaction(estimated_limit.then_some(LimitReason::Estimated))?;
        job.limits = limits;
        job.record_start(&client);
        Ok(job)
    })?;
    tauri::async_runtime::spawn(async move {
        let key = read_required_key(&app, client.provider()).await;
        let result = job.run(&client, key).await;
        let _ = update(&app, |state| state.finish_compaction(job.id, result));
    });
    Ok(())
}

#[tauri::command]
pub(crate) async fn assistant_choose_attachments(
    window: WebviewWindow,
) -> Result<Vec<PathBuf>, String> {
    require_active_conversation_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        // A macOS sheet follows the pet's small window, which can sit at the screen edge.
        let parent = (window.label() == WINDOW).then_some(&window);
        pick_files(window.app_handle(), "选择附件", parent)
    })
    .await
    .map_err(|_| "暂时无法打开文件选择器")?
}

#[tauri::command]
pub(crate) async fn assistant_add_attachments(
    window: WebviewWindow,
    paths: Vec<PathBuf>,
) -> Result<AddedAttachments, String> {
    let owner = window_presentation(window.label())?;
    let app = window.app_handle().clone();
    let (scope, epoch) = with_state(&app, |state| {
        state.require_presentation(owner)?;
        Ok::<_, String>((state.scope_id(), state.presentation_revision()))
    })??;
    let supports_images = model_preferences(&app)?
        .chat_model()?
        .supports_attachment_images();
    let preflight = tauri::async_runtime::spawn_blocking(move || {
        DropPreflight::inspect(paths, supports_images)
    })
    .await
    .map_err(|_| "暂时无法检查附件")?;
    update(&app, |state| {
        require_scope(state, scope)?;
        state.require_presentation(owner)?;
        if state.presentation_revision() != epoch {
            return Err("对话已切换，请重新添加附件".into());
        }
        Ok(state.attachments.accept(preflight))
    })
}

#[tauri::command]
pub(crate) fn assistant_remove_attachment(
    window: WebviewWindow,
    id: u64,
    only_unsent: Option<bool>,
) -> Result<(), String> {
    let owner = window_presentation(window.label())?;
    update(window.app_handle(), |state| {
        state.require_presentation(owner)?;
        state.remove_attachment(
            id,
            owner == Presentation::Pet || only_unsent.unwrap_or(false),
        );
        Ok(())
    })
}

fn assistant_system_prompt(app: &AppHandle) -> Result<String, String> {
    app.state::<PreferencesState>()
        .read_assistant(|settings| settings.system_prompt.clone())
        .map_err(|_| "无法读取 AI 对话设置".into())
}

fn require_scope(state: &Session, scope: u64) -> Result<(), String> {
    if scope != state.scope_id() {
        return Err("对话已切换，请重新添加附件".into());
    }
    Ok(())
}

fn attachment_failure(
    app: &AppHandle,
    scope: u64,
    submission: u64,
    failure: DraftFailure,
) -> String {
    let _ = update(app, |state| {
        require_scope(state, scope)?;
        state.record_attachment_failure(submission, &failure)
    });
    failure.message
}

async fn prepare_explicit_skills(
    registry: SkillRegistry,
    parts: &[DraftPart],
    budget: usize,
) -> Result<TurnSkills, String> {
    let ids = DraftPart::skill_ids(parts);
    if ids.is_empty() {
        return Ok(TurnSkills::default());
    }
    tauri::async_runtime::spawn_blocking(move || {
        TurnSkills::prepare_explicit(&registry, &ids, budget)
    })
    .await
    .map_err(|_| "暂时无法读取 Skill")?
}

struct DraftContext {
    scope: u64,
    revision: u64,
    system_prompt: String,
    history_tokens: usize,
    referenced_archives: bool,
    has_attachment_history: bool,
    tool_history: tool_history::Availability,
    authored: String,
    attachment_budget: usize,
    document_collection: Option<document_collection::Snapshot>,
}

impl DraftContext {
    fn require_current(&self, state: &Session) -> Result<(), String> {
        require_scope(state, self.scope)?;
        if state.context_revision() != self.revision {
            return Err("对话上下文已变化，请重试".into());
        }
        Ok(())
    }

    fn usage(
        &self,
        client: &ChatClient,
        user_tokens: usize,
        skills: &TurnSkills,
        memory: Option<&super::memory::turn::Capture>,
        has_attachments: bool,
    ) -> Usage {
        let system = turn::system_message(
            self.system_prompt.clone(),
            crate::countdown::Clock::now(),
            skills,
            memory,
            self.has_attachment_history,
            has_attachments,
            client.supports_web_search(),
            self.document_collection.is_some(),
            self.tool_history,
            self.referenced_archives,
        );
        let tools = turn::request_tools(
            client,
            skills,
            memory,
            self.document_collection.is_some(),
            self.tool_history,
            self.referenced_archives,
        );
        let fixed =
            context::message_tokens(&system, 0) + context::tool_tokens(&tools) + user_tokens;
        Usage::estimate(client.context_window(), fixed, self.history_tokens)
    }
}

async fn resolve_draft(
    app: &AppHandle,
    client: &ChatClient,
    parts: &[DraftPart],
) -> Result<(DraftContext, Draft, TurnSkills), String> {
    let system_prompt = assistant_system_prompt(app)?;
    let authored = parts
        .iter()
        .filter_map(|part| match part {
            DraftPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let published = app.state::<document_collection::Runtime>().snapshot()?;
    let (
        scope,
        revision,
        history_tokens,
        has_attachment_history,
        tool_history,
        document_collection,
        archives,
    ) = with_state(app, |state| {
        Ok::<_, String>((
            state.scope_id(),
            state.context_revision(),
            state.history_tokens(),
            state.has_attachment_history(),
            state.tool_history_availability(),
            state.document_collection_for_turn(published),
            state.reference_sources(parts, super::persistence::now())?,
        ))
    })??;
    // This is a local attachment/Skill byte ceiling. History uses the token budget.
    let budget = client
        .attachment_text_budget_bytes()
        .saturating_sub(system_prompt.len());
    let skills = prepare_explicit_skills(skill_desktop::registry(app)?, parts, budget).await?;
    let context = DraftContext {
        scope,
        revision,
        system_prompt,
        history_tokens: history_tokens + archives.tokens(),
        referenced_archives: archives.references().next().is_some(),
        has_attachment_history,
        tool_history,
        authored,
        attachment_budget: budget.saturating_sub(skills.prompt().len()),
        document_collection,
    };
    let draft = with_state(app, |state| {
        context.require_current(state)?;
        state.attachments.resolve_references(
            parts.to_vec(),
            |id| skills.name(id),
            |id| archives.title(id),
        )
    })??;
    Ok((context, draft, skills))
}

async fn prepare_additions(
    app: &AppHandle,
    client: &ChatClient,
    context: &DraftContext,
    mut skills: TurnSkills,
    content_bytes: usize,
    user_tokens: usize,
    has_attachments: bool,
) -> Result<(TurnSkills, Option<super::memory::turn::Capture>), String> {
    let usage = context.usage(client, user_tokens, &skills, None, has_attachments);
    let remaining_bytes = context.attachment_budget.saturating_sub(content_bytes);
    let remaining = usage.limit.map_or(remaining_bytes, |limit| {
        remaining_bytes.min(context::send_threshold(limit).saturating_sub(usage.estimated_tokens))
    });
    let registry = skill_desktop::registry(app)?;
    let memory_app = app.clone();
    let authored = context.authored.clone();
    let (mut skills, memory, runtime_budget) = tauri::async_runtime::spawn_blocking(move || {
        let memory = memory::prepare(&memory_app, authored, remaining);
        let remaining =
            remaining.saturating_sub(memory.as_ref().map_or(0, |memory| memory.prompt().len()));
        let catalog_bytes = skills.add_catalog(&registry, remaining);
        (skills, memory, remaining - catalog_bytes)
    })
    .await
    .map_err(|_| "暂时无法准备对话上下文")?;
    skills.explicit_enabled(&skill_desktop::registry(app)?)?;
    let source_app = app.clone();
    skills.set_runtime(runtime_budget, move || skill_desktop::registry(&source_app));
    Ok((skills, memory))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftCheck {
    context: Usage,
    error: Option<String>,
}

#[tauri::command]
pub(crate) async fn assistant_check_draft(
    window: WebviewWindow,
    parts: Vec<DraftPart>,
) -> Result<DraftCheck, String> {
    let owner = window_presentation(window.label())?;
    let app = window.app_handle();
    with_state(app, |state| state.require_presentation(owner))??;
    let client = model_preferences(app)?.chat_model()?;
    let (context, draft, skills) = resolve_draft(app, &client, &parts).await?;
    let has_attachments = draft.has_attachments();
    let supports_images = client.supports_attachment_images();
    let size =
        tauri::async_runtime::spawn_blocking(move || draft.measure(supports_images, usize::MAX))
            .await
            .map_err(|_| "暂时无法检查附件")?
            .map_err(|failure| failure.message)?;
    let content_bytes = size
        .reference
        .len()
        .saturating_add(size.attachment_text_bytes);
    let image_tokens = client
        .context_window()
        .map_or(0, |window| window.image_tokens);
    let user_tokens = context::message_tokens(&ChatMessage::User(size.reference.clone()), 0)
        + size.attachment_text_bytes.div_ceil(3)
        + size.image_count * (image_tokens + 24);
    let error = (has_attachments && content_bytes > context.attachment_budget)
        .then(|| "本轮文本附件超过可读取的大小，请移除附件或换用较小的文件".into());
    let (skills, memory) = prepare_additions(
        app,
        &client,
        &context,
        skills,
        content_bytes,
        user_tokens,
        has_attachments,
    )
    .await?;
    with_state(app, |state| context.require_current(state))??;
    Ok(DraftCheck {
        context: context.usage(
            &client,
            user_tokens,
            &skills,
            memory.as_ref(),
            has_attachments,
        ),
        error,
    })
}

#[tauri::command]
pub(crate) async fn assistant_send(
    window: WebviewWindow,
    scope_id: u64,
    presentation_revision: u64,
    revision: u64,
) -> Result<Option<Usage>, String> {
    let owner = window_presentation(window.label())?;
    let app = window.app_handle().clone();
    let submission = update(&app, |state| {
        state.reserve_submission(owner, scope_id, presentation_revision, revision)
    })?;
    let id = submission.id;
    let result = send_reserved_draft(&app, submission).await;
    let _ = update(&app, |state| state.abandon_submission(id));
    result
}

async fn send_reserved_draft(
    app: &AppHandle,
    submission: Submission,
) -> Result<Option<Usage>, String> {
    let Submission { id, parts } = submission;
    let client = Arc::new(model_preferences(app)?.chat_model()?);
    let (draft_context, draft, skills) = resolve_draft(app, &client, &parts).await?;
    with_state(app, |state| state.require_submission(id))??;
    let supports_images = client.supports_attachment_images();
    let items = draft.items.clone();
    let attachment_budget = draft_context.attachment_budget;
    let loaded = tauri::async_runtime::spawn_blocking(move || {
        draft.load(supports_images, attachment_budget)
    })
    .await
    .map_err(|_| "暂时无法读取附件")?
    .map_err(|failure| attachment_failure(app, draft_context.scope, id, failure))?;
    if skills.has_loaded() && loaded.prompt.len() > attachment_budget {
        return Err("Skill 和消息超过本轮可用上下文，请减少引用或缩短对话".into());
    }
    let images = attachments::encode_images(&client, loaded.images)
        .await
        .map_err(|failure| attachment_failure(app, draft_context.scope, id, failure))?;
    let content_bytes = loaded.prompt.len();
    let user = if images.is_empty() {
        ChatMessage::User(loaded.prompt)
    } else {
        ChatMessage::UserWithImages {
            content: loaded.prompt,
            images,
        }
    };
    let user_tokens = context::message_tokens(
        &user,
        client
            .context_window()
            .map_or(0, |window| window.image_tokens),
    );
    let has_attachments = !items.is_empty();
    let memory_reply = memory::protect_reply(app).await;
    let (skills, memory) = prepare_additions(
        app,
        &client,
        &draft_context,
        skills,
        content_bytes,
        user_tokens,
        has_attachments,
    )
    .await?;
    let usage = draft_context.usage(
        &client,
        user_tokens,
        &skills,
        memory.as_ref(),
        has_attachments,
    );
    if usage.blocked {
        with_state(app, |state| {
            state.require_submission(id)?;
            draft_context.require_current(state)
        })??;
        return Ok(Some(usage));
    }
    let context = update(app, |state| {
        draft_context.require_current(state)?;
        if !state.attachments.contains(&items) {
            return Err("发送期间附件已移除，请检查后重试".into());
        }
        let mut context = state.start_submission(
            id,
            loaded.display,
            draft_context.system_prompt,
            parts,
            &items,
        )?;
        if let Some(archives) = &mut context.archive_context {
            let archive_app = app.clone();
            let scope = draft_context.scope;
            archives.set_validator(move |ids| {
                with_state(&archive_app, |state| {
                    require_scope(state, scope)?;
                    state.require_archive_sources(ids, super::persistence::now())
                })?
            });
        }
        context.skills = skills;
        context.memory = memory;
        context.document_collection = draft_context.document_collection;
        if has_attachments {
            state.set_latest_memory_context(loaded.reference.clone());
            context.user_reference = Some(loaded.reference);
            context.user_content = Some(user);
        }
        Ok(context)
    })?;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        run_reply(app, context, client, loaded.text_edits).await;
        drop(memory_reply);
    });
    Ok(None)
}

async fn run_reply(
    app: AppHandle,
    mut context: TurnContext,
    client: Arc<ChatClient>,
    text_edits: BTreeMap<usize, tools::TextSnapshot>,
) {
    let id = context.id;
    let app = &app;
    let scope = with_state(app, Session::scope_id).ok();
    let clock = context.clock.local;
    let evolution_client = Arc::clone(&client);
    let evolution_request = context.text.clone();
    let mut evolution_history = context
        .history
        .iter()
        .rev()
        .take(16)
        .cloned()
        .collect::<Vec<_>>();
    if context.has_history_summary && context.history.len() > 16 {
        evolution_history.extend(context.history.first().cloned());
    }
    let connection = read_required_key(app, client.provider()).await;
    let attachment_edits = TurnEdits {
        intent: context.text.clone(),
        system_prompt: format!("{}{}", context.system_prompt, context.skills.prompt()),
        history: if text_edits.is_empty() {
            Vec::new()
        } else {
            context.history.clone()
        },
        files: text_edits,
    };
    let tool_key = connection.as_ref().ok().cloned();
    let connection = std::future::ready(connection.map(|key| (client.clone(), key)));
    let client = client.as_ref();
    let attachment_edits = &attachment_edits;
    let tool_key = tool_key.as_deref();
    context.web_search = tool_key.and_then(|key| tools::web_search::Turn::new(client, key));
    let tool_set = tools::BuiltinTools::new(context.web_search.as_ref());
    let tool_set = &tool_set;
    let requests = context.requests.clone();
    let requests = requests.as_ref();
    let archive_permits = Mutex::new(BTreeMap::new());
    let archive_permits = &archive_permits;
    let archive_readers = Mutex::new(BTreeMap::new());
    let archive_readers = &archive_readers;
    let result = turn::run(
        context,
        connection,
        |text| {
            let _ = update(app, |state| state.append_reply(id, text));
        },
        |call, cancel, room| async move {
            if tool_history::is_lookup(&call.name) {
                if let Some(source) = archive::Lookup::parse(&call)? {
                    let (access, title) =
                        with_archive_reader(app, &source, archive_readers, |state, reader| {
                            Ok((source.access(reader)?, state.archive_title(source.id)))
                        })?;
                    authorize_archive_read(app, id, &call, &cancel, archive_permits, access, title)
                        .await?;
                    if cancel.is_cancelled() {
                        return Err(tools::CANCELLED.into());
                    }
                    return with_archive_reader(app, &source, archive_readers, |_, reader| {
                        reader.execute(source.call.clone(), room)
                    });
                }
                let access = with_state(app, |state| state.archive_lookup_access(&call))??;
                authorize_archive_read(app, id, &call, &cancel, archive_permits, access, None)
                    .await?;
                return Ok(String::new());
            }
            update(app, |state| state.record_tool_start(id, &call))?;
            let result = async {
                if let Some(request) = tools::reminders::prepare(&call) {
                    let request = request?;
                    let app = app.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        use crate::countdown::{desktop, Clock};
                        super::execution::with_commit(&cancel, &cancel, || {
                            Ok(request.execute(
                                Clock::now,
                                |request| desktop::create(&app, request),
                                || desktop::list(&app),
                                |id| desktop::cancel(&app, id),
                            ))
                        })
                        .map_err(str::to_owned)?
                    })
                    .await
                    .map_err(|_| "倒计时工具执行失败".to_string())?
                } else if let Some(content) = attachment_edits.read(&call)? {
                    Ok(content)
                } else if let Some(edit) = tools::attachment_edit(&call)? {
                    let key = tool_key.ok_or("暂时无法读取 API Key")?;
                    execute_attachment_edit(
                        app,
                        id,
                        &call.id,
                        edit,
                        &cancel,
                        attachment_edits,
                        EditModel {
                            client,
                            key,
                            requests,
                        },
                    )
                    .await
                } else {
                    execute_tool(app, id, &call, &cancel, tool_set).await
                }
            }
            .await;
            update(app, |state| state.record_tool_end(id, &call.id, &result))?;
            result
        },
    )
    .await;
    let observation = scope
        .zip(result.as_ref().ok())
        .map(|(scope, turn)| evolution::Observation {
            session: scope,
            turn: id,
            clock,
            request: evolution_request,
            answer: turn
                .messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    ChatMessage::Assistant(text) => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default(),
            context: evolution_history.into_iter().rev().collect(),
            tools: turn.tool_observations.clone(),
            skills: turn.skill_revisions.clone(),
        });
    let committed = update(app, |state| {
        state.finish_reply_with_memory(id, result, |staged| memory::commit_turn(app, id, staged))
    });
    if let (Ok(()), Some(observation), Some(key)) = (committed, observation, tool_key) {
        evolution::schedule(app.clone(), evolution_client, key.to_owned(), observation);
    }
}

fn with_archive_reader<T>(
    app: &AppHandle,
    source: &archive::Lookup,
    readers: &Mutex<BTreeMap<u64, tool_history::Archive>>,
    action: impl FnOnce(&Session, &tool_history::Archive) -> Result<T, String>,
) -> Result<T, String> {
    with_state(app, |state| {
        let now = super::persistence::now();
        state.require_archive_source(source.id, now)?;
        let mut readers = readers.lock().map_err(|_| "归档原文暂不可用")?;
        let reader = match readers.entry(source.id) {
            std::collections::btree_map::Entry::Occupied(reader) => reader.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(state.read_archive(source.id, now)?)
            }
        };
        action(state, reader)
    })?
}

async fn authorize_archive_read(
    app: &AppHandle,
    turn: u64,
    call: &ToolCall,
    cancel: &CancellationToken,
    permits: &Mutex<BTreeMap<String, CancellationToken>>,
    access: Option<tool_history::LookupAccess>,
    source_title: Option<String>,
) -> Result<(), String> {
    let Some(scope) = access else {
        return Ok(());
    };
    {
        let mut permits = permits.lock().map_err(|_| "归档授权暂不可用")?;
        if scope.continuing {
            return if !cancel.is_cancelled()
                && permits
                    .get(&scope.key)
                    .is_some_and(|permit| !permit.is_cancelled())
            {
                Ok(())
            } else {
                Err("归档授权已失效，请从第一页重新申请".into())
            };
        }
        permits.remove(&scope.key);
    }
    update(app, |state| {
        state.register_approval_preview(
            turn,
            &call.id,
            ApprovalPreview::ConversationArchive(ArchiveApproval {
                started_at: state.started_at(),
                source_title,
                description: scope.description,
            }),
        )
    })?;
    let request = PermissionRequest {
        invocation_id: call.id.clone(),
        tool_name: call.name.clone(),
        requirement: PermissionRequirement::ConversationArchive(scope.key.clone()),
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(tools::CANCELLED.into()),
        result = tools::authorize_tool(request, |request| async move { tool_authorization(app, turn, request) }) => result,
    };
    update(app, |state| state.finish_tool(turn, &call.id, None))?;
    let authorized = result?;
    permits
        .lock()
        .map_err(|_| "归档授权暂不可用")?
        .insert(scope.key, authorized.validity);
    Ok(())
}

pub(super) async fn read_required_key(
    app: &AppHandle,
    provider: &Provider,
) -> Result<String, String> {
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
    tool_set: &tools::BuiltinTools,
) -> Result<String, String> {
    let mut result = tool_set
        .execute(
            call,
            cancel,
            |invocation, preview| {
                update(app, |state| {
                    state.register_approval_preview(turn, invocation, preview)
                })
            },
            |request| async move { tool_authorization(app, turn, request) },
        )
        .await;
    let web_search = result
        .as_mut()
        .ok()
        .and_then(|output| output.web_search.take());
    update(app, |state| state.finish_tool(turn, &call.id, web_search))?;
    result.map(|output| output.model)
}

fn tool_authorization(
    app: &AppHandle,
    turn: u64,
    request: PermissionRequest,
) -> Result<super::permissions::Authorization, String> {
    app.state::<PreferencesState>()
        .read_assistant(|settings| {
            update(app, |state| {
                state.authorize_tool(turn, request, &settings.tool_permissions)
            })
        })
        .map_err(|_| "无法读取工具权限")?
}

async fn execute_attachment_edit(
    app: &AppHandle,
    turn: u64,
    invocation: &str,
    edit: tools::AttachmentEdit,
    cancel: &CancellationToken,
    edits: &TurnEdits,
    model: EditModel<'_>,
) -> Result<String, String> {
    let request = edit.permission(edits.file(&edit)?.path.clone(), invocation);
    update(app, |state| {
        state.register_approval_preview(turn, invocation, edit.preview())
    })?;
    let permission = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(tools::CANCELLED.into()),
        result = tools::authorize_tool(request, |request| async move {
            tool_authorization(app, turn, request)
        }) => result,
    };
    let _ = update(app, |state| {
        state.remove_approval_preview(turn, invocation);
        Ok(())
    });
    let permission = permission?.validity;
    let result = edits
        .apply(edit, model, cancel, &permission, |path, can_force| {
            update(app, |state| {
                state.begin_attachment_conflict(turn, path, can_force)
            })
            .map(|(_, receive)| receive)
        })
        .await;
    let _ = update(app, |state| {
        state.clear_attachment_conflict(turn);
        Ok(())
    });
    result
}
