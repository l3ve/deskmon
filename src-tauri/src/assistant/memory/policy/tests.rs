use super::*;
use crate::assistant::memory::{CandidateView, Scope, TopicView};
use serde_json::json;

fn project(id: u64, name: &str, path: &str) -> Scope {
    Scope::Project {
        id,
        name: name.into(),
        path: Some(path.into()),
    }
}

fn proposal(source: &str, updates: serde_json::Value) -> Proposal {
    let mut entry = json!({
        "topic": "提交说明语言",
        "text": "提交说明使用英文",
        "evidence": source,
        "scope": "infer"
    });
    for (name, value) in updates.as_object().unwrap() {
        entry[name] = value.clone();
    }
    parse_proposals(&json!({"proposals": [entry]}).to_string())
        .unwrap()
        .pop()
        .unwrap()
}

#[test]
fn accepts_model_wording_for_both_reproduced_residence_statements() {
    let snapshot = Snapshot::default();
    for (source, title) in [
        ("记住我住在杭州", "常住城市"),
        ("我现在生活在杭州", "居住城市"),
    ] {
        let result = resolve_proposal(
            proposal(
                source,
                json!({"topic": title, "text": "用户现居杭州", "scope": "global"}),
            ),
            Source::Auto,
            source,
            &snapshot,
            None,
            None,
        );
        assert!(
            matches!(&result, Ok((Decision::Ready(Draft { topic, text, .. }), _)) if topic == title && text == "用户现居杭州"),
            "{source}: {:?}",
            result.err()
        );
    }
}

#[test]
fn validates_evidence_location_fields_and_credentials() {
    let snapshot = Snapshot::default();
    let authored = "以后提交说明用英文";
    let secret = "以后提交说明用英文，API Key：sk-exampleAAAAAAAAAAAAAA";
    for (source, quote, updates, rejection) in [
        (authored, "", json!({}), Rejection::InvalidEvidenceLength),
        (
            authored,
            "提交说明用中文",
            json!({}),
            Rejection::EvidenceNotFound,
        ),
        (
            authored,
            authored,
            json!({"topic":" "}),
            Rejection::InvalidTopic,
        ),
        (
            authored,
            authored,
            json!({"text":" "}),
            Rejection::InvalidContent,
        ),
        (
            authored,
            authored,
            json!({"condition":"无效\u{0000}条件"}),
            Rejection::InvalidCondition,
        ),
        (secret, authored, json!({}), Rejection::CredentialDetected),
        (
            authored,
            authored,
            json!({"text":"密码：sensitiveExample"}),
            Rejection::CredentialDetected,
        ),
    ] {
        for route in [Source::Auto, Source::Manual] {
            assert_eq!(
                resolve_proposal(
                    proposal(quote, updates.clone()),
                    route,
                    source,
                    &snapshot,
                    None,
                    None
                )
                .err(),
                Some(rejection),
            );
        }
    }
}

#[test]
fn replaces_only_on_explicit_correction() {
    let snapshot = Snapshot::default();
    for (source, expected) in [
        ("以后也可以用英文写提交说明", false),
        ("以后用英文写提交说明", false),
        ("例如：以后改用英文写提交说明", false),
        ("以后改用英文写提交说明吗？", false),
        ("之前中文版作废，以后改用英文写提交说明", true),
    ] {
        let p = proposal(source, json!({"replace": true}));
        assert!(matches!(
            resolve(p, Source::Auto, source, &snapshot, None),
            Some(Decision::Ready(Draft { replace, .. })) if replace == expected
        ));
    }
}

#[test]
fn uses_only_grounded_project_scope() {
    let snapshot = Snapshot {
        scopes: vec![
            project(1, "Deskmon", "/projects/a/Deskmon"),
            project(2, "Deskmon", "/projects/b/Deskmon"),
            project(3, "Poetry", "/projects/Poetry"),
        ],
        ..Snapshot::default()
    };
    let prior = vec!["现在处理 Poetry 项目".into()];
    assert_eq!(select_project(&snapshot, "写个提交说明", &prior), Some(3));
    assert_eq!(
        select_project(&snapshot, "对比一下 Deskmon 的做法", &prior),
        Some(3)
    );
    assert_eq!(select_project(&snapshot, "改 Deskmon 项目", &prior), None);
    assert_eq!(
        select_project(&snapshot, "改 /projects/b/Deskmon/src", &prior),
        Some(2)
    );
    assert_eq!(
        select_project(&snapshot, "改 Deskmon 和 Poetry 项目", &prior),
        None
    );
    assert_eq!(
        select_project(&snapshot, "切换到新项目 Workbench", &prior),
        None
    );
    assert_eq!(
        select_project(&snapshot, "接下来处理 Workbench 项目", &prior),
        None
    );
    assert_eq!(
        select_project(&snapshot, "修改 /projects/b/Deskmon-copy/src", &[]),
        None
    );
    assert_eq!(
        select_project(
            &snapshot,
            "解释这份日志：\n\x60\x60\x60\n/projects/b/Deskmon/src\n\x60\x60\x60",
            &prior
        ),
        Some(3)
    );

    let source = "这个项目以后用英文写提交说明";
    assert!(resolve(
        proposal(source, json!({})),
        Source::Auto,
        source,
        &snapshot,
        None
    )
    .is_none());
    assert!(matches!(
        resolve(
            proposal(source, json!({})),
            Source::Manual,
            source,
            &snapshot,
            None
        ),
        Some(Decision::NeedsScope { .. })
    ));
    let forged = proposal(source, json!({"scope":"project", "projectName":"Invented"}));
    assert!(resolve(forged, Source::Auto, source, &snapshot, None).is_none());

    let named = "Workbench 项目以后用英文写提交说明";
    let grounded = proposal(named, json!({"scope":"project", "projectName":"Workbench"}));
    assert!(matches!(
        resolve(grounded, Source::Auto, named, &snapshot, None),
        Some(Decision::Ready(Draft { scope: ScopeTarget::NewProject { name, .. }, .. }))
            if name == "Workbench"
    ));

    let source = "Poetry 的提交说明以后用英文";
    assert!(matches!(
        resolve(
            proposal(source, json!({"scope":"global"})),
            Source::Auto,
            source,
            &snapshot,
            None
        ),
        Some(Decision::Ready(Draft {
            scope: ScopeTarget::Project { id: 3 },
            ..
        }))
    ));
    let ambiguous = "Deskmon 项目的提交说明以后用英文";
    assert!(resolve(
        proposal(ambiguous, json!({})),
        Source::Auto,
        ambiguous,
        &snapshot,
        None
    )
    .is_none());
}

fn candidate(id: u64, content: &str, confidence: u8, available: bool) -> CandidateView {
    CandidateView {
        id,
        text: content.into(),
        confidence,
        available,
        updated_at: 1_796_269_200_000,
        source: Source::Auto,
    }
}

fn group(
    id: u64,
    scope: Scope,
    title: &str,
    condition: Option<&str>,
    candidates: Vec<CandidateView>,
) -> TopicView {
    TopicView {
        id,
        scope,
        title: title.into(),
        condition: condition.map(str::to_owned),
        candidates,
        revoked: vec![],
    }
}

#[test]
fn candidate_id_does_not_merge_different_values() {
    let snapshot = Snapshot {
        topics: vec![group(
            10,
            Scope::Global,
            "测试框架",
            None,
            vec![candidate(100, "测试框架使用 Vitest", 100, true)],
        )],
        ..Snapshot::default()
    };
    let raw = "以后测试框架使用 Jest";
    let draft = proposal(
        raw,
        json!({"topic":"测试框架", "text":"测试框架使用 Jest", "topicId":10, "candidateId":100}),
    );
    assert!(matches!(
        resolve(draft, Source::Auto, raw, &snapshot, None),
        Some(Decision::Ready(Draft { text, .. })) if text.ends_with("Jest")
    ));
}

#[test]
fn auto_topic_id_reuses_a_valid_group_without_title_overlap() {
    let snapshot = Snapshot {
        topics: vec![
            group(10, Scope::Global, "住哪儿", None, vec![]),
            group(
                20,
                project(1, "Deskmon", "/projects/Deskmon"),
                "居住城市",
                None,
                vec![],
            ),
            group(30, Scope::Global, "居住城市", Some("项目出差期间"), vec![]),
        ],
        ..Snapshot::default()
    };
    let source = "我现在生活在杭州";
    let with_topic_id = |id| {
        proposal(
            source,
            json!({
                "topic":"居住城市", "text":"用户现居杭州", "topicId":id, "scope":"global"
            }),
        )
    };
    assert!(matches!(
        resolve(with_topic_id(10), Source::Auto, source, &snapshot, None),
        Some(Decision::Ready(Draft { topic, .. })) if topic == "住哪儿"
    ));
    for id in [20, 30, 99] {
        assert_eq!(
            resolve_proposal(
                with_topic_id(id),
                Source::Auto,
                source,
                &snapshot,
                None,
                None
            )
            .err(),
            Some(Rejection::InvalidTopicReference),
        );
    }
}

#[test]
fn reaffirmation_checks_current_evidence_and_candidate_scope() {
    let deskmon = project(1, "Deskmon", "/projects/Deskmon");
    let poetry = project(2, "Poetry", "/projects/Poetry");
    let mut topic = group(
        10,
        deskmon.clone(),
        "提交说明语言",
        Some("国内同事"),
        vec![candidate(100, "国内同事的提交说明用中文", 100, true)],
    );
    topic
        .revoked
        .push(candidate(101, "国内同事的提交说明用英文", 0, false));
    let snapshot = Snapshot {
        scopes: vec![deskmon, poetry],
        topics: vec![topic],
        ..Snapshot::default()
    };
    let authored = "这条还是按给国内同事用汉语的约定来";
    let read = |id, evidence: &str| {
        parse_proposals::<AutoProposal>(
            &json!({"proposals":[{
                "action":"reaffirm", "candidateId":id, "evidence":evidence,
            }]})
            .to_string(),
        )
        .unwrap()
        .pop()
        .unwrap()
    };
    let (draft, _) =
        resolve_automatic(read(100, authored), authored, &snapshot, Some(1), None).unwrap();
    assert_eq!(draft.scope, ScopeTarget::Project { id: 1 });
    assert_eq!(draft.condition.as_deref(), Some("国内同事"));
    assert_eq!(draft.text, "国内同事的提交说明用中文");
    assert!(!draft.replace);

    for (id, evidence, current_project, rejection) in [
        (100, authored, Some(2), Rejection::UnresolvedScope),
        (100, "上一轮的原文", Some(1), Rejection::EvidenceNotFound),
        (101, authored, Some(1), Rejection::InvalidCandidateReference),
        (999, authored, Some(1), Rejection::InvalidCandidateReference),
    ] {
        assert_eq!(
            resolve_automatic(
                read(id, evidence),
                authored,
                &snapshot,
                current_project,
                None
            )
            .unwrap_err(),
            rejection
        );
    }

    let attempts_to_rename = json!({"proposals":[{
        "action":"reaffirm", "candidateId":100, "text":"改成粤语", "evidence":authored,
    }]});
    assert!(matches!(
        parse_proposals::<AutoProposal>(&attempts_to_rename.to_string()),
        Err(ParseError::InvalidArguments)
    ));

    let mixed_operations = json!({"proposals":[{
        "action":"new", "topic":"提交说明语言", "text":"改成粤语", "candidateId":100, "evidence":authored,
    }]});
    let proposal = parse_proposals::<AutoProposal>(&mixed_operations.to_string())
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        resolve_automatic(proposal, authored, &snapshot, Some(1), None).unwrap_err(),
        Rejection::CandidateReferenceRequiresReaffirmation
    );
}

#[test]
fn includes_all_enabled_groups_with_their_scope_and_conditions() {
    let deskmon = project(1, "Deskmon", "/projects/Deskmon");
    let poetry = project(2, "Poetry", "/projects/Poetry");
    let global = group(
        10,
        Scope::Global,
        "提交说明语言",
        Some("国内同事"),
        vec![candidate(100, "全局用法", 100, true)],
    );
    let mut scoped = group(
        20,
        deskmon.clone(),
        "提交说明语言",
        Some("国内同事"),
        vec![
            candidate(200, "项目首选", 100, true),
            candidate(201, "正权重显示零", 0, true),
            candidate(202, "手动停用词条", 0, false),
        ],
    );
    scoped.revoked.push(candidate(203, "已撤销词条", 100, true));
    let overseas = group(
        30,
        poetry.clone(),
        "提交说明语言",
        Some("海外同事"),
        vec![candidate(300, "海外词条", 100, true)],
    );
    let snapshot = Snapshot {
        scopes: vec![deskmon, poetry],
        topics: vec![global, scoped, overseas],
        ..Snapshot::default()
    };
    let rendered = history_prompt(&snapshot, 10_000);
    assert!(rendered.contains("项目首选"));
    assert!(rendered.contains("正权重显示零"));
    assert!(!rendered.contains("手动停用词条"));
    assert!(!rendered.contains("已撤销词条"));
    assert!(rendered.contains("全局用法"));
    assert!(rendered.contains("海外词条"));
    let groups = rendered
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0]["scope"], json!({"kind": "global"}));
    assert_eq!(groups[1]["scope"]["path"], "/projects/Deskmon");
    assert_eq!(groups[1]["condition"], "国内同事");
    assert_eq!(groups[2]["scope"]["name"], "Poetry");
    assert_eq!(groups[2]["condition"], "海外同事");
}

#[test]
fn adds_whole_groups_in_store_order_until_the_budget_runs_out() {
    let first = group(
        1,
        Scope::Global,
        "一组",
        None,
        vec![
            candidate(10, "第一个候选", 70, true),
            candidate(11, "第二个候选", 30, true),
        ],
    );
    let mut snapshot = Snapshot {
        topics: vec![first],
        ..Snapshot::default()
    };
    let first_group = history_prompt(&snapshot, 10_000);
    assert!(history_prompt(&snapshot, first_group.len() - 1).is_empty());
    snapshot.topics.push(group(
        2,
        Scope::Global,
        "二组",
        None,
        vec![candidate(20, "第三个候选", 100, true)],
    ));
    assert_eq!(history_prompt(&snapshot, first_group.len()), first_group);
}

#[test]
fn matches_all_condition_terms_for_memory_proposals() {
    let condition = "国内同事且内部发布";
    for input in ["发给国内同事", "内部发布", "给海外同事内部发布"] {
        assert!(!condition_applies(input, condition));
    }
    assert!(condition_applies("发给国内的同事，用于内部发布", condition));
}

#[test]
fn model_receives_the_semantic_rules_and_its_condition_survives_validation() {
    let snapshot = Snapshot::default();
    let prompt = auto_system_prompt(&snapshot, None, 10_000);
    assert!(prompt.contains("复述、引用、假设、举例、提问、一次性或暂定指令不计入"));
    assert!(prompt.contains("原话未支持的事实"));
    assert!(prompt.contains("evidence 必须逐字引用本轮原文"));

    let source = "给国内同事的提交说明用中文，给海外同事的用英文";
    let result = resolve(
        proposal(
            "给海外同事的用英文",
            json!({"topic": "提交说明语言", "text": "面向海外团队成员时以英语撰写提交信息", "condition": "面向海外团队成员"}),
        ),
        Source::Auto,
        source,
        &snapshot,
        None,
    );
    assert!(matches!(
        result,
        Some(Decision::Ready(Draft { condition: Some(condition), text, .. }))
            if condition == "面向海外团队成员" && text == "面向海外团队成员时以英语撰写提交信息"
    ));
}

#[test]
fn negated_revocation_never_replaces_and_offsets_follow_the_user_text() {
    let snapshot = Snapshot::default();
    for raw in [
        "旧规则不要作废，以后提交说明也可以用英文",
        "中文版不应作废，以后提交说明用英文",
        "中文版没有作废，以后提交说明用英文",
        "考虑对旧规则作废，以后提交说明用英文",
    ] {
        let mut entry = proposal(raw, json!({"replace": true}));
        assert!(
            !evidence::explicit_replacement(raw, "以后提交说明用英文"),
            "{raw}"
        );
        entry.evidence = raw.split('，').next_back().unwrap().into();
        if let Some(Decision::Ready(draft)) = resolve(entry, Source::Auto, raw, &snapshot, None) {
            assert!(!draft.replace, "{raw}");
        }
    }
    let text = "以后改用中文写提交说明。以后改用英文写提交说明。";
    let first = proposal(
        "以后改用中文写提交说明",
        json!({"text":"提交说明使用中文","replace":true}),
    );
    let last = proposal("以后改用英文写提交说明", json!({"replace":true}));
    let offset = |proposal| {
        resolve_proposal(proposal, Source::Auto, text, &snapshot, None, None)
            .ok()
            .unwrap()
            .1
    };
    assert!(offset(last) > offset(first));
}

#[test]
fn discovers_new_named_task_scope_without_crossing_a_switch_or_ambiguity() {
    let snapshot = Snapshot::default();
    let raw = "这个项目以后用英文写提交说明";
    let recent = ["现在处理 Deskmon 项目".to_owned()];
    let project = discover_project(&snapshot, raw, &recent);
    assert_eq!(
        project,
        Some(ScopeTarget::NewProject {
            name: "Deskmon".into(),
            path: None
        })
    );
    assert!(matches!(
        resolve_with_context(proposal(raw, json!({"scope": "project"})), Source::Auto, raw, &snapshot, None, project.as_ref()),
        Some(Decision::Ready(Draft { scope: ScopeTarget::NewProject { name, .. }, .. })) if name == "Deskmon"
    ));
    assert!(resolve_with_context(
        proposal(raw, json!({"scope":"project","projectName":"Guessed"})),
        Source::Auto,
        raw,
        &snapshot,
        None,
        project.as_ref(),
    )
    .is_none());
    for latest in [
        "现在处理 Deskmon 和 Poetry 项目",
        "切换到另一个项目",
        "比较 Deskmon 和 Poetry 项目",
    ] {
        let recent = ["现在处理 Deskmon 项目".to_owned(), latest.to_owned()];
        assert_eq!(discover_project(&snapshot, raw, &recent), None, "{latest}");
    }
}

#[test]
fn routes_synonyms_to_paused_candidates_without_recalling_them() {
    let snapshot = Snapshot {
        topics: vec![group(
            10,
            Scope::Global,
            "提交说明语言",
            None,
            vec![candidate(100, "提交说明使用英文", 0, false)],
        )],
        ..Snapshot::default()
    };
    let raw = "以后提交说明用英文";
    for source in [Source::Auto, Source::Manual] {
        assert!(matches!(
            resolve(proposal(raw, json!({"text": "提交说明用英文"})), source, raw, &snapshot, None),
            Some(Decision::Ready(Draft { text, .. })) if text == "提交说明使用英文"
        ));
    }
    assert!(history_prompt(&snapshot, 10_000).is_empty());
    assert!(!manual_system_prompt(&snapshot, raw, None, 10_000).contains("提交说明使用英文"));
}
