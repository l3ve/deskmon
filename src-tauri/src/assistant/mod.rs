mod credential;
mod deepseek;
mod trace;

use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;
pub(crate) use trace::TraceStatus;
use trace::{TraceContext, TraceLog};

pub(crate) const WINDOW: &str = "assistant";
const STATE_EVENT: &str = "deskmon-assistant-state";
const MAX_CONTEXT_TURNS: usize = 12;
const MAX_MESSAGE_BYTES: usize = 24_000;
const SYSTEM_PROMPT: &str =
    "你是 Deskmon 桌面助手，用用户的语言回复。你只能进行文字对话，无法访问或操作用户设备上的文件。";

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
    key_configured: Option<bool>,
    messages: Vec<Message>,
    history: Vec<[Value; 2]>,
    reply: Option<Reply>,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
struct Message {
    role: &'static str,
    text: String,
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
    history: Vec<Value>,
    cancel: CancellationToken,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    revision: u64,
    scope_id: u64,
    key_configured: bool,
    messages: Vec<Message>,
    reply_running: bool,
    error: Option<String>,
}

impl Session {
    fn trace_scope(&self) -> TraceContext {
        self.trace.scope(self.scope_id)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            revision: self.revision,
            scope_id: self.scope_id,
            key_configured: self.key_configured.unwrap_or(false),
            messages: self.messages.clone(),
            reply_running: self.reply.is_some(),
            error: self.error.clone(),
        }
    }

    fn cancel_reply(&mut self) {
        if let Some(reply) = self.reply.take() {
            self.trace_scope()
                .turn(reply.id)
                .record("cancel_requested", || json!({}));
            reply.cancel.cancel();
        }
    }

    fn reset_chat(&mut self) {
        self.cancel_reply();
        if !self.messages.is_empty() {
            self.trace_scope().record("session_ended", || json!({}));
        }
        self.scope_id += 1;
        self.messages.clear();
        self.history.clear();
        self.error = None;
    }

    fn begin_reply(&mut self, text: String) -> Result<TurnContext, String> {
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
            });
            self.active_reply(id)?.display_index = Some(index);
        }
        Ok(())
    }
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
    let (result, snapshot) = {
        let shared = app.state::<Assistant>();
        let mut state = shared.state.lock().map_err(|_| "AI 对话状态暂不可用")?;
        let result = f(&mut state)?;
        state.revision += 1;
        (result, state.snapshot())
    };
    let _ = app.emit_to(WINDOW, STATE_EVENT, snapshot);
    Ok(result)
}

fn set_configured(app: &AppHandle, configured: bool) -> Result<(), String> {
    if with_state(app, |state| state.key_configured)? != Some(configured) {
        update(app, |state| {
            state.key_configured = Some(configured);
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
    require_window(&window, super::SETTINGS_WINDOW)?;
    with_state(window.app_handle(), |state| state.trace.status())
}

#[tauri::command]
pub(crate) async fn assistant_set_log_enabled(
    window: WebviewWindow,
    enabled: bool,
) -> Result<TraceStatus, String> {
    require_window(&window, super::SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    let trace = with_state(&app, |state| state.trace.clone())?;
    tauri::async_runtime::spawn_blocking(move || {
        let app_state = app.state::<super::AppState>();
        let mut settings = app_state.settings.lock().map_err(|_| "无法读取偏好设置")?;
        if enabled {
            trace.prepare_directory()?;
        }
        let mut updated = settings.clone();
        updated.assistant_trace_enabled = enabled;
        super::save_settings(&app, &updated).map_err(|_| "无法保存 AI 对话日志设置")?;
        trace.set_enabled(enabled);
        *settings = updated;
        Ok(trace.status())
    })
    .await
    .map_err(|_| "暂时无法更新 AI 对话日志设置")?
}

#[tauri::command]
pub(crate) async fn assistant_open_log_directory(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, super::SETTINGS_WINDOW)?;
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
pub(crate) async fn assistant_key_status(window: WebviewWindow) -> Result<bool, String> {
    require_window(&window, super::SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            let configured = credential::get()?.is_some();
            set_configured(&app, configured)?;
            Ok(configured)
        })
    })
    .await
    .map_err(|_| "暂时无法读取钥匙串")?
}

#[tauri::command]
pub(crate) async fn assistant_save_key(window: WebviewWindow, key: String) -> Result<(), String> {
    require_window(&window, super::SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            credential::save(&key)?;
            set_configured(&app, true)
        })
    })
    .await
    .map_err(|_| "暂时无法保存 API Key")?
}

#[tauri::command]
pub(crate) async fn assistant_clear_key(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, super::SETTINGS_WINDOW)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&app, || {
            credential::clear()?;
            update(&app, |state| {
                state.key_configured = Some(false);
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
    if with_state(&app, |state| state.key_configured)?.is_none() {
        let access_app = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            with_key_access(&access_app, || {
                set_configured(&access_app, credential::get()?.is_some())
            })
        })
        .await;
    }
    with_state(&app, Session::snapshot)
}

#[tauri::command]
pub(crate) fn assistant_open_settings(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    super::open_settings_window_at(app.clone(), "index.html#settings?assistant")?;
    let _ = app.emit_to(
        super::SETTINGS_WINDOW,
        "deskmon-settings-open-assistant",
        (),
    );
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
    let context = update(&app, |state| state.begin_reply(text.into()))?;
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
        state.active_reply(id)?;
        state.reply = None;
        match result {
            Ok(messages) => {
                state.history.push(messages);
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

async fn run_with_key(app: &AppHandle, context: TurnContext) -> Result<[Value; 2], String> {
    let key_app = app.clone();
    let key = tauri::async_runtime::spawn_blocking(move || {
        with_key_access(&key_app, || {
            let key = credential::get()?;
            set_configured(&key_app, key.is_some())?;
            key.ok_or_else(|| "请先在偏好设置配置 DeepSeek API Key".into())
        })
    })
    .await
    .map_err(|_| "暂时无法读取钥匙串".to_string())
    .and_then(|key| key);
    let trace = key.as_ref().map_or_else(
        |_| context.trace.clone(),
        |key| context.trace.with_secret(key),
    );
    trace.record(
        "user_message",
        || json!({"role":"user","content":context.text}),
    );
    let key = key?;
    let client = deepseek::Client::new()?;
    let id = context.id;
    complete_turn(&client, &key, context, |text| {
        let _ = update(app, |state| state.append_reply(id, text));
    })
    .await
}

async fn complete_turn(
    client: &deepseek::Client,
    key: &str,
    context: TurnContext,
    on_text: impl FnMut(&str) + Send,
) -> Result<[Value; 2], String> {
    let user_message = json!({"role":"user", "content":context.text});
    let mut messages = vec![json!({"role":"system", "content":SYSTEM_PROMPT})];
    messages.extend(context.history);
    messages.push(user_message.clone());

    let request = context.trace.request(1);
    let content = client
        .complete(key, &messages, &context.cancel, Some(&request), on_text)
        .await?;
    Ok([user_message, json!({"role":"assistant", "content":content})])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        thread,
        time::Duration,
    };

    #[test]
    fn a_reset_invalidates_old_reply_events() {
        let mut state = Session::default();
        let first = state.begin_reply("你好".into()).unwrap();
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

    fn reply(mut socket: BufReader<TcpStream>, delta: Value, finish: &str) {
        let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        let payload = format!("data: {event}\n\ndata: [DONE]\n\n");
        write!(socket.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
    }

    #[tokio::test]
    async fn a_folder_request_starts_an_ordinary_chat_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let text = "帮我整理下载文件夹";
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            assert!(body.get("tools").is_none());
            assert_eq!(
                body["messages"],
                json!([
                    {"role":"system", "content":SYSTEM_PROMPT},
                    {"role":"user", "content":"你好"},
                    {"role":"assistant", "content":"有什么可以帮你？"},
                    {"role":"user", "content":text},
                ])
            );
            reply(socket, json!({"content":"我可以提供整理建议。"}), "stop");
        });

        let mut state = Session::default();
        state.history.push([
            json!({"role":"user", "content":"你好"}),
            json!({"role":"assistant", "content":"有什么可以帮你？"}),
        ]);
        let context = state.begin_reply(text.into()).unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].text, text);
        let id = context.id;
        let client = deepseek::Client::for_test(endpoint).unwrap();
        let messages = complete_turn(&client, "sk-test", context, |chunk| {
            state.append_reply(id, chunk).unwrap();
        })
        .await
        .unwrap();
        server.join().unwrap();
        assert_eq!(state.messages[1].text, "我可以提供整理建议。");
        assert_eq!(messages[1]["content"], state.messages[1].text);
    }
}
