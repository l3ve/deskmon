use super::{CollectionRoot, Preferences, Runtime, Turn};
use serde_json::Value;
use std::{
    fs,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

#[tokio::test]
async fn an_automatic_update_keeps_the_turns_original_evidence_until_the_next_turn() {
    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir(&materials).unwrap();
    let price = materials.join("price.txt");
    fs::write(&price, "订单 ZK42 报价 800 元").unwrap();
    let runtime = Arc::new(Runtime::default());
    let settings = Preferences {
        root: Some(CollectionRoot::select(&materials).unwrap()),
        ..Preferences::default()
    };
    let refresh = runtime.reconfigure(settings, false).unwrap().unwrap();
    let app_data = directory.path().join("app-data");
    let (changed, updates) = mpsc::channel();
    let (continue_update, waiting) = mpsc::channel();
    let worker = thread::spawn({
        let runtime = runtime.clone();
        move || {
            let pause = std::cell::Cell::new(true);
            runtime.watch(refresh, &app_data, || {
                let status = serde_json::to_value(runtime.status().unwrap()).unwrap();
                let block = status["usable"] == true && status["updating"] == true;
                changed.send(status).unwrap();
                if block && pause.replace(false) {
                    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            });
        }
    });
    wait_for(&updates, |status| {
        status["usable"] == true && status["updating"] == false
    });

    fs::write(&price, "订单 ZK42 报价 900 元").unwrap();
    wait_for(&updates, |status| status["updating"] == true);
    let mut during_update = Turn::new(runtime.snapshot().unwrap().unwrap());
    continue_update.send(()).unwrap();
    wait_for(&updates, |status| {
        status["usable"] == true && status["updating"] == false
    });
    let mut after_update = Turn::new(runtime.snapshot().unwrap().unwrap());

    assert_eq!(excerpt(&mut during_update).await, "订单 ZK42 报价 800 元");
    assert_eq!(excerpt(&mut after_update).await, "订单 ZK42 报价 900 元");
    let cited = during_update.into_citations().unwrap();
    assert_eq!(
        serde_json::to_value(&cited[0]).unwrap()["excerpt"],
        "订单 ZK42 报价 800 元"
    );

    runtime.reconfigure(Preferences::default(), false).unwrap();
    worker.join().unwrap();
}

fn wait_for(updates: &mpsc::Receiver<Value>, matches: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if matches(&status) {
            return status;
        }
    }
}

async fn excerpt(turn: &mut Turn) -> String {
    evidence(turn).await[0]["excerpt"].as_str().unwrap().into()
}

#[tokio::test]
async fn an_unreadable_subdirectory_does_not_hide_the_rest_of_the_collection() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    let restricted = materials.join("restricted");
    fs::create_dir_all(restricted.join("orders")).unwrap();
    fs::write(materials.join("price.txt"), "ZK42 报价 800 元").unwrap();
    fs::write(restricted.join("orders/hotel.txt"), "ZK42 入住时间 15:00").unwrap();
    let root = CollectionRoot::select(&materials).unwrap();
    let runtime = Arc::new(Runtime::default());
    let settings = Preferences {
        root: Some(root),
        ..Preferences::default()
    };
    let (updated, worker) = run_watch(&runtime, settings, directory.path().join("app-data"));
    assert_eq!(wait_for(&updated, ready)["files"]["readableCount"], 2);

    fs::set_permissions(&restricted, fs::Permissions::from_mode(0o000)).unwrap();
    let status = wait_for(&updated, |status| !status["updating"].as_bool().unwrap());
    let snapshot = runtime.snapshot().unwrap().unwrap();
    fs::set_permissions(&restricted, fs::Permissions::from_mode(0o700)).unwrap();
    let recovered = wait_for(&updated, ready);
    assert_eq!(recovered["files"]["readableCount"], 2);
    assert_eq!(
        recovered["files"]["unreadableDirectories"],
        serde_json::json!([])
    );
    runtime.reconfigure(Preferences::default(), false).unwrap();
    worker.join().unwrap();

    assert!(ready(&status));
    assert_eq!(status["error"], Value::Null);
    assert_eq!(status["files"]["readableCount"], 1);
    assert_eq!(
        status["files"]["unreadableDirectories"][0]["relativePath"],
        "restricted"
    );
    let mut turn = Turn::new(snapshot);
    let hits = evidence(&mut turn).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["excerpt"], "ZK42 报价 800 元");
    let batch = turn.check(r#"{"queries":["ZK42"]}"#, 10_000).await.unwrap();
    let batch: Value = serde_json::from_str(&batch).unwrap();
    assert_eq!(batch["coverage"]["total"], 1);
    assert_eq!(batch["coverage"]["unreadable"], 0);
    assert_eq!(batch["scopeIncomplete"], true);
    turn.confirm_coverage();
    let report = turn.coverage_report().unwrap();
    assert!(report.summary.contains("文件清单不完整"));
    assert!(report.details.contains("restricted"));
}

#[tokio::test]
async fn startup_reconciles_changes_from_when_the_application_was_closed() {
    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    let nested = materials.join("travel");
    let app_data = directory.path().join("app-data");
    fs::create_dir_all(&nested).unwrap();
    fs::write(materials.join("price.txt"), "ZK42 报价 800 元").unwrap();
    fs::write(materials.join("removed.txt"), "ZK42 已取消的订单").unwrap();
    fs::write(nested.join("hotel.txt"), "ZK42 入住时间 15:00").unwrap();
    let settings = Preferences {
        root: Some(CollectionRoot::select(&materials).unwrap()),
        ..Preferences::default()
    };

    let first_runtime = Arc::new(Runtime::default());
    let (initial, worker) = run_watch(&first_runtime, settings.clone(), app_data.clone());
    wait_for(&initial, ready);
    first_runtime
        .reconfigure(Preferences::default(), false)
        .unwrap();
    worker.join().unwrap();

    fs::write(materials.join("price.txt"), "ZK42 报价 900 元").unwrap();
    fs::remove_file(materials.join("removed.txt")).unwrap();
    fs::rename(&nested, materials.join("receipts")).unwrap();
    fs::write(materials.join("new.txt"), "ZK42 新增发票").unwrap();

    let restarted = Arc::new(Runtime::default());
    let (updated, worker) = run_watch(&restarted, settings, app_data);
    let status = wait_for(&updated, ready);
    assert_eq!(status["files"]["readableCount"], 3);

    let mut turn = Turn::new(restarted.snapshot().unwrap().unwrap());
    let hits = evidence(&mut turn).await;
    assert_eq!(hits.len(), 3);
    for (path, text) in [
        ("price.txt", "ZK42 报价 900 元"),
        ("new.txt", "ZK42 新增发票"),
        ("receipts/hotel.txt", "ZK42 入住时间 15:00"),
    ] {
        assert!(hits
            .iter()
            .any(|hit| hit["relativePath"] == path && hit["excerpt"] == text));
    }

    restarted
        .reconfigure(Preferences::default(), false)
        .unwrap();
    worker.join().unwrap();
}

fn run_watch(
    runtime: &Arc<Runtime>,
    settings: Preferences,
    app_data: std::path::PathBuf,
) -> (mpsc::Receiver<Value>, thread::JoinHandle<()>) {
    let refresh = runtime.reconfigure(settings, true).unwrap().unwrap();
    let runtime = runtime.clone();
    let (events, updates) = mpsc::channel();
    let worker = thread::spawn(move || {
        runtime.watch(refresh, &app_data, || {
            events
                .send(serde_json::to_value(runtime.status().unwrap()).unwrap())
                .unwrap();
        });
    });
    (updates, worker)
}

fn ready(status: &Value) -> bool {
    status["usable"] == true && status["updating"] == false
}

async fn evidence(turn: &mut Turn) -> Vec<Value> {
    let result = turn
        .search(r#"{"queries":["ZK42"]}"#, 10_000)
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    result["evidence"].as_array().unwrap().clone()
}

#[tokio::test]
async fn running_index_follows_moves_but_requires_authorization_for_a_replaced_root() {
    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    let nested = materials.join("travel");
    let app_data = directory.path().join("app-data");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("hotel.txt"), "ZK42 入住时间 15:00").unwrap();

    let runtime = Arc::new(Runtime::default());
    let settings = |path| Preferences {
        root: Some(CollectionRoot::select(path).unwrap()),
        ..Preferences::default()
    };
    let (updated, worker) = run_watch(&runtime, settings(&materials), app_data.clone());
    wait_for(&updated, ready);
    fs::rename(&nested, materials.join("receipts")).unwrap();
    wait_for(&updated, |status| status["updating"] == true);
    wait_for(&updated, ready);
    let mut old_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    let hits = evidence(&mut old_turn).await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["relativePath"], "receipts/hotel.txt");

    fs::rename(&materials, directory.path().join("original")).unwrap();
    fs::create_dir(&materials).unwrap();
    fs::write(materials.join("new.txt"), "ZK42 来自新目录").unwrap();
    wait_for(&updated, |status| {
        status["usable"] == false && status["error"].is_string()
    });
    assert!(runtime.snapshot().unwrap().is_none());
    assert!(old_turn.into_citations().unwrap()[0].open_path().is_err());

    let (updated, next_worker) = run_watch(&runtime, settings(&materials), app_data);
    worker.join().unwrap();
    wait_for(&updated, ready);
    let mut new_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    assert_eq!(excerpt(&mut new_turn).await, "ZK42 来自新目录");

    runtime.reconfigure(Preferences::default(), false).unwrap();
    next_worker.join().unwrap();
}

#[test]
fn collection_reports_missing_ranges_and_keeps_readable_evidence_from_other_files() {
    use super::{test_fixtures::word_fixture, Snapshot};
    use serde_json::json;
    use std::io::Cursor;
    use tokio_util::sync::CancellationToken;

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("material");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("room.txt"), "RM62 订单可以续住").unwrap();
    fs::write(root.join("old.doc"), b"legacy Word format").unwrap();
    fs::write(root.join("bad.pdf"), b"corrupted PDF").unwrap();
    fs::write(
        root.join("mixed.pdf"),
        include_bytes!("../fixtures/collection-text-and-image.pdf"),
    )
    .unwrap();
    fs::write(
        root.join("encrypted.pdf"),
        include_bytes!("../fixtures/collection-encrypted.pdf"),
    )
    .unwrap();
    let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    compound.create_stream("EncryptionInfo").unwrap();
    compound.create_stream("EncryptedPackage").unwrap();
    fs::write(root.join("locked.docx"), compound.into_inner().into_inner()).unwrap();
    let interrupted_word = word_fixture(
        r#"<w:p><w:r><w:t>可用的 SK26 段落</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>RC22 可用的单元格</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>INCOMPLETE"#,
    );
    fs::write(root.join("partial.docx"), interrupted_word).unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(&root).unwrap(),
        &workspace.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let status = serde_json::to_value(index.files()).unwrap();
    assert_eq!(status["readableCount"], 3);
    let issues = status["issues"].as_array().unwrap();
    let kind = |path: &str| {
        issues
            .iter()
            .find(|issue| issue["relativePath"] == path)
            .unwrap()
    };
    for (file, expected_kind, reason) in [
        ("mixed.pdf", "partial", "第 1 页无可提取文字层"),
        ("encrypted.pdf", "failed", "PDF 已加密"),
        ("locked.docx", "failed", "DOCX 已加密"),
        ("old.doc", "failed", "暂不支持旧版 Word"),
        ("bad.pdf", "failed", "PDF 解析失败"),
        ("partial.docx", "partial", "表 1 / 行 1 / 单元格 2"),
    ] {
        let issue = kind(file);
        assert_eq!(issue["kind"], json!(expected_kind));
        assert!(
            issue["reason"].as_str().unwrap().contains(reason),
            "{issue}"
        );
    }
    let evidence = index
        .search(
            &[
                "RM62".into(),
                "FL26".into(),
                "SK26 RC22".into(),
                "INCOMPLETE".into(),
            ],
            6,
        )
        .unwrap();
    assert_eq!(evidence.len(), 4);
    assert!(evidence
        .iter()
        .any(|hit| hit.excerpt == "RC22 可用的单元格"));
    assert!(evidence
        .iter()
        .all(|hit| !hit.excerpt.contains("INCOMPLETE")));
}
