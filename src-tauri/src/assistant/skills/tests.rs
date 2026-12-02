use super::*;
use std::{fs, path::Path};

fn source(directory: &Path, name: &str, body: &str) {
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: >-\n  Write a report\n  from notes.\n---\n{body}"),
    )
    .unwrap();
}

#[test]
fn the_catalog_follows_the_source_path_and_reuses_an_existing_registration() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let mut registry = SkillRegistry::default();
    assert!(SkillRegistry::inspect_import(first.path()).is_err());
    source(first.path(), "report", "old workflow");
    source(second.path(), "report", "another workflow");
    registry.register(SkillRegistry::inspect_import(first.path()).unwrap());
    let first_id = registry.list()[0].id.clone();
    registry.register(SkillRegistry::inspect_import(first.path()).unwrap());
    registry.register(SkillRegistry::inspect_import(second.path()).unwrap());
    let entries = registry.list();
    assert_eq!(entries.len(), 2);
    assert_ne!(entries[0].id, entries[1].id);
    assert_eq!(entries[0].description, "Write a report from notes.");
    assert!(entries[0].enabled);

    let saved = serde_json::to_string(&registry).unwrap();
    assert!(!saved.contains("old workflow"));
    let mut registry: SkillRegistry = serde_json::from_str(&saved).unwrap();
    source(first.path(), "updated-report", "new workflow");
    assert_eq!(registry.list()[0].name, "updated-report");
    assert!(registry
        .load(&first_id)
        .unwrap()
        .instructions
        .contains("new workflow"));
    fs::write(first.path().join("SKILL.md"), b"broken").unwrap();
    assert!(registry.list()[0].unavailable.is_some());
    assert!(registry.load(&first_id).is_err());
    source(first.path(), "report", "repaired");
    registry.set_enabled(&first_id, false).unwrap();
    assert!(registry.load(&first_id).is_err());
    registry.set_enabled(&first_id, true).unwrap();
    assert!(registry.list()[0].unavailable.is_none());
    registry.remove(&first_id).unwrap();
    assert!(first.path().join("SKILL.md").exists());
}

#[test]
fn invalid_imports_identify_missing_or_invalid_metadata_or_encoding() {
    let folder = tempfile::tempdir().unwrap();
    for contents in [
        b"---\nname: report\n---\nbody".as_slice(),
        b"---\nname: report\ndescription: [wrong, type]\n---\nbody".as_slice(),
        b"---\nname: report\ndescription: valid\n---\n\xff".as_slice(),
    ] {
        fs::write(folder.path().join("SKILL.md"), contents).unwrap();
        assert!(SkillRegistry::inspect_import(folder.path()).is_err());
    }
}

#[test]
fn explicit_skills_are_deduplicated_and_catalog_does_not_include_unselected_bodies() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    source(first.path(), "report", "private explicit workflow");
    source(second.path(), "summary", "private implicit workflow");
    let mut registry = SkillRegistry::default();
    for path in [first.path(), second.path()] {
        registry.register(SkillRegistry::inspect_import(path).unwrap());
    }
    let entries = registry.list();
    let ids = vec![entries[0].id.clone(), entries[0].id.clone()];
    let mut turn = TurnSkills::prepare_explicit(&registry, &ids, 65_536).unwrap();
    turn.add_catalog(&registry, 65_536);
    assert_eq!(
        turn.prompt().matches("private explicit workflow").count(),
        1
    );
    assert!(turn.prompt().contains("summary"));
    assert!(!turn.prompt().contains("private implicit workflow"));
    assert!(TurnSkills::prepare_explicit(&registry, &ids, 5).is_err());
    assert!(TurnSkills::prepare_explicit(&registry, &["removed".into()], 65_536).is_err());
}

#[tokio::test]
async fn an_automatic_selection_respects_changes_to_live_enablement() {
    use std::sync::{Arc, Mutex};

    let folder = tempfile::tempdir().unwrap();
    source(folder.path(), "report", "private workflow");
    let mut registry = SkillRegistry::default();
    registry.register(SkillRegistry::inspect_import(folder.path()).unwrap());
    let id = registry.list()[0].id.clone();

    let mut turn = TurnSkills::prepare_explicit(&registry, &[], 65_536).unwrap();
    turn.add_catalog(&registry, 65_536);
    let state = Arc::new(Mutex::new(registry));
    let current = Arc::clone(&state);
    turn.set_runtime(65_536, move || Ok(current.lock().unwrap().clone()));
    state.lock().unwrap().set_enabled(&id, false).unwrap();

    let args = serde_json::json!({"id": id}).to_string();
    let error = turn
        .load(&args, &tokio_util::sync::CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.contains("已停用"));
    assert!(!turn.has_loaded());
}

#[cfg(target_os = "macos")]
#[test]
fn a_replaced_source_folder_cannot_redirect_the_registration() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let registered = parent.path().join("registered");
    let unrelated = parent.path().join("unrelated");
    fs::create_dir(&registered).unwrap();
    fs::create_dir(&unrelated).unwrap();
    source(&registered, "report", "private workflow");
    source(&unrelated, "report", "unrelated secret");

    let mut registry = SkillRegistry::default();
    registry.register(SkillRegistry::inspect_import(&registered).unwrap());
    let id = registry.list()[0].id.clone();
    fs::rename(&registered, parent.path().join("moved")).unwrap();
    symlink(&unrelated, &registered).unwrap();
    assert!(registry.list()[0].unavailable.is_some());
    assert!(registry.load(&id).is_err());
}

#[test]
fn a_changed_invalid_body_is_excluded_from_the_model_catalog() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("SKILL.md");
    let mut registry = SkillRegistry::default();
    source(folder.path(), "report", "valid workflow");
    registry.register(SkillRegistry::inspect_import(folder.path()).unwrap());
    let mut turn = TurnSkills::default();
    turn.add_catalog(&registry, 65_536);
    assert!(turn.definition().is_some());

    for invalid in [
        b"---\nname: hidden-invalid\ndescription: valid header\n---\n\xff".as_slice(),
        b"---\nname: hidden-invalid\ndescription: valid header\n---\ninvalid\0body".as_slice(),
    ] {
        fs::write(&path, invalid).unwrap();
        let mut turn = TurnSkills::default();
        turn.add_catalog(&registry.clone(), 65_536);
        assert!(registry.list()[0].unavailable.is_some());
        assert!(turn.definition().is_none());
        assert!(!turn.prompt().contains("hidden-invalid"));
    }

    source(folder.path(), "repaired", "valid again");
    let mut turn = TurnSkills::default();
    turn.add_catalog(&registry, 65_536);
    assert!(turn.definition().is_some());
    assert!(turn.prompt().contains("repaired"));
    assert!(registry.list()[0].unavailable.is_none());
}

#[test]
fn a_catalog_that_exceeds_the_budget_advises_the_model_without_exceeding_it() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(
        folder.path().join("SKILL.md"),
        format!(
            "---\nname: report\ndescription: {}\n---\nworkflow",
            "long ".repeat(200)
        ),
    )
    .unwrap();
    let mut registry = SkillRegistry::default();
    registry.register(SkillRegistry::inspect_import(folder.path()).unwrap());

    let mut turn = TurnSkills::default();
    let used = turn.add_catalog(&registry, 384);
    assert_eq!(used, turn.prompt().len());
    assert!(used <= 384);
    assert!(turn.prompt().contains("上下文预算"));
    assert!(turn.prompt().contains('@'));
    assert!(turn.definition().is_none());
}
