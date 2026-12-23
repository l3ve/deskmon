use super::{
    default_system_prompt, memory_acceptance_client, run_memory_acceptance_reply, Session,
};
use crate::{
    assistant::{
        attachments::DraftPart,
        memory::{
            turn::Capture,
            writing::{Change, EntryContent},
            Evidence, MemoryType, Snapshot, Source, Store,
        },
    },
    model::{ChatClient, ChatMessage},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::task::JoinSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    id: String,
    dialogue: Vec<Message>,
    #[serde(default)]
    existing_memories: Vec<ExistingMemory>,
    attachment: Option<String>,
    date: Option<NaiveDate>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExistingMemory {
    text: String,
    memory_type: MemoryType,
    source: Source,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Expected {
    should_propose: bool,
    #[serde(default)]
    contains: Vec<Vec<String>>,
    #[serde(default)]
    excludes: Vec<String>,
    final_entries: Option<Vec<EntryExpectation>>,
}

#[derive(Deserialize)]
struct EntryExpectation {
    contains: Vec<Vec<String>>,
    #[serde(default)]
    excludes: Vec<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CaseResult {
    id: String,
    expected_write: bool,
    wrote: Option<bool>,
    explicit_request: Option<bool>,
    total_tokens: Option<u64>,
    phases: Vec<Value>,
    changed_entries: Vec<EntryContent>,
    removed_ids: Vec<u64>,
    final_entries: Vec<EntryContent>,
    status: &'static str,
    reason: Option<String>,
}

#[tokio::test]
#[ignore = "runs synthetic Memory Skill cases through real model requests and a temporary memory store"]
async fn real_deepseek_uses_backend_memory_flow_for_the_50_case_suite() {
    let suite = PathBuf::from(env::var_os("DESKMON_MEMORY_E2E_SUITE").expect("set the suite path"));
    let report =
        PathBuf::from(env::var_os("DESKMON_MEMORY_E2E_REPORT").expect("set the new report path"));
    let app_data = env::var_os("DESKMON_MEMORY_E2E_APP_DATA").map(PathBuf::from);
    let mut cases: Vec<Case> = serde_json::from_slice(&fs::read(&suite).unwrap()).unwrap();
    assert_eq!(cases.len(), 50, "expected all 50 fixtures");
    assert_eq!(
        cases
            .iter()
            .map(|case| &case.id)
            .collect::<BTreeSet<_>>()
            .len(),
        50,
        "duplicate fixture IDs"
    );
    if let Ok(selected) = env::var("DESKMON_TEST_MEMORY_CASES") {
        cases.retain(|case| selected.split(',').any(|id| id == case.id));
    }
    assert!(!cases.is_empty(), "no matching fixture IDs");
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&report)
        .unwrap();
    let (client, key) = memory_acceptance_client();
    let model = client.model().to_owned();
    let client = Arc::new(client);
    let key: Arc<str> = key.into();
    let total = cases.len();
    let mut cases = cases.into_iter();
    let mut pending = JoinSet::new();
    let mut submit = |pending: &mut JoinSet<_>| {
        if let Some(case) = cases.next() {
            let (client, key, app_data) = (client.clone(), key.clone(), app_data.clone());
            pending.spawn(async move { evaluate(&client, &key, case, app_data.as_deref()).await });
        }
    };
    for _ in 0..4 {
        submit(&mut pending);
    }
    let mut results = Vec::with_capacity(total);
    while let Some(done) = pending.join_next().await {
        let result = done.unwrap();
        println!(
            "{} {} expected_write={} actual_write={:?} {}",
            result.id,
            result.status,
            result.expected_write,
            result.wrote,
            result.reason.as_deref().unwrap_or_default()
        );
        results.push(result);
        submit(&mut pending);
    }
    results.sort_by(|left, right| left.id.cmp(&right.id));
    let passed = results.iter().filter(|case| case.status == "pass").count();
    let mismatches = results
        .iter()
        .filter(|case| case.status == "mismatch")
        .count();
    let errors = results.iter().filter(|case| case.status == "error").count();
    serde_json::to_writer_pretty(
        &mut output,
        &json!({
            "model": model,
            "suite": suite,
            "skillOverride": app_data.is_some(),
            "passed": passed,
            "mismatches": mismatches,
            "errors": errors,
            "total": total,
            "totalTokens": results.iter().filter_map(|case| case.total_tokens).sum::<u64>(),
            "cases": results,
        }),
    )
    .unwrap();
    writeln!(output).unwrap();
    println!("入库验收 {passed}/{total}，行为不符 {mismatches}，执行错误 {errors}");
    assert_eq!(passed, total, "详见 {}", report.display());
}

async fn evaluate(
    client: &ChatClient,
    key: &str,
    case: Case,
    app_data: Option<&Path>,
) -> CaseResult {
    let mut result = CaseResult {
        id: case.id.clone(),
        expected_write: case.expected.should_propose,
        ..CaseResult::default()
    };
    if let Err(error) = run_case(client, key, case, app_data, &mut result).await {
        result.status = "error";
        result.reason = Some(error);
    }
    result
}

async fn run_case(
    client: &ChatClient,
    key: &str,
    case: Case,
    app_data: Option<&Path>,
    result: &mut CaseResult,
) -> Result<(), String> {
    let root = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = root.path().join("memory.json");
    let store = Store::open(path.clone())?;
    seed_memory(&store, case.existing_memories)?;
    let before = store.snapshot()?;
    let mut session = Session::default();
    let log_dir = root.path().join("logs");
    session.trace().configure(Some(log_dir.clone()), true);
    let (current, history) = case.dialogue.split_last().ok_or("用例缺少用户消息")?;
    if current.role != "user" {
        return Err("用例末条消息需要来自用户".into());
    }
    let mut context = session.begin_reply(current.content.clone(), default_system_prompt())?;
    if let Some(date) = case.date {
        let local = date.and_hms_opt(12, 0, 0).unwrap();
        context.clock = crate::countdown::Clock::fixed(local, local.and_utc());
    }
    context.history = history
        .iter()
        .map(|message| match message.role.as_str() {
            "user" => Ok(ChatMessage::User(message.content.clone())),
            "assistant" => Ok(ChatMessage::Assistant(message.content.clone())),
            _ => Err("用例包含未知消息角色"),
        })
        .collect::<Result<_, _>>()?;
    if let Some(body) = case.attachment {
        let path = root.path().join("fixture.txt");
        fs::write(&path, body).map_err(|error| error.to_string())?;
        let item = session
            .attachments
            .add(vec![path], false)
            .attachments
            .pop()
            .ok_or("无法准备测试附件")?;
        let loaded = session
            .attachments
            .resolve(vec![
                DraftPart::Text {
                    text: current.content.clone(),
                },
                DraftPart::Attachment { id: item.id },
            ])?
            .load(false, 16_000)
            .map_err(|failure| failure.message)?;
        context.user_reference = Some(loaded.reference);
        context.user_content = Some(ChatMessage::User(loaded.prompt));
    }
    context.memory = Capture::prepare(before.clone(), current.content.clone(), 12_000, app_data);
    let reply = run_memory_acceptance_reply(client, key, context, &mut session, &store).await;
    result.phases = read_phases(&log_dir)?;
    let (explicit_request, tokens) = reply?;
    result.explicit_request = Some(explicit_request);
    result.total_tokens = tokens;
    let after = Store::open(path)?.snapshot()?;
    let wrote = after.revision != before.revision;
    result.wrote = Some(wrote);
    collect_changes(result, &before, &after);
    check_phases(&result.phases)?;
    result.reason = compare(&case.expected, result, wrote);
    result.status = if result.reason.is_some() {
        "mismatch"
    } else {
        "pass"
    };
    Ok(())
}

fn seed_memory(store: &Store, memories: Vec<ExistingMemory>) -> Result<(), String> {
    let mut edited = BTreeMap::<MemoryType, Vec<String>>::new();
    for (index, memory) in memories.into_iter().enumerate() {
        if memory.source == Source::Edited {
            edited
                .entry(memory.memory_type)
                .or_default()
                .push(memory.text);
        } else {
            store.apply_writes(
                vec![Change::New(EntryContent {
                    text: memory.text,
                    memory_type: memory.memory_type,
                })],
                Evidence {
                    source: memory.source,
                    key: format!("fixture:{index}"),
                },
                store.snapshot()?.revision,
            )?;
        }
    }
    for (kind, entries) in edited {
        store.replace_section(kind, "", &entries.join("\n\n"))?;
    }
    Ok(())
}

fn read_phases(directory: &Path) -> Result<Vec<Value>, String> {
    let mut phases = Vec::new();
    for file in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = file.map_err(|error| error.to_string())?.path();
        let trace = fs::read_to_string(path).map_err(|error| error.to_string())?;
        for line in trace.lines() {
            let event: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
            if event["type"]
                .as_str()
                .is_some_and(|name| name.starts_with("memory_"))
            {
                phases.push(json!({"phase":event["type"],"data":event["data"]}));
            }
        }
    }
    Ok(phases)
}

fn check_phases(phases: &[Value]) -> Result<(), String> {
    let mut decision = false;
    for phase in phases {
        let name = phase["phase"].as_str().unwrap_or_default();
        let data = &phase["data"];
        match name {
            "memory_proposal_validation" if data["proposals"].is_array() => decision = true,
            "memory_request_decision" | "memory_review" if data["status"] != "checked" => {
                return Err(format!("{name}: {}", data["status"]));
            }
            "memory_request_decision" => decision = true,
            _ => {}
        }
    }
    decision
        .then_some(())
        .ok_or_else(|| "模型未返回有效的记忆判断".into())
}

fn collect_changes(result: &mut CaseResult, before: &Snapshot, after: &Snapshot) {
    let old: BTreeMap<_, _> = before
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .map(|entry| (entry.id, (entry.text.as_str(), entry.memory_type)))
        .collect();
    let current: BTreeSet<_> = after
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .map(|entry| {
            let content = EntryContent {
                text: entry.text.clone(),
                memory_type: entry.memory_type,
            };
            if old.get(&entry.id) != Some(&(entry.text.as_str(), entry.memory_type)) {
                result.changed_entries.push(content.clone());
            }
            result.final_entries.push(content);
            entry.id
        })
        .collect();
    result.removed_ids = old
        .keys()
        .copied()
        .filter(|id| !current.contains(id))
        .collect();
}

fn compare(expected: &Expected, result: &CaseResult, wrote: bool) -> Option<String> {
    if wrote != expected.should_propose {
        return Some(
            if wrote {
                "本应跳过却写入"
            } else {
                "本应写入却未落盘"
            }
            .into(),
        );
    }
    let text = normalize(
        &result
            .changed_entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    for group in &expected.contains {
        if !group.iter().any(|term| text.contains(&normalize(term))) {
            return Some(format!("实际写入缺少：{}", group.join("／")));
        }
    }
    if let Some(term) = expected
        .excludes
        .iter()
        .find(|term| text.contains(&normalize(term)))
    {
        return Some(format!("实际写入包含不应出现的内容：{term}"));
    }
    if let Some(entries) = &expected.final_entries {
        let mut unmatched: Vec<_> = result
            .final_entries
            .iter()
            .map(|entry| normalize(&entry.text))
            .collect();
        if unmatched.len() != entries.len() {
            return Some(format!(
                "预期落盘后有 {} 条记忆，实际有 {} 条",
                entries.len(),
                unmatched.len()
            ));
        }
        for entry in entries {
            let found = unmatched.iter().position(|text| {
                entry
                    .contains
                    .iter()
                    .all(|group| group.iter().any(|term| text.contains(&normalize(term))))
                    && entry
                        .excludes
                        .iter()
                        .all(|term| !text.contains(&normalize(term)))
            });
            let Some(index) = found else {
                return Some(format!(
                    "落盘后缺少符合预期的独立词条：{:?}",
                    entry.contains
                ));
            };
            unmatched.swap_remove(index);
        }
    }
    None
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}
