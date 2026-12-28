use super::*;

#[tokio::test]
async fn official_dialogue_supports_proactive_search_and_local_only_instructions() {
    use crate::assistant::document_collection::{CollectionRoot, Snapshot};

    const CURRENT: &str = "杭州明天天气咋样";
    const LOCAL_ONLY: &str = "只用本地资料，杭州明天天气咋样？";
    const EVIDENCE: &str = "测试用简历：常住城市为杭州，从事软件工程。";
    const QUERY: &str = "杭州 明天 天气预报";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("materials");
    std::fs::create_dir(&root).unwrap();
    let collection_root = CollectionRoot::select(&root).unwrap();
    let empty = Snapshot::build(
        collection_root.clone(),
        &directory.path().join("empty"),
        &CancellationToken::new(),
    )
    .unwrap();
    std::fs::write(root.join("resume.md"), EVIDENCE).unwrap();
    let collection = Snapshot::build(
        collection_root,
        &directory.path().join("populated"),
        &CancellationToken::new(),
    )
    .unwrap();

    let (listener, client) = web_search_fixture();
    let server = thread::spawn(move || {
        for expected_evidence in [None, Some(EVIDENCE)] {
            let (socket, request) = recv_request(&listener);
            assert_search_directions(&request, CURRENT, expected_evidence);
            reply(socket, web_search_calls([QUERY]), "tool_calls");

            let (socket, request) = recv_request(&listener);
            assert_eq!(request, json!({"query":QUERY,"count":5}));
            reply_json(socket, "200 OK", json!({"results":[]}));

            let (socket, request) = recv_request(&listener);
            assert_eq!(last_tool_results(&request)[0]["results"], json!([]));
            reply(socket, json!({"content":"缺少足够的公开信息。"}), "stop");
        }

        let (socket, request) = recv_request(&listener);
        assert_search_directions(&request, LOCAL_ONLY, Some(EVIDENCE));
        reply(socket, json!({"content":"本地资料未提供天气。"}), "stop");
    });

    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    for (question, collection) in [
        (CURRENT, empty),
        (CURRENT, collection.clone()),
        (LOCAL_ONLY, collection),
    ] {
        run_search_for(
            &session,
            &client,
            3,
            requested.clone(),
            question,
            Some(collection),
        )
        .await
        .unwrap();
    }
    server.join().unwrap();
    assert!(approvals.try_recv().is_err());
    let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
    for index in [1, 3] {
        assert_eq!(
            snapshot["messages"][index]["webSearches"][0]["query"],
            QUERY
        );
    }
    assert!(snapshot["messages"][5]["webSearches"].is_null());
}

fn assert_search_directions(request: &Value, question: &str, expected_evidence: Option<&str>) {
    assert!(offers_web_search(request));
    assert!(offers_tool(request, "search_document_collection"));
    let prompt = request["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("先主动调用 web_search，再依据结果回答"));
    assert!(prompt.contains("用户要求只用本地资料或不要联网时，按指定范围回答"));
    assert!(prompt.contains("资料片段缺少相关证据且所缺的是可公开核实的事实时"));
    let messages = request["messages"].as_array().unwrap();
    let user = messages
        .iter()
        .rposition(|message| message["role"] == "user")
        .unwrap();
    assert_eq!(messages[user]["content"], question);
    let evidence = messages[user + 1..]
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| serde_json::from_str::<Value>(message["content"].as_str()?).ok())
        .find_map(|payload| {
            payload["evidence"]
                .as_array()?
                .first()?
                .get("excerpt")?
                .as_str()
                .map(str::to_owned)
        });
    assert_eq!(evidence.as_deref(), expected_evidence);
}

#[tokio::test]
async fn approved_web_search_sends_only_the_exact_query_and_returns_hits() {
    let (listener, client) = web_search_fixture();
    let query = "  Tauri release site:github.com  ";
    let public_hit = json!({"title":"Tauri release","url":"https://example.com/tauri",
        "summary":"Release notes.","date":"2026-12-04T00:00:00Z"});
    let unquoted_hit = json!({"title":"Other hit","url":"https://example.com/other",
        "summary":"Not cited.","date":null});
    let hits = json!([public_hit, unquoted_hit]);
    let service_hits = hits.clone();
    let (check_no_search, checked) = std::sync::mpsc::channel();
    let (confirm, confirmed) = tokio::sync::oneshot::channel();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(socket, web_search_calls([query]), "tool_calls");
        checked.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(listener.accept(), Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock));
        confirm.send(()).unwrap();

        let (socket, request, headers) = recv_request_with_headers(&listener);
        assert!(headers.starts_with("POST /v1/tools/search HTTP/1.1\r\n"));
        assert!(headers.contains("authorization: Bearer test-search-key\r\n"));
        assert_eq!(request, json!({"query":query,"count":5}));
        reply_json(socket, "200 OK", json!({"results":service_hits}));

        let (socket, request) = recv_request(&listener);
        assert_eq!(
            last_tool_results(&request),
            vec![json!({"query":query,"results":service_hits})]
        );
        reply(
            socket,
            json!({"content":"[发布公告](https://example.com/tauri)。"}),
            "stop",
        );
    });
    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    let dialogue = run_web_search_dialogue(&session, &client, 0, requested);
    let authorize = async {
        let card = approvals.recv().await.unwrap();
        assert_eq!(card["kind"], "webSearch");
        assert_eq!(
            card["webSearch"],
            json!({"query":query,"provider":"DeepSeek"})
        );
        check_no_search.send(()).unwrap();
        confirmed.await.unwrap();
        let id = card["id"].as_u64().unwrap();
        let mut session = session.lock().unwrap();
        assert!(session
            .resolve_approval(id, ApprovalDecision::SessionFile, None)
            .is_err());
        session
            .resolve_approval(id, ApprovalDecision::Once, None)
            .unwrap();
    };
    let (result, ()) = tokio::join!(dialogue, authorize);
    result.unwrap();
    server.join().unwrap();
    let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
    assert_eq!(
        snapshot["messages"][1]["webSearches"],
        json!([{"query":query,"results":[
            {"title":"Tauri release","url":"https://example.com/tauri","date":"2026-12-04T00:00:00Z"},
            {"title":"Other hit","url":"https://example.com/other"},
        ]}])
    );
    assert_eq!(
        snapshot["messages"][1]["text"],
        "[发布公告](https://example.com/tauri)。"
    );
}

#[tokio::test]
async fn full_access_allows_seven_sequential_web_requests_and_a_final_answer() {
    let (listener, client) = web_search_fixture();
    let server = thread::spawn(move || {
        let hit = json!({
            "title":"Tauri 公告", "url":"https://example.com/release",
            "summary":"Public release detail", "date":null,
        });
        for number in 1..=7 {
            let (socket, request) = recv_request(&listener);
            assert!(offers_web_search(&request));
            if number > 1 {
                assert_eq!(last_tool_results(&request)[0]["results"], json!([hit]));
            }
            let query = format!("question {number}");
            reply(socket, web_search_calls([&query]), "tool_calls");
            let (socket, request) = recv_request(&listener);
            assert_eq!(request, json!({"query":query,"count":5}));
            reply_json(socket, "200 OK", json!({"results":[hit]}));
        }
        let (socket, request) = recv_request(&listener);
        assert!(!offers_web_search(&request));
        assert!(offers_tool(&request, "read_file"));
        assert!(request["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("7 次"));
        assert_eq!(last_tool_results(&request)[0]["results"], json!([hit]));
        reply(socket, web_search_calls(["stale"; 13]), "tool_calls");
        let (socket, request) = recv_request(&listener);
        assert!(request["tools"] == json!([]), "{request}");
        assert_eq!(last_tool_results(&request)[0]["results"], json!([hit]));
        reply(
            socket,
            json!({"content":"找到[公告](https://example.com/release)，其余信息证据不足。"}),
            "stop",
        );
    });
    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    let result = run_web_search_dialogue(&session, &client, 3, requested).await;
    server.join().unwrap();
    result.unwrap();
    assert!(approvals.try_recv().is_err());
    let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
    let searches = snapshot["messages"][1]["webSearches"].as_array().unwrap();
    assert_eq!(searches.len(), 7);
    assert_eq!(
        searches[6],
        json!({"query":"question 7","results":[
            {"title":"Tauri 公告","url":"https://example.com/release"},
        ]})
    );
    assert!(snapshot["messages"][1]["text"]
        .as_str()
        .unwrap()
        .contains("https://example.com/release"));
}

#[tokio::test]
async fn repeated_unavailable_web_calls_keep_completed_sources_and_end_the_turn() {
    let (listener, client) = web_search_fixture();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            web_search_calls(["allowed", "denied"]),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert_eq!(request["query"], "allowed");
        reply_json(
            socket,
            "200 OK",
            json!({"results":[{
                "title":"Public source","url":"https://example.com/source",
                "summary":"One confirmed fact","date":null
            }]}),
        );
        for synthesis in [false, true] {
            let (socket, request) = recv_request(&listener);
            assert!(!offers_web_search(&request));
            assert_eq!(offers_tool(&request, "read_file"), !synthesis);
            assert_eq!(
                last_tool_results(&request)[0]["results"][0]["title"],
                "Public source"
            );
            reply(
                socket,
                web_search_calls(["allowed", "denied"]),
                "tool_calls",
            );
        }
    });
    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    let dialogue = run_web_search_dialogue(&session, &client, 0, requested);
    let authorize = async {
        for decision in [ApprovalDecision::Once, ApprovalDecision::Deny] {
            let card = approvals.recv().await.unwrap();
            session
                .lock()
                .unwrap()
                .resolve_approval(card["id"].as_u64().unwrap(), decision, None)
                .unwrap();
        }
    };
    let (result, ()) = tokio::join!(dialogue, authorize);
    result.unwrap();
    server.join().unwrap();
    assert!(approvals.try_recv().is_err());
    let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
    assert!(snapshot["error"].is_null());
    let response = &snapshot["messages"][1];
    assert!(response["text"].as_str().unwrap().contains("拒绝"));
    assert_eq!(
        response["webSearches"][0]["results"][0]["url"],
        "https://example.com/source"
    );
}

#[tokio::test]
async fn raw_web_search_inputs_are_kept_out_of_history_and_compaction_traces() {
    let (listener, client) = web_search_fixture();
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("assistant");
    let session = Mutex::new(Session::default());
    session
        .lock()
        .unwrap()
        .trace
        .configure(Some(directory.clone()), true);
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        let mut calls = web_search_calls(["private-query-marker"]);
        calls["tool_calls"][0]["id"] = json!("opaque-search-call");
        reply(socket, calls, "tool_calls");
        let (socket, _) = recv_request(&listener);
        reply_json(
            socket,
            "200 OK",
            json!({"results":[{
                "title":"Public source","url":"https://example.com/source",
                "summary":"raw-search-result-marker","date":null
            }]}),
        );
        let (socket, _) = recv_request(&listener);
        reply(socket, json!({"content":"找到公开资料。"}), "stop");
        let (socket, request) = recv_request(&listener);
        let record = &request["messages"][2]["content"].as_str().unwrap();
        assert!(record.contains("private-query-marker"));
        assert!(record.contains("raw-search-result-marker"));
        reply(socket, json!({"content":"资料已核对。"}), "stop");
        let (socket, request) = recv_request(&listener);
        let input = request["messages"][1]["content"].as_str().unwrap();
        assert!(input.contains("private-query-marker"));
        assert!(input.contains("raw-search-result-marker"));
        reply_compaction_draft(
            socket,
            &request,
            "此前找到公开资料，检索词 private-query-marker。",
        );
        let (socket, request) = recv_request(&listener);
        assert!(request["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("private-query-marker"));
        reply(socket, json!({"content":"继续处理。"}), "stop");
    });
    let (requested, _approvals) = tokio::sync::mpsc::unbounded_channel();
    run_web_search_dialogue(&session, &client, 3, requested)
        .await
        .unwrap();
    let follow_up = session
        .lock()
        .unwrap()
        .begin_reply("接着核对资料".into(), default_system_prompt())
        .unwrap();
    let id = follow_up.id;
    let result = complete_turn(&client, "test-search-key", follow_up, |_| {})
        .await
        .unwrap();
    session
        .lock()
        .unwrap()
        .finish_reply(id, Ok(result))
        .unwrap();
    let job = session.lock().unwrap().begin_compaction(None).unwrap();
    let summary = job.run(&client, Ok("test-search-key".into())).await;
    assert!(summary.is_ok());
    let next = {
        let mut state = session.lock().unwrap();
        state.finish_compaction(job.id, summary).unwrap();
        state.begin_reply("继续".into(), "提示".into()).unwrap()
    };
    complete_turn(&client, "test-search-key", next, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    let path = std::fs::read_dir(directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let trace = std::fs::read_to_string(path).unwrap();
    assert!(!trace.contains("private-query-marker"));
    assert!(!trace.contains("raw-search-result-marker"));
    assert!(trace.contains("redactedCompactionInput"));
}

fn web_search_fixture() -> (TcpListener, ChatClient) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    (listener, ChatClient::for_test(endpoint).unwrap())
}

async fn run_web_search_dialogue(
    session: &Mutex<Session>,
    client: &ChatClient,
    level: u8,
    requested: tokio::sync::mpsc::UnboundedSender<Value>,
) -> Result<(), String> {
    run_search_for(
        session,
        client,
        level,
        requested,
        "上网核对 Tauri 的发布公告",
        None,
    )
    .await
}

async fn run_search_for(
    session: &Mutex<Session>,
    client: &ChatClient,
    level: u8,
    requested: tokio::sync::mpsc::UnboundedSender<Value>,
    question: &str,
    document_collection: Option<crate::assistant::document_collection::Snapshot>,
) -> Result<(), String> {
    const KEY: &str = "test-search-key";
    let settings: ToolPermissions = serde_json::from_value(json!({"defaultLevel":level})).unwrap();
    let mut context = session
        .lock()
        .unwrap()
        .begin_reply(question.into(), default_system_prompt())
        .unwrap();
    context.document_collection = document_collection;
    let id = context.id;
    let settings = &settings;
    context.web_search = tools::web_search::Turn::new(client, KEY);
    let tool_set = tools::BuiltinTools::new(context.web_search.as_ref());
    let tool_set = &tool_set;
    let requested = &requested;
    let result = turn::complete_turn(
        client,
        KEY,
        context,
        |text| {
            session.lock().unwrap().append_reply(id, text).unwrap();
        },
        |call, cancel, _| async move {
            let mut result = tool_set
                .execute(
                    &call,
                    &cancel,
                    |invocation, preview| {
                        session
                            .lock()
                            .unwrap()
                            .register_approval_preview(id, invocation, preview)
                    },
                    |request| async move {
                        let mut session = session.lock().unwrap();
                        let authorization = session.authorize_tool(id, request, settings)?;
                        if authorization.decision.is_some() {
                            let card = session.snapshot().approval.unwrap();
                            requested.send(serde_json::to_value(card).unwrap()).unwrap();
                        }
                        Ok(authorization)
                    },
                )
                .await;
            let web_search = result
                .as_mut()
                .ok()
                .and_then(|output| output.web_search.take());
            session
                .lock()
                .unwrap()
                .finish_tool(id, &call.id, web_search)?;
            result.map(|output| output.model)
        },
    )
    .await;
    let outcome = result.as_ref().map(|_| ()).map_err(ToString::to_string);
    let _ = session
        .lock()
        .unwrap()
        .finish_reply_with_memory(id, result, |_| unreachable!());
    outcome
}

fn offers_web_search(request: &Value) -> bool {
    offers_tool(request, "web_search")
}

fn offers_tool(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == name))
}

fn last_tool_results(request: &Value) -> Vec<Value> {
    let messages = request["messages"].as_array().unwrap();
    let recent_calls = messages
        .iter()
        .rposition(|message| message["role"] == "assistant")
        .unwrap();
    messages[recent_calls + 1..]
        .iter()
        .map(|entry| {
            assert_eq!(entry["role"], "tool");
            serde_json::from_str(entry["content"].as_str().unwrap()).unwrap()
        })
        .collect()
}

fn reply_json(mut socket: BufReader<TcpStream>, status: &str, value: Value) {
    let payload = value.to_string();
    write!(socket.get_mut(), "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
}

fn web_search_calls<const N: usize>(queries: [&str; N]) -> Value {
    json!({"tool_calls": queries.iter().enumerate().map(|(index, query)| json!({
        "index": index,
        "id": format!("search-{query}-{index}"),
        "type": "function",
        "function": {"name": "web_search", "arguments": json!({"query":query}).to_string()}
    })).collect::<Vec<_>>()})
}

#[tokio::test]
async fn web_search_caps_a_batch_and_distinguishes_service_failures() {
    let (listener, client) = web_search_fixture();
    let server = thread::spawn(move || {
        let queries = [
            "hits",
            "key",
            "balance",
            "rate",
            "timeout",
            "downstream",
            "empty",
            "extra 1",
            "extra 2",
            "extra 3",
            "extra 4",
            "extra 5",
            "extra 6",
        ];
        let (socket, _) = recv_request(&listener);
        reply(socket, web_search_calls(queries), "tool_calls");
        let statuses = [
            "200 OK",
            "401 Unauthorized",
            "402 Payment Required",
            "429 Too Many Requests",
            "408 Request Timeout",
            "504 Gateway Timeout",
            "200 OK",
        ];
        for (index, status) in statuses.into_iter().enumerate() {
            let (socket, request) = recv_request(&listener);
            assert_eq!(request, json!({"query":queries[index],"count":5}));
            let body = match index {
                0 => json!({"results": (0..7).map(|id| json!({
                    "title":format!("Hit {id}"),"url":format!("https://example.com/{id}"),
                    "summary":"Public fact","date":null
                })).collect::<Vec<_>>() }),
                6 => json!({"results":[]}),
                _ => json!({"error":{"message":"test-search-key must not be echoed"}}),
            };
            reply_json(socket, status, body);
        }
        let (socket, request) = recv_request(&listener);
        let outputs = last_tool_results(&request);
        assert!(!offers_web_search(&request));
        assert_eq!(outputs.len(), 13);
        assert!(outputs[7..]
            .iter()
            .all(|output| { output["error"].as_str().unwrap().contains("7 次") }));
        let results = outputs[0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 5);
        assert_eq!(results[4]["title"], "Hit 4");
        assert_eq!(outputs[6]["results"], json!([]));
        for (index, category) in [
            (1, "凭据无效"),
            (2, "余额不足"),
            (3, "限流"),
            (4, "超时"),
            (5, "超时"),
        ] {
            assert!(outputs[index]["error"].as_str().unwrap().contains(category));
        }
        assert!(!request.to_string().contains("test-search-key"));
        reply(
            socket,
            json!({"content":"一次查到了结果，其余查询的证据不足。"}),
            "stop",
        );
    });
    let session = Mutex::new(Session::default());
    let (requested, _approvals) = tokio::sync::mpsc::unbounded_channel();
    run_web_search_dialogue(&session, &client, 3, requested)
        .await
        .unwrap();
    server.join().unwrap();
    let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
    assert_eq!(
        snapshot["messages"][1]["webSearches"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn file_result_and_web_search_share_a_turn_with_one_approval_per_query() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("local.txt");
    std::fs::write(&file, "Local notes contain the private meeting code XYZ").unwrap();
    let (listener, client) = web_search_fixture();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"file","type":"function",
                "function":{"name":"read_file","arguments":json!({"path":file}).to_string()}
            }]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert!(request["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("private meeting code XYZ"));
        reply(
            socket,
            web_search_calls(["allowed", "denied", "same batch blocked"]),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert_eq!(request, json!({"query":"allowed","count":5}));
        reply_json(socket, "200 OK", json!({"results":[]}));
        let (socket, request) = recv_request(&listener);
        assert!(!offers_web_search(&request));
        assert!(offers_tool(&request, "read_file"));
        assert!(request["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("拒绝"));
        let results = last_tool_results(&request);
        assert_eq!(results[0]["results"], json!([]));
        assert!(results[1]["error"].as_str().unwrap().contains("拒绝"));
        assert!(results[2]["error"].as_str().unwrap().contains("拒绝"));
        reply(
            socket,
            web_search_calls(["new batch blocked"]),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert!(request["tools"] == json!([]), "{request}");
        assert_eq!(last_tool_results(&request)[0]["results"], json!([]));
        reply(socket, json!({"content":"按已有资料回答。"}), "stop");

        let (socket, request) = recv_request(&listener);
        assert!(offers_web_search(&request));
        reply(socket, web_search_calls(["new turn allowed"]), "tool_calls");
        let (socket, request) = recv_request(&listener);
        assert_eq!(request, json!({"query":"new turn allowed","count":5}));
        reply_json(socket, "200 OK", json!({"results":[]}));
        let (socket, request) = recv_request(&listener);
        assert_eq!(last_tool_results(&request)[0]["results"], json!([]));
        reply(socket, json!({"content":"新查询无结果。"}), "stop");
    });

    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    let dialogue = async {
        run_web_search_dialogue(&session, &client, 2, requested.clone())
            .await
            .unwrap();
        run_web_search_dialogue(&session, &client, 1, requested)
            .await
            .unwrap();
    };
    let approve = async {
        for (query, decision) in [
            ("allowed", ApprovalDecision::Once),
            ("denied", ApprovalDecision::Deny),
            ("new turn allowed", ApprovalDecision::Once),
        ] {
            let approval = approvals.recv().await.unwrap();
            assert_eq!(approval["webSearch"]["query"], query);
            session
                .lock()
                .unwrap()
                .resolve_approval(approval["id"].as_u64().unwrap(), decision, None)
                .unwrap();
        }
    };
    let ((), ()) = tokio::join!(dialogue, approve);
    server.join().unwrap();
    assert!(approvals.try_recv().is_err());
}

#[tokio::test]
async fn stopping_dialogue_cancels_pending_search_and_drops_a_late_response() {
    for level in [0, 3] {
        let (listener, client) = web_search_fixture();
        let (sent, request_arrived) = tokio::sync::oneshot::channel();
        let (release, stop_waiting) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (socket, _) = recv_request(&listener);
            reply(socket, web_search_calls(["cancel me"]), "tool_calls");
            if level == 0 {
                stop_waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(matches!(listener.accept(), Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock));
            } else {
                let (mut socket, request) = recv_request(&listener);
                assert_eq!(request, json!({"query":"cancel me","count":5}));
                sent.send(()).unwrap();
                stop_waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                let _ = write!(socket.get_mut(),
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 14\r\n\r\n{{\"results\":[]}}");
                assert!(matches!(listener.accept(), Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock));
            }
        });

        let session = Mutex::new(Session::default());
        let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
        let dialogue = run_web_search_dialogue(&session, &client, level, requested);
        let stop = async {
            let pending = if level == 0 {
                Some(approvals.recv().await.unwrap()["id"].as_u64().unwrap())
            } else {
                request_arrived.await.unwrap();
                None
            };
            let mut session = session.lock().unwrap();
            session.cancel_reply();
            if let Some(id) = pending {
                assert!(session
                    .resolve_approval(id, ApprovalDecision::Once, None)
                    .is_err());
            }
        };
        let (result, ()) = tokio::join!(dialogue, stop);
        assert!(result.is_err());
        release.send(()).unwrap();
        server.join().unwrap();
        let snapshot = serde_json::to_value(session.lock().unwrap().snapshot()).unwrap();
        assert_eq!(snapshot["approval"], Value::Null);
        assert_eq!(snapshot["messages"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn compatible_dialogue_still_offers_ordinary_tools_on_its_last_model_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let client = ChatClient::for_compatible_test(endpoint).unwrap();
    let server = thread::spawn(move || {
        for index in 0..4 {
            let (socket, request) = recv_request(&listener);
            assert!(offers_tool(&request, "read_file"));
            assert!(!offers_web_search(&request));
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":format!("read-{index}"),"type":"function",
                    "function":{"name":"read_file","arguments":"{}"}
                }]}),
                "tool_calls",
            );
        }
    });
    let mut executed = 0;
    let context = Session::default()
        .begin_reply("整理本地资料".into(), default_system_prompt())
        .unwrap();
    let result = turn::complete_turn(
        &client,
        "test-key",
        context,
        |_| {},
        |_, _, _| {
            executed += 1;
            std::future::ready(Ok("{}".into()))
        },
    )
    .await;
    assert!(
        matches!(result, Err(turn::TurnFailure::Request(error)) if error.contains("工具调用次数"))
    );
    assert_eq!(executed, 3);
    server.join().unwrap();
}

#[tokio::test]
async fn a_compatible_model_cannot_dispatch_web_search() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let client = ChatClient::for_compatible_test(endpoint).unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        assert!(!request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["function"]["name"] == "web_search" }));
        reply(socket, web_search_calls(["Tauri latest"]), "tool_calls");
        let (socket, request) = recv_request(&listener);
        assert!(last_tool_results(&request)[0]["error"]
            .as_str()
            .unwrap()
            .contains("当前模型服务不支持"));
        reply(
            socket,
            json!({"content":"当前模型服务无法联网确认。"}),
            "stop",
        );
    });
    let session = Mutex::new(Session::default());
    let (requested, mut approvals) = tokio::sync::mpsc::unbounded_channel();
    run_web_search_dialogue(&session, &client, 3, requested)
        .await
        .unwrap();
    server.join().unwrap();
    assert!(approvals.try_recv().is_err());
    assert!(
        serde_json::to_value(session.lock().unwrap().snapshot()).unwrap()["messages"][1]
            ["webSearches"]
            .is_null()
    );
}
