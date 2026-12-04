use super::*;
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
