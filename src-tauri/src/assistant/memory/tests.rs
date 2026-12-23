use super::*;
use serde_json::json;
use tempfile::tempdir;

fn write_legacy_memory(path: &std::path::Path, project: Option<u64>) {
    use crate::platform::atomic_file::{self, Access};
    use std::io::Write;

    let data = json!({
        "version": 1,
        "revision": 1,
        "next_id": 3,
        "last_timestamp": 1,
        "projects": [],
        "topics": [{
            "id": 1,
            "project": project,
            "title": "旧主题",
            "condition": null,
            "candidates": [{
                "id": 2,
                "text": "旧词条",
                "weight": 1,
                "updated_at": 1,
                "last_evidence": 1,
                "source": "auto"
            }],
            "revoked": [],
            "latest": 2,
            "paused_total": null
        }],
        "receipts": [{"source": "auto", "key": "legacy", "candidate_ids": [2]}],
        "manual_claims": {"legacy-selection": 2}
    });
    atomic_file::replace(path, Access::Private, |file| {
        file.write_all(data.to_string().as_bytes())
    })
    .unwrap();
}

#[test]
fn section_edits_preserve_text_and_only_conflict_with_changes_to_the_same_section() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    write_legacy_memory(&path, None);
    let store = Store::open(path.clone()).unwrap();
    let background = "\n  常住杭州。\n\n主力电脑是 Mac。  \n\n";
    assert!(store.snapshot().unwrap().topics.is_empty());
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
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(persisted["topics"][0]["candidates"][0]["text"], "旧词条");
    assert_eq!(persisted["manual_claims"]["legacy-selection"], 2);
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
    assert_eq!(saved[0].candidate_id, id);
    assert_eq!(saved[1].memory_type, Some(MemoryType::Preference));
    let reopened = Store::open(path).unwrap();
    let sections = reopened.sections().unwrap().sections;
    assert_eq!(
        sections[0].text,
        "  常住上海；办公用 Mac。\n\n和妹妹照顾猫。\n"
    );
    assert_eq!(sections[1].text, "推荐美食时也考虑辣味。");
}

#[test]
fn corrupt_project_references_cannot_widen_to_global_scope() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    write_legacy_memory(&path, Some(42));
    assert!(Store::open(path)
        .err()
        .is_some_and(|error| error.contains("项目作用域无效")));
}

#[cfg(unix)]
#[test]
fn persistence_is_private_and_a_failed_write_does_not_mutate_the_snapshot() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().unwrap();
    let subdirectory = directory.path().join("private");
    let path = subdirectory.join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    store
        .replace_section(MemoryType::Preference, "", "提交说明使用英文。")
        .unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
        0
    );
    let before = store.snapshot().unwrap();
    std::fs::rename(&subdirectory, directory.path().join("moved")).unwrap();
    std::fs::write(&subdirectory, "").unwrap();
    assert!(store
        .replace_section(
            MemoryType::Preference,
            "提交说明使用英文。",
            "提交说明使用中文。"
        )
        .is_err());
    assert_eq!(store.snapshot().unwrap().revision, before.revision);
    assert_eq!(
        store.sections().unwrap().sections[1].text,
        "提交说明使用英文。"
    );
}

#[test]
fn automatic_write_retry_reuses_the_original_result_after_reopening() {
    use super::writing::{Change, EntryContent};

    let directory = tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let evidence = || Evidence {
        source: Source::Auto,
        key: "original-turn".into(),
    };
    let change = |text: &str| {
        Change::New(EntryContent {
            text: text.into(),
            memory_type: MemoryType::Preference,
        })
    };
    let first = store
        .apply_writes(vec![change("先看结论。")], evidence(), 0)
        .unwrap();
    drop(store);

    let reopened = Store::open(path).unwrap();
    let repeated = reopened
        .apply_writes(vec![change("先看示例。")], evidence(), 0)
        .unwrap();
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].candidate_id, first[0].candidate_id);
    assert_eq!(reopened.sections().unwrap().sections[1].text, "先看结论。");
}
