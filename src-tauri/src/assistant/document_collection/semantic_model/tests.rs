use crate::assistant::document_collection::Runtime;
use serde_json::json;
use std::{
    env, fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    thread,
    time::Duration,
};

#[test]
fn settings_distinguish_a_missing_model_from_an_incomplete_installation() {
    let app_data = tempfile::tempdir().unwrap();
    let runtime = Runtime::default();
    runtime.semantic_model().restore(Ok(app_data.path()));
    let status = serde_json::to_value(runtime.status().unwrap()).unwrap();
    assert_eq!(
        status["semanticModel"],
        json!({"kind": "missing", "totalBytes": 24_449_967})
    );

    let model_path = super::cache::installation_path(app_data.path(), &super::PROFILES[0]);
    fs::create_dir_all(&model_path).unwrap();
    fs::write(model_path.join("model_quantized.onnx"), b"partial").unwrap();

    let restarted = Runtime::default();
    restarted.semantic_model().restore(Ok(app_data.path()));
    let status = serde_json::to_value(restarted.status().unwrap()).unwrap();
    assert_eq!(status["semanticModel"]["kind"], "incompatible");
    assert!(!status["semanticModel"]["error"]
        .as_str()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn interrupted_and_corrupt_downloads_surface_failures_and_allow_retry() {
    let app_data = tempfile::tempdir().unwrap();
    let runtime = Runtime::default();
    let model = runtime.semantic_model();
    model.restore(Ok(app_data.path()));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let status =
        || serde_json::to_value(runtime.status().unwrap()).unwrap()["semanticModel"].clone();

    for (content_length, body, message) in [
        ("", b"incomplete".to_vec(), "不完整"),
        (
            "Content-Length: 439125\r\n",
            b"incomplete".to_vec(),
            "下载中断",
        ),
        ("", vec![0; 439_125], "校验失败"),
    ] {
        let (source, response) = serve_model_response(content_length, body);

        let download = model.begin_download().unwrap().unwrap();
        assert_eq!(status()["kind"], "downloading");
        assert!(model.begin_download().unwrap().is_none());
        download
            .install_from(app_data.path(), &client, &source, || {})
            .await;
        response.join().unwrap();

        let failure = status();
        assert_eq!(failure["kind"], "failed");
        assert!(
            failure["error"].as_str().unwrap().contains(message),
            "{failure}"
        );
        assert!(model.encoder().unwrap().is_none());
        assert!(!super::cache::installation_path(app_data.path(), &super::PROFILES[0]).exists());
    }
}

fn serve_model_response(content_length: &str, body: Vec<u8>) -> (String, thread::JoinHandle<()>) {
    serve_model_responses(vec![(content_length.to_owned(), body)])
}

fn serve_model_responses(responses: Vec<(String, Vec<u8>)>) -> (String, thread::JoinHandle<()>) {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let response = thread::spawn(move || {
        for (content_length, body) in responses {
            let (mut connection, _) = server.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0; 1];
            while !request.ends_with(b"\r\n\r\n") {
                connection.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            write!(
                connection,
                "HTTP/1.1 200 OK\r\n{content_length}Connection: close\r\n\r\n"
            )
            .unwrap();
            connection.write_all(&body).unwrap();
        }
    });
    (url, response)
}

#[tokio::test]
#[ignore = "downloads the pinned public BGE model and requires the prepared runtime"]
async fn settings_download_and_restart_replace_a_damaged_installation() {
    let app_data = tempfile::tempdir().unwrap();
    let model_path = super::cache::installation_path(app_data.path(), &super::PROFILES[0]);
    fs::create_dir_all(&model_path).unwrap();
    fs::write(model_path.join("tokenizer.json"), b"damaged").unwrap();

    let runtime = Runtime::default();
    let model = runtime.semantic_model();
    model.restore(Ok(app_data.path()));
    assert_eq!(
        serde_json::to_value(runtime.status().unwrap()).unwrap()["semanticModel"]["kind"],
        "incompatible"
    );
    model
        .begin_download()
        .unwrap()
        .unwrap()
        .install(app_data.path(), || {})
        .await;
    let status = serde_json::to_value(runtime.status().unwrap()).unwrap();
    assert_eq!(status["semanticModel"]["kind"], "ready", "{status}");
    let version = model.encoder().unwrap().unwrap().version().to_owned();

    let restarted = Runtime::default();
    restarted.semantic_model().restore(Ok(app_data.path()));
    let restored = restarted.semantic_model().encoder().unwrap().unwrap();
    assert_eq!(restored.version(), version);
}

#[test]
#[ignore = "requires the two pinned BGE files in DESKMON_TEST_BGE_ARTIFACTS"]
fn compatible_installation_encodes_local_chinese_queries_and_english_passages() {
    let artifacts = PathBuf::from(env::var_os("DESKMON_TEST_BGE_ARTIFACTS").unwrap());
    let app_data = tempfile::tempdir().unwrap();
    let model_path = super::cache::installation_path(app_data.path(), &super::PROFILES[0]);
    fs::create_dir_all(&model_path).unwrap();
    for file in ["model_quantized.onnx", "tokenizer.json"] {
        fs::copy(artifacts.join(file), model_path.join(file)).unwrap();
    }

    let runtime = Runtime::default();
    runtime.semantic_model().restore(Ok(app_data.path()));
    let status = serde_json::to_value(runtime.status().unwrap()).unwrap();
    assert_eq!(status["semanticModel"]["kind"], "ready");
    let model = runtime.semantic_model().encoder().unwrap().unwrap();
    let query = model
        .encode_query("提前到酒店可以把行李暂存在前台吗？")
        .unwrap();
    let passages = model
        .encode_passages(&[
            "Guests may leave their bags with the front desk before check-in.",
            "Parking costs ten dollars per day and is charged at checkout.",
        ])
        .unwrap();

    assert_eq!(query.len(), 512);
    assert_eq!(passages.len(), 2);
    let score =
        |left: &[f32], right: &[f32]| left.iter().zip(right).map(|(a, b)| a * b).sum::<f32>();
    for vector in [&query, &passages[0], &passages[1]] {
        assert!((score(vector, vector) - 1.0).abs() < 0.0001);
    }
    assert!(score(&query, &passages[0]) > score(&query, &passages[1]));
}

#[tokio::test]
async fn first_download_in_a_new_release_restores_the_installed_version_without_a_root() {
    let app_data = tempfile::tempdir().unwrap();
    let runtime = Runtime::with_model(Model::with_profiles(PROFILES));
    let model = runtime.semantic_model();
    model.restore(Ok(app_data.path()));
    assert_eq!(status(&runtime)["semanticModel"]["kind"], "missing");
    assert!(model.begin_update().unwrap().is_none());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let (source, server) =
        serve_model_responses(vec![("Content-Length: 3\r\n".into(), b"abc".to_vec()); 2]);
    model
        .begin_download()
        .unwrap()
        .unwrap()
        .install_from(app_data.path(), &client, &source, || {})
        .await;
    server.join().unwrap();
    assert_eq!(status(&runtime)["semanticModel"]["version"], "fixture/two");

    let restarted = Runtime::with_model(Model::with_profiles(PROFILES));
    restarted.semantic_model().restore(Ok(app_data.path()));
    let restored = status(&restarted);
    assert_eq!(restored["semanticModel"]["version"], "fixture/two");
    assert!(restored["semanticModel"]["update"].is_null());
    assert!(restarted.snapshot().unwrap().is_none());
}

#[tokio::test]
async fn update_publishes_the_matching_index_and_reuses_it_after_restart() {
    let fixture = UpgradeFixture::new();
    let prior_release = fixture.runtime_with_profiles(&PROFILES[..1]);
    let watcher = fixture.watch(&prior_release, true);
    wait_until(&prior_release, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    assert!(status(&prior_release)["semanticModel"]["update"].is_null());
    stop_watch(&prior_release, watcher);

    let runtime = fixture.runtime();
    let watcher = fixture.watch(&runtime, true);
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
            && status["semanticModel"]["update"]["kind"] == "available"
    });
    let old_turn = fixture.turn(&runtime);
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "first policy");

    runtime
        .start_model_install(ModelInstall::Update, fixture.app_data.clone(), || {})
        .unwrap();
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
            && status["semanticModel"]["label"] == "Fixture Two"
    });
    assert_eq!(status(&runtime)["semanticModel"]["version"], "fixture/two");
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "second policy");
    let mut old_turn = old_turn;
    let (_, evidence) = old_turn.prefetch("退款申请", 10_000, 11).await.unwrap();
    let evidence: Value = serde_json::from_str(&evidence).unwrap();
    assert_eq!(evidence["evidence"][0]["excerpt"], "first policy");
    let citations = old_turn.into_citations().unwrap();
    assert_eq!(
        serde_json::to_value(&citations[0]).unwrap()["excerpt"],
        "first policy"
    );
    stop_watch(&runtime, watcher);

    let restarted = fixture.runtime();
    assert_eq!(status(&restarted)["semanticModel"]["label"], "Fixture Two");
    assert!(status(&restarted)["semanticModel"]["update"].is_null());
    let watcher = fixture.watch(&restarted, true);
    wait_until(&restarted, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    assert_eq!(retrieved(fixture.turn(&restarted)).await, "second policy");
    stop_watch(&restarted, watcher);
}

#[tokio::test]
async fn a_committed_upgrade_keeps_the_same_selected_model_before_and_after_restart() {
    let fixture = UpgradeFixture::new();
    let runtime = fixture.runtime();
    let watcher = fixture.watch(&runtime, true);
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    let old_turn = fixture.turn(&runtime);

    // Simulate a failure reading the committed publication by corrupting its
    // manifest only when the durable selection is written.
    let connection = rusqlite::Connection::open(
        fixture
            .app_data
            .join("document-collection/collection.sqlite3"),
    )
    .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER unreadable_publication AFTER INSERT ON active_semantic_model
             BEGIN
               INSERT INTO directory_issues (relative_path, reason)
                 VALUES ('damaged', x'FF');
             END;",
        )
        .unwrap();
    fixture.prepare_update(&runtime).await;
    runtime.schedule_semantic(false, || {}).unwrap();
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "failed"
            || status["semanticModel"]["update"]["kind"] == "failed"
    });

    let restarted = fixture.runtime();
    assert_eq!(
        status(&runtime)["semanticModel"]["version"],
        status(&restarted)["semanticModel"]["version"]
    );
    assert_eq!(status(&runtime)["semanticModel"]["version"], "fixture/two");
    assert_eq!(status(&runtime)["semanticIndex"]["kind"], "failed");
    let mut fallback = fixture.turn(&runtime);
    assert!(fallback.prefetch("退款申请", 10_000, 12).await.is_none());
    assert_eq!(retrieved(old_turn).await, "first policy");

    connection
        .execute_batch(
            "DROP TRIGGER unreadable_publication;
             DELETE FROM directory_issues WHERE relative_path = 'damaged';",
        )
        .unwrap();
    runtime.schedule_semantic(true, || {}).unwrap();
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "second policy");
    stop_watch(&runtime, watcher);
}

#[tokio::test]
async fn download_and_encoding_failures_leave_the_current_pair_usable_and_can_retry() {
    let fixture = UpgradeFixture::new();
    let second = fixture.materials.join("two.txt");
    fs::write(&second, "second policy with failed encoding").unwrap();
    let runtime = fixture.runtime();
    let watcher = fixture.watch(&runtime, true);
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for (content_length, body, message) in [
        ("Content-Length: 3\r\n", b"x".to_vec(), "下载中断"),
        ("", b"bad".to_vec(), "校验失败"),
    ] {
        let (source, response) = serve_model_response(content_length, body);
        let download = runtime.semantic_model().begin_update().unwrap().unwrap();
        assert_eq!(
            status(&runtime)["semanticModel"]["update"]["kind"],
            "downloading"
        );
        assert!(runtime.semantic_model().begin_update().unwrap().is_none());
        download
            .install_from(&fixture.app_data, &client, &source, || {})
            .await;
        response.join().unwrap();
        let status = status(&runtime);
        assert_eq!(status["semanticModel"]["label"], "Fixture One");
        assert_eq!(status["semanticModel"]["update"]["kind"], "failed");
        assert!(status["semanticModel"]["update"]["error"]
            .as_str()
            .unwrap()
            .contains(message));
        assert_eq!(status["semanticIndex"]["kind"], "ready");
        assert_eq!(retrieved(fixture.turn(&runtime)).await, "first policy");
    }

    fixture.prepare_update(&runtime).await;
    runtime.schedule_semantic(false, || {}).unwrap();
    wait_until(&runtime, |status| {
        status["semanticModel"]["update"]["kind"] == "failed"
    });
    let failed = status(&runtime);
    assert_eq!(
        failed["semanticModel"]["update"]["error"],
        "候选模型编码失败"
    );
    assert_eq!(failed["semanticModel"]["label"], "Fixture One");
    assert_eq!(failed["semanticIndex"]["kind"], "ready");
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "first policy");

    fs::write(second, "second policy recovered").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut turn = fixture.turn(&runtime);
        let result = turn
            .search(r#"{"queries": ["recovered"]}"#, 10_000)
            .await
            .unwrap();
        if result.contains("second policy recovered") {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fixture.prepare_update(&runtime).await;
    runtime.schedule_semantic(false, || {}).unwrap();
    wait_until(&runtime, |status| {
        status["semanticModel"]["label"] == "Fixture Two"
            && status["semanticIndex"]["kind"] == "ready"
    });
    assert_eq!(
        retrieved(fixture.turn(&runtime)).await,
        "second policy recovered"
    );
    stop_watch(&runtime, watcher);
}

#[tokio::test]
async fn update_rebuilds_for_changed_documents_and_never_publishes_a_previous_root() {
    let fixture = UpgradeFixture::new();
    let second = fixture.materials.join("two.txt");
    fs::write(&second, "second policy initial wait to encode").unwrap();
    let alternate = fixture.materials.with_file_name("alternate");
    fs::create_dir(&alternate).unwrap();
    fs::write(alternate.join("new-one.txt"), "first policy new root").unwrap();
    fs::write(
        alternate.join("new-two.txt"),
        "second policy new root wait to encode",
    )
    .unwrap();
    let (pause, paused) = mpsc::channel();
    *ENCODE_PAUSE.lock().unwrap() = Some(pause);

    let runtime = fixture.runtime();
    let watcher = fixture.watch(&runtime, true);
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    let old_turn = fixture.turn(&runtime);
    fixture.prepare_update(&runtime).await;
    runtime.schedule_semantic(false, || {}).unwrap();
    let (initial, resume_initial) = paused.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(initial, "second policy initial wait to encode");
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "first policy");

    fs::write(second, "second policy revised wait to encode").unwrap();
    let (revised, resume_revised) = paused.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(revised, "second policy revised wait to encode");
    resume_initial.send(()).unwrap();
    assert_eq!(status(&runtime)["semanticModel"]["label"], "Fixture One");
    assert_eq!(retrieved(fixture.turn(&runtime)).await, "first policy");

    let next_watcher = watch(&runtime, &alternate, &fixture.app_data, false);
    let (new_root, resume_new_root) = paused.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(new_root, "second policy new root wait to encode");
    resume_revised.send(()).unwrap();
    assert_eq!(status(&runtime)["semanticModel"]["label"], "Fixture One");
    assert_eq!(
        retrieved(fixture.turn(&runtime)).await,
        "first policy new root"
    );
    resume_new_root.send(()).unwrap();
    wait_until(&runtime, |status| {
        status["semanticModel"]["label"] == "Fixture Two"
            && status["semanticModel"]["update"].is_null()
    });
    assert_eq!(
        retrieved(fixture.turn(&runtime)).await,
        "second policy new root wait to encode"
    );
    assert_eq!(retrieved(old_turn).await, "first policy");
    *ENCODE_PAUSE.lock().unwrap() = None;
    stop_watch(&runtime, next_watcher);
    watcher.join().unwrap();
}

#[tokio::test]
async fn restart_recovers_only_the_selected_pair_after_an_update_waiting_for_documents() {
    let fixture = UpgradeFixture::new();
    let runtime = fixture.runtime();
    let watcher = fixture.watch(&runtime, true);
    wait_until(&runtime, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    stop_watch(&runtime, watcher);

    fixture.prepare_update(&runtime).await;
    runtime.schedule_semantic(false, || {}).unwrap();
    assert_eq!(status(&runtime)["semanticModel"]["label"], "Fixture One");
    assert_eq!(
        status(&runtime)["semanticModel"]["update"]["kind"],
        "waiting"
    );
    drop(runtime);

    let restarted = fixture.runtime();
    assert_eq!(status(&restarted)["semanticModel"]["label"], "Fixture One");
    assert_eq!(
        status(&restarted)["semanticModel"]["update"]["kind"],
        "available"
    );
    let watcher = fixture.watch(&restarted, true);
    wait_until(&restarted, |status| {
        status["semanticIndex"]["kind"] == "ready"
    });
    assert_eq!(retrieved(fixture.turn(&restarted)).await, "first policy");
    stop_watch(&restarted, watcher);
}

use super::{
    descriptor::{Artifact, Descriptor},
    Embedding, EmbeddingModel, Model,
};
use crate::assistant::document_collection::{
    runtime::ModelInstall, CollectionRoot, Preferences, Turn,
};
use serde_json::Value;
use std::{
    path::Path,
    sync::{mpsc, Arc, Mutex},
    time::Instant,
};

const FIXTURE_ARTIFACT: Artifact = Artifact {
    name: "model.bin",
    remote_path: "model.bin",
    bytes: 3,
    sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
};

const FIXTURE_TOKENIZER: Artifact = Artifact {
    name: "tokenizer.json",
    remote_path: "tokenizer.json",
    ..FIXTURE_ARTIFACT
};

static PROFILES: &[Descriptor] = &[
    Descriptor {
        name: "fixture",
        revision: "one",
        version: "fixture/one",
        label: "Fixture One",
        source: "https://example.invalid",
        weights: FIXTURE_ARTIFACT,
        tokenizer: FIXTURE_TOKENIZER,
        load: load_fixture,
    },
    Descriptor {
        name: "fixture",
        revision: "two",
        version: "fixture/two",
        label: "Fixture Two",
        source: "https://example.invalid",
        weights: FIXTURE_ARTIFACT,
        tokenizer: FIXTURE_TOKENIZER,
        load: load_fixture,
    },
];

fn load_fixture(
    descriptor: &'static Descriptor,
    _: super::cache::Verified,
) -> Result<Arc<dyn EmbeddingModel>, String> {
    Ok(Arc::new(FixtureEncoder(descriptor.version)))
}

type EncodeGate = (String, mpsc::Sender<()>);
static ENCODE_PAUSE: Mutex<Option<mpsc::Sender<EncodeGate>>> = Mutex::new(None);

struct FixtureEncoder(&'static str);

impl EmbeddingModel for FixtureEncoder {
    fn version(&self) -> &str {
        self.0
    }

    fn encode_query(&self, _: &str) -> Result<Embedding, String> {
        let mut vector = [0.0; 512];
        vector[usize::from(self.0 == "fixture/two")] = 1.0;
        Ok(vector)
    }

    fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String> {
        passages
            .iter()
            .map(|passage| {
                if self.0 == "fixture/two" {
                    if passage.contains("failed encoding") {
                        return Err("候选模型编码失败".into());
                    }
                    if passage.contains("wait to encode") {
                        let pause = ENCODE_PAUSE.lock().unwrap().clone().unwrap();
                        let (resume, resumed) = mpsc::channel();
                        pause.send(((*passage).into(), resume)).unwrap();
                        resumed
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|error| error.to_string())?;
                    }
                }
                let mut vector = [0.0; 512];
                // Version two changes both the vector coordinates and the
                // preferred passage. A mixed-version pair ranks the wrong answer.
                let first = passage.contains("first");
                if first == (self.0 == "fixture/one") {
                    vector[0] = std::f32::consts::FRAC_1_SQRT_2;
                    vector[1] = std::f32::consts::FRAC_1_SQRT_2;
                } else {
                    vector[2] = 1.0;
                }
                Ok(vector)
            })
            .collect()
    }
}

struct UpgradeFixture {
    _directory: tempfile::TempDir,
    materials: PathBuf,
    app_data: PathBuf,
}

impl UpgradeFixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let materials = directory.path().join("materials");
        let app_data = directory.path().join("app-data");
        fs::create_dir(&materials).unwrap();
        fs::write(materials.join("one.txt"), "first policy").unwrap();
        fs::write(materials.join("two.txt"), "second policy").unwrap();
        for profile in PROFILES {
            let path = super::cache::installation_path(&app_data, profile);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("model.bin"), b"abc").unwrap();
            fs::write(path.join("tokenizer.json"), b"abc").unwrap();
        }
        Self {
            _directory: directory,
            materials,
            app_data,
        }
    }

    fn runtime(&self) -> Runtime {
        self.runtime_with_profiles(PROFILES)
    }

    fn runtime_with_profiles(&self, profiles: &'static [Descriptor]) -> Runtime {
        let runtime = Runtime::with_model(Model::with_profiles(profiles));
        runtime.semantic_model().restore(Ok(&self.app_data));
        runtime
    }

    fn watch(&self, runtime: &Runtime, restore: bool) -> thread::JoinHandle<()> {
        watch(runtime, &self.materials, &self.app_data, restore)
    }

    fn turn(&self, runtime: &Runtime) -> Turn {
        Turn::new(runtime.snapshot().unwrap().unwrap())
    }

    async fn prepare_update(&self, runtime: &Runtime) {
        runtime
            .semantic_model()
            .begin_update()
            .unwrap()
            .unwrap()
            .install(&self.app_data, || {})
            .await;
    }
}

fn watch(
    runtime: &Runtime,
    materials: &Path,
    data: &Path,
    restore: bool,
) -> thread::JoinHandle<()> {
    let mut settings = Preferences::default();
    settings.root = Some(CollectionRoot::select(materials).unwrap());
    let refresh = runtime.reconfigure(settings, restore).unwrap().unwrap();
    let runtime = runtime.clone();
    let data = data.to_path_buf();
    thread::spawn(move || runtime.watch(refresh, &data, || {}))
}

fn stop_watch(runtime: &Runtime, watcher: thread::JoinHandle<()>) {
    runtime.reconfigure(Preferences::default(), false).unwrap();
    watcher.join().unwrap();
}

fn status(runtime: &Runtime) -> Value {
    serde_json::to_value(runtime.status().unwrap()).unwrap()
}

fn wait_until(runtime: &Runtime, condition: impl Fn(&Value) -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let observed = status(runtime);
        if condition(&observed) {
            return;
        }
        assert!(Instant::now() < until, "{observed}");
        thread::sleep(Duration::from_millis(10));
    }
}

async fn retrieved(mut turn: Turn) -> String {
    let result = turn
        .search(r#"{"queries": ["退款申请"]}"#, 10_000)
        .await
        .unwrap();
    serde_json::from_str::<Value>(&result).unwrap()["evidence"][0]["excerpt"]
        .as_str()
        .unwrap()
        .to_owned()
}
