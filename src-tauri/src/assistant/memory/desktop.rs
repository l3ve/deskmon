use super::{
    organize::{Organizer, Outcome, Trigger},
    policy,
    turn::{Capture, Feedback, Staged},
    writing::selection,
    Action, ApplyResult, Draft, Evidence, MemoryType, OrganizationPreview, SavedEntry, ScopeTarget,
    SectionSnapshot, Snapshot, Source, Store, ORGANIZATION_PROMPT,
};
use crate::{
    assistant::{
        desktop::{read_required_key, require_window, with_state, WINDOW},
        session::RenderedMemorySelection,
    },
    model::{ChatMessage, Completion},
    settings::model_preferences,
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::OwnedRwLockReadGuard;
use tokio_util::sync::CancellationToken;

const MANUAL_TOPIC_BUDGET: usize = 3_000;
const MANUAL_RESULT_LIMIT: usize = 32;
const PENDING_LIMIT: usize = 96;
const ORGANIZATION_EVENT: &str = "deskmon-assistant-memory-organization";

#[derive(Default)]
pub(crate) struct Runtime {
    store: OnceLock<Result<Store, String>>,
    instance: OnceLock<u128>,
    manual: Mutex<ManualState>,
    organizer: Organizer,
}

#[derive(Default)]
struct ManualState {
    next_id: u64,
    running: HashMap<String, CancellationToken>,
    pending: HashMap<u64, Pending>,
    completed: VecDeque<(String, ManualResult)>,
}

#[derive(Clone)]
struct Pending {
    scope_id: u64,
    key: String,
    revision: u64,
    draft: Draft,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManualResult {
    saved: Vec<SavedEntry>,
    pending: Vec<PendingView>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingView {
    id: u64,
    topic: String,
    text: String,
}

struct SelectionJob<'a> {
    runtime: &'a Runtime,
    key: String,
    cancel: CancellationToken,
}

impl<'a> SelectionJob<'a> {
    fn start(runtime: &'a Runtime, manual: &mut ManualState, key: String) -> Result<Self, String> {
        if manual.running.contains_key(&key) {
            return Err("正在总结这段选区".into());
        }
        let cancel = CancellationToken::new();
        manual.running.insert(key.clone(), cancel.clone());
        Ok(Self {
            runtime,
            key,
            cancel,
        })
    }
}

impl Drop for SelectionJob<'_> {
    fn drop(&mut self) {
        if let Ok(mut manual) = self.runtime.manual.lock() {
            manual.running.remove(&self.key);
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

    fn remember_result(manual: &mut ManualState, key: String, result: ManualResult) {
        manual.completed.push_back((key, result));
        if manual.completed.len() > MANUAL_RESULT_LIMIT {
            manual.completed.pop_front();
        }
    }
}

pub(in crate::assistant) fn clear_pending(app: &AppHandle) {
    if let Ok(mut manual) = Runtime::get(app).manual.lock() {
        for cancel in manual.running.values() {
            cancel.cancel();
        }
        manual.pending.clear();
        manual.completed.clear();
    }
}

pub(in crate::assistant) fn prepare(
    app: &AppHandle,
    authored: String,
    budget: usize,
) -> Option<Capture> {
    let mut snapshot = Runtime::get(app).store(app).ok()?.snapshot().ok()?;
    snapshot.topics.retain_mut(|topic| {
        topic.candidates.retain(|entry| entry.memory_type.is_some());
        !topic.candidates.is_empty()
    });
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
        Ok(result) => Feedback {
            saved: result.saved,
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
pub(crate) fn assistant_memory_snapshot(window: WebviewWindow) -> Result<Snapshot, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    Runtime::get(app).store(app)?.snapshot()
}

#[tauri::command]
pub(crate) fn assistant_memory_mutate(
    window: WebviewWindow,
    action: Action,
    expected_revision: u64,
) -> Result<Snapshot, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    Runtime::get(app)
        .store(app)?
        .mutate(action, expected_revision)
}

#[tauri::command]
pub(crate) async fn assistant_memory_organize(
    window: WebviewWindow,
    project_id: Option<u64>,
) -> Result<OrganizationPreview, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let store = Runtime::get(app).store(app)?;
    let client = model_preferences(app)?.chat_model()?;
    let request = store.start_organization(project_id, client.attachment_text_budget_bytes())?;
    let result = async {
        let api_key = read_required_key(app, client.provider()).await?;
        let messages = [
            ChatMessage::System(ORGANIZATION_PROMPT.into()),
            ChatMessage::User(request.input),
        ];
        let completion = client
            .complete(
                &api_key,
                &messages,
                &[],
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await?;
        let Completion::Text { content, .. } = completion else {
            return Err("模型没有返回可用的整理结果".into());
        };
        store.preview_organization(&request.id, &content)
    }
    .await;
    if result.is_err() {
        store.discard_organization(&request.id)?;
    }
    result
}

#[tauri::command]
pub(crate) fn assistant_memory_finish_organization(
    window: WebviewWindow,
    id: String,
    apply: bool,
) -> Result<Snapshot, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    Runtime::get(app)
        .store(app)?
        .finish_organization(&id, apply)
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
    let job = {
        let mut manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
        SelectionJob::start(
            runtime,
            &mut manual,
            selection_key(scope_id, message_index, start, end),
        )?
    };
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
        let _manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
        if job.cancel.is_cancelled() {
            return Ok(Feedback {
                notice: Some("已取消总结。".into()),
                ..Feedback::default()
            });
        }
        let changes = changes?;
        let result = store.apply_writes(
            changes,
            runtime.evidence(
                Source::Manual,
                &format!("selected:{:032x}", rand::random::<u128>()),
            ),
            snapshot.revision,
        )?;
        Ok(Feedback {
            notice: result
                .saved
                .is_empty()
                .then(|| "选区没有新增可保存的记忆。".into()),
            saved: result.saved,
            ..Feedback::default()
        })
    })?
}

#[tauri::command]
pub(crate) async fn assistant_memory_summarize(
    window: WebviewWindow,
    scope_id: u64,
    message_index: usize,
    start: usize,
    end: usize,
    rendered: Option<RenderedMemorySelection>,
) -> Result<ManualResult, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let (selected, recent) = with_state(app, |session| {
        Ok::<_, String>((
            session
                .memory_selection(scope_id, message_index, start, end, rendered.as_ref())?
                .1,
            session.recent_memory_context(message_index.saturating_add(1)),
        ))
    })??;
    let runtime = Runtime::get(app);
    let store = runtime.store(app)?;
    let job = {
        let mut manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
        let key = selection_key(scope_id, message_index, start, end);
        if let Some((_, result)) = manual.completed.iter().find(|(id, _)| id == &key) {
            let mut result = result.clone();
            result.saved = store.refresh_saved(&result.saved)?;
            result
                .pending
                .retain(|pending| manual.pending.contains_key(&pending.id));
            return Ok(result);
        }
        SelectionJob::start(runtime, &mut manual, key)?
    };
    if with_state(app, |session| session.scope_id() != scope_id)? {
        return Err("选中的对话内容已失效，请重新选取".into());
    }
    let snapshot = store.snapshot()?;
    let project = policy::select_project(&snapshot, &selected, &recent);
    let discovered = if project.is_none() {
        policy::discover_project(&snapshot, &selected, &recent)
    } else {
        None
    };
    let client = model_preferences(app)?.chat_model()?;
    let budget = client.attachment_text_budget_bytes();
    let mut summary_prompt = policy::manual_system_prompt(
        &snapshot,
        &selected,
        project,
        budget
            .saturating_sub(selected.len())
            .min(MANUAL_TOPIC_BUDGET),
    );
    if let Some(ScopeTarget::NewProject { name, path }) = &discovered {
        summary_prompt.push_str("\n\n从附近对话确认的项目线索（仅用于解析指代）：");
        summary_prompt.push_str(&json!({"projectName": name, "projectPath": path}).to_string());
    }
    if summary_prompt.len().saturating_add(selected.len()) > budget {
        return Err("选中的文字超过总结预算，请缩小选区".into());
    }
    let api_key = read_required_key(app, client.provider()).await?;
    let messages = [
        ChatMessage::System(summary_prompt),
        ChatMessage::User(selected.clone()),
    ];
    let completion = client
        .complete(&api_key, &messages, &[], &job.cancel, None, |_| {})
        .await?;
    let Completion::Text { content, .. } = completion else {
        return Err("模型没有返回可保存的记忆总结".into());
    };
    let proposals = policy::parse_proposals(content.trim())
        .map_err(|_| "模型没有返回可保存的记忆总结".to_string())?;
    let mut ready = Vec::new();
    let mut unresolved = Vec::new();
    for proposal in proposals {
        match policy::resolve_with_context(
            proposal,
            Source::Manual,
            &selected,
            &snapshot,
            project,
            discovered.as_ref(),
        ) {
            Some(policy::Decision::Ready(draft)) => ready.push(draft),
            Some(policy::Decision::NeedsScope {
                topic,
                condition,
                text,
                replace,
            }) => {
                // The placeholder is replaced by the user's choice before this draft is applied.
                unresolved.push(Draft {
                    scope: ScopeTarget::Global,
                    topic,
                    condition,
                    text,
                    replace,
                });
            }
            None => {}
        }
    }
    if ready.is_empty() && unresolved.is_empty() {
        return Err("这段选区没有可保存的记忆".into());
    }
    with_state(app, |session| {
        session.memory_selection(scope_id, message_index, start, end, rendered.as_ref())?;
        let mut manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
        if job.cancel.is_cancelled() {
            return Err("已取消总结".into());
        }
        manual.pending.retain(|_, entry| entry.scope_id == scope_id);
        if manual.pending.len().saturating_add(unresolved.len()) > PENDING_LIMIT {
            return Err("有待确认作用域的记忆，请先完成或取消".into());
        }
        let ApplyResult { saved, snapshot } = if ready.is_empty() {
            if store.snapshot()?.revision != snapshot.revision {
                return Err("记忆已更新，请重新选取保存".into());
            }
            ApplyResult {
                saved: Vec::new(),
                snapshot,
            }
        } else {
            store.apply(
                ready,
                runtime.evidence(Source::Manual, &job.key),
                snapshot.revision,
            )?
        };
        let mut result = ManualResult {
            saved,
            pending: Vec::new(),
        };
        for draft in unresolved {
            manual.next_id += 1;
            let id = manual.next_id;
            result.pending.push(PendingView {
                id,
                topic: draft.topic.clone(),
                text: draft.text.clone(),
            });
            manual.pending.insert(
                id,
                Pending {
                    scope_id,
                    key: job.key.clone(),
                    revision: snapshot.revision,
                    draft,
                },
            );
        }
        Runtime::remember_result(&mut manual, job.key.clone(), result.clone());
        Ok(result)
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
    let manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
    if let Some(cancel) = manual
        .running
        .get(&selection_key(scope_id, message_index, start, end))
    {
        cancel.cancel();
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
pub(crate) fn assistant_memory_resolve(
    window: WebviewWindow,
    id: u64,
    scope: Option<ScopeTarget>,
) -> Result<ManualResult, String> {
    require_window(&window, WINDOW)?;
    let app = window.app_handle();
    let runtime = Runtime::get(app);
    with_state(app, |session| {
        let mut manual = runtime.manual.lock().map_err(|_| "手动记忆暂不可用")?;
        let pending = manual
            .pending
            .get(&id)
            .filter(|pending| pending.scope_id == session.scope_id())
            .cloned()
            .ok_or("这条待保存的记忆已失效")?;
        let saved = if let Some(scope) = scope {
            if matches!(scope, ScopeTarget::Global) {
                return Err("请为这条记忆选择项目作用域".into());
            }
            let draft = Draft {
                scope,
                ..pending.draft
            };
            let result = runtime.store(app)?.apply(
                vec![draft],
                runtime.evidence(Source::Manual, &pending.key),
                pending.revision,
            )?;
            for other in manual.pending.values_mut() {
                if other.key == pending.key && other.revision == pending.revision {
                    other.revision = result.snapshot.revision;
                }
            }
            result.saved
        } else {
            Vec::new()
        };
        manual.pending.remove(&id);
        if let Some((_, result)) = manual
            .completed
            .iter_mut()
            .find(|(key, _)| key == &pending.key)
        {
            result.pending.retain(|draft| draft.id != id);
            result.saved.extend(saved.iter().cloned());
        }
        Ok(ManualResult {
            saved,
            pending: Vec::new(),
        })
    })?
}
