use super::*;
use serde_json::json;
use tempfile::tempdir;

fn draft(text: &str) -> Draft {
    Draft {
        scope: ScopeTarget::Global,
        topic: "提交说明语言".into(),
        condition: None,
        text: text.into(),
        replace: false,
    }
}

fn save(store: &Store, entries: Vec<Draft>, source: Source, key: &str) -> ApplyResult {
    store
        .apply(
            entries,
            Evidence {
                source,
                key: key.into(),
            },
            store.snapshot().unwrap().revision,
        )
        .unwrap()
}

fn scores(snapshot: &Snapshot) -> Vec<(&str, u8, bool)> {
    snapshot.topics[0]
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.text.as_str(),
                candidate.confidence,
                candidate.available,
            )
        })
        .collect()
}

fn edit(store: &Store, action: Action) -> Snapshot {
    store
        .mutate(action, store.snapshot().unwrap().revision)
        .unwrap()
}

#[test]
fn section_edits_preserve_text_and_only_conflict_with_changes_to_the_same_section() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let background = "\n  常住杭州。\n\n主力电脑是 Mac。  \n\n";
    save(&store, vec![draft("旧词条")], Source::Auto, "legacy");
    assert!(store
        .sections()
        .unwrap()
        .sections
        .iter()
        .all(|section| section.text.is_empty()));

    store
        .replace_section(MemoryType::Background, "", background)
        .unwrap();
    store
        .replace_section(MemoryType::Preference, "", "先看结论。")
        .unwrap();
    assert!(store
        .replace_section(MemoryType::Background, "", "过期草稿")
        .is_err());
    let reopened = Store::open(path).unwrap();
    let snapshot = reopened.sections().unwrap();
    assert_eq!(snapshot.sections[0].text, background);
    assert_eq!(snapshot.sections[1].text, "先看结论。");
    assert_eq!(snapshot.sections[2].memory_type, MemoryType::OngoingMatter);

    let saved = reopened
        .replace_section(MemoryType::Background, background, "")
        .unwrap();
    assert!(saved.sections[0].text.is_empty());
    assert_eq!(saved.sections[1].text, "先看结论。");
}

#[test]
fn approved_memory_changes_patch_the_intended_text_in_the_section() {
    use super::writing::{Change, EntryContent};

    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let background = "  常住杭州；办公用 Mac。\n\n和妹妹照顾猫。\n";
    store
        .replace_section(MemoryType::Background, "", background)
        .unwrap();
    let snapshot = store.snapshot().unwrap();
    let id = snapshot.topics[0].candidates[0].id;
    let mut capture =
        turn::Capture::prepare(snapshot.clone(), "我搬到上海了".into(), 12_000, None).unwrap();
    let mut proposal = json!({
        "action":"update","candidateId":id,"memoryType":"个人背景","text":"常住上海",
        "evidence":"我搬到上海了",
    });
    let rejected: serde_json::Value = serde_json::from_str(
        &capture
            .stage(&json!({"explicitRequest":false,"proposals":[proposal]}).to_string())
            .unwrap()
            .tool_result(),
    )
    .unwrap();
    assert_eq!(rejected["rejections"][0]["reason"], "invalid_target_quote");
    proposal["targetQuote"] = json!("常住杭州");
    assert_eq!(
        capture
            .stage(&json!({"explicitRequest":false,"proposals":[proposal]}).to_string())
            .unwrap()
            .staged_count,
        0
    );
    proposal["text"] = json!("常住上海；办公用 Mac。；办公用 Mac。");
    assert_eq!(
        capture
            .stage(&json!({"explicitRequest":false,"proposals":[proposal]}).to_string())
            .unwrap()
            .staged_count,
        0
    );
    proposal["text"] = json!("常住上海；办公用 Mac。");
    assert_eq!(
        capture
            .stage(&json!({"explicitRequest":false,"proposals":[proposal]}).to_string())
            .unwrap()
            .staged_count,
        1
    );
    let saved = store
        .apply_writes(
            vec![
                Change::Update {
                    id,
                    entry: EntryContent {
                        text: "常住上海；办公用 Mac。".into(),
                        memory_type: MemoryType::Background,
                    },
                    target_quote: Some("常住杭州".into()),
                },
                Change::New(EntryContent {
                    text: "推荐美食时也考虑辣味。".into(),
                    memory_type: MemoryType::Preference,
                }),
            ],
            Evidence {
                source: Source::Auto,
                key: "automatic-write".into(),
            },
            snapshot.revision,
        )
        .unwrap();
    assert_eq!(saved.saved[0].candidate_id, id);
    assert_eq!(saved.saved[1].memory_type, Some(MemoryType::Preference));
    let reopened = Store::open(path).unwrap();
    let sections = reopened.sections().unwrap().sections;
    assert_eq!(
        sections[0].text,
        "  常住上海；办公用 Mac。\n\n和妹妹照顾猫。\n"
    );
    assert_eq!(sections[1].text, "推荐美食时也考虑辣味。");
}

#[test]
fn scores_reflect_frequency_and_exactly_one_recency_bonus() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let first = save(&store, vec![draft("英文")], Source::Auto, "a");
    assert_eq!(scores(&first.snapshot), [("英文", 100, true)]);
    let second = save(&store, vec![draft("中文")], Source::Auto, "b");
    assert_eq!(
        scores(&second.snapshot),
        [("中文", 60, true), ("英文", 40, true)]
    );
    let third = save(&store, vec![draft("英文")], Source::Auto, "c");
    assert_eq!(
        scores(&third.snapshot),
        [("英文", 71, true), ("中文", 29, true)]
    );
    assert_eq!(third.saved[0].candidate_id, first.saved[0].candidate_id);
}

#[test]
fn hands_on_confirmation_accumulates_once_per_route_through_restarts() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let original = save(&store, vec![draft("英文。")], Source::Auto, "same");
    save(&store, vec![draft("中文")], Source::Auto, "alternative");
    let manual = save(&store, vec![draft("英文")], Source::Manual, "same");
    assert_eq!(manual.saved[0].candidate_id, original.saved[0].candidate_id);
    assert_eq!(
        scores(&manual.snapshot),
        [("英文。", 78, true), ("中文", 22, true)]
    );
    drop(store);
    let reopened = Store::open(path).unwrap();
    let retry = reopened
        .apply(
            vec![draft("英文")],
            Evidence {
                source: Source::Manual,
                key: "same".into(),
            },
            1,
        )
        .unwrap();
    assert_eq!(retry.saved[0].candidate_id, original.saved[0].candidate_id);
    assert_eq!(retry.snapshot.revision, manual.snapshot.revision);
    assert_eq!(scores(&retry.snapshot), scores(&manual.snapshot));
}

#[test]
fn manual_selection_claims_each_resolved_candidate_once() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let selection = || Evidence {
        source: Source::Manual,
        key: "selection".into(),
    };
    let first = save(&store, vec![draft("英文")], Source::Manual, "selection");
    let mut project = draft("英文");
    project.scope = ScopeTarget::NewProject {
        name: "Docs".into(),
        path: Some("/work/./docs".into()),
    };
    assert!(store
        .apply(vec![draft("英文"), project.clone()], selection(), 0)
        .is_err());
    assert_eq!(store.snapshot().unwrap().scopes.len(), 1);
    let second = store
        .apply(vec![project], selection(), first.snapshot.revision)
        .unwrap();
    let Scope::Project { id, .. } = second.snapshot.scopes[1] else {
        panic!("missing project");
    };
    assert_ne!(second.saved[0].candidate_id, first.saved[0].candidate_id);

    let mut project_retry = draft("英文。");
    project_retry.scope = ScopeTarget::Project { id };
    let retry = store
        .apply(vec![draft(" 英文 "), project_retry.clone()], selection(), 0)
        .unwrap();
    assert_eq!(retry.snapshot.revision, second.snapshot.revision);
    assert_eq!(retry.saved[0].candidate_id, first.saved[0].candidate_id);
    assert_eq!(retry.saved[1].candidate_id, second.saved[0].candidate_id);

    let new_candidate = save(&store, vec![draft("中文")], Source::Manual, "selection");
    assert_eq!(
        scores(&new_candidate.snapshot),
        [("中文", 56, true), ("英文", 44, true)]
    );
    project_retry.condition = Some("海外同事".into());
    let new_condition = save(&store, vec![project_retry], Source::Manual, "selection");
    assert_eq!(new_condition.snapshot.topics.len(), 3);
    assert_ne!(
        new_condition.saved[0].candidate_id,
        second.saved[0].candidate_id
    );
}

#[test]
fn a_manual_selection_retry_cannot_restore_a_deleted_candidate() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let mut selected = draft("唯一的私密词条");
    selected.topic = "私密主题".into();
    let first = save(&store, vec![selected.clone()], Source::Manual, "selection");
    let deleted = edit(
        &store,
        Action::Delete {
            id: first.saved[0].candidate_id,
        },
    );
    drop(store);
    let persisted = std::fs::read_to_string(&path).unwrap();
    assert!(!persisted.contains(&selected.text));
    assert!(!persisted.contains(&selected.topic));
    let store = Store::open(path).unwrap();
    let retry = store
        .apply(
            vec![selected.clone()],
            Evidence {
                source: Source::Manual,
                key: "selection".into(),
            },
            first.snapshot.revision,
        )
        .unwrap();
    assert_eq!(retry.snapshot.revision, deleted.revision);
    assert!(retry.snapshot.topics.is_empty());
    assert!(retry.saved.is_empty());
    let fresh = save(
        &store,
        vec![selected.clone()],
        Source::Manual,
        "new selection",
    );
    assert_ne!(fresh.saved[0].candidate_id, first.saved[0].candidate_id);
    let old = save(&store, vec![selected], Source::Manual, "selection");
    assert!(old.saved.is_empty());
    assert_eq!(old.snapshot.revision, fresh.snapshot.revision);
}

#[test]
fn automatic_turn_receipt_still_reuses_the_whole_original_result() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let first = save(&store, vec![draft("英文")], Source::Auto, "turn");
    let mut other = draft("中文");
    other.topic = "界面语言".into();
    let retry = store
        .apply(
            vec![other],
            Evidence {
                source: Source::Auto,
                key: "turn".into(),
            },
            0,
        )
        .unwrap();
    assert_eq!(retry.snapshot.revision, first.snapshot.revision);
    assert_eq!(retry.saved[0].candidate_id, first.saved[0].candidate_id);
    assert_eq!(retry.snapshot.topics.len(), 1);
}

#[test]
fn individual_conditions_and_homonymous_project_paths_stay_separate() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let mut domestic = draft("中文");
    domestic.condition = Some("国内同事".into());
    let mut international = draft("英文");
    international.condition = Some("海外同事".into());
    let projects = ["/work/docs", "/other/docs"].map(|path| {
        let mut entry = draft("中文");
        entry.scope = ScopeTarget::NewProject {
            name: "Docs".into(),
            path: Some(path.into()),
        };
        entry
    });
    let state = save(
        &store,
        vec![domestic, international]
            .into_iter()
            .chain(projects)
            .collect(),
        Source::Auto,
        "batch",
    );
    assert_eq!(state.saved.len(), 4);
    assert_eq!(state.snapshot.topics.len(), 4);
    assert_eq!(state.snapshot.scopes.len(), 3);
    assert!(state
        .snapshot
        .topics
        .iter()
        .all(|topic| topic.candidates[0].confidence == 100));
}

#[test]
fn explicit_replacement_archives_conflicts_and_idempotence_does_not_resurrect_deletion() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    save(&store, vec![draft("英文")], Source::Auto, "a");
    save(&store, vec![draft("中文")], Source::Auto, "b");
    let mut replacement = draft("使用中文");
    replacement.replace = true;
    let saved = save(&store, vec![replacement.clone()], Source::Auto, "replace");
    assert_eq!(scores(&saved.snapshot), [("使用中文", 100, true)]);
    assert_eq!(saved.snapshot.topics[0].revoked.len(), 2);
    let removed_id = saved.saved[0].candidate_id;
    let deleted = edit(&store, Action::Delete { id: removed_id });
    assert!(deleted.topics.is_empty());
    let retried = save(&store, vec![replacement], Source::Auto, "replace");
    assert!(retried.snapshot.topics.is_empty());
    assert!(retried.saved.is_empty());
    assert!(store
        .apply(
            vec![draft("使用中文")],
            Evidence {
                source: Source::Auto,
                key: "in-flight".into()
            },
            saved.snapshot.revision,
        )
        .is_err());
    let new = save(&store, vec![draft("使用中文")], Source::Auto, "fresh");
    assert_ne!(new.saved[0].candidate_id, removed_id);
    assert_eq!(scores(&new.snapshot), [("使用中文", 100, true)]);
    assert!(new.snapshot.topics[0].revoked.is_empty());
}

#[test]
fn paused_candidate_remains_paused_after_its_competitor_is_deleted() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let english = save(&store, vec![draft("英文")], Source::Auto, "a").saved[0].candidate_id;
    let chinese = save(&store, vec![draft("中文")], Source::Auto, "b").saved[0].candidate_id;
    let paused = edit(
        &store,
        Action::Confidence {
            id: english,
            value: 0,
        },
    );
    assert_eq!(scores(&paused), [("中文", 100, true), ("英文", 0, false)]);
    let deleted = edit(&store, Action::Delete { id: chinese });
    assert_eq!(scores(&deleted), [("英文", 0, false)]);
    let back = edit(&store, Action::Undo);
    assert_eq!(scores(&back), scores(&paused));
    let english_later = save(&store, vec![draft("英文")], Source::Auto, "c");
    assert_eq!(english_later.saved[0].candidate_id, english);
    assert!(scores(&english_later.snapshot).iter().all(|entry| entry.2));
}

#[test]
fn manual_rebasing_preserves_weight_and_tiny_positive_scores_remain_available() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let english = save(&store, vec![draft("英文")], Source::Auto, "a").saved[0].candidate_id;
    save(&store, vec![draft("中文")], Source::Auto, "b");
    let edited = edit(
        &store,
        Action::Confidence {
            id: english,
            value: 80,
        },
    );
    assert_eq!(scores(&edited), [("英文", 80, true), ("中文", 20, true)]);
    let newly_learned = save(&store, vec![draft("中文")], Source::Auto, "c");
    assert_eq!(
        scores(&newly_learned.snapshot),
        [("中文", 50, true), ("英文", 50, true)]
    );
    let tiny = edit(
        &store,
        Action::Confidence {
            id: english,
            value: 1,
        },
    );
    assert_eq!(scores(&tiny), [("中文", 99, true), ("英文", 1, true)]);
    for index in 0..18 {
        save(
            &store,
            vec![draft("中文")],
            Source::Auto,
            &format!("later-{index}"),
        );
    }
    let rounded = store.snapshot().unwrap();
    assert_eq!(scores(&rounded), [("中文", 100, true), ("英文", 0, true)]);
}

#[test]
fn undo_preserves_unrelated_changes_and_refuses_to_overwrite_a_recreated_topic() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let old = save(&store, vec![draft("英文")], Source::Auto, "a");
    edit(
        &store,
        Action::Delete {
            id: old.saved[0].candidate_id,
        },
    );
    let mut unrelated = draft("亚太地区");
    unrelated.topic = "受众".into();
    save(&store, vec![unrelated], Source::Auto, "b");
    let restored = edit(&store, Action::Undo);
    assert_eq!(restored.topics.len(), 2);
    assert!(restored
        .topics
        .iter()
        .any(|topic| topic.id == old.saved[0].topic_id));

    edit(
        &store,
        Action::Delete {
            id: old.saved[0].candidate_id,
        },
    );
    let replacement = save(&store, vec![draft("中文")], Source::Auto, "c");
    assert!(!replacement.snapshot.can_undo);
    assert!(store
        .mutate(Action::Undo, replacement.snapshot.revision)
        .is_err());
}

#[test]
fn move_merges_equivalent_destination_candidates_without_removing_other_values() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let source = save(&store, vec![draft("中文")], Source::Auto, "a");
    let mut project = draft("中文");
    project.scope = ScopeTarget::NewProject {
        name: "Docs".into(),
        path: None,
    };
    let target = save(&store, vec![project], Source::Auto, "b");
    let Scope::Project { id, .. } = target.snapshot.scopes[1] else {
        panic!("missing project")
    };
    let mut alternative = draft("英文");
    alternative.scope = ScopeTarget::Project { id };
    save(&store, vec![alternative], Source::Auto, "c");
    let moved = edit(
        &store,
        Action::Move {
            id: source.saved[0].candidate_id,
            scope: ScopeTarget::Project { id },
        },
    );
    assert_eq!(moved.topics.len(), 1);
    assert_eq!(moved.topics[0].candidates.len(), 2);
    assert_eq!(
        moved.topics[0].candidates[0].id,
        target.saved[0].candidate_id
    );
}

#[test]
fn plain_move_keeps_a_paused_candidate_and_replacement_move_activates_it() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let source = save(&store, vec![draft("中文")], Source::Auto, "source");
    let id = source.saved[0].candidate_id;
    edit(&store, Action::Confidence { id, value: 0 });

    let scope = ScopeTarget::NewProject {
        name: "Docs".into(),
        path: Some("/work/docs".into()),
    };
    let mut destination = draft("英文");
    destination.scope = scope.clone();
    let target = save(&store, vec![destination], Source::Auto, "destination");
    let target_id = target.saved[0].candidate_id;
    let Scope::Project { id: project_id, .. } = target.snapshot.scopes[1] else {
        panic!("missing project");
    };
    let plain = edit(
        &store,
        Action::Move {
            id,
            scope: scope.clone(),
        },
    );
    assert_eq!(plain.topics.len(), 1);
    assert_eq!(scores(&plain), [("英文", 100, true), ("中文", 0, false)]);
    let back = edit(
        &store,
        Action::Move {
            id,
            scope: ScopeTarget::Global,
        },
    );
    let source = back
        .topics
        .iter()
        .find(|topic| topic.scope == Scope::Global)
        .unwrap();
    assert_eq!(source.candidates[0].id, id);
    assert!(!source.candidates[0].available);

    let before = back.revision;
    let action = serde_json::from_value(serde_json::json!({
        "type": "moveReplace",
        "id": id,
        "scope": {"kind": "project", "id": project_id}
    }))
    .unwrap();
    let replaced = edit(&store, action);
    assert_eq!(replaced.revision, before + 1);
    assert_eq!(replaced.topics.len(), 1);
    assert_eq!(scores(&replaced), [("中文", 100, true)]);
    assert_eq!(replaced.topics[0].candidates[0].id, id);
    assert_eq!(replaced.topics[0].revoked[0].id, target_id);
    assert_eq!(
        edit(&store, Action::MoveReplace { id, scope }).revision,
        replaced.revision
    );
    drop(store);
    let reopened = Store::open(path).unwrap().snapshot().unwrap();
    assert_eq!(scores(&reopened), scores(&replaced));
    assert_eq!(reopened.topics[0].revoked[0].id, target_id);
}

#[test]
fn corrupt_project_references_cannot_widen_to_global_scope() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let mut project_only = draft("仅项目内使用");
    project_only.scope = ScopeTarget::NewProject {
        name: "Docs".into(),
        path: None,
    };
    save(&store, vec![project_only], Source::Auto, "a");
    drop(store);
    let mut contents: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    contents["projects"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_vec(&contents).unwrap()).unwrap();
    assert!(Store::open(path).is_err());
}

#[cfg(unix)]
#[test]
fn persistence_is_private_and_a_failed_write_does_not_mutate_the_snapshot() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().unwrap();
    let subdirectory = directory.path().join("private");
    let path = subdirectory.join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let saved = save(&store, vec![draft("英文")], Source::Auto, "a");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
        0
    );
    std::fs::rename(&subdirectory, directory.path().join("moved")).unwrap();
    std::fs::write(&subdirectory, "").unwrap();
    assert!(store
        .mutate(
            Action::Delete {
                id: saved.saved[0].candidate_id
            },
            saved.snapshot.revision
        )
        .is_err());
    let unchanged = store.snapshot().unwrap();
    assert_eq!(unchanged.revision, saved.snapshot.revision);
    assert_eq!(scores(&unchanged), [("英文", 100, true)]);
}

#[test]
fn organization_previews_topic_renaming_and_keeps_original_text() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let saved = save(&store, vec![draft("提交说明用中文")], Source::Auto, "first");
    let original = &saved.snapshot.topics[0];
    let candidate = &original.candidates[0];
    let request = store.start_organization(None, 16_384).unwrap();
    let input: serde_json::Value = serde_json::from_str(&request.input).unwrap();
    assert_eq!(
        input,
        serde_json::json!([{
            "id": candidate.id,
            "title": "提交说明语言",
            "condition": null,
            "text": "提交说明用中文"
        }])
    );

    let response = json!({"topics": [{
        "title": "提交信息语言",
        "candidateIds": [candidate.id]
    }]});
    let preview = store
        .preview_organization(&request.id, &response.to_string())
        .unwrap();
    assert_eq!(preview.before[0].title, "提交说明语言");
    assert_eq!(preview.after[0].title, "提交信息语言");
    assert_eq!(store.snapshot().unwrap().revision, saved.snapshot.revision);

    store.finish_organization(&request.id, true).unwrap();
    let reloaded = Store::open(path).unwrap().snapshot().unwrap();
    let updated = &reloaded.topics[0];
    assert_eq!(updated.id, original.id);
    assert_eq!(updated.candidates[0].id, candidate.id);
    assert_eq!(updated.candidates[0].text, candidate.text);
    assert_eq!(updated.candidates[0].updated_at, candidate.updated_at);
    assert_eq!(updated.candidates[0].confidence, 100);
}

fn in_topic(topic: &str, text: &str) -> Draft {
    Draft {
        topic: topic.into(),
        ..draft(text)
    }
}

fn organization_result(store: &Store, topics: serde_json::Value) -> (String, OrganizationPreview) {
    let request = store.start_organization(None, 16_384).unwrap();
    let response = json!({ "topics": topics });
    let preview = store
        .preview_organization(&request.id, &response.to_string())
        .unwrap();
    (request.id, preview)
}

#[test]
fn organization_merges_synonyms_and_groups_conflicts_with_existing_weight() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    save(
        &store,
        vec![draft("提交说明用德文")],
        Source::Auto,
        "obsolete",
    );
    let zh = save(
        &store,
        vec![Draft {
            replace: true,
            ..draft("提交说明用中文")
        }],
        Source::Auto,
        "preferred",
    )
    .saved[0]
        .candidate_id;
    let same = save(
        &store,
        vec![in_topic("Commit 文案语言", "Commit message 用中文")],
        Source::Auto,
        "synonym",
    )
    .saved[0]
        .candidate_id;
    let other = save(
        &store,
        vec![in_topic("提交信息语言", "提交说明用英文")],
        Source::Auto,
        "other",
    )
    .saved[0]
        .candidate_id;
    let (id, preview) = organization_result(
        &store,
        json!([{
            "title": "提交说明语言",
            "candidateIds": [other],
            "merges": [{ "sourceIds": [zh, same], "text": "提交说明用中文" }]
        }]),
    );
    assert_eq!(preview.before.len(), 3);
    assert_eq!(preview.after.len(), 1);
    let topic = &preview.after[0];
    let values: Vec<_> = topic
        .candidates
        .iter()
        .map(|entry| (entry.text.as_str(), entry.confidence))
        .collect();
    assert_eq!(values, [("提交说明用中文", 57), ("提交说明用英文", 43)]);
    assert_eq!(topic.revoked[0].text, "提交说明用德文");

    store.finish_organization(&id, true).unwrap();
    let reloaded = Store::open(path).unwrap();
    let snapshot = reloaded.snapshot().unwrap();
    assert_eq!(snapshot.candidate_redirects.get(&same), Some(&zh));
    let prompt = policy::history_prompt(&snapshot, 10_000);
    assert!(prompt.contains("提交说明用中文"));
    assert!(prompt.contains("提交说明用英文"));
    assert!(!prompt.contains("提交说明用德文"));
    assert!(!prompt.contains("Commit message 用中文"));
    let repeated = save(
        &reloaded,
        vec![in_topic("Commit 文案语言", "Commit message 用中文")],
        Source::Auto,
        "synonym",
    );
    assert_eq!(repeated.saved[0].candidate_id, zh);
    assert_eq!(repeated.snapshot.revision, snapshot.revision);
    assert_eq!(repeated.snapshot.topics.len(), 1);
}

#[test]
fn organization_splits_independent_agreements_and_reuses_existing_topics() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let english =
        save(&store, vec![draft("提交说明用英文")], Source::Auto, "first").saved[0].candidate_id;
    let composite = save(
        &store,
        vec![in_topic("语言约定", "提交说明用中文，界面文案用英文")],
        Source::Manual,
        "composite",
    );
    let original = &composite.snapshot.topics[1].candidates[0];
    let (id, preview) = organization_result(
        &store,
        json!([
            { "title": "提交说明语言", "splits": [{ "sourceId": original.id, "text": "提交说明用中文" }] },
            { "title": "界面文案语言", "splits": [{ "sourceId": original.id, "text": "界面文案用英文" }] }
        ]),
    );
    assert_eq!(preview.after.len(), 2);
    let applied = store.finish_organization(&id, true).unwrap();
    let commit = applied
        .topics
        .iter()
        .find(|topic| topic.title == "提交说明语言")
        .unwrap();
    let interface = applied
        .topics
        .iter()
        .find(|topic| topic.title == "界面文案语言")
        .unwrap();
    assert_eq!(commit.candidates[0].text, "提交说明用中文");
    assert_eq!(commit.candidates[0].confidence, 71);
    assert_eq!(commit.candidates[0].updated_at, original.updated_at);
    assert_eq!(commit.candidates[1].id, english);
    assert_eq!(interface.candidates[0].text, "界面文案用英文");
    assert_eq!(interface.candidates[0].updated_at, original.updated_at);
    assert_eq!(interface.candidates[0].source, Source::Manual);

    let new = save(
        &store,
        vec![in_topic("界面文案语言", "界面文案用中文")],
        Source::Auto,
        "new preference",
    );
    let interface = new
        .snapshot
        .topics
        .iter()
        .find(|topic| topic.title == "界面文案语言")
        .unwrap();
    assert_eq!(interface.candidates[0].confidence, 57);
}

#[test]
fn organization_limits_model_input_and_keeps_paused_entries_out_of_scoring() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let stale = save(&store, vec![draft("旧提交约定")], Source::Auto, "old").saved[0].candidate_id;
    edit(
        &store,
        Action::Replace {
            id: stale,
            text: "提交说明用中文".into(),
        },
    );
    let paused = save(
        &store,
        vec![draft("提交说明用法文")],
        Source::Auto,
        "paused",
    )
    .saved[0]
        .candidate_id;
    let original = edit(
        &store,
        Action::Confidence {
            id: paused,
            value: 0,
        },
    );
    let zh = original.topics[0]
        .candidates
        .iter()
        .find(|entry| entry.available)
        .unwrap()
        .id;
    save(
        &store,
        vec![Draft {
            scope: ScopeTarget::NewProject {
                name: "Deskmon".into(),
                path: None,
            },
            ..draft("项目私有规则")
        }],
        Source::Auto,
        "project",
    );
    let request = store.start_organization(None, 16_384).unwrap();
    for excluded in [
        "旧提交约定",
        "提交说明用法文",
        "项目私有规则",
        "weight",
        "confidence",
    ] {
        assert!(!request.input.contains(excluded));
    }
    let result = json!({"topics": [{
        "title": "提交信息语言", "candidateIds": [zh]
    }]});
    let preview = store
        .preview_organization(&request.id, &result.to_string())
        .unwrap();
    assert!(preview.after[0]
        .candidates
        .iter()
        .any(|entry| entry.id == paused && !entry.available));
    assert_eq!(preview.after[0].revoked[0].text, "旧提交约定");
    store.finish_organization(&request.id, false).unwrap();
    assert_eq!(store.snapshot().unwrap().topics[0].title, "提交说明语言");
}

#[test]
fn organization_rejects_cross_condition_and_unknown_references() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let saved = save(
        &store,
        vec![
            draft("提交说明用中文"),
            Draft {
                condition: Some("海外同事".into()),
                ..draft("提交说明用英文")
            },
        ],
        Source::Auto,
        "two",
    );
    let ids: Vec<_> = saved.saved.iter().map(|entry| entry.candidate_id).collect();
    let request = store.start_organization(None, 16_384).unwrap();
    for group in [
        json!({ "title": "提交语言", "merges": [{ "sourceIds": ids, "text": "使用英文" }] }),
        json!({ "title": "提交语言", "candidateIds": [u64::MAX] }),
    ] {
        let proposals = json!({ "topics": [group] });
        assert!(store
            .preview_organization(&request.id, &proposals.to_string())
            .is_err());
    }
    assert!(store.finish_organization(&request.id, true).is_err());
    assert_eq!(store.snapshot().unwrap().revision, saved.snapshot.revision);
}

#[test]
fn organization_rejects_changes_in_the_selected_scope_only() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let first =
        save(&store, vec![draft("提交说明用中文")], Source::Auto, "first").saved[0].candidate_id;
    let (id, _) = organization_result(
        &store,
        json!([{ "title": "提交信息语言", "candidateIds": [first] }]),
    );
    save(
        &store,
        vec![Draft {
            scope: ScopeTarget::NewProject {
                name: "Deskmon".into(),
                path: None,
            },
            ..draft("项目约定")
        }],
        Source::Auto,
        "project",
    );
    assert!(store.finish_organization(&id, true).is_ok());

    let (id, _) = organization_result(
        &store,
        json!([{ "title": "Git 提交说明语言", "candidateIds": [first] }]),
    );
    let newer = save(
        &store,
        vec![draft("仍需核对的另一个候选")],
        Source::Auto,
        "newer",
    );
    assert!(store
        .finish_organization(&id, true)
        .unwrap_err()
        .contains("请重新整理"));
    assert_eq!(store.snapshot().unwrap().revision, newer.snapshot.revision);
}

#[test]
fn organization_undo_restores_only_affected_topics_and_rejects_later_writes() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let first =
        save(&store, vec![draft("提交说明用中文")], Source::Auto, "first").saved[0].candidate_id;
    let (id, _) = organization_result(
        &store,
        json!([{ "title": "提交信息语言", "candidateIds": [first] }]),
    );
    let applied = store.finish_organization(&id, true).unwrap();
    assert!(applied.can_undo_organization);
    assert!(
        !Store::open(path)
            .unwrap()
            .snapshot()
            .unwrap()
            .can_undo_organization
    );
    save(
        &store,
        vec![in_topic("界面文案", "界面文案用英文")],
        Source::Auto,
        "unrelated",
    );
    let restored = store
        .mutate(Action::UndoOrganization, applied.revision)
        .unwrap();
    assert_eq!(restored.topics[0].title, "提交说明语言");
    assert_eq!(restored.topics[0].candidates[0].text, "提交说明用中文");
    assert_eq!(restored.topics[1].title, "界面文案");
    assert!(!restored.can_undo_organization);

    let (id, _) = organization_result(
        &store,
        json!([{ "title": "提交信息语言", "candidateIds": [first] }]),
    );
    store.finish_organization(&id, true).unwrap();
    let newer = save(
        &store,
        vec![in_topic("提交信息语言", "需要英文提交说明")],
        Source::Auto,
        "later",
    );
    assert!(store
        .mutate(Action::UndoOrganization, newer.snapshot.revision)
        .unwrap_err()
        .contains("本次整理无法撤销"));
    assert_eq!(store.snapshot().unwrap().revision, newer.snapshot.revision);
}

#[test]
fn organization_keeps_original_data_when_there_is_no_change_or_the_write_fails() {
    let directory = tempdir().unwrap();
    let subdirectory = directory.path().join("private");
    let store = Store::open(subdirectory.join("memory.json")).unwrap();
    let saved = save(
        &store,
        vec![draft("提交说明用中文")],
        Source::Auto,
        "original",
    );
    let candidate = saved.saved[0].candidate_id;
    let (id, preview) = organization_result(
        &store,
        json!([{ "title": "提交说明语言", "candidateIds": [candidate] }]),
    );
    assert!(preview.before.is_empty() && preview.after.is_empty());
    assert!(store.finish_organization(&id, true).is_err());

    let (id, _) = organization_result(
        &store,
        json!([{ "title": "提交信息语言", "candidateIds": [candidate] }]),
    );
    std::fs::rename(&subdirectory, directory.path().join("moved")).unwrap();
    std::fs::write(&subdirectory, "").unwrap();
    assert!(store.finish_organization(&id, true).is_err());
    let unchanged = store.snapshot().unwrap();
    assert_eq!(unchanged.revision, saved.snapshot.revision);
    assert_eq!(unchanged.topics[0].title, "提交说明语言");
    assert!(!unchanged.can_undo_organization);
}

#[test]
fn organization_uses_latest_eligible_evidence_in_the_new_group() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    save(&store, vec![draft("提交说明用英文")], Source::Auto, "first");
    let newer = save(
        &store,
        vec![in_topic("语言杂项", "提交说明用中文")],
        Source::Auto,
        "second",
    )
    .saved[0]
        .candidate_id;
    let interface = save(
        &store,
        vec![in_topic("语言杂项", "界面文案用英文")],
        Source::Auto,
        "third",
    )
    .saved[0]
        .candidate_id;
    let (_, preview) = organization_result(
        &store,
        json!([
            { "title": "提交说明语言", "candidateIds": [newer] },
            { "title": "界面文案语言", "candidateIds": [interface] }
        ]),
    );
    let commit = preview
        .after
        .iter()
        .find(|topic| topic.title == "提交说明语言")
        .unwrap();
    assert_eq!(commit.candidates[0].text, "提交说明用中文");
    assert_eq!(commit.candidates[0].confidence, 60);
    assert_eq!(commit.candidates[1].confidence, 40);
}

#[test]
fn organization_moves_history_even_if_incoming_entries_reuse_the_old_topic() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let old =
        save(&store, vec![draft("提交说明用德文")], Source::Auto, "old").saved[0].candidate_id;
    edit(
        &store,
        Action::Replace {
            id: old,
            text: "提交说明用中文".into(),
        },
    );
    let paused = save(
        &store,
        vec![draft("提交说明用法文")],
        Source::Auto,
        "paused",
    )
    .saved[0]
        .candidate_id;
    let snapshot = edit(
        &store,
        Action::Confidence {
            id: paused,
            value: 0,
        },
    );
    let selected = snapshot.topics[0]
        .candidates
        .iter()
        .find(|entry| entry.available)
        .unwrap()
        .id;
    let incoming = save(
        &store,
        vec![in_topic("提交信息语言", "提交说明使用英文")],
        Source::Auto,
        "incoming",
    )
    .saved[0]
        .candidate_id;

    let (_, preview) = organization_result(
        &store,
        json!([
            { "title": "提交说明语言", "candidateIds": [incoming] },
            { "title": "提交文案默认语言", "candidateIds": [selected] }
        ]),
    );
    let renamed = preview
        .after
        .iter()
        .find(|topic| topic.title == "提交文案默认语言")
        .unwrap();
    assert_eq!(renamed.revoked[0].text, "提交说明用德文");
    assert!(renamed
        .candidates
        .iter()
        .any(|entry| entry.id == paused && !entry.available));
    let reused = preview
        .after
        .iter()
        .find(|topic| topic.title == "提交说明语言")
        .unwrap();
    assert!(reused.revoked.is_empty());
    assert_eq!(reused.candidates.len(), 1);
}

#[test]
fn organization_keeps_a_saved_link_and_shows_origins_when_split_results_all_merge() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let commit = save(
        &store,
        vec![draft("提交说明用中文")],
        Source::Auto,
        "commit",
    )
    .saved[0]
        .candidate_id;
    let interface = save(
        &store,
        vec![in_topic("界面文案语言", "界面文案用英文")],
        Source::Auto,
        "interface",
    )
    .saved[0]
        .candidate_id;
    let composite = save(
        &store,
        vec![in_topic("语言约定", "提交说明用中文，界面文案用英文")],
        Source::Manual,
        "combined",
    );
    let origin = composite.saved[0].candidate_id;
    let (id, preview) = organization_result(
        &store,
        json!([
            { "title": "提交说明语言", "merges": [{ "sourceIds": [commit, origin], "text": "提交说明用中文" }] },
            { "title": "界面文案语言", "merges": [{ "sourceIds": [interface, origin], "text": "界面文案用英文" }] }
        ]),
    );
    assert_eq!(preview.sources.get(&commit), Some(&vec![commit, origin]));
    assert_eq!(
        preview.sources.get(&interface),
        Some(&vec![interface, origin])
    );
    let applied = store.finish_organization(&id, true).unwrap();
    assert_eq!(applied.candidate_redirects.get(&origin), Some(&commit));

    let restored = edit(&store, Action::UndoOrganization);
    assert!(restored.candidate_redirects.is_empty());
    assert!(restored
        .topics
        .iter()
        .any(|topic| topic.title == "语言约定"));
}

#[test]
fn organization_groups_conflicting_entries_without_rewriting_them() {
    let directory = tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let chinese = save(
        &store,
        vec![draft("提交说明默认用中文")],
        Source::Auto,
        "chinese",
    );
    let english = save(
        &store,
        vec![in_topic("Commit 文案语言", "Commit message 默认用英文")],
        Source::Manual,
        "english",
    );
    let chinese_id = chinese.saved[0].candidate_id;
    let english_id = english.saved[0].candidate_id;
    let request = store.start_organization(None, 16_384).unwrap();
    let reply = json!({"topics": [{
        "title": "提交说明语言",
        "candidateIds": [chinese_id, english_id]
    }]});
    let preview = store
        .preview_organization(&request.id, &reply.to_string())
        .unwrap();
    assert_eq!(preview.before.len(), 2);
    assert_eq!(preview.after.len(), 1);

    let original = store.snapshot().unwrap();
    assert_eq!(original.revision, english.snapshot.revision);
    let applied = store.finish_organization(&request.id, true).unwrap();
    let [topic] = applied.topics.as_slice() else {
        panic!("expected one regrouped topic");
    };
    let entries: Vec<_> = topic
        .candidates
        .iter()
        .map(|candidate| (candidate.id, candidate.text.as_str(), candidate.confidence))
        .collect();
    assert_eq!(
        entries,
        [
            (english_id, "Commit message 默认用英文", 71),
            (chinese_id, "提交说明默认用中文", 29),
        ]
    );
}
