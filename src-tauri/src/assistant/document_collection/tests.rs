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
