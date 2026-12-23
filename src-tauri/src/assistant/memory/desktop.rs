use super::{
    organize::{Organizer, Outcome, Trigger},
    policy,
    turn::{Capture, Feedback, Staged},
    writing::selection,
    Evidence, MemoryType, SectionSnapshot, Source, Store,
};
use crate::{
    assistant::{
        desktop::{read_required_key, require_window, with_state, WINDOW},
        session::RenderedMemorySelection,
    },
    settings::model_preferences,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::OwnedRwLockReadGuard;
use tokio_util::sync::CancellationToken;

const ORGANIZATION_EVENT: &str = "deskmon-assistant-memory-organization";

#[derive(Default)]
pub(crate) struct Runtime {
    store: OnceLock<Result<Store, String>>,
    instance: OnceLock<u128>,
    selections: Mutex<HashMap<String, CancellationToken>>,
    organizer: Organizer,
}

struct SelectionJob<'a> {
    runtime: &'a Runtime,
    key: String,
    cancel: CancellationToken,
}

impl<'a> SelectionJob<'a> {
    fn start(runtime: &'a Runtime, key: String) -> Result<Self, String> {
        let mut selections = runtime.selections.lock().map_err(|_| "手动记忆暂不可用")?;
        if selections.contains_key(&key) {
            return Err("正在总结这段选区".into());
        }
        let cancel = CancellationToken::new();
        selections.insert(key.clone(), cancel.clone());
        Ok(Self {
            runtime,
            key,
            cancel,
        })
    }
}

impl Drop for SelectionJob<'_> {
    fn drop(&mut self) {
        if let Ok(mut selections) = self.runtime.selections.lock() {
            selections.remove(&self.key);
        }
    }
}

impl Runtime {
    fn get(app: &AppHandle) -> &Self {
        app.state::<Self>().inner()
    }

    fn store(&self, app: &AppHandle) -> Result<&Store, String> {
        self.store
            .get_or_init(|| {
                let directory = app
                    .path()
                    .app_data_dir()
                    .map_err(|_| "无法定位个性记忆目录")?;
                Store::open(directory.join("assistant-memory.json"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn evidence(&self, source: Source, key: &str) -> Evidence {
        Evidence {
            source,
            key: format!("{:032x}:{key}", self.instance.get_or_init(rand::random)),
        }
    }
}

pub(in crate::assistant) fn cancel_selections(app: &AppHandle) {
    if let Ok(selections) = Runtime::get(app).selections.lock() {
        for cancel in selections.values() {
            cancel.cancel();
        }
    }
}

pub(in crate::assistant) fn prepare(
    app: &AppHandle,
    authored: String,
    budget: usize,
) -> Option<Capture> {
    let snapshot = Runtime::get(app).store(app).ok()?.snapshot().ok()?;
    let app_data = app.path().app_data_dir().ok();
    Capture::prepare(snapshot, authored, budget, app_data.as_deref())
}

pub(in crate::assistant) fn commit_turn(app: &AppHandle, id: u64, staged: Staged) -> Feedback {
    let runtime = Runtime::get(app);
    let result = runtime.store(app).and_then(|store| {
        store.apply_writes(
            staged.changes,
            runtime.evidence(Source::Auto, &format!("turn:{id}")),
            staged.revision,
        )
    });
    match result {
        Ok(saved) => Feedback {
            saved,
            ..Feedback::default()
        },
        Err(error) => Feedback {
            error: Some(error),
            ..Feedback::default()
        },
    }
}

#[tauri::command]
pub(crate) fn assistant_memory_sections(window: WebviewWindow) -> Result<MemoryPage, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let runtime = Runtime::get(app);
    Ok(MemoryPage {
        snapshot: runtime.store(app)?.sections()?,
        organizing: runtime.organizer.is_running(),
    })
}

#[derive(Serialize)]
pub(crate) struct MemoryPage {
    #[serde(flatten)]
    snapshot: SectionSnapshot,
    organizing: bool,
}

pub(in crate::assistant) async fn protect_reply(app: &AppHandle) -> OwnedRwLockReadGuard<()> {
    Runtime::get(app).organizer.protect_reply().await
}

pub(in crate::assistant) fn organize_after_conversation(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = organize_sections(&app, Trigger::ConversationEnded).await {
            eprintln!("无法自动整理个性记忆：{error}");
        }
    });
}

#[tauri::command]
pub(crate) async fn assistant_memory_organize_sections(
    window: WebviewWindow,
) -> Result<Outcome, String> {
    require_window(&window, WINDOW)?;
    organize_sections(window.app_handle(), Trigger::Manual).await
}

async fn organize_sections(app: &AppHandle, trigger: Trigger) -> Result<Outcome, String> {
    let runtime = Runtime::get(app);
    let result = runtime
        .organizer
        .run(
            runtime.store(app)?,
            trigger,
            async {
                let client = model_preferences(app)?.chat_model()?;
                let key = read_required_key(app, client.provider()).await?;
                Ok((client, key))
            },
            || {
                let _ = app.emit_to(WINDOW, ORGANIZATION_EVENT, ());
            },
        )
        .await;
    if !matches!(&result, Ok(Outcome::Busy)) {
        let _ = app.emit_to(WINDOW, ORGANIZATION_EVENT, ());
    }
    result
}

#[tauri::command]
pub(crate) fn assistant_memory_replace_section(
    window: WebviewWindow,
    memory_type: MemoryType,
    expected_text: String,
    text: String,
) -> Result<SectionSnapshot, String> {
    require_window(&window, WINDOW)?;
    Runtime::get(window.app_handle())
        .store(window.app_handle())?
        .replace_section(memory_type, &expected_text, &text)
}

#[tauri::command]
pub(crate) async fn assistant_memory_save_selection(
    window: WebviewWindow,
    scope_id: u64,
    message_index: usize,
    start: usize,
    end: usize,
    rendered: Option<RenderedMemorySelection>,
) -> Result<Feedback, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let (role, selected) = with_state(app, |session| {
        session
            .memory_selection(scope_id, message_index, start, end, rendered.as_ref())
            .map(|(role, selected)| (role.to_owned(), selected))
    })??;
    if policy::contains_credential(&selected) {
        return Err("选区包含疑似凭据，请缩小选区".into());
    }
    let runtime = Runtime::get(app);
    let job = SelectionJob::start(runtime, selection_key(scope_id, message_index, start, end))?;
    if with_state(app, |session| session.scope_id() != scope_id)? {
        return Err("选中的对话内容已失效，请重新选取".into());
    }
    let store = runtime.store(app)?;
    let snapshot = store.snapshot()?;
    let client = model_preferences(app)?.chat_model()?;
    let api_key = read_required_key(app, client.provider()).await?;
    let changes =
        selection::extract(&client, &api_key, &selected, &role, &snapshot, &job.cancel).await;
    with_state(app, |session| {
        session.memory_selection(scope_id, message_index, start, end, rendered.as_ref())?;
        let _selections = runtime.selections.lock().map_err(|_| "手动记忆暂不可用")?;
        if job.cancel.is_cancelled() {
            return Ok(Feedback {
                notice: Some("已取消总结。".into()),
                ..Feedback::default()
            });
        }
        let changes = changes?;
        let saved = store.apply_writes(
            changes,
            runtime.evidence(
                Source::Manual,
                &format!("selected:{:032x}", rand::random::<u128>()),
            ),
            snapshot.revision,
        )?;
        Ok(Feedback {
            notice: saved
                .is_empty()
                .then(|| "选区没有需要新增或修改的个性记忆。".into()),
            saved,
            ..Feedback::default()
        })
    })?
}

fn selection_key(scope_id: u64, message_index: usize, start: usize, end: usize) -> String {
    format!("selection:{scope_id}:{message_index}:{start}:{end}")
}

#[tauri::command]
pub(crate) fn assistant_memory_cancel_summarize(
    window: WebviewWindow,
    scope_id: u64,
    message_index: usize,
    start: usize,
    end: usize,
) -> Result<bool, String> {
    require_window(&window, WINDOW)?;
    let runtime = Runtime::get(window.app_handle());
    let selections = runtime.selections.lock().map_err(|_| "手动记忆暂不可用")?;
    if let Some(cancel) = selections.get(&selection_key(scope_id, message_index, start, end)) {
        cancel.cancel();
        return Ok(true);
    }
    Ok(false)
}
