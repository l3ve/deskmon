use super::*;
use crate::assistant::skills::evolution::{
    analysis::{accept, Assessment},
    store::Action,
};

fn manifest(body: &str) -> String {
    format!("---\nname: daily-news\ndescription: 当日简报\n---\n{body}")
}

fn observation(session: u64, turn: u64, skills: BTreeMap<String, String>) -> Observation {
    Observation {
        session,
        turn,
        clock: chrono::NaiveDate::from_ymd_opt(2026, 12, 28)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap(),
        request: "查两站的当日新闻并输出简报。".into(),
        answer: "简报和两个来源链接。".into(),
        context: Vec::new(),
        tools: Vec::new(),
        skills,
    }
}

fn submit(
    state: &mut State,
    observation: &Observation,
    value: serde_json::Value,
    known: &BTreeMap<String, bool>,
) {
    let judgment: Assessment = serde_json::from_value(value).unwrap();
    accept(state, observation, judgment, known);
}

fn complete(workflow: Option<&str>, new_workflow: bool) -> serde_json::Value {
    json!({"goal":"当天资讯","requirements":["两站","附链接"],"steps":["查询","去重","整理"],
        "delivery":"含两站链接的简报","complete":true,"evidence":["answer"],
        "workflow_id":workflow,"new_workflow":new_workflow})
}

#[test]
fn a_repeated_turn_and_an_unclassified_task_do_not_trigger_extraction() {
    let mut state = State::default();
    let known = BTreeMap::new();
    submit(
        &mut state,
        &observation(1, 1, BTreeMap::new()),
        json!({"tasks":[complete(None,false)]}),
        &known,
    );
    let workflow = state.workflows.keys().next().unwrap().clone();
    let second = observation(2, 1, BTreeMap::new());
    let previous = state.tasks.keys().next().cloned();
    for _ in 0..2 {
        submit(
            &mut state,
            &second,
            json!({"tasks":[{
                "task_id":previous, "workflow_id":workflow,
                "goal":"当天资讯", "steps":["查询","去重","整理"], "delivery":"含两站链接的简报",
                "complete":true,"evidence":["answer: 已交付"]
            }]}),
            &known,
        );
    }
    submit(
        &mut state,
        &observation(3, 1, BTreeMap::new()),
        json!({"tasks":[complete(None,false)]}),
        &known,
    );
    assert!(extractions(&state).is_empty());
    let pending = state
        .tasks
        .iter()
        .find(|(_, task)| task.workflow.is_none())
        .unwrap()
        .0
        .clone();
    let mut update = complete(Some(&workflow), false);
    update["task_id"] = json!(pending);
    submit(
        &mut state,
        &observation(3, 2, BTreeMap::new()),
        json!({"tasks":[update]}),
        &known,
    );
    let requests = extractions(&state);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]
            .tasks
            .iter()
            .map(|(_, task)| task.session)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[test]
fn repeated_feedback_during_the_same_task_only_counts_once() {
    let mut state = State::default();
    let known = BTreeMap::from([("skill".into(), true)]);
    state.skills.entry("skill".into()).or_default().automatic = true;
    for index in 1..=3 {
        let run = observation(index, 1, BTreeMap::from([("skill".into(), "v1".into())]));
        submit(
            &mut state,
            &run,
            json!({"tasks":[complete(None,false)],"feedback":[{
                "task_index":0,"skill_id":"skill","rule":"过滤旧闻","scope":"每日简报",
                "expected":"只收当天的新闻","observed":"含昨天的新闻","evidence":"user"
            }]}),
            &known,
        );
        if index == 1 {
            let task = state.tasks.keys().next().unwrap().clone();
            submit(
                &mut state,
                &observation(1, 2, BTreeMap::new()),
                json!({"feedback":[{
                    "task_id":task,"skill_id":"skill","rule":"过滤旧闻","scope":"每日简报",
                    "expected":"只收当天的新闻","observed":"用户再次指出昨天的文章","evidence":"user"
                }]}),
                &known,
            );
        }
        assert_eq!(optimizations(&state).len(), usize::from(index == 3));
    }
    let plans = optimizations(&state);
    assert_eq!(plans[0].feedback.len(), 3);
    assert!(plans[0].feedback[0].evidence.contains('\n'));
}

fn candidate(store: &Store, directory: &std::path::Path, text: &str, review: Review) -> String {
    let base = Bundle::baseline(directory, None, []).unwrap();
    let replacement = base
        .changed(vec![FileChange {
            path: "SKILL.md".into(),
            content: Some(manifest(text)),
        }])
        .unwrap();
    let version = Version::new(replacement, text.into());
    let id = version.id.clone();
    store
        .update(|state| {
            state.skills.get_mut("news").unwrap().candidate = Some(Candidate {
                version,
                base,
                point: "dates".into(),
                feedback: Vec::new(),
                review,
                attempted: None,
            });
            Ok(())
        })
        .unwrap();
    id
}

#[test]
fn manual_upgrade_skip_and_rollback_update_the_registered_source() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("skill");
    fs::create_dir(&path).unwrap();
    let path = path.canonicalize().unwrap();
    fs::write(path.join("SKILL.md"), manifest("第一版")).unwrap();
    let store_path = home.path().join("evolution");
    let store = Store::open(Some(store_path.clone()));
    store
        .action("news", &path, Action::SetAutomatic { enabled: true })
        .unwrap();
    let skipped = candidate(
        &store,
        &path,
        "跳过的版本",
        Review::MissingData("没有旧文章".into()),
    );
    assert!(store.review("news", &skipped).is_ok());
    store
        .action(
            "news",
            &path,
            Action::Skip {
                version: skipped.clone(),
            },
        )
        .unwrap();
    assert!(store.review("news", &skipped).is_err());
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md")).unwrap(),
        manifest("第一版")
    );

    for text in ["第二版", "第三版", "第四版", "第五版"] {
        let version = candidate(
            &store,
            &path,
            text,
            Review::MissingCapability("缺少验证手段".into()),
        );
        store
            .action("news", &path, Action::Upgrade { version })
            .unwrap();
    }
    drop(store);
    let restored = Store::open(Some(store_path));
    let status = serde_json::to_value(restored.summary("news")).unwrap();
    assert_eq!(status["history"].as_array().unwrap().len(), 3);
    assert_eq!(status["current"]["reason"], "第五版");
    let third = status["history"][1]["id"].as_str().unwrap();
    restored
        .action(
            "news",
            &path,
            Action::Rollback {
                version: third.into(),
            },
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md")).unwrap(),
        manifest("第三版")
    );
    let status = serde_json::to_value(restored.summary("news")).unwrap();
    let fifth = status["history"][0]["id"].as_str().unwrap();
    restored
        .action(
            "news",
            &path,
            Action::Rollback {
                version: fifth.into(),
            },
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md")).unwrap(),
        manifest("第五版")
    );
}

#[test]
fn manual_upgrade_rejects_a_candidate_after_external_manual_edit() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("skill");
    fs::create_dir(&path).unwrap();
    let path = path.canonicalize().unwrap();
    fs::write(path.join("SKILL.md"), manifest("第一版")).unwrap();
    let store = Store::open(Some(home.path().join("evolution")));
    store
        .action("news", &path, Action::SetAutomatic { enabled: true })
        .unwrap();
    let version = candidate(
        &store,
        &path,
        "待判断的第二版",
        Review::MissingData("缺样本".into()),
    );
    fs::write(path.join("SKILL.md"), manifest("我自己的编辑")).unwrap();
    assert!(store
        .action("news", &path, Action::Upgrade { version })
        .is_err());
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md")).unwrap(),
        manifest("我自己的编辑")
    );
}

#[tokio::test]
#[ignore = "uses the configured model with three synthetic completed conversations"]
async fn real_model_groups_three_completed_briefs_and_generates_a_skill() {
    let client = crate::model::ModelPreferences::default()
        .chat_model()
        .unwrap();
    let key = client
        .provider()
        .key()
        .unwrap()
        .expect("需要已配置的模型密钥");
    let mut state = State::default();
    for index in 0..3 {
        let mut run = observation(index + 1, 1, BTreeMap::new());
        run.clock += chrono::Duration::days(index as i64);
        run.request = format!(
            "请查 36氪和 InfoQ 在 {} 发布的新闻，去重后给我一份带原文链接的简报。",
            run.clock.date()
        );
        run.answer = format!("{} 两站均已核查。去重后的简报：\n- 数据库缓存在服务端的实践 [36氪](https://36kr.com/example)\n- 开源框架发布 [InfoQ](https://infoq.cn/example)",run.clock.date());
        run.tools = [("36kr.com","数据库缓存在服务端的实践"),("infoq.cn","开源框架发布")].iter().map(|(site,title)| RecordedTool {
            name:"web_search".into(),arguments:json!({"query":site}).to_string(),
            result:json!({"results":[{"title":title,"url":format!("https://{site}/example"),"date":run.clock.date().to_string()}]}).to_string(),
            succeeded:true,
        }).collect();
        let judgment = analysis::assess(&client, &key, &run, &state, &json!([]))
            .await
            .unwrap();
        let detail = format!("{judgment:?}");
        analysis::accept(&mut state, &run, judgment, &BTreeMap::new());
        assert_eq!(
            extractions(&state).len(),
            usize::from(index == 2),
            "判断：{detail}，任务：{:?}",
            state
                .tasks
                .values()
                .map(|task| (&task.goal, &task.workflow, task.completed))
                .collect::<Vec<_>>()
        );
    }
    let request = extractions(&state).pop().unwrap();
    let contents = generate_manifest(&client, &key, &request, Vec::new())
        .await
        .unwrap();
    assert!(
        contents.to_ascii_lowercase().contains("infoq")
            && (contents.contains("36氪") || contents.to_ascii_lowercase().contains("36kr"))
    );
    assert!(!contents.contains("2026-12-28"));
}
