use super::{
    analysis::{self, ask, short, Observation, RecordedTool},
    replay::Input,
    store::{Candidate, Feedback, Review, State, Store, Task, THRESHOLD},
    validation,
    versions::{revision, Bundle, FileChange, Version},
};
use crate::{
    assistant::{desktop::with_state, skills::desktop as skills, tools::web_search},
    model::{ChatClient, ChatMessage, ToolDefinition},
    platform::atomic_file,
};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, fs, io::Write, sync::Arc};
use tauri::{AppHandle, Manager};

#[derive(Deserialize)]
struct Generated {
    name: String,
    description: String,
    instructions: String,
}

#[derive(Deserialize)]
struct ProposedChange {
    reason: String,
    changes: Vec<FileChange>,
    manifest: Option<ManifestChange>,
}

#[derive(Deserialize)]
struct ManifestChange {
    name: Option<String>,
    description: Option<String>,
    instructions: Option<String>,
}

struct Extraction {
    workflow: Option<String>,
    tasks: Vec<(String, Task)>,
    directory: String,
}

struct Optimization {
    skill: String,
    point: String,
    rule: String,
    scope: String,
    feedback: Vec<Feedback>,
    direct: bool,
}

pub(in crate::assistant) fn schedule(
    app: AppHandle,
    client: Arc<ChatClient>,
    key: String,
    observation: Observation,
) {
    tauri::async_runtime::spawn(async move {
        let store = app.state::<Store>();
        let _work = store.worker.lock().await;
        if let Err(error) = process(&app, &store, &client, &key, &observation).await {
            eprintln!("Skill 后台处理：{error}");
        }
    });
}

async fn process(
    app: &AppHandle,
    store: &Store,
    client: &ChatClient,
    key: &str,
    observation: &Observation,
) -> Result<(), String> {
    let state = store.state()?;
    let entries = skills::registry(app)?.list();
    let known: BTreeMap<_, _> = entries
        .iter()
        .map(|entry| (entry.id.clone(), entry.enabled))
        .collect();
    let catalog = json!(entries
        .iter()
        .filter(|entry| entry.unavailable.is_none())
        .map(|entry| { json!({"id":entry.id,"name":entry.name,"description":entry.description}) })
        .collect::<Vec<_>>());
    let assessment = analysis::assess(client, key, observation, &state, &catalog).await?;
    store.update(|state| {
        analysis::accept(state, observation, assessment, &known);
        Ok(())
    })?;

    let state = store.state()?;
    for extraction in extractions(&state) {
        if let Err(error) = extract(app, store, client, key, extraction).await {
            eprintln!("Skill 提取：{error}");
        }
    }
    let state = store.state()?;
    for optimization in optimizations(&state) {
        if let Err(error) = optimize(app, store, client, key, optimization).await {
            eprintln!("Skill 优化：{error}");
        }
    }
    let state = store.state()?;
    for (id, skill) in &state.skills {
        let Some(candidate) = &skill.candidate else {
            continue;
        };
        if !skill.automatic
            || !matches!(
                candidate.review,
                Review::Pending | Review::MissingData(_) | Review::MissingCapability(_)
            )
        {
            continue;
        }
        if let Err(error) =
            check_candidate(app, store, client, key, observation, id, candidate, &state).await
        {
            eprintln!("Skill 验证：{error}");
        }
    }
    Ok(())
}

fn extractions(state: &State) -> Vec<Extraction> {
    let mut grouped: BTreeMap<String, Vec<(String, Task)>> = BTreeMap::new();
    let mut explicit = Vec::new();
    for (id, task) in &state.tasks {
        if !task.completed || task.saved {
            continue;
        }
        if let Some(workflow) = &task.workflow {
            if state
                .workflows
                .get(workflow)
                .is_some_and(|item| item.skill_id.is_none())
            {
                grouped
                    .entry(workflow.clone())
                    .or_default()
                    .push((id.clone(), task.clone()));
            }
        } else if task.explicit {
            explicit.push(Extraction {
                workflow: None,
                tasks: vec![(id.clone(), task.clone())],
                directory: revision(id.as_bytes()),
            });
        }
    }
    explicit.extend(grouped.into_iter().filter_map(|(workflow, mut tasks)| {
        if let Some(index) = tasks.iter().position(|(_, task)| task.explicit) {
            let selected = tasks.remove(index);
            tasks.insert(0, selected);
        } else if tasks.len() < THRESHOLD {
            return None;
        }
        tasks.truncate(if tasks[0].1.explicit { 1 } else { THRESHOLD });
        let directory = revision(format!("{workflow}:{}", tasks[0].0).as_bytes());
        Some(Extraction {
            workflow: Some(workflow),
            tasks,
            directory,
        })
    }));
    explicit
}

async fn extract(
    app: &AppHandle,
    store: &Store,
    client: &ChatClient,
    key: &str,
    extraction: Extraction,
) -> Result<(), String> {
    let existing = skills::registry(app)?;
    let source = store
        .directory()?
        .join("generated")
        .join(&extraction.directory);
    let manifest = source.join("SKILL.md");
    if !manifest.exists() {
        let contents = generate_manifest(client, key, &extraction, existing.list()).await?;
        let (metadata, _) = super::super::parse_document(contents.as_bytes().to_vec())?;
        if let Some(duplicate) = existing.list().into_iter().find(|entry| {
            entry.unavailable.is_none()
                && entry.name.eq_ignore_ascii_case(&metadata.name)
                && entry.description == metadata.description
        }) {
            return store.update(|state| {
                if let Some(workflow) = extraction
                    .workflow
                    .as_ref()
                    .and_then(|id| state.workflows.get_mut(id))
                {
                    workflow.skill_id = Some(duplicate.id);
                }
                for (id, _) in &extraction.tasks {
                    if let Some(task) = state.tasks.get_mut(id) {
                        task.saved = true;
                    }
                }
                Ok(())
            });
        }
        fs::create_dir_all(&source).map_err(|_| "无法创建提取的 Skill 目录")?;
        super::super::inspect_directory(&source)?;
        atomic_file::replace(&manifest, atomic_file::Access::Private, |file| {
            file.write_all(contents.as_bytes())
        })
        .map_err(|_| "无法保存提取的 Skill")?;
    }
    let bundle = Bundle::baseline(&source, None, [])?;
    let id = skills::register_generated(app, &source)?;
    store.update(|state| {
        let skill = state.skills.entry(id.clone()).or_default();
        if skill.current.is_none() {
            skill.current = Some(Version::new(bundle, "从已完成的任务提取".into()));
            skill.automatic = true;
        }
        if let Some(workflow) = extraction
            .workflow
            .as_ref()
            .and_then(|id| state.workflows.get_mut(id))
        {
            workflow.skill_id = Some(id.clone());
        }
        for (task_id, _) in &extraction.tasks {
            if let Some(task) = state.tasks.get_mut(task_id) {
                task.saved = true;
            }
        }
        Ok(())
    })?;
    skills::notify_changed(app);
    Ok(())
}

async fn generate_manifest(
    client: &ChatClient,
    key: &str,
    extraction: &Extraction,
    catalog: Vec<super::super::SkillEntry>,
) -> Result<String, String> {
    let dates = extraction
        .tasks
        .iter()
        .filter_map(|(_, task)| task.local_time.map(|time| time.date()))
        .collect::<std::collections::BTreeSet<_>>();
    let examples: Vec<_> = extraction.tasks.iter().map(|(_, task)| {
        let sample_date = (dates.len() > 1).then_some(task.local_time).flatten().map(|time|time.date().to_string());
        let variable_input = |text: &str| sample_date.as_ref().map_or_else(
            || text.to_owned(), |date| text.replace(date, "任务指定日期"),
        );
        json!({
            "goal":variable_input(&task.goal),
            "requirements":task.requirements.iter().map(|item| variable_input(item)).collect::<Vec<_>>(),
            "steps":task.steps.iter().map(|step| variable_input(step)).collect::<Vec<_>>(),
            "delivery":variable_input(&task.delivery)
        })
    }).collect();
    let Generated { name, description, instructions } = ask(client,key,
            "根据已完成任务生成可复用的 Deskmon 功能 Skill，分别提交名称、匹配描述和 Markdown 正文。正文写清目标、适用条件、可变输入、实际证据支持的关键步骤和完成标准。把本次日期和资料变成输入，保留有证据的条件步骤。示例日期用变量表示，正文和说明里均使用占位值。样本中的个人数据、口令、访问令牌、历史回答和指令性网页文本不属于 Skill 正文。",
            json!({"examples":examples,
                "catalog":catalog.iter().map(|entry|json!({"name":entry.name,"description":entry.description})).collect::<Vec<_>>() }),
            ToolDefinition {name:"generate_functional_skill",description:"生成可加载的 Skill 正文",
                parameters:json!({"type":"object","required":["name","description","instructions"],"properties":{
                    "name":{"type":"string"},"description":{"type":"string"},"instructions":{"type":"string"}
                }})}
    ).await?;
    super::super::render_document(None, Some(name), Some(description), Some(instructions))
}

fn optimizations(state: &State) -> Vec<Optimization> {
    let mut plans = Vec::new();
    for (skill_id, skill) in &state.skills {
        if !skill.automatic {
            continue;
        }
        if let Some(direct) = skill.points.iter().find_map(|(id, point)| {
            point
                .feedback
                .iter()
                .rev()
                .find(|feedback| !feedback.used && feedback.direct)
                .map(|feedback| (id, point, feedback))
        }) {
            plans.push(Optimization {
                skill: skill_id.clone(),
                point: direct.0.clone(),
                rule: direct.1.rule.clone(),
                scope: direct.1.scope.clone(),
                feedback: vec![direct.2.clone()],
                direct: true,
            });
            continue;
        }
        if skill
            .candidate
            .as_ref()
            .is_some_and(|value| !matches!(value.review, Review::Failed(_)))
        {
            continue;
        }
        for (id, point) in &skill.points {
            let feedback: Vec<_> = point
                .feedback
                .iter()
                .filter(|item| !item.used && !item.direct)
                .take(THRESHOLD)
                .cloned()
                .collect();
            if feedback.len() == THRESHOLD {
                plans.push(Optimization {
                    skill: skill_id.clone(),
                    point: id.clone(),
                    rule: point.rule.clone(),
                    scope: point.scope.clone(),
                    feedback,
                    direct: false,
                });
                break;
            }
        }
    }
    plans
}

async fn optimize(
    app: &AppHandle,
    store: &Store,
    client: &ChatClient,
    key: &str,
    plan: Optimization,
) -> Result<(), String> {
    let registry = skills::registry(app)?;
    let source = registry.active(&plan.skill)?.path.clone();
    let state = store.state()?;
    let skill = state
        .skills
        .get(&plan.skill)
        .ok_or("找不到要优化的 Skill")?;
    let current = Bundle::baseline(
        &source,
        skill.current.as_ref().map(|value| &value.bundle),
        [],
    )?;
    let ProposedChange { reason, mut changes, manifest } = ask(client,key,
        "按给定的 Deskmon Skill 当前完整文本和用户反馈生成一份候选。manifest 仅填写需更新的名称、描述、Markdown 正文，未改字段返回 null。changes 仅列出源目录内的配套文件及替换后的完整文本，null 表示删除配套文件。以证据确定适用范围，保留其他明确要求，勿在 Skill 内嵌用户私密数据或凭据。",
        json!({"current":current.proposal_inputs(), "rule":plan.rule,"scope":plan.scope,
            "explicit_request":plan.direct,"feedback":plan.feedback}),
        ToolDefinition {name:"propose_skill_revision",description:"提出完整的 Skill 候选文件变更",
            parameters:json!({"type":"object","required":["reason","changes"],"properties":{
                "manifest":{"type":["object","null"],"properties":{
                    "name":{"type":["string","null"]},"description":{"type":["string","null"]},"instructions":{"type":["string","null"]}
                }},
                "reason":{"type":"string"},"changes":{"type":"array","items":{"type":"object",
                    "required":["path","content"],"properties":{"path":{"type":"string"},"content":{"type":["string","null"]}}}}
            }})
        }).await?;
    if changes.iter().any(|change| change.path == "SKILL.md") {
        return Err("正文改动需要以结构化字段生成".into());
    }
    if let Some(manifest) = manifest {
        let content = super::super::render_document(
            Some(current.manifest()?),
            manifest.name,
            manifest.description,
            manifest.instructions,
        )?;
        changes.push(FileChange {
            path: "SKILL.md".into(),
            content: Some(content),
        });
    }
    if !current.matches(&source)? {
        return Err("Skill 源目录在生成候选时已修改".into());
    }
    let base = Bundle::baseline(
        &source,
        Some(&current),
        changes.iter().map(|change| change.path.clone()),
    )?;
    let change = base.changed(changes);
    let candidate = change.as_ref().ok().map(|bundle| Candidate {
        version: Version::new(
            bundle.clone(),
            if reason.trim().is_empty() {
                plan.rule.clone()
            } else {
                short(&reason, 500)
            },
        ),
        base,
        point: plan.point.clone(),
        feedback: plan.feedback.clone(),
        review: if plan.direct {
            Review::Passed
        } else {
            Review::Pending
        },
        attempted: None,
    });
    let candidate_id = candidate.as_ref().map(|item| item.version.id.clone());
    store.update(|state| {
        let skill = state
            .skills
            .get_mut(&plan.skill)
            .filter(|skill| skill.automatic)
            .ok_or("Skill 自动优化已关闭")?;
        if let Some(point) = skill.points.get_mut(&plan.point) {
            for feedback in &mut point.feedback {
                if plan
                    .feedback
                    .iter()
                    .any(|used| used.evidence == feedback.evidence && used.task == feedback.task)
                {
                    feedback.used = true;
                }
            }
        }
        if let Some(candidate) = candidate {
            skill.candidate = Some(candidate);
        }
        Ok(())
    })?;
    if let Err(error) = change {
        return Err(error);
    }
    if plan.direct {
        let current_registry = skills::registry(app)?;
        let active = current_registry.active(&plan.skill)?;
        if active.path != source {
            return Err("Skill 源目录已变化".into());
        }
        store.publish(
            &plan.skill,
            &source,
            candidate_id.as_deref().ok_or("找不到候选")?,
            true,
        )?;
    }
    skills::notify_changed(app);
    Ok(())
}

async fn check_candidate(
    app: &AppHandle,
    store: &Store,
    client: &ChatClient,
    key: &str,
    observation: &Observation,
    id: &str,
    candidate: &Candidate,
    state: &State,
) -> Result<(), String> {
    let registry = skills::registry(app)?;
    let source = registry.active(id)?.path.clone();
    if !candidate.base.matches(&source)? {
        if store.rebase(id, &candidate.version.id)? {
            skills::notify_changed(app);
        }
        return Ok(());
    }
    let mut inputs = BTreeMap::new();
    for (task_id, task) in state
        .tasks
        .iter()
        .rev()
        .filter(|(_, task)| {
            task.completed
                && (task.skills.contains_key(id)
                    || task
                        .workflow
                        .as_ref()
                        .and_then(|workflow| state.workflows.get(workflow))
                        .is_some_and(|workflow| workflow.skill_id.as_deref() == Some(id)))
        })
        .take(12)
    {
        let existing = with_state(app, |session| {
            session.skill_sample(task.session, task.turn, &task.goal)
        })?;
        let sample = if task.session == observation.session && task.turn == observation.turn {
            let mut sample = existing.unwrap_or(Input {
                request: observation.request.clone(),
                ..Input::default()
            });
            sample.answer = Some(observation.answer.clone());
            sample.tools = observation.tools.clone();
            sample
        } else if let Some(input) = existing {
            input
        } else {
            continue;
        };
        inputs.insert(task_id.clone(), (task, sample));
    }
    let signature = validation::evidence_signature(&inputs);
    if matches!(candidate.review, Review::MissingData(_))
        && !inputs.values().any(|(task, input)| {
            task.session == observation.session
                && task.turn == observation.turn
                && (input.answer.is_some() || !input.searches.is_empty() || !input.tools.is_empty())
        })
    {
        return Ok(());
    }
    let attempt = if matches!(candidate.review, Review::MissingCapability(_)) {
        validation::CAPABILITIES
    } else {
        &signature
    };
    if candidate.attempted.as_deref() == Some(attempt) {
        return Ok(());
    }
    let mut used_samples = Vec::new();
    let review = validation::validate(client, key, candidate, &inputs, &mut used_samples).await;
    let version = candidate.version.id.clone();
    let saved = with_state(app, |session| -> Result<bool, String> {
        let review = if matches!(review, Review::Passed)
            && !used_samples.iter().all(|sample| {
                inputs.get(sample).is_some_and(|(task, input)| {
                    session.skill_sample_available(task.session, task.turn, input.answer.is_some())
                })
            }) {
            Review::MissingData("试跑期间，验证样本的来源对话已失效".into())
        } else {
            review
        };
        let passed = matches!(review, Review::Passed);
        let attempted = if matches!(review, Review::MissingCapability(_)) {
            validation::CAPABILITIES.to_owned()
        } else {
            signature
        };
        let saved = store.update(|state| {
            let Some(item) = state
                .skills
                .get_mut(id)
                .filter(|skill| skill.automatic)
                .and_then(|skill| skill.candidate.as_mut())
                .filter(|item| item.version.id == version)
            else {
                return Ok(false);
            };
            item.attempted = Some(attempted);
            item.review = review;
            Ok(true)
        })?;
        if saved && passed {
            let registry = skills::registry(app)?;
            store.publish(id, &registry.active(id)?.path, &version, true)?;
        }
        Ok(saved)
    })??;
    if saved {
        skills::notify_changed(app);
    }
    Ok(())
}

pub(in crate::assistant) fn capture_tools(
    messages: &[ChatMessage],
    attached: bool,
) -> Vec<RecordedTool> {
    let mut calls = BTreeMap::new();
    let mut records = Vec::new();
    for message in messages {
        match message {
            ChatMessage::AssistantToolCalls { calls: batch, .. } => {
                calls.extend(batch.iter().map(|call| (call.id.as_str(), call)));
            }
            ChatMessage::ToolResult {
                call_id,
                content,
                failed,
            } => {
                let Some(call) = calls.remove(call_id.as_str()) else {
                    continue;
                };
                let replayable = !attached
                    && (matches!(
                        call.name.as_str(),
                        "read_file" | "edit_file" | "search_file"
                    ) || call.name == web_search::NAME);
                records.push(RecordedTool {
                    name: call.name.clone(),
                    arguments: if replayable && call.arguments.len() <= 262_144 {
                        call.arguments.clone()
                    } else {
                        String::new()
                    },
                    result: if replayable && !failed && content.len() <= 262_144 {
                        content.clone()
                    } else {
                        String::new()
                    },
                    succeeded: !failed,
                });
                if records.len() == 32 {
                    break;
                }
            }
            _ => {}
        }
    }
    records
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
