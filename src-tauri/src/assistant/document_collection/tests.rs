use super::{CollectionRoot, Preferences, RetrievalMode, Runtime, Snapshot, Turn};
use serde_json::Value;
use std::{
    fs,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

#[test]
fn new_conversations_default_to_collection_disabled_unless_enabled_in_preferences() {
    assert!(!Preferences::default().enabled_by_default());
    let unset: Preferences = serde_json::from_str("{}").unwrap();
    assert!(!unset.enabled_by_default());
    let enabled: Preferences = serde_json::from_str(r#"{"enabledByDefault":true}"#).unwrap();
    assert!(enabled.enabled_by_default());
}

#[test]
fn legacy_semantic_preference_migrates_to_a_retrieval_mode() {
    for (input, expected) in [
        (serde_json::json!({}), RetrievalMode::Hybrid),
        (
            serde_json::json!({"semanticEnabled": true}),
            RetrievalMode::Hybrid,
        ),
        (
            serde_json::json!({"semanticEnabled": false}),
            RetrievalMode::Bm25,
        ),
        (
            serde_json::json!({"retrievalMode": "vector"}),
            RetrievalMode::Vector,
        ),
    ] {
        let preferences: Preferences = serde_json::from_value(input).unwrap();
        assert_eq!(preferences.retrieval_mode, expected);
        let saved = serde_json::to_value(preferences).unwrap();
        assert_eq!(
            saved["retrievalMode"],
            serde_json::to_value(expected).unwrap()
        );
        assert!(saved.get("semanticEnabled").is_none());
    }
}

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
            use std::sync::{
                atomic::{AtomicBool, Ordering},
                Mutex,
            };
            let pause = AtomicBool::new(true);
            let waiting = Mutex::new(waiting);
            let observed = runtime.clone();
            runtime.watch(refresh, &app_data, move || {
                let status = serde_json::to_value(observed.status().unwrap()).unwrap();
                let block = status["usable"] == true && status["updating"] == true;
                changed.send(status).unwrap();
                if block && pause.swap(false, Ordering::Relaxed) {
                    waiting
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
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
        let observed = runtime.clone();
        runtime.watch(refresh, &app_data, move || {
            let _ = events.send(serde_json::to_value(observed.status().unwrap()).unwrap());
        });
    });
    (updates, worker)
}

fn ready(status: &Value) -> bool {
    status["usable"] == true && status["updating"] == false
}

pub(in crate::assistant) struct AcceptanceCollection {
    pub(in crate::assistant) runtime: Arc<Runtime>,
    pub(in crate::assistant) updates: mpsc::Receiver<Value>,
    worker: thread::JoinHandle<()>,
}

impl AcceptanceCollection {
    pub(in crate::assistant) fn start(
        materials: &std::path::Path,
        app_data: &std::path::Path,
        artifacts: &std::path::Path,
    ) -> (Self, Duration, Value, Instant) {
        let installation = app_data.join("document-collection/semantic-models/bge-small-zh-v1.5/75c43b069aac4d136ba6bc1122f995fedcfd2781");
        fs::create_dir_all(&installation).unwrap();
        for file in ["model_quantized.onnx", "tokenizer.json"] {
            fs::copy(artifacts.join(file), installation.join(file)).unwrap();
        }
        let runtime = Arc::new(Runtime::default());
        let started = Instant::now();
        runtime.restore_model(Ok(app_data), || {});
        let load = started.elapsed();
        let status = serde_json::to_value(runtime.status().unwrap()).unwrap();
        assert_eq!(status["semanticModel"]["kind"], "ready", "{status}");
        let settings = Preferences {
            root: Some(CollectionRoot::select(materials).unwrap()),
            ..Preferences::default()
        };
        let watching = Instant::now();
        let (updates, worker) = run_watch(&runtime, settings, app_data.to_owned());
        (
            Self {
                runtime,
                updates,
                worker,
            },
            load,
            status,
            watching,
        )
    }

    pub(in crate::assistant) fn enabled(&self, enabled: bool) -> (Snapshot, Value) {
        let mode = if enabled {
            RetrievalMode::Hybrid
        } else {
            RetrievalMode::Bm25
        };
        self.runtime.set_retrieval_mode(mode).unwrap();
        let snapshot = self.runtime.snapshot().unwrap().unwrap();
        let status = serde_json::to_value(self.runtime.status().unwrap()).unwrap();
        let model = status["semanticModel"]["version"].as_str().unwrap();
        assert!(snapshot.has_semantic(model), "{status}");
        let versions = serde_json::json!({
            "corpusVersion": snapshot.revision(), "vectorCorpusVersion": snapshot.revision(),
            "modelVersion": model, "retrievalMode": status["retrievalMode"],
        });
        (snapshot, versions)
    }

    pub(in crate::assistant) fn stop(self) {
        self.runtime
            .reconfigure(Preferences::default(), false)
            .unwrap();
        self.worker.join().unwrap();
    }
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

#[tokio::test]
async fn prefetch_prioritizes_complete_paths_and_compound_ids_across_passages() {
    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir_all(materials.join("b")).unwrap();
    fs::write(materials.join("b/report.txt"), "另一份报告。").unwrap();
    fs::write(materials.join("b/报告.txt"), "又一份报告。").unwrap();
    fs::write(materials.join("decoy.txt"), "123 456 报告报告报告。").unwrap();
    fs::write(
        materials.join("source.md"),
        "# 报告
编号 123-456 的首段。

编号 123-456 的次段。",
    )
    .unwrap();
    let runtime = Arc::new(Runtime::default());
    let (updates, watcher) = run_watch(
        &runtime,
        Preferences {
            root: Some(CollectionRoot::select(&materials).unwrap()),
            ..Preferences::default()
        },
        directory.path().join("app-data"),
    );
    wait_for(&updates, ready);

    let mut results = Vec::new();
    for question in [
        "a/report.txt（订单 123-456）报告",
        "a/项目报告.txt（订单 123-456）报告",
    ] {
        let mut turn = Turn::new(runtime.snapshot().unwrap().unwrap());
        let (_, result) = turn.prefetch(question, 10_000, 1).await.unwrap();
        results.push(serde_json::from_str::<Value>(&result).unwrap());
    }

    runtime.reconfigure(Preferences::default(), false).unwrap();
    watcher.join().unwrap();

    for result in results {
        let evidence = result["evidence"].as_array().unwrap();
        assert_eq!(evidence[0]["relativePath"], "source.md", "{evidence:?}");
        assert_eq!(evidence[1]["relativePath"], "source.md", "{evidence:?}");
        assert!(
            evidence[..2]
                .iter()
                .any(|hit| hit["excerpt"].as_str().unwrap().contains("次段")),
            "{evidence:?}"
        );
    }
}

#[tokio::test]
async fn semantic_evidence_is_available_to_prefetch_and_followup_with_exact_matches_first() {
    use super::semantic_model::{Embedding, EmbeddingModel};
    use serde_json::json;

    struct FixtureModel;

    impl EmbeddingModel for FixtureModel {
        fn version(&self) -> &'static str {
            "evidence-fixture"
        }

        fn encode_query(&self, _: &str) -> Result<Embedding, String> {
            let mut vector = [0.0; 512];
            vector[0] = 1.0;
            Ok(vector)
        }

        fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String> {
            Ok(passages
                .iter()
                .map(|passage| {
                    let mut vector = [0.0; 512];
                    vector[usize::from(!passage.contains("bags"))] = 1.0;
                    vector
                })
                .collect())
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir(&materials).unwrap();
    fs::write(
        materials.join("welcome.txt"),
        "The front desk stores bags until check-in.",
    )
    .unwrap();
    fs::write(materials.join("gateway.txt"), "ERR-42 清除缓存后重试。").unwrap();
    fs::write(
        materials.join("gateway-extra.txt"),
        "ERR-420 联系值班工程师。",
    )
    .unwrap();
    fs::write(
        materials.join("退款.txt"),
        "已出票价款遵循航空公司改签条款。",
    )
    .unwrap();
    fs::write(materials.join("预订退款.txt"), "未出票价款按原渠道退回。").unwrap();

    let runtime = Arc::new(Runtime::default());
    let (updates, watcher) = run_watch(
        &runtime,
        Preferences {
            root: Some(CollectionRoot::select(&materials).unwrap()),
            ..Preferences::default()
        },
        directory.path().join("app-data"),
    );
    wait_for(&updates, ready);
    let question = "能在入住前寄存行李吗";
    let mut keyword_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    assert!(keyword_turn.prefetch(question, 10_000, 1).await.is_none());
    runtime.set_retrieval_mode(RetrievalMode::Vector).unwrap();
    let mut unavailable = Turn::new(runtime.snapshot().unwrap().unwrap());
    let exact = json!({"queries": ["gateway.txt里错误码ERR-42怎么处理"]}).to_string();
    assert!(unavailable
        .prefetch("错误码ERR-42怎么处理", 10_000, 1)
        .await
        .is_none());
    assert_eq!(
        unavailable.search(&exact, 10_000).await.unwrap_err(),
        "仅向量检索暂不可用"
    );
    runtime.set_retrieval_mode(RetrievalMode::Hybrid).unwrap();

    runtime
        .semantic_model()
        .install_fixture(Arc::new(FixtureModel));
    let (events, semantic) = mpsc::channel();
    let observed = runtime.clone();
    runtime
        .schedule_semantic(false, move || {
            events
                .send(serde_json::to_value(observed.status().unwrap()).unwrap())
                .unwrap();
        })
        .unwrap();
    wait_for(&semantic, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });

    let mut hybrid_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    let (_, result) = hybrid_turn.prefetch(question, 10_000, 2).await.unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["evidence"][0]["relativePath"], "welcome.txt");
    assert_eq!(
        serde_json::to_value(&hybrid_turn.into_citations().unwrap()[0]).unwrap()["excerpt"],
        "The front desk stores bags until check-in."
    );

    for (query, expected) in [
        (question, "welcome.txt"),
        ("错误码ERR-42怎么处理", "gateway.txt"),
        ("gateway-extra.txt里写了什么", "gateway-extra.txt"),
        ("预订退款.txt里的退款政策是什么", "预订退款.txt"),
    ] {
        let mut turn = Turn::new(runtime.snapshot().unwrap().unwrap());
        let result = turn
            .search(&json!({"queries": [query]}).to_string(), 10_000)
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["evidence"][0]["relativePath"], expected, "{query}");
    }
    assert!(keyword_turn.prefetch(question, 10_000, 3).await.is_none());

    runtime.set_retrieval_mode(RetrievalMode::Vector).unwrap();
    let mut vector_prefetch = Turn::new(runtime.snapshot().unwrap().unwrap());
    let mut vector_search = Turn::new(runtime.snapshot().unwrap().unwrap());
    runtime.set_retrieval_mode(RetrievalMode::Bm25).unwrap();
    let mut keyword_only = Turn::new(runtime.snapshot().unwrap().unwrap());
    let (_, initial) = vector_prefetch
        .prefetch("错误码ERR-42怎么处理", 10_000, 4)
        .await
        .unwrap();
    let subsequent = vector_search.search(&exact, 10_000).await.unwrap();
    for result in [initial, subsequent] {
        let evidence: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(evidence["evidence"][0]["relativePath"], "welcome.txt");
    }
    let result: Value =
        serde_json::from_str(&keyword_only.search(&exact, 10_000).await.unwrap()).unwrap();
    assert_eq!(result["evidence"][0]["relativePath"], "gateway.txt");

    runtime.reconfigure(Preferences::default(), false).unwrap();
    watcher.join().unwrap();
}

#[tokio::test]
async fn keyword_revision_publishes_while_vectors_build_and_old_turns_keep_their_citations() {
    use super::semantic_model::{Embedding, EmbeddingModel};
    use serde_json::json;
    use std::sync::Mutex;

    struct PausedModel {
        encoded: mpsc::Sender<String>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl EmbeddingModel for PausedModel {
        fn version(&self) -> &str {
            "revision-fixture"
        }

        fn encode_query(&self, _: &str) -> Result<Embedding, String> {
            let mut vector = [0.0; 512];
            vector[0] = 1.0;
            Ok(vector)
        }

        fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String> {
            passages
                .iter()
                .map(|passage| {
                    if passage.contains("Revised") {
                        self.resume
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|err| err.to_string())?;
                    }
                    self.encoded.send((*passage).to_owned()).unwrap();
                    let mut vector = [0.0; 512];
                    vector[usize::from(!passage.contains("bags"))] = 1.0;
                    Ok(vector)
                })
                .collect()
        }
    }

    async fn paths(turn: &mut Turn, query: &str) -> Vec<String> {
        let content = turn
            .search(&json!({"queries": [query]}).to_string(), 10_000)
            .await
            .unwrap();
        serde_json::from_str::<Value>(&content).unwrap()["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["relativePath"].as_str().unwrap().to_owned())
            .collect()
    }

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    let alternate = directory.path().join("alternate");
    let app_data = directory.path().join("app-data");
    fs::create_dir(&materials).unwrap();
    fs::create_dir(&alternate).unwrap();
    let hotel = materials.join("hotel.md");
    fs::write(&hotel, "ZK42 Original policy stores bags at reception.").unwrap();
    fs::write(
        materials.join("breakfast.txt"),
        "Breakfast is served at seven.",
    )
    .unwrap();
    fs::write(
        alternate.join("other.txt"),
        "Visitors may store bags in lockers.",
    )
    .unwrap();
    let settings = Preferences {
        root: Some(CollectionRoot::select(&materials).unwrap()),
        ..Preferences::default()
    };
    let (encoded, encoded_passages) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let encoder = Arc::new(PausedModel {
        encoded,
        resume: Mutex::new(paused),
    });
    let runtime = Arc::new(Runtime::default());
    runtime.semantic_model().install_fixture(encoder.clone());
    let (updates, watcher) = run_watch(&runtime, settings.clone(), app_data.clone());
    let semantic_ready =
        |status: &Value| ready(status) && status["semanticIndex"]["kind"] == "ready";
    wait_for(&updates, semantic_ready);
    assert_eq!(encoded_passages.try_iter().count(), 2);

    let question = "能在入住前寄存行李吗";
    let mut old_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    fs::write(&hotel, "ZK42 Revised policy keeps bags in a locked room.").unwrap();
    wait_for(&updates, |status| {
        ready(status) && status["semanticIndex"]["kind"] == "building"
    });
    let mut keyword_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    assert!(paths(&mut keyword_turn, question).await.is_empty());
    assert_eq!(
        excerpt(&mut keyword_turn).await,
        "ZK42 Revised policy keeps bags in a locked room."
    );
    assert_eq!(paths(&mut old_turn, question).await[0], "hotel.md");
    let cited = old_turn.into_citations().unwrap();
    assert_eq!(
        serde_json::to_value(&cited[0]).unwrap()["excerpt"],
        "ZK42 Original policy stores bags at reception."
    );
    // A file outside the supported formats wakes the watcher without changing
    // the published collection. Its batch must leave the in-flight build alone.
    fs::write(materials.join("preview.bin"), "not indexed").unwrap();
    wait_for(&updates, |status| status["updating"] == true);
    wait_for(&updates, ready);
    // Leave a second permit so a restarted build fails the count assertion
    // instead of waiting for the fixture encoder's timeout.
    resume.send(()).unwrap();
    resume.send(()).unwrap();
    wait_for(&updates, semantic_ready);
    assert_eq!(
        encoded_passages.try_iter().collect::<Vec<_>>(),
        ["ZK42 Revised policy keeps bags in a locked room."]
    );

    let mut enabled_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    runtime.set_retrieval_mode(RetrievalMode::Bm25).unwrap();
    let mut disabled_turn = Turn::new(runtime.snapshot().unwrap().unwrap());
    assert_eq!(paths(&mut enabled_turn, question).await[0], "hotel.md");
    assert!(paths(&mut disabled_turn, question).await.is_empty());
    runtime.reconfigure(Preferences::default(), false).unwrap();
    watcher.join().unwrap();

    let mut settings = settings;
    settings.set_retrieval_mode(RetrievalMode::Bm25);
    let stored = serde_json::to_value(settings).unwrap();
    assert_eq!(stored["retrievalMode"], json!("bm25"));
    let settings: Preferences = serde_json::from_value(stored).unwrap();
    let restarted = Arc::new(Runtime::default());
    restarted.semantic_model().install_fixture(encoder);
    let (updates, watcher) = run_watch(&restarted, settings, app_data.clone());
    wait_for(&updates, semantic_ready);
    let mut disabled_turn = Turn::new(restarted.snapshot().unwrap().unwrap());
    assert!(paths(&mut disabled_turn, question).await.is_empty());

    restarted.set_retrieval_mode(RetrievalMode::Hybrid).unwrap();
    let mut reenabled_turn = Turn::new(restarted.snapshot().unwrap().unwrap());
    assert_eq!(paths(&mut reenabled_turn, question).await[0], "hotel.md");
    assert!(encoded_passages.try_recv().is_err());

    fs::remove_file(hotel).unwrap();
    wait_for(&updates, |status| {
        semantic_ready(status) && status["files"]["readableCount"] == 1
    });
    let mut after_delete = Turn::new(restarted.snapshot().unwrap().unwrap());
    assert_eq!(paths(&mut after_delete, question).await, ["breakfast.txt"]);
    assert_eq!(
        serde_json::to_value(&reenabled_turn.into_citations().unwrap()[0]).unwrap()["excerpt"],
        "ZK42 Revised policy keeps bags in a locked room."
    );

    let (updates, alternate_watcher) = run_watch(
        &restarted,
        Preferences {
            root: Some(CollectionRoot::select(&alternate).unwrap()),
            ..Preferences::default()
        },
        app_data,
    );
    wait_for(&updates, semantic_ready);
    let mut after_switch = Turn::new(restarted.snapshot().unwrap().unwrap());
    assert_eq!(paths(&mut after_switch, question).await, ["other.txt"]);
    restarted
        .reconfigure(Preferences::default(), false)
        .unwrap();
    watcher.join().unwrap();
    alternate_watcher.join().unwrap();
}
