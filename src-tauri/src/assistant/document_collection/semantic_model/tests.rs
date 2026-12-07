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

    let model_path = super::cache::installation_path(app_data.path());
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
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let source = format!("http://{}", server.local_addr().unwrap());
        let response = thread::spawn(move || {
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
        });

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
        assert!(!super::cache::installation_path(app_data.path()).exists());
    }
}

#[tokio::test]
#[ignore = "downloads the pinned public BGE model and requires the prepared runtime"]
async fn settings_download_and_restart_replace_a_damaged_installation() {
    let app_data = tempfile::tempdir().unwrap();
    let model_path = super::cache::installation_path(app_data.path());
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
    let model_path = super::cache::installation_path(app_data.path());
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
