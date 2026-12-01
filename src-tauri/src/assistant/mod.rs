mod approval;
pub(crate) mod desktop;
mod permissions;
mod tools;
mod trace;
use crate::{
    app_preferences::{
        model_preferences, open_settings_window_at, PreferencesState, WINDOW as SETTINGS_WINDOW,
    },
    model::{ChatClient, ChatMessage, Completion, Provider, ToolCall},
    platform::dialogs::pick_folder,
    settings::save_settings,
};
use approval::{ApprovalCard, ApprovalPreviews};
use permissions::{ApprovalDecision, PermissionRequest, Permissions, SessionGrant};
pub(crate) use permissions::{ToolPermissions, ToolPermissionsPatch};

use serde::Serialize;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;
pub(crate) use trace::TraceStatus;
use trace::{TraceContext, TraceLog};

pub(crate) const WINDOW: &str = "assistant";
const STATE_EVENT: &str = "deskmon-assistant-state";
const MAX_CONTEXT_TURNS: usize = 12;
const MAX_MESSAGE_BYTES: usize = 24_000;
const MAX_TOOL_ROUNDS: u64 = 3;
const CANCELLED: &str = tools::CANCELLED;

#[derive(Default)]
pub(crate) struct Assistant {
    state: Mutex<Session>,
    key_access: Mutex<()>,
}

#[derive(Default)]
struct Session {
    trace: TraceLog,
    revision: u64,
    scope_id: u64,
    next_id: u64,
    key_status: Option<KeyStatus>,
    messages: Vec<Message>,
    history: Vec<Vec<ChatMessage>>,
    permissions: Permissions,
    approval_previews: ApprovalPreviews,
    reply: Option<Reply>,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    role: &'static str,
    text: String,
    total_tokens: Option<u64>,
    completed: bool,
}

struct TurnResult {
    messages: Vec<ChatMessage>,
    total_tokens: Option<u64>,
}

struct Reply {
    id: u64,
    cancel: CancellationToken,
    display_index: Option<usize>,
}

struct TurnContext {
    id: u64,
    trace: TraceContext,
    text: String,
    system_prompt: String,
    history: Vec<ChatMessage>,
    cancel: CancellationToken,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyStatus {
    configured: bool,
    provider_name: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    revision: u64,
    scope_id: u64,
    key_configured: bool,
    provider_name: Option<String>,
    messages: Vec<Message>,
    reply_running: bool,
    error: Option<String>,
    approval: Option<ApprovalCard>,
    session_grants: Vec<SessionGrant>,
}

#[derive(Clone, Serialize)]
pub(crate) struct PermissionSnapshot {
    revision: u64,
    grants: Vec<SessionGrant>,
}
impl Session {
    fn permission_snapshot(&self) -> PermissionSnapshot {
        PermissionSnapshot {
            revision: self.permissions.grants_revision(),
            grants: self.permissions.grants(),
        }
    }
}

impl Session {
    fn trace_scope(&self) -> TraceContext {
        self.trace.scope(self.scope_id)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            revision: self.revision,
            scope_id: self.scope_id,
            key_configured: self
                .key_status
                .as_ref()
                .is_some_and(|status| status.configured),
            provider_name: self
                .key_status
                .as_ref()
                .map(|status| status.provider_name.clone()),
            messages: self.messages.clone(),
            reply_running: self.reply.is_some(),
            error: self.error.clone(),
            approval: self
                .permissions
                .pending()
                .map(|pending| self.approval_previews.card(&pending)),
            session_grants: self.permissions.grants(),
        }
    }

    fn cancel_reply(&mut self) {
        self.permissions.cancel_pending();
        self.approval_previews.clear();
        if let Some(reply) = self.reply.take() {
            if let Some(index) = reply.display_index {
                self.messages[index].completed = true;
            }
            self.trace_scope()
                .turn(reply.id)
                .record("cancel_requested", || json!({}));
            tools::cancel_tool_execution(&reply.cancel);
        }
    }

    fn reset_chat(&mut self) {
        self.cancel_reply();
        self.permissions.clear();
        if !self.messages.is_empty() {
            self.trace_scope().record("session_ended", || json!({}));
        }
        self.scope_id += 1;
        self.messages.clear();
        self.history.clear();
        self.error = None;
    }

    fn begin_reply(&mut self, text: String, system_prompt: String) -> Result<TurnContext, String> {
        if self.reply.is_some() {
            return Err("请先停止当前回复".into());
        }

        self.next_id += 1;
        let id = self.next_id;
        let trace = self.trace_scope().turn(id);
        trace.record("turn_started", || json!({}));
        let cancel = CancellationToken::new();
        self.messages.push(Message {
            role: "user",
            text: text.clone(),
            total_tokens: None,
            completed: false,
        });
        self.error = None;
        self.reply = Some(Reply {
            id,
            cancel: cancel.clone(),
            display_index: None,
        });
        Ok(TurnContext {
            id,
            trace,
            text,
            system_prompt,
            history: self.history.iter().flatten().cloned().collect(),
            cancel,
        })
    }

    fn active_reply(&mut self, id: u64) -> Result<&mut Reply, String> {
        self.reply
            .as_mut()
            .filter(|reply| reply.id == id)
            .ok_or_else(|| "请求已结束".into())
    }

    fn append_reply(&mut self, id: u64, text: &str) -> Result<(), String> {
        let index = self.active_reply(id)?.display_index;
        if let Some(index) = index {
            self.messages[index].text.push_str(text);
        } else {
            let index = self.messages.len();
            self.messages.push(Message {
                role: "assistant",
                text: text.into(),
                total_tokens: None,
                completed: false,
            });
            self.active_reply(id)?.display_index = Some(index);
        }
        Ok(())
    }
}

pub(crate) fn tool_permissions_changed(app: &AppHandle) -> Result<(), String> {
    update(app, |state| {
        state.cancel_reply();
        state.permissions.invalidate();
        Ok(())
    })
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
        state.permissions.revoke(grant_id)?;
        state.cancel_reply();
        Ok(())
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
        let turn = state
            .permissions
            .pending_turn()
            .ok_or("这条授权请求已失效")?;
        state.active_reply(turn)?;
        state
            .permissions
            .resolve(approval_id, decision, directory.as_deref())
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
        let grants_revision = state.permissions.grants_revision();
        let result = f(&mut state)?;
        state.revision += 1;
        (
            result,
            state.snapshot(),
            (grants_revision != state.permissions.grants_revision())
                .then(|| state.permission_snapshot()),
        )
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

fn key_status(provider: &Provider, configured: bool) -> KeyStatus {
    KeyStatus {
        configured,
        provider_name: provider.name().into(),
    }
}

fn set_key_status(app: &AppHandle, status: KeyStatus) -> Result<(), String> {
    if !with_state(app, |state| state.key_status.as_ref() == Some(&status))? {
        update(app, |state| {
            state.key_status = Some(status);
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
    let _ = with_state(app, |state| state.trace.configure(directory, enabled));
}

#[tauri::command]
pub(crate) fn assistant_log_status(window: WebviewWindow) -> Result<TraceStatus, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    with_state(window.app_handle(), |state| state.trace.status())
}

#[tauri::command]
pub(crate) async fn assistant_set_log_enabled(
    window: WebviewWindow,
    enabled: bool,
) -> Result<TraceStatus, String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    let trace = with_state(&app, |state| state.trace.clone())?;
    tauri::async_runtime::spawn_blocking(move || {
        let app_state = app.state::<PreferencesState>();
        let mut settings = app_state.settings.lock().map_err(|_| "无法读取偏好设置")?;
        if enabled {
            trace.prepare_directory()?;
        }
        let mut updated = settings.clone();
        updated.assistant_trace_enabled = enabled;
        save_settings(&app, &updated).map_err(|_| "无法保存 AI 对话日志设置")?;
        trace.set_enabled(enabled);
        *settings = updated;
        Ok(trace.status())
    })
    .await
    .map_err(|_| "暂时无法更新 AI 对话日志设置")?
}

#[tauri::command]
pub(crate) async fn assistant_open_log_directory(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, SETTINGS_WINDOW)?;
    let trace = with_state(window.app_handle(), |state| state.trace.clone())?;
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
            let status = key_status(&provider, provider.key()?.is_some());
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
            set_key_status(&app, key_status(&provider, true))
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
                state.key_status = Some(key_status(&provider, false));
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
    if with_state(&app, |state| state.key_status.is_none())? {
        let provider = model_preferences(&app)?.provider()?;
        let provider_name = provider.name().to_owned();
        let access_app = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            with_key_access(&access_app, || {
                let configured = provider.key()?.is_some();
                set_key_status(&access_app, key_status(&provider, configured))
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
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_MESSAGE_BYTES {
        return Err("请输入消息，或缩短后再发送".into());
    }
    let app = window.app_handle().clone();
    let system_prompt = app
        .state::<PreferencesState>()
        .settings
        .lock()
        .map_err(|_| "无法读取 AI 对话设置")?
        .assistant_system_prompt
        .clone();
    let context = update(&app, |state| state.begin_reply(text.into(), system_prompt))?;
    tauri::async_runtime::spawn(run_reply(app, context));
    Ok(())
}

async fn run_reply(app: AppHandle, context: TurnContext) {
    let id = context.id;
    let trace = context.trace.clone();
    let cancel = context.cancel.clone();
    let result = run_with_key(&app, context).await;
    if let Err(error) = &result {
        if cancel.is_cancelled() {
            trace.record("turn_cancelled", || json!({"message":error}));
        } else {
            trace.record("turn_error", || json!({"message":error}));
        }
    }
    let _ = update(&app, |state| {
        let display_index = state.active_reply(id)?.display_index;
        state.reply = None;
        if let Some(index) = display_index {
            state.messages[index].completed = true;
        }
        match result {
            Ok(turn) => {
                if let Some(index) = display_index {
                    state.messages[index].total_tokens = turn.total_tokens;
                }
                state.history.push(turn.messages);
                if state.history.len() > MAX_CONTEXT_TURNS {
                    state.history.remove(0);
                }
                trace.record("turn_completed", || json!({}));
            }
            Err(error) => state.error = Some(error),
        }
        Ok(())
    });
}

async fn read_required_key(app: &AppHandle, provider: &Provider) -> Result<String, String> {
    let key_app = app.clone();
    let provider = provider.clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&key_app, || {
            let key = provider.key()?;
            set_key_status(&key_app, key_status(&provider, key.is_some()))?;
            key.ok_or_else(|| provider.missing_key_message())
        })
    })
    .await
    .map_err(|_| "暂时无法读取钥匙串".to_string())?
}

async fn run_with_key(app: &AppHandle, context: TurnContext) -> Result<TurnResult, String> {
    let connection = async {
        let client = model_preferences(app)?.chat_model()?;
        let key = read_required_key(app, client.provider()).await?;
        Ok::<_, String>((client, key))
    }
    .await;
    let trace = connection.as_ref().map_or_else(
        |_| context.trace.clone(),
        |(_, key)| context.trace.with_secret(key),
    );
    trace.record(
        "user_message",
        || json!({"role":"user","content":context.text}),
    );
    let (client, key) = connection?;
    let id = context.id;
    complete_turn(
        &client,
        &key,
        context,
        |text| {
            let _ = update(app, |state| state.append_reply(id, text));
        },
        |calls, cancel| execute_tools(app.clone(), id, calls, cancel),
    )
    .await
}

async fn complete_turn<F, Fut>(
    client: &ChatClient,
    key: &str,
    context: TurnContext,
    mut on_text: impl FnMut(&str) + Send,
    mut run_tools: F,
) -> Result<TurnResult, String>
where
    F: FnMut(Vec<ToolCall>, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<ChatMessage>, String>>,
{
    let mut messages = vec![ChatMessage::System(context.system_prompt)];
    messages.extend(context.history);
    let turn_start = messages.len();
    messages.push(ChatMessage::User(context.text));

    let mut call_ids = std::collections::HashSet::new();
    let mut total_tokens = Some(0_u64);
    let trace = context.trace.with_secret(key);
    let tools = tools::definitions();
    for request_id in 1..=MAX_TOOL_ROUNDS + 1 {
        let request = trace.request(request_id);
        let record = |event, payload: &dyn Fn() -> Value| request.record(event, payload);
        let completion = client
            .complete(
                key,
                &messages,
                &tools,
                &context.cancel,
                Some(&record),
                &mut on_text,
            )
            .await?;
        messages.push(completion.message());
        total_tokens = total_tokens
            .zip(completion.total_tokens())
            .and_then(|(total, tokens)| total.checked_add(tokens));
        match completion {
            Completion::Text { .. } => {
                on_text("");
                return Ok(TurnResult {
                    messages: messages.split_off(turn_start),
                    total_tokens,
                });
            }
            Completion::ToolCalls { calls, .. } => {
                if request_id > MAX_TOOL_ROUNDS {
                    break;
                }
                if !calls.iter().all(|call| call_ids.insert(call.id.clone())) {
                    return Err(format!("{} 返回了重复的工具调用", client.provider().name()));
                }
                messages.extend(run_tools(calls, context.cancel.clone()).await?);
            }
        }
    }
    Err("这轮对话的工具调用次数已达到上限".into())
}

#[cfg(test)]
async fn execute_unchecked_tools(
    calls: Vec<ToolCall>,
    cancel: &CancellationToken,
) -> Result<Vec<ChatMessage>, String> {
    let worker_cancel = cancel.clone();
    let worker = tauri::async_runtime::spawn_blocking(move || {
        calls
            .into_iter()
            .map(|call| {
                if worker_cancel.is_cancelled() {
                    return Err(CANCELLED.into());
                }
                let content = tools::execute(&call.name, &call.arguments)
                    .unwrap_or_else(|error| json!({"error":error}).to_string());
                Ok(ChatMessage::ToolResult {
                    call_id: call.id,
                    content,
                })
            })
            .collect()
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(CANCELLED.into()),
        result = worker => result.map_err(|_| "暂时无法执行工具")?,
    }
}

async fn execute_tools(
    app: AppHandle,
    turn: u64,
    calls: Vec<ToolCall>,
    cancel: CancellationToken,
) -> Result<Vec<ChatMessage>, String> {
    let mut messages = Vec::new();
    for call in calls {
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        let result = execute_tool(&app, turn, &call, &cancel).await;
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        let content = result.unwrap_or_else(|error| json!({"error":error}).to_string());
        messages.push(ChatMessage::ToolResult {
            call_id: call.id,
            content,
        });
    }
    Ok(messages)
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
                state.active_reply(turn)?;
                state.approval_previews.register(turn, invocation, preview);
                Ok(())
            })
        },
        |request: PermissionRequest| async move {
            let shared = app.state::<PreferencesState>();
            let settings = shared.settings.lock().map_err(|_| "无法读取工具权限")?;
            update(app, |state| {
                state.active_reply(turn)?;
                state
                    .permissions
                    .authorize(turn, request, &settings.assistant_tool_permissions)
            })
        },
    )
    .await;
    let _ = update(app, |state| {
        state.approval_previews.remove(turn, &call.id);
        Ok(())
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use approval::ApprovalPreview;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        thread,
        time::Duration,
    };

    use permissions::Authorization;

    async fn execute_tool_with_callbacks<P, F, Fut>(
        call: &ToolCall,
        cancel: &CancellationToken,
        present: P,
        authorize: F,
    ) -> Result<String, String>
    where
        P: FnOnce(&str, ApprovalPreview) -> Result<(), String>,
        F: FnOnce(PermissionRequest) -> Fut,
        Fut: std::future::Future<Output = Result<CancellationToken, String>>,
    {
        tools::execute_call(call, cancel, present, |request| async move {
            authorize(request).await.map(|validity| Authorization {
                validity,
                decision: None,
            })
        })
        .await
    }

    async fn execute_tool_with_authorizer<F, Fut>(
        call: &ToolCall,
        cancel: &CancellationToken,
        authorize: F,
    ) -> Result<String, String>
    where
        F: FnOnce(PermissionRequest) -> Fut,
        Fut: std::future::Future<Output = Result<CancellationToken, String>>,
    {
        execute_tool_with_callbacks(call, cancel, |_, _| Ok(()), authorize).await
    }

    async fn complete_turn(
        client: &ChatClient,
        key: &str,
        context: TurnContext,
        on_text: impl FnMut(&str) + Send,
    ) -> Result<TurnResult, String> {
        super::complete_turn(client, key, context, on_text, |calls, cancel| async move {
            execute_unchecked_tools(calls, &cancel).await
        })
        .await
    }

    #[tokio::test]
    async fn presentation_and_permission_requests_use_separate_channels() {
        use std::sync::{Arc, Mutex};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "old").unwrap();
        let call = ToolCall {
            id: "call_edit".into(),
            name: "edit_file".into(),
            arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
        };
        let session = Arc::new(Mutex::new(Session::default()));
        let turn = session
            .lock()
            .unwrap()
            .begin_reply("edit".into(), "prompt".into())
            .unwrap()
            .id;
        let presented = session.clone();
        let authorized = session.clone();
        let result = execute_tool_with_callbacks(
            &call,
            &CancellationToken::new(),
            move |invocation, preview| {
                assert_eq!(invocation, "call_edit");
                presented
                    .lock()
                    .unwrap()
                    .approval_previews
                    .register(turn, invocation, preview);
                Ok(())
            },
            move |request| async move {
                assert_eq!(request.invocation_id, "call_edit");
                let (waiting, token) = {
                    let mut state = authorized.lock().unwrap();
                    let waiting = state.permissions.request(turn, request);
                    let card = state.snapshot().approval.unwrap();
                    let value = serde_json::to_value(&card).unwrap();
                    assert_eq!(value["oldText"], "old");
                    assert_eq!(value["newText"], "new");
                    state
                        .permissions
                        .resolve(card.id, ApprovalDecision::Once, None)
                        .unwrap();
                    (waiting, state.permissions.revision_cancel())
                };
                assert!(waiting.await.unwrap());
                Ok(token)
            },
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["changed"],
            true
        );
        assert!(session.lock().unwrap().snapshot().approval.is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
    }

    #[test]
    fn cancel_clears_pending_authorization_and_its_preview() {
        let mut state = Session::default();
        let turn = state
            .begin_reply("edit".into(), "prompt".into())
            .unwrap()
            .id;
        state.approval_previews.register(
            turn,
            "call_edit",
            ApprovalPreview::TextReplacement {
                old_text: "private old".into(),
                new_text: "private new".into(),
            },
        );
        let _waiting = state.permissions.request(
            turn,
            PermissionRequest {
                invocation_id: "call_edit".into(),
                tool_name: "edit_file".into(),
                requirement: permissions::PermissionRequirement::File {
                    path: "/project/a".into(),
                    access: permissions::FileAccess::Write,
                },
            },
        );
        assert!(state.snapshot().approval.is_some());
        state.cancel_reply();
        assert!(state.snapshot().approval.is_none());
        assert!(state.approval_previews.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unified_gate_denies_every_tool_before_opening_or_reading_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.bin");
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        for (name, args, access) in [
            (
                "read_file",
                json!({"path":path}),
                permissions::FileAccess::Read,
            ),
            (
                "search_file",
                json!({"path":path,"query":"old"}),
                permissions::FileAccess::Read,
            ),
            (
                "edit_file",
                json!({"path":path,"old_text":"old","new_text":"new"}),
                permissions::FileAccess::Write,
            ),
        ] {
            let call = ToolCall {
                id: "call_test".into(),
                name: name.into(),
                arguments: args.to_string(),
            };
            let result = execute_tool_with_authorizer(
                &call,
                &CancellationToken::new(),
                |requirements| async move {
                    assert!(matches!(requirements.requirement,permissions::PermissionRequirement::File {access:declared,..} if declared==access));
                    assert_eq!(requirements.tool_name, name);
                    Err("denied by unified gate".into())
                },
            )
            .await;
            assert_eq!(result.unwrap_err(), "denied by unified gate");
        }
    }

    #[tokio::test]
    async fn unified_gate_waits_for_approval_and_rejects_a_changed_edit_target() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "old").unwrap();
        let call = ToolCall {
            id: "call_test".into(),
            name: "edit_file".into(),
            arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
        };
        let (requested, request) = tokio::sync::oneshot::channel();
        let (approve, approval) = tokio::sync::oneshot::channel();
        let cancel = CancellationToken::new();
        let execution = execute_tool_with_authorizer(&call, &cancel, |requirements| async move {
            requested
                .send(requirements)
                .unwrap_or_else(|_| panic!("missing request observer"));
            approval.await.unwrap()
        });
        let decide = async {
            let requirements = request.await.unwrap();
            assert_eq!(requirements.invocation_id, "call_test");
            assert!(matches!(
                requirements.requirement,
                permissions::PermissionRequirement::File {
                    access: permissions::FileAccess::Write,
                    ..
                }
            ));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
            std::fs::write(&path, "outside change").unwrap();
            approve.send(Ok(CancellationToken::new())).unwrap();
        };
        let (result, _) = tokio::join!(execution, decide);
        assert!(result.unwrap_err().contains("文件内容已变化"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "outside change");
    }

    #[tokio::test]
    async fn unified_gate_can_cancel_while_waiting_and_will_not_run_a_revoked_operation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "old").unwrap();
        let call = ToolCall {
            id: "call_test".into(),
            name: "edit_file".into(),
            arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
        };
        let cancel = CancellationToken::new();
        let (requested, request) = tokio::sync::oneshot::channel();
        let execution = execute_tool_with_authorizer(&call, &cancel, |_| async move {
            requested.send(()).unwrap();
            std::future::pending::<Result<CancellationToken, String>>().await
        });
        let stop = async {
            request.await.unwrap();
            tools::cancel_tool_execution(&cancel);
        };
        let (result, _) = tokio::join!(execution, stop);
        assert_eq!(result.unwrap_err(), CANCELLED);
        let revoked = CancellationToken::new();
        revoked.cancel();
        let result = execute_tool_with_authorizer(&call, &CancellationToken::new(), |_| async {
            Ok(revoked)
        })
        .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[tokio::test]
    async fn unified_gate_passes_authorized_read_search_and_edit_results_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "old").unwrap();
        for (name, args) in [
            ("read_file", json!({"path":path})),
            ("search_file", json!({"path":path,"query":"old"})),
            (
                "edit_file",
                json!({"path":path,"old_text":"old","new_text":"new"}),
            ),
        ] {
            let call = ToolCall {
                id: "call_test".into(),
                name: name.into(),
                arguments: args.to_string(),
            };
            let result =
                execute_tool_with_authorizer(&call, &CancellationToken::new(), |_| async {
                    Ok(CancellationToken::new())
                })
                .await
                .unwrap();
            if name == "read_file" {
                assert_eq!(result, "old");
            } else if name == "search_file" {
                assert_eq!(
                    serde_json::from_str::<Value>(&result).unwrap()["matched_lines"],
                    1
                );
            } else {
                assert_eq!(
                    serde_json::from_str::<Value>(&result).unwrap()["changed"],
                    true
                );
            }
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn assistant_trace_redacts_the_active_key_in_requests_and_stream_events() {
        const KEY: &str = "endpoint-credential-example";
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("assistant");
        let mut state = Session::default();
        state.trace.configure(Some(directory.clone()), true);
        let context = state
            .begin_reply(format!("echo {KEY}"), "prompt".into())
            .unwrap();
        let turn_id = context.id;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (socket, _) = recv_request(&listener);
            reply(socket, json!({"content":KEY}), "stop");
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        complete_turn(&client, KEY, context, |_| {}).await.unwrap();
        server.join().unwrap();
        assert!(state.trace.status().error.is_none());
        let path = std::fs::read_dir(directory)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(!raw.contains(KEY));
        let events: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let request = events
            .iter()
            .find(|event| event["type"] == "llm_request")
            .unwrap();
        assert_eq!(
            request["data"]["body"]["messages"][1]["content"],
            "echo [REDACTED]"
        );
        let stream = events
            .iter()
            .find(|event| event["type"] == "llm_stream")
            .unwrap();
        assert_eq!(stream["turnId"], turn_id);
        assert_eq!(
            stream["data"]["event"]["choices"][0]["delta"]["content"],
            "[REDACTED]"
        );
    }

    #[tokio::test]
    async fn the_model_turn_waits_for_file_approval_before_reading_and_continuing() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "approved body").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let arguments = json!({"path":path}).to_string();
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let server = thread::spawn(move || {
            let (socket, _) = recv_request(&listener);
            counted.fetch_add(1, Ordering::SeqCst);
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":"call_read","type":"function",
                    "function":{"name":"read_file","arguments":arguments}
                }]}),
                "tool_calls",
            );
            let (socket, body) = recv_request(&listener);
            counted.fetch_add(1, Ordering::SeqCst);
            assert_eq!(body["messages"][3]["content"], "approved body");
            reply(socket, json!({"content":"已读取。"}), "stop");
        });
        let permissions = Arc::new(Mutex::new(Permissions::default()));
        let executor_permissions = permissions.clone();
        let (requested, card) = tokio::sync::oneshot::channel();
        let mut requested = Some(requested);
        let mut state = Session::default();
        let context = state
            .begin_reply(
                "读取文件".into(),
                crate::model::DEFAULT_SYSTEM_PROMPT.into(),
            )
            .unwrap();
        let turn_id = context.id;
        let client = ChatClient::for_test(endpoint).unwrap();
        let conversation = super::complete_turn(
            &client,
            "sk-test",
            context,
            |_| {},
            move |calls, cancel| {
                let permissions = executor_permissions.clone();
                let requested = requested.take().unwrap();
                async move {
                    let call = calls.into_iter().next().unwrap();
                    let content = tools::execute_call(
                        &call,
                        &cancel,
                        |_, _| Ok(()),
                        move |request| async move {
                            let (authorization, id) = {
                                let mut permissions = permissions.lock().unwrap();
                                let authorization = permissions.authorize(
                                    turn_id,
                                    request,
                                    &ToolPermissions::default(),
                                )?;
                                assert!(authorization.decision.is_some());
                                (authorization, permissions.pending().unwrap().id)
                            };
                            requested.send(id).unwrap();
                            Ok(authorization)
                        },
                    )
                    .await?;
                    Ok(vec![ChatMessage::ToolResult {
                        call_id: call.id,
                        content,
                    }])
                }
            },
        );
        let approval = async {
            let id = card.await.unwrap();
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            permissions
                .lock()
                .unwrap()
                .resolve(id, ApprovalDecision::Once, None)
                .unwrap();
        };
        let (result, _) = tokio::join!(conversation, approval);
        server.join().unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(
            result.unwrap().messages.last(),
            Some(&ChatMessage::Assistant("已读取。".into()))
        );
    }

    #[test]
    fn a_reset_invalidates_old_reply_events() {
        let mut state = Session::default();
        let first = state
            .begin_reply("你好".into(), crate::model::DEFAULT_SYSTEM_PROMPT.into())
            .unwrap();
        state.reset_chat();
        assert!(first.cancel.is_cancelled());
        assert!(state.append_reply(first.id, "过期回复").is_err());
        assert!(state.snapshot().messages.is_empty());
        assert!(!state.snapshot().reply_running);
    }

    fn recv_request(listener: &TcpListener) -> (BufReader<TcpStream>, Value) {
        let start = std::time::Instant::now();
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(5) =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture request not received: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (reader, serde_json::from_slice(&body).unwrap())
    }

    fn reply(socket: BufReader<TcpStream>, delta: Value, finish: &str) {
        let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        reply_events(socket, &[event]);
    }

    fn reply_events(mut socket: BufReader<TcpStream>, events: &[Value]) {
        let mut payload = String::new();
        for event in events {
            payload.push_str(&format!("data: {event}\n\n"));
        }
        payload.push_str("data: [DONE]\n\n");
        write!(socket.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
    }

    #[tokio::test]
    async fn sends_search_results_back_to_the_model_with_all_tools() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "unrelated\na\nb\nneedle\nc\nd\nmore unrelated").unwrap();
        let user_text = format!("在 `{}` 中搜索 needle", path.display());
        let arguments = json!({"path":path,"query":"needle"}).to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (socket, first) = recv_request(&listener);
            assert_eq!(first["tools"][2]["function"]["name"], "search_file");
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":"call_search","type":"function",
                    "function":{"name":"search_file","arguments":arguments}
                }]}),
                "tool_calls",
            );
            let (socket, second) = recv_request(&listener);
            assert_eq!(first["tools"], second["tools"]);
            let result = &second["messages"][3];
            assert_eq!(result["tool_call_id"], "call_search");
            let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["matches"][0]["line_number"], 4);
            assert_eq!(result["matches"][0]["context"], "a\nb\nneedle\nc\nd");
            reply(socket, json!({"content":"在第 4 行找到了。"}), "stop");
        });
        let mut state = Session::default();
        let context = state
            .begin_reply(user_text, crate::model::DEFAULT_SYSTEM_PROMPT.into())
            .unwrap();
        let client = ChatClient::for_test(endpoint).unwrap();
        let turn = complete_turn(&client, "sk-test", context, |_| {})
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            turn.messages.last(),
            Some(&ChatMessage::Assistant("在第 4 行找到了。".into()))
        );
    }

    #[tokio::test]
    async fn compatible_provider_completes_a_read_then_edit_tool_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        std::fs::write(&path, "before\nold\nafter").unwrap();
        let path_string = path.to_str().unwrap().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let replacement = "修改后的正文".repeat(500);
        let expected = replacement.clone();
        let server = thread::spawn(move || {
            let (socket, first) = recv_request(&listener);
            assert_eq!(first["model"], "configured-chat");
            assert!(first.get("thinking").is_none());
            assert!(first.get("stream_options").is_none());
            assert_eq!(first["tools"][1]["function"]["name"], "edit_file");
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":"call_read","type":"function",
                    "function":{"name":"read_file","arguments":json!({"path":path_string}).to_string()}
                }]}),
                "tool_calls",
            );
            let (socket, second) = recv_request(&listener);
            assert_eq!(second["tools"], first["tools"]);
            assert_eq!(second["messages"][3]["content"], "before\nold\nafter");
            let arguments =
                json!({"path":path_string,"old_text":"old","new_text":replacement}).to_string();
            assert!(arguments.len() > 4096);
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":"call_edit","type":"function",
                    "function":{"name":"edit_file","arguments":arguments}
                }]}),
                "tool_calls",
            );
            let (socket, third) = recv_request(&listener);
            assert_eq!(third["tools"], first["tools"]);
            let result = &third["messages"][5];
            assert_eq!(result["role"], "tool");
            assert_eq!(result["tool_call_id"], "call_edit");
            let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["changed"], true);
            assert_eq!(result["replacements"], 1);
            reply(socket, json!({"content":"文件已修改。"}), "stop");
        });
        let mut state = Session::default();
        let context = state
            .begin_reply(
                format!("修改 `{}` 中的 old", path.display()),
                crate::model::DEFAULT_SYSTEM_PROMPT.into(),
            )
            .unwrap();
        let client = ChatClient::for_compatible_test(endpoint).unwrap();
        let result = complete_turn(&client, "sk-test", context, |_| {})
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            result.messages.last(),
            Some(&ChatMessage::Assistant("文件已修改。".into()))
        );
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("before\n{expected}\nafter")
        );
    }

    #[tokio::test]
    async fn a_folder_request_starts_an_ordinary_chat_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let text = "帮我整理下载文件夹";
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            assert_eq!(body["tools"].as_array().unwrap().len(), 3);
            assert_eq!(body["tools"][0]["function"]["name"], "read_file");
            assert_eq!(
                body["tools"][0]["function"]["parameters"]["required"],
                json!(["path"])
            );
            assert_eq!(
                body["messages"],
                json!([
                    {"role":"system", "content":crate::model::DEFAULT_SYSTEM_PROMPT},
                    {"role":"user", "content":"你好"},
                    {"role":"assistant", "content":"有什么可以帮你？"},
                    {"role":"user", "content":text},
                ])
            );
            reply(socket, json!({"content":"我可以提供整理建议。"}), "stop");
        });

        let mut state = Session::default();
        state.history.push(vec![
            ChatMessage::User("你好".into()),
            ChatMessage::Assistant("有什么可以帮你？".into()),
        ]);
        let context = state
            .begin_reply(text.into(), crate::model::DEFAULT_SYSTEM_PROMPT.into())
            .unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].text, text);
        let id = context.id;
        let client = ChatClient::for_test(endpoint).unwrap();
        let messages = complete_turn(&client, "sk-test", context, |chunk| {
            state.append_reply(id, chunk).unwrap();
        })
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(state.messages[1].text, "我可以提供整理建议。");
        assert_eq!(
            messages.messages[1],
            ChatMessage::Assistant(state.messages[1].text.clone())
        );
        assert!(messages.total_tokens.is_none());
    }

    #[tokio::test]
    async fn reads_the_user_path_after_a_fragmented_tool_call_and_preserves_the_turn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("我的 笔记.txt");
        let user_path = path.to_string_lossy().into_owned();
        let prompt = format!("总结 `{user_path}`。");
        let mut state = Session::default();
        let file_text = "这是最新的文件正文。\n第二行。";
        std::fs::write(path, file_text).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let expected = json!({"role":"tool","tool_call_id":"call_read","content":file_text});
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            let definitions = &body["tools"];
            assert_eq!(definitions.as_array().unwrap().len(), 3);
            assert_eq!(definitions[0]["function"]["name"], "read_file");
            assert_eq!(definitions[1]["function"]["name"], "edit_file");
            assert_eq!(definitions[2]["function"]["name"], "search_file");
            assert_eq!(body["messages"][0]["content"], "这是自定义提示词");
            assert_eq!(body["messages"].as_array().unwrap().len(), 2);
            assert_eq!(
                body["messages"][1]["content"],
                format!("总结 `{user_path}`。")
            );
            let arguments = json!({"path":user_path}).to_string();
            let (first_fragment, second_fragment) =
                arguments.split_at(arguments.find(':').unwrap() + 1);
            reply_events(
                socket,
                &[
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                        "index":0,"id":"call_read","type":"function",
                        "function":{"name":"read_file","arguments":first_fragment}
                    }]}}]}),
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                        "index":0,"function":{"arguments":second_fragment}
                    }]}}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],
                        "usage":{"total_tokens":120}}),
                ],
            );
            let (socket, body) = recv_request(&listener);
            assert_eq!(body["tools"], *definitions);
            assert_eq!(body["messages"][0]["content"], "这是自定义提示词");
            assert_eq!(
                body["messages"][2]["tool_calls"][0]["function"]["arguments"],
                arguments
            );
            assert_eq!(body["messages"][3], expected);
            reply_events(
                socket,
                &[json!({
                    "choices":[{"index":0,"delta":{"content":"文件有两行。"},"finish_reason":"stop"}],
                    "usage":{"total_tokens":300}
                })],
            );
        });
        let context = state
            .begin_reply(prompt, "这是自定义提示词".into())
            .unwrap();
        let id = context.id;
        let client = ChatClient::for_test(endpoint).unwrap();
        let turn = complete_turn(&client, "sk-test", context, |chunk| {
            state.append_reply(id, chunk).unwrap()
        })
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(state.messages[1].text, "文件有两行。");
        state.reply = None;
        assert_eq!(turn.total_tokens, Some(420));
        assert_eq!(
            turn.messages.last(),
            Some(&ChatMessage::Assistant("文件有两行。".into()))
        );
        state.history.push(turn.messages);
        let follow_up = state
            .begin_reply("第二行是什么？".into(), "这是下一轮提示词".into())
            .unwrap();
        assert_eq!(follow_up.system_prompt, "这是下一轮提示词");
        assert_eq!(
            follow_up.history[2],
            ChatMessage::ToolResult {
                call_id: "call_read".into(),
                content: file_text.into()
            }
        );
    }
}
