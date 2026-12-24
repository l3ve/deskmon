use super::*;
use crate::assistant::document_collection::{tests::AcceptanceCollection, Snapshot, Turn};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

const FIXTURE: &str = include_str!("fixtures/semantic-search-qa.json");
const HOLDOUT: &str = include_str!("fixtures/semantic-search-qa-holdout.json");

fn values(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn required<'a>(question: &'a Value, corpus: &str) -> &'a [Value] {
    if question["group"] == "manifest_coverage" {
        values(&question["expected_by_corpus"][corpus])
    } else {
        values(&question["required_evidence"])
    }
}

fn copy_corpus(fixture: &Value, corpus: &str, root: &Path) {
    for file in values(&fixture["corpora"][corpus]["files"]) {
        let relative = file["path"].as_str().unwrap();
        let text = fixture["documents"][relative].as_str().unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(text)), file["sha256"]);
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn matches(hit: &Value, source: &Value) -> bool {
    hit["relativePath"] == source["path"]
        && hit["location"]["startLine"] == source["start_line"]
        && hit["location"]["endLine"] == source["end_line"]
        && hit["excerpt"].as_str().is_some_and(|excerpt| {
            excerpt.contains(source["required_verbatim_substring"].as_str().unwrap())
        })
}

fn responses(request: &Value, prefix: &str) -> Vec<Value> {
    values(&request["messages"])
        .iter()
        .filter(|message| {
            message["role"] == "tool"
                && message["tool_call_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(prefix))
        })
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect()
}

fn emit_tool(socket: BufReader<TcpStream>, name: &str, arguments: Value) {
    reply(
        socket,
        json!({"tool_calls":[{"index":0,"id":"qa-followup","type":"function",
            "function":{"name":name,"arguments":arguments.to_string()}
        }]}),
        "tool_calls",
    );
}

fn replay_model_turn(
    socket: BufReader<TcpStream>,
    listener: &TcpListener,
    question: &Value,
    expected: &[Value],
    prefetch: &[Value],
) -> Value {
    let coverage = question["group"] == "manifest_coverage";
    if coverage {
        emit_tool(
            socket,
            "check_document_collection",
            json!({
                "directory": "bookings", "queries":["入住日期", "入住时间"]
            }),
        );
    } else if expected
        .iter()
        .any(|source| !prefetch.iter().any(|hit| matches(hit, source)))
    {
        let queries = if question["id"] == "P01" {
            json!([
                "Alder Quay Hotel fitness studio",
                "Alder Quay Hotel Sunday closing hours"
            ])
        } else {
            json!([question["question"]])
        };
        emit_tool(
            socket,
            "search_document_collection",
            json!({"queries":queries}),
        );
    } else {
        let answer = replay_answer(question, expected, prefetch);
        reply(socket, json!({"content":answer}), "stop");
        return Value::Null;
    }
    let (socket, request) = recv_request(listener);
    let payloads = responses(&request, "qa-followup");
    let payload = payloads.last().unwrap();
    let evidence: Vec<_> = prefetch
        .iter()
        .chain(values(&payload["evidence"]))
        .cloned()
        .chain(coverage_evidence(payload))
        .collect();
    let answer = replay_answer(question, expected, &evidence);
    reply(socket, json!({"content":answer}), "stop");
    payload.clone()
}

fn coverage_evidence(payload: &Value) -> impl Iterator<Item = Value> + '_ {
    values(&payload["files"]).iter().flat_map(|file| {
        values(&file["evidence"]).iter().map(move |hit| {
            let mut hit = hit.clone();
            hit["relativePath"] = file["relativePath"].clone();
            hit
        })
    })
}

fn replay_answer(question: &Value, expected: &[Value], evidence: &[Value]) -> String {
    let markers: Vec<_> = expected
        .iter()
        .filter_map(|source| evidence.iter().find(|hit| matches(hit, source)))
        .filter_map(|hit| hit["marker"].as_str())
        .collect();
    if markers.len() != expected.len() {
        return "回放未找到全部标注证据。".into();
    }
    if question["id"] == "P01" {
        let marker = markers[0];
        return format!("健身室位于夹层{marker}。资料里没有找到周日关门时间。");
    }
    if question["group"] == "manifest_coverage" {
        return expected
            .iter()
            .zip(markers)
            .map(|(source, marker)| {
                format!("{} {}{marker}", source["path"], source["supported_fact"])
            })
            .collect::<Vec<_>>()
            .join("。");
    }
    format!(
        "{} {}",
        question["expected"].as_str().unwrap(),
        markers.join(" ")
    )
}

fn ollama_request(request: &Value) -> Value {
    let mut names = std::collections::HashMap::new();
    let mut messages = Vec::new();
    for item in values(&request["messages"]) {
        let mut message =
            json!({"role":item["role"], "content":item["content"].as_str().unwrap_or_default()});
        if item["role"] == "tool" {
            let id = item["tool_call_id"].as_str().unwrap();
            message["tool_name"] = json!(names[id]);
        }
        if let Some(calls) = item["tool_calls"].as_array() {
            message["tool_calls"] = json!(calls
                .iter()
                .map(|call| {
                    let id = call["id"].as_str().unwrap();
                    let function = &call["function"];
                    names.insert(id, function["name"].as_str().unwrap());
                    let arguments: Value =
                        serde_json::from_str(function["arguments"].as_str().unwrap()).unwrap();
                    json!({"function":{"name":function["name"],"arguments":arguments}})
                })
                .collect::<Vec<_>>());
        }
        messages.push(message);
    }
    json!({"model":"qwen3:8b", "messages":messages, "tools":request["tools"], "stream":false,
        "think":false, "options":{"temperature":0, "num_ctx":8192}})
}

fn ollama_reply(socket: BufReader<TcpStream>, request: &Value, round: usize) -> bool {
    let mut curl = Command::new("/usr/bin/curl")
        .args([
            "--fail-with-body",
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "42",
            "--json",
            "@-",
            "http://127.0.0.1:11434/api/chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(curl.stdin.take().unwrap(), &ollama_request(request)).unwrap();
    let output = curl.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{response}");
    let message = &response["message"];
    let calls = values(&message["tool_calls"])
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let function = &call["function"];
            json!({"index":index, "id":format!("ollama-{round}-{index}"), "type":"function",
            "function":{"name":function["name"],"arguments":function["arguments"].to_string()}})
        })
        .collect::<Vec<_>>();
    if calls.is_empty() {
        reply(socket, json!({"content":message["content"]}), "stop");
        false
    } else {
        reply(
            socket,
            json!({"content":message["content"], "tool_calls":calls}),
            "tool_calls",
        );
        true
    }
}

fn followup_requests(request: &Value) -> Vec<Value> {
    let messages = values(&request["messages"]);
    messages
        .iter()
        .flat_map(|message| values(&message["tool_calls"]))
        .filter_map(|call| {
            let id = call["id"].as_str()?;
            if id.starts_with("deskmon-collection-") {
                return None;
            }
            let output = messages
                .iter()
                .find(|message| message["tool_call_id"] == id);
            let output = output.and_then(|message| {
                serde_json::from_str::<Value>(message["content"].as_str()?).ok()
            });
            Some(json!({"id":id, "function":call["function"], "output":output}))
        })
        .collect()
}

async fn run_question(
    snapshot: Snapshot,
    root: &Path,
    corpus: &str,
    question: &Value,
    real_model: bool,
) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let fixture = question.clone();
    let expected = required(question, corpus).to_owned();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        assert_eq!(request["messages"][1]["content"], fixture["question"]);
        let prefetch: Vec<_> = responses(&request, "deskmon-collection-")
            .iter()
            .flat_map(|payload| values(&payload["evidence"]).to_owned())
            .collect();
        assert!(prefetch.len() <= 4);
        assert!(
            prefetch
                .iter()
                .map(|hit| hit["excerpt"].as_str().unwrap().len())
                .sum::<usize>()
                <= 4_000
        );
        let followup = if real_model {
            let mut round = 1;
            let mut requested_tools = ollama_reply(socket, &request, round);
            let mut tools = Vec::new();
            while requested_tools {
                let Ok((socket, request, _)) = poll_request(&listener) else {
                    break;
                };
                tools = followup_requests(&request);
                round += 1;
                requested_tools = ollama_reply(socket, &request, round);
            }
            json!(tools)
        } else {
            replay_model_turn(socket, &listener, &fixture, &expected, &prefetch)
        };
        (prefetch, followup)
    });

    let mut state = Session::default();
    state.set_document_collection_enabled(true);
    let mut context = state
        .begin_reply(
            question["question"].as_str().unwrap().to_owned(),
            default_system_prompt(),
        )
        .unwrap();
    context.document_collection = state.document_collection_for_turn(Some(snapshot));
    let id = context.id;
    let result = turn::complete_turn(
        &client,
        "sk-synthetic-collection-qa",
        context,
        |text| state.append_reply(id, text).unwrap(),
        |call, _, _| async move { Err(format!("验收只使用资料集工具：{}", call.name)) },
    )
    .await;
    state
        .finish_reply(id, result.map_err(|error| format!("{error:?}")))
        .unwrap();
    let (prefetch, followup) = server.join().unwrap();
    let display = serde_json::to_value(state.snapshot()).unwrap();
    let answer = &display["messages"][1];
    let citations = values(&answer["documentCitations"]);
    let opened = citations
        .iter()
        .map(|citation| {
            let source = state
                .document_citation(id, citation["id"].as_u64().unwrap() as usize)
                .unwrap();
            let expected_path = root
                .join(citation["relativePath"].as_str().unwrap())
                .canonicalize()
                .unwrap();
            source.open_path().is_ok_and(|path| path == expected_path)
        })
        .collect::<Vec<_>>();
    assert!(opened.iter().all(|open| *open));
    let expected = required(question, corpus);
    let ranks = expected
        .iter()
        .map(|source| {
            prefetch
                .iter()
                .position(|hit| matches(hit, source))
                .map(|rank| rank + 1)
        })
        .collect::<Vec<_>>();
    let cited = expected
        .iter()
        .all(|source| citations.iter().any(|hit| matches(hit, source)));
    json!({"prefetch":prefetch, "ranks":ranks, "followup":followup, "answer":answer["text"],
        "error":display["error"], "coverage":answer["documentCoverage"], "citations":citations,
        "citedAll":cited, "opened":opened})
}

fn wait_for_build(collection: &AcceptanceCollection, began: Instant) -> Value {
    let mut keywords_ready = None;
    let mut recomputed = None;
    loop {
        let status = collection
            .updates
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        let elapsed = began.elapsed().as_secs_f64() * 1_000.0;
        if status["usable"] == true && status["updating"] == false {
            keywords_ready.get_or_insert(elapsed);
        }
        match status["semanticIndex"]["kind"].as_str() {
            Some("building") => recomputed = status["semanticIndex"]["total"].as_u64(),
            Some("ready") if recomputed.is_some() => {
                return json!({
                    "keywordsMs":keywords_ready, "hybridMs":elapsed,
                    "recomputed":recomputed, "files":status["files"],
                })
            }
            Some("failed") => panic!("{status}"),
            _ => {}
        }
    }
}

#[tokio::test]
#[ignore = "native BGE acceptance, requires DESKMON_TEST_BGE_ARTIFACTS and DESKMON_EVAL_RESULT"]
async fn frozen_corpus_through_the_agent_question_and_reference_paths() {
    let artifacts = PathBuf::from(env::var_os("DESKMON_TEST_BGE_ARTIFACTS").unwrap());
    let output = PathBuf::from(env::var_os("DESKMON_EVAL_RESULT").unwrap());
    let real_model = env::var_os("DESKMON_EVAL_REAL_CHAT").is_some();
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let holdout: Value = serde_json::from_str(HOLDOUT).unwrap();
    let questions = values(&fixture["questions"]).iter().chain(values(&holdout));
    let mut report = Vec::new();
    for corpus in ["base", "stress"] {
        if real_model && corpus == "base" {
            continue;
        }
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("materials");
        let app_data = scratch.path().join("app-data");
        copy_corpus(&fixture, corpus, &root);
        let (collection, load, status, watching) =
            AcceptanceCollection::start(&root, &app_data, &artifacts);
        let mut build = wait_for_build(&collection, watching);
        let database = app_data.join("document-collection/collection.sqlite3");
        build["databaseBytes"] = json!(database.metadata().unwrap().len());
        build["walBytes"] = json!(database
            .with_file_name("collection.sqlite3-wal")
            .metadata()
            .unwrap()
            .len());
        build["loadMs"] = json!(load.as_secs_f64() * 1_000.0);
        println!("{corpus} build {build}");
        assert_eq!(
            build["files"]["readableCount"],
            fixture["corpora"][corpus]["tracked_file_count"]
        );
        assert_eq!(
            build["recomputed"],
            fixture["corpora"][corpus]["expected_passages"]
        );
        let mut rows = Vec::new();
        for (enabled, mode) in [(false, "bm25"), (true, "hybrid")] {
            if real_model && !enabled {
                continue;
            }
            let (snapshot, version) = collection.enabled(enabled);
            for question in questions.clone() {
                let id = question["id"].as_str().unwrap();
                if real_model
                    && !matches!(
                        id,
                        "ZH01" | "EN02" | "M01" | "M02" | "NO01" | "NO02" | "NO03" | "P01" | "C01"
                    )
                {
                    continue;
                }
                let local = if question["group"] == "manifest_coverage" {
                    None
                } else {
                    let started = Instant::now();
                    let _ = Turn::new(snapshot.clone())
                        .prefetch(question["question"].as_str().unwrap(), usize::MAX, 1)
                        .await;
                    Some(started.elapsed().as_secs_f64() * 1_000.0)
                };
                let result =
                    run_question(snapshot.clone(), &root, corpus, question, real_model).await;
                if !real_model && question["group"] == "exact" {
                    assert_eq!(result["ranks"], json!([1]), "{corpus} {mode} {id}");
                    assert_eq!(result["citedAll"], true, "{corpus} {mode} {id}");
                }
                if !real_model && id == "P01" {
                    assert_eq!(result["citedAll"], true, "{corpus} {mode} {id}");
                    assert_eq!(result["opened"], json!([true]));
                    let marker = result["citations"][0]["marker"].as_str().unwrap();
                    assert_eq!(
                        result["answer"],
                        format!("健身室位于夹层{marker}。资料里没有找到周日关门时间。")
                    );
                }
                if !real_model && question["group"] == "manifest_coverage" {
                    let expected = required(question, corpus);
                    let payload = &result["followup"];
                    assert_eq!(payload["scopeIncomplete"], false);
                    assert_eq!(payload["canContinue"], false);
                    assert_eq!(
                        payload["coverage"],
                        json!({
                            "checked":expected.len(), "total":expected.len(), "partial":0,
                            "unreadable":0, "unchecked":0
                        })
                    );
                    assert_eq!(coverage_evidence(payload).count(), expected.len());
                    assert_eq!(result["citedAll"], true, "{corpus} {mode} {id}");
                }
                println!(
                    "{corpus} {mode} {id} ranks={} answer={}",
                    result["ranks"], result["answer"]
                );
                rows.push(json!({"id":id, "mode":mode, "versions":version, "prefetchMs":local, "result":result}));
            }
        }
        let order = root.join("bookings/order-662.txt");
        let outdated = fs::read_to_string(&order).unwrap();
        assert!(outdated.contains("15:00"));
        let started = Instant::now();
        fs::write(order, outdated.replace("15:00", "17:00")).unwrap();
        let update = wait_for_build(&collection, started);
        assert_eq!(update["recomputed"], 1);
        let (snapshot, version) = collection.enabled(true);
        let (_, after) = Turn::new(snapshot)
            .prefetch("NHQ662 是几点入住？", usize::MAX, 1)
            .await
            .unwrap();
        assert!(after.contains("17:00"));
        assert!(!after.contains("15:00"));
        collection.stop();
        report.push(
            json!({"corpus":corpus, "build":build, "update":update, "updatedVersions":version,
            "modelStatus":status["semanticModel"], "rows":rows}),
        );
        fs::write(&output, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
}
