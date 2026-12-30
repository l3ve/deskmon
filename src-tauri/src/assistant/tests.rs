use super::*;
use crate::{
    assistant::{permissions, preferences::default_system_prompt, tools, turn},
    model::{ChatClient, ToolCall},
};
use serde_json::Value;
use std::sync::Mutex;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};
use tools::CANCELLED;

#[tokio::test]
async fn compaction_viewer_follows_original_ranges_and_only_committed_results() {
    use crate::assistant::compaction::viewer::Source;

    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let id = session.scope_id();
    let now = persistence::now();
    let source = Source::Current { id };
    add_completed_turn(&mut session, "重复🙂。重复🙂。", &"甲".repeat(480));
    add_completed_turn(&mut session, "另一轮的原话。", &"乙".repeat(480));
    let job = session.begin_compaction(None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let sources = input["sources"].as_array().unwrap();
        let first = &sources[0];
        let second = &sources[1];
        assert_eq!(first["position"]["text"], "重复🙂。");
        assert_eq!(second["position"]["text"], "重复🙂。");
        let rest: Vec<_> = sources.iter().skip(1).map(|source| &source["id"]).collect();
        reply(
            socket,
            json!({"content":json!({"fragments":[
            {"sourceIds":[first["id"]],"summary":"第一次出现"},
            {"sourceIds":rest,"summary":"其余历史"}
        ]}).to_string()}),
            "stop",
        );
        let (socket, request) = recv_request(&listener);
        let summaries = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["content"].as_str())
            .find_map(|text| text.strip_prefix("已压缩的对话片段摘要：\n"))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(summaries).unwrap(),
            json!([
                {"fragmentId":1,"summary":"第一次出现"}, {"fragmentId":2,"summary":"其余历史"}
            ])
        );
        reply(socket, json!({"content":"仍未压缩"}), "stop");
    });
    let summary = job.run(&client, Ok("test-key".into())).await;
    assert!(summary.is_ok(), "{:?}", summary.as_ref().err());
    session.finish_compaction(job.id, summary).unwrap();

    let view = serde_json::to_value(session.compaction_view(source, now).unwrap()).unwrap();
    assert_eq!(view["result"]["id"], job.id);
    assert_eq!(
        view["result"]["summaries"],
        json!([
            {"fragmentId":1,"summary":"第一次出现"}, {"fragmentId":2,"summary":"其余历史"}
        ])
    );
    assert_eq!(
        view["result"]["messages"][0]["ranges"],
        json!([
            {"fragmentId":1,"byteOffset":0,"text":"重复🙂。"},
            {"fragmentId":2,"byteOffset":13,"text":"重复🙂。"}
        ])
    );
    assert_eq!(view["result"]["messages"][2]["turn"], 2);
    let followup = session
        .begin_reply("压缩后新增的正文".into(), "提示".into())
        .unwrap();
    let followup_id = followup.id;
    let finished = complete_turn(&client, "test-key", followup, |_| {})
        .await
        .unwrap();
    session.finish_reply(followup_id, Ok(finished)).unwrap();
    server.join().unwrap();
    let retry = session.begin_compaction(None).unwrap();
    let during = serde_json::to_value(session.compaction_view(source, now).unwrap()).unwrap();
    assert_eq!(during["result"], view["result"]);
    session
        .finish_compaction(retry.id, Err("模拟失败".into()))
        .unwrap();
    let after = serde_json::to_value(session.compaction_view(source, now).unwrap()).unwrap();
    assert_eq!(after["result"], view["result"]);
}

#[test]
fn reopening_a_conversation_recovers_the_draft_and_marks_a_reply_interrupted() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conversations");
    let mut session = Session::open(true, &path).unwrap();
    session.set_presentation(Presentation::Full, None);
    let draft = vec![DraftPart::Text {
        text: "续写草稿".into(),
    }];
    let reply = session
        .update(|session| session.begin_reply("一个问题".into(), "提示".into()))
        .unwrap()
        .0;
    session
        .update(|session| session.append_reply(reply.id, "回答的前半段"))
        .unwrap();
    let completed = ToolCall {
        id: "completed".into(),
        name: "read_file".into(),
        arguments: "{}".into(),
    };
    let pending = ToolCall {
        id: "pending".into(),
        name: "edit_file".into(),
        arguments: "{}".into(),
    };
    session
        .update(|session| session.record_tool_start(reply.id, &completed))
        .unwrap();
    session
        .update(|session| {
            session.record_tool_end(reply.id, &completed.id, &Ok("之前读取的内容".into()))
        })
        .unwrap();
    session
        .update(|session| session.record_tool_start(reply.id, &pending))
        .unwrap();
    session
        .save_draft(
            Presentation::Full,
            session.scope_id(),
            session.presentation_revision(),
            0,
            draft,
            DraftSelection::default(),
        )
        .unwrap();
    drop(session);

    let reopened = Session::open(false, &path).unwrap();
    let snapshot = serde_json::to_value(reopened.snapshot()).unwrap();
    assert_eq!(snapshot["draft"]["parts"][0]["text"], "续写草稿");
    assert_eq!(snapshot["messages"][0]["text"], "一个问题");
    assert_eq!(snapshot["messages"][1]["text"], "回答的前半段");
    assert_eq!(
        snapshot["messages"][2]["text"],
        "回复已中断。\nread_file 已完成\nedit_file 结果未确认"
    );
    assert!(reopened.history_messages().any(|message| matches!(message, ChatMessage::ToolHistory { content, .. } if content.contains("之前读取的内容"))));
    assert_eq!(snapshot["replyRunning"], false);
    assert_eq!(snapshot["documentCollectionEnabled"], true);
}

#[test]
fn compaction_viewer_reads_saved_tool_details_for_the_selected_source_and_result() {
    use crate::assistant::compaction::viewer::{Source, ToolPosition};

    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let id = session.scope_id();
    let now = persistence::now();
    let short = "已确认退款规则";
    let long = format!("{}\n完毕🙂", "合成规则".repeat(800));
    let reply = session
        .begin_reply("请核对规则".into(), "提示".into())
        .unwrap();
    session
        .finish_reply(
            reply.id,
            Ok(TurnResult {
                messages: vec![
                    ChatMessage::User("请核对规则".into()),
                    ChatMessage::AssistantToolCalls {
                        content: String::new(),
                        calls: vec![
                            ToolCall {
                                id: "short".into(),
                                name: "read_file".into(),
                                arguments: "{\"path\":\"short.txt\"}".into(),
                            },
                            ToolCall {
                                id: "long".into(),
                                name: "read_file".into(),
                                arguments: "{\"path\":\"long.txt\"}".into(),
                            },
                        ],
                    },
                    ChatMessage::ToolResult {
                        call_id: "short".into(),
                        content: short.into(),
                        failed: false,
                    },
                    ChatMessage::ToolResult {
                        call_id: "long".into(),
                        content: long.clone(),
                        failed: false,
                    },
                    ChatMessage::Assistant("规则已核对。".into()),
                ],
                total_tokens: None,
                used_skills: vec![],
                skill_revisions: Default::default(),
                tool_observations: Vec::new(),
                document_citations: None,
                document_coverage: None,
                has_attachment_reference: false,
                memory: None,
                explicit_memory: false,
            }),
        )
        .unwrap();
    let job = session.begin_compaction(None).unwrap();
    session
        .finish_compaction(job.id, Ok(job.fixture_summary("已核对规则")))
        .unwrap();
    let summary = session
        .compaction_view(Source::Current { id }, now)
        .unwrap()
        .unwrap();
    let view = serde_json::to_value(summary).unwrap();
    assert_eq!(view["result"]["messages"][1]["name"], "read_file");
    assert_eq!(view["result"]["messages"][2]["kind"], "tool");
    assert!(!view.to_string().contains(short));
    let inline = ToolPosition {
        result_id: job.id,
        turn: 1,
        message: 2,
    };
    let archived = ToolPosition {
        result_id: job.id,
        turn: 1,
        message: 3,
    };
    let details = serde_json::to_value(
        session
            .compaction_view_tool(Source::Current { id }, inline, now)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(details["result"], short);
    assert_eq!(details["arguments"], "{\"path\":\"short.txt\"}");
    let details = serde_json::to_value(
        session
            .compaction_view_tool(Source::Current { id }, archived, now)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(details["result"], long);

    session.start_new_chat(false, now).unwrap();
    let archive = Source::Archive { id };
    assert!(session
        .compaction_view(Source::Current { id }, now)
        .unwrap()
        .is_none());
    let pending = serde_json::to_value(session.compaction_view(archive, now).unwrap()).unwrap();
    assert_eq!(pending["result"], view["result"]);
    assert_eq!(pending["notice"], "归档正在压缩…");
    let (_, archive_job) = session.next_archive_job(now).unwrap().unwrap();
    let archive_job = archive_job.unwrap();
    session
        .finish_archive_job(
            id,
            now,
            Ok(archive_job
                .prepare_archive("退款规则".into(), archive_job.fixture_summary("归档规则"))),
        )
        .unwrap();
    assert!(session
        .compaction_view_tool(archive, archived, now)
        .is_err());
    let position = ToolPosition {
        result_id: archive_job.id,
        ..archived
    };
    drop(session);
    let session = Session::open(false, directory.path()).unwrap();
    let details = serde_json::to_value(
        session
            .compaction_view_tool(archive, position, now)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(details["arguments"], "{\"path\":\"long.txt\"}");
    assert_eq!(details["result"], long);
    let expiry = serde_json::to_value(session.compaction_view(archive, now).unwrap()).unwrap()
        ["expiresAt"]
        .as_i64()
        .unwrap();
    assert!(session.compaction_view(archive, expiry).unwrap().is_none());
    assert!(session
        .compaction_view_tool(archive, position, expiry)
        .is_err());
    session.delete_archive(id).unwrap();
    assert!(session.compaction_view(archive, now).unwrap().is_none());
}

#[test]
fn only_ended_conversations_expire_three_calendar_months_after_switching() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let end = chrono::DateTime::parse_from_rfc3339("2026-01-31T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    let expiry = chrono::DateTime::parse_from_rfc3339("2026-04-30T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    add_completed_turn(&mut session, "以前的问题", "以前的回答");
    assert!(session.archive_entries(expiry).unwrap().is_empty());
    session.start_new_chat(false, end).unwrap();
    let archives = serde_json::to_value(session.archive_entries(expiry - 1).unwrap()).unwrap();
    assert_eq!(archives[0]["endedAt"], end);
    assert!(session.archive_entries(expiry).unwrap().is_empty());
    assert!(session.snapshot().messages.is_empty());
}

#[test]
fn upgrading_legacy_conversations_clears_the_current_chat_and_archives_once() {
    let directory = tempfile::tempdir().unwrap();
    let mut legacy = Session::open(false, directory.path()).unwrap();
    let now = persistence::now();
    add_completed_turn(&mut legacy, "旧归档", "已结束");
    let old_archive = legacy.scope_id();
    legacy.start_new_chat(false, now).unwrap();
    add_completed_turn(&mut legacy, "旧聊天", "仍打开");
    let old_current = legacy.scope_id();
    legacy.checkpoint();
    drop(legacy);
    let fixture =
        rusqlite::Connection::open(directory.path().join("conversations.sqlite3")).unwrap();
    fixture
        .execute_batch("DROP TABLE archive_compaction;")
        .unwrap();
    fixture.pragma_update(None, "user_version", 1).unwrap();
    for id in [old_archive, old_current] {
        fixture
            .execute("INSERT INTO screenshot VALUES (?1, 1, x'01')", [id as i64])
            .unwrap();
        fixture
            .execute("INSERT INTO tool_record VALUES (?1, 0, x'01')", [id as i64])
            .unwrap();
    }
    drop(fixture);

    let mut upgraded = Session::open(false, directory.path()).unwrap();
    assert!(upgraded.snapshot().messages.is_empty());
    assert!(upgraded.archive_entries(now).unwrap().is_empty());
    let store = Store::open(directory.path()).unwrap();
    for id in [old_archive, old_current] {
        assert!(store.screenshot(id, 1).is_err());
        assert!(store.tool_records(id).unwrap().is_empty());
    }
    add_completed_turn(&mut upgraded, "新聊天", "升级后保存");
    upgraded.checkpoint();
    drop(upgraded);

    let reopened = Session::open(false, directory.path()).unwrap();
    assert_eq!(reopened.snapshot().messages[0].text, "新聊天");
}

#[tokio::test]
async fn a_short_archived_conversation_resumes_preparation_and_gets_a_topic() {
    let directory = tempfile::tempdir().unwrap();
    let now = persistence::now();
    let mut session = Session::open(false, directory.path()).unwrap();
    add_completed_turn(&mut session, "退款？", "可以。");
    session.start_new_chat(false, now).unwrap();
    assert!(session.snapshot().messages.is_empty());
    let entries = serde_json::to_value(session.archive_entries(now).unwrap()).unwrap();
    assert_eq!(entries[0]["status"], "pending");
    drop(session);

    let session = Session::open(false, directory.path()).unwrap();
    let (id, job) = session.next_archive_job(now).unwrap().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        assert!(request.to_string().contains("退款？"));
        reply_compaction_draft(socket, &request, "已确认可以申请退款。");
        let (socket, request) = recv_request(&listener);
        assert!(request.to_string().contains("已确认可以申请退款。"));
        reply(
            socket,
            json!({"content":"{\"title\":\"退款方案\"}"}),
            "stop",
        );
    });
    let result = job
        .unwrap()
        .run_archive(&client, Ok("test-key".into()))
        .await;
    session.finish_archive_job(id, now, result).unwrap();
    server.join().unwrap();
    let entries = serde_json::to_value(session.archive_entries(now).unwrap()).unwrap();
    assert_eq!(entries[0]["title"], "退款方案");
    assert_eq!(entries[0]["status"], "ready");
    assert!(session.next_archive_job(now).unwrap().is_none());
    assert!(session.snapshot().messages.is_empty());
}

#[tokio::test]
async fn a_sent_archive_reference_reaches_follow_up_requests_until_the_source_is_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let now = persistence::now();
    add_completed_turn(&mut session, "PRIVATE_ORIGINAL", "已确定方案。");
    session.start_new_chat(false, now).unwrap();
    let (id, job) = session.next_archive_job(now).unwrap().unwrap();
    let job = job.unwrap();
    session
        .finish_archive_job(
            id,
            now,
            Ok(job.prepare_archive("旧方案".into(), job.fixture_summary("ARCHIVE_SUMMARY"))),
        )
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        for expected in [true, true, false] {
            let (socket, request) = recv_request(&listener);
            let payload = request.to_string();
            assert_eq!(
                payload.matches("ARCHIVE_SUMMARY").count(),
                usize::from(expected)
            );
            assert!(!payload.contains("PRIVATE_ORIGINAL"));
            reply(socket, json!({"content":"收到"}), "stop");
        }
    });
    let turn = session
        .begin_reply_with_draft(
            "继续".into(),
            "提示".into(),
            vec![DraftPart::Archive { id }, DraftPart::Archive { id }],
        )
        .unwrap();
    let turn_id = turn.id;
    session
        .finish_reply(
            turn_id,
            complete_turn(&client, "key", turn, |_| {})
                .await
                .map_err(|error| error.to_string()),
        )
        .unwrap();
    session.checkpoint();
    drop(session);

    let mut session = Session::open(false, directory.path()).unwrap();
    let follow_up = session
        .begin_reply("展开第二步".into(), "提示".into())
        .unwrap();
    let turn_id = follow_up.id;
    session
        .finish_reply(
            turn_id,
            complete_turn(&client, "key", follow_up, |_| {})
                .await
                .map_err(|error| error.to_string()),
        )
        .unwrap();
    session.delete_archive(id).unwrap();
    let after_delete = session
        .begin_reply("继续第三步".into(), "提示".into())
        .unwrap();
    complete_turn(&client, "key", after_delete, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    assert!(session
        .snapshot()
        .messages
        .iter()
        .any(|message| message.text == "继续"));
}

#[tokio::test]
async fn ending_the_conversation_during_its_first_reply_preserves_the_sent_turn_for_archiving() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let pending = session
        .begin_reply("正在处理的约定".into(), "提示".into())
        .unwrap();
    session.append_reply(pending.id, "已经收到请求。").unwrap();
    let now = persistence::now();
    session.start_new_chat(false, now).unwrap();
    let (_, job) = session.next_archive_job(now).unwrap().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let payload = request.to_string();
        assert!(payload.contains("正在处理的约定"));
        assert!(payload.contains("已经收到请求。"));
        reply_compaction_draft(socket, &request, "约定尚在处理。");
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"content":"{\"title\":\"待处理约定\"}"}),
            "stop",
        );
    });
    job.unwrap()
        .run_archive(&client, Ok("test-key".into()))
        .await
        .unwrap();
    server.join().unwrap();
    assert!(session.snapshot().messages.is_empty());
}

#[tokio::test]
async fn removing_an_archive_stops_model_continuation_even_during_the_same_turn() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let now = persistence::now();
    add_completed_turn(&mut session, "需要引用的对话", "原答复");
    session.start_new_chat(false, now).unwrap();
    let (id, job) = session.next_archive_job(now).unwrap().unwrap();
    let job = job.unwrap();
    session
        .finish_archive_job(
            id,
            now,
            Ok(job.prepare_archive("旧对话".into(), job.fixture_summary("REMOVABLE_SUMMARY"))),
        )
        .unwrap();
    let mut context = session
        .begin_reply_with_draft(
            "继续处理".into(),
            "提示".into(),
            vec![DraftPart::Archive { id }],
        )
        .unwrap();
    let session = Arc::new(Mutex::new(session));
    let validator_session = Arc::clone(&session);
    context
        .archive_context
        .as_mut()
        .unwrap()
        .set_validator(move |ids| {
            validator_session
                .lock()
                .unwrap()
                .require_archive_sources(ids, now)
        });

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        assert!(request.to_string().contains("REMOVABLE_SUMMARY"));
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"tool","type":"function","function":{"name":"read_dir","arguments":"{\"path\":\"/tmp\"}"}}]}),
            "tool_calls",
        );
    });
    let result = turn::complete_turn(
        &client,
        "key",
        context,
        |_| {},
        |_, _, _| {
            let result = session.lock().unwrap().remove_archive_reference(id);
            async move { result.map(|()| "[]".into()) }
        },
    )
    .await;
    assert!(
        matches!(result, Err(TurnFailure::Request(error)) if error == super::super::archive::UNAVAILABLE)
    );
    server.join().unwrap();
}

#[test]
fn an_archive_failure_waits_for_retry_and_a_deleted_archive_cannot_be_published() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let now = persistence::now();
    add_completed_turn(&mut session, "归档请求", "答复");
    session.start_new_chat(false, now).unwrap();
    let (id, _) = session.next_archive_job(now).unwrap().unwrap();
    assert!(session
        .finish_archive_job(id, now, Err("模拟模型失败".into()))
        .unwrap());
    drop(session);

    let session = Session::open(false, directory.path()).unwrap();
    let entries = serde_json::to_value(session.archive_entries(now).unwrap()).unwrap();
    assert_eq!(entries[0]["status"], "failed");
    assert_eq!(entries[0]["error"], "模拟模型失败");
    assert!(session.next_archive_job(now).unwrap().is_none());
    session.retry_archive(id, now).unwrap();
    let (retried, job) = session.next_archive_job(now).unwrap().unwrap();
    let job = job.unwrap();
    assert_eq!(retried, id);
    session.delete_archive(id).unwrap();
    assert!(!session
        .finish_archive_job(
            id,
            now,
            Ok(job.prepare_archive("晚到的归档".into(), job.fixture_summary("迟到摘要")))
        )
        .unwrap());
    assert!(session.archive_entries(now).unwrap().is_empty());
}

#[tokio::test]
async fn archive_readback_distinguishes_equal_fragment_ids_and_respects_scoped_approval() {
    let directory = tempfile::tempdir().unwrap();
    let mut state = Session::open(false, directory.path()).unwrap();
    let now = persistence::now();
    let mut ids = Vec::new();
    for original in ["SOURCE_ONE_ORIGINAL", "SOURCE_TWO_ORIGINAL"] {
        add_completed_turn(&mut state, original, "归档历史");
        state.start_new_chat(false, now).unwrap();
        let (id, job) = state.next_archive_job(now).unwrap().unwrap();
        let job = job.unwrap();
        state
            .finish_archive_job(
                id,
                now,
                Ok(job.prepare_archive("同名归档".into(), job.fixture_summary("可引用摘要"))),
            )
            .unwrap();
        ids.push(id);
    }
    let [first, second] = ids[..] else {
        unreachable!()
    };
    state.set_presentation(Presentation::Full, None);
    let turn = state
        .begin_reply_with_draft(
            "请核对原话".into(),
            "提示".into(),
            vec![
                DraftPart::Archive { id: first },
                DraftPart::Archive { id: second },
            ],
        )
        .unwrap();
    let turn_id = turn.id;
    let state = Mutex::new(state);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let payload = request.to_string();
        assert!(!payload.contains("SOURCE_ONE_ORIGINAL"));
        assert!(!payload.contains("SOURCE_TWO_ORIGINAL"));
        let calls = [first, second].into_iter().enumerate().map(|(index, id)| json!({
            "index":index, "id":format!("scope-{index}"), "type":"function", "function":{
                "name":"read_content_fragment", "arguments":json!({"archiveId":id,"fragmentId":1}).to_string()
            }
        })).collect::<Vec<_>>();
        reply(socket, json!({"tool_calls":calls}), "tool_calls");
        let (socket, request) = recv_request(&listener);
        let payload = request.to_string();
        assert!(payload.contains("SOURCE_ONE_ORIGINAL"));
        assert!(!payload.contains("SOURCE_TWO_ORIGINAL"));
        assert!(payload.contains("用户拒绝"));
        reply(socket, json!({"content":"已核对。"}), "stop");
    });
    turn::complete_turn(
        &client,
        "key",
        turn,
        |_| {},
        |call, _, room| {
            let state = &state;
            async move {
                let source = super::super::archive::Lookup::parse(&call)?.unwrap();
                let (authorization, reader) = {
                    let mut state = state.lock().unwrap();
                    let reader = state.read_archive(source.id, now)?;
                    let access = source.access(&reader)?.unwrap();
                    let authorization = state.authorize_tool(
                        turn_id,
                        PermissionRequest {
                            invocation_id: call.id,
                            tool_name: call.name,
                            requirement: permissions::PermissionRequirement::ConversationArchive(
                                access.key,
                            ),
                        },
                        &ToolPermissions::default(),
                    )?;
                    let card = state.snapshot().approval.unwrap();
                    let revision = state.presentation_revision();
                    let decision = if source.id == first {
                        ApprovalDecision::Once
                    } else {
                        ApprovalDecision::Deny
                    };
                    state.resolve_approval_from(
                        Presentation::Full,
                        revision,
                        card.id,
                        decision,
                        None,
                    )?;
                    (authorization, reader)
                };
                if !authorization.decision.unwrap().await.unwrap() {
                    return Err("用户拒绝".into());
                }
                state
                    .lock()
                    .unwrap()
                    .require_archive_source(source.id, now)?;
                reader.execute(source.call, room)
            }
        },
    )
    .await
    .unwrap();
    server.join().unwrap();
}

#[test]
fn failed_archive_checkpoint_keeps_the_original_model_history() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    add_completed_turn(&mut session, "用户约定的原文", "确认原约定");
    session.checkpoint();
    let failure =
        rusqlite::Connection::open(directory.path().join("conversations.sqlite3")).unwrap();
    failure.execute_batch("CREATE TRIGGER reject_save BEFORE UPDATE ON conversation BEGIN SELECT RAISE(ABORT, 'fixture checkpoint failure'); END;").unwrap();
    let job = session.begin_compaction(None).unwrap();
    session
        .finish_compaction(job.id, Ok(job.fixture_summary("摘要")))
        .unwrap();
    assert!(session.snapshot().error.is_some());
    assert_eq!(
        session.history_messages().next(),
        Some(&ChatMessage::User("用户约定的原文".into()))
    );
    drop(session);
    let restored = Session::open(false, directory.path()).unwrap();
    assert_eq!(
        restored.history_messages().next(),
        Some(&ChatMessage::User("用户约定的原文".into()))
    );
}

#[tokio::test]
async fn archive_originals_reach_the_model_only_after_the_user_approves() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    let long_reply = "原".repeat(9_300);
    add_completed_turn(&mut session, "ARCHIVED-ORIGINAL", &long_reply);
    let job = session.begin_compaction(None).unwrap();
    session
        .finish_compaction(job.id, Ok(job.fixture_summary("任务摘要")))
        .unwrap();
    drop(session);
    let mut session = Session::open(false, directory.path()).unwrap();
    session.set_presentation(Presentation::Full, None);
    let session = Mutex::new(session);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        for allowed in [false, true] {
            let (socket, request) = recv_request(&listener);
            assert!(!request.to_string().contains("ARCHIVED-ORIGINAL"));
            assert!(request.to_string().contains("read_content_fragment"));
            reply(
                socket,
                json!({"tool_calls":[{"index":0,"id":"lookup", "type":"function", "function":{"name":"read_content_fragment","arguments":"{\"fragmentId\":1}"}}]}),
                "tool_calls",
            );
            let mut original = String::new();
            for page in 1..=20 {
                let (socket, request) = recv_request(&listener);
                let results = reminder_results(&request);
                let result = results.last().unwrap();
                if !allowed {
                    assert!(result["error"].is_string());
                    assert!(!request.to_string().contains("ARCHIVED-ORIGINAL"));
                    reply(socket, json!({"content":"尊重拒绝。"}), "stop");
                    break;
                }
                original.push_str(result["content"].as_str().unwrap());
                if let Some(cursor) = result["nextCursor"].as_str() {
                    assert!(request["tools"]
                        .to_string()
                        .contains("read_content_fragment"));
                    let arguments = json!({"fragmentId":1,"cursor":cursor}).to_string();
                    reply(
                        socket,
                        json!({"tool_calls":[{"index":0,"id":format!("lookup-{page}"),"type":"function","function":{"name":"read_content_fragment","arguments":arguments}}]}),
                        "tool_calls",
                    );
                } else {
                    assert!(page > 8);
                    let raw: Vec<Value> = original
                        .lines()
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect();
                    assert_eq!(raw[0]["text"], "ARCHIVED-ORIGINAL");
                    assert_eq!(raw[0]["turn"], 1);
                    assert_eq!(raw[0]["message"], 1);
                    assert_eq!(raw[1]["message"], 2);
                    let joined: String = raw[1..]
                        .iter()
                        .map(|part| part["text"].as_str().unwrap())
                        .collect();
                    assert_eq!(joined, long_reply);
                    reply(socket, json!({"content":"已完成。"}), "stop");
                    break;
                }
            }
        }
    });
    for allowed in [false, true] {
        let context = session
            .lock()
            .unwrap()
            .begin_reply("核对约定".into(), "提示".into())
            .unwrap();
        let turn = context.id;
        let result = turn::complete_turn(
            &client,
            "sk-test",
            context,
            |_| {},
            |call, _, _| {
                let decision = {
                    let mut session = session.lock().unwrap();
                    let scope = session.archive_lookup_access(&call).unwrap().unwrap();
                    if scope.continuing {
                        assert!(allowed);
                        None
                    } else {
                        let mut policy = ToolPermissions::default();
                        policy.default_level = permissions::PermissionLevel::Full;
                        let authorization = session
                            .authorize_tool(
                                turn,
                                PermissionRequest {
                                    invocation_id: call.id,
                                    tool_name: call.name,
                                    requirement:
                                        permissions::PermissionRequirement::ConversationArchive(
                                            scope.key,
                                        ),
                                },
                                &policy,
                            )
                            .unwrap();
                        let card = session.snapshot().approval.unwrap();
                        let revision = session.presentation_revision();
                        let decision = if allowed {
                            ApprovalDecision::Once
                        } else {
                            ApprovalDecision::Deny
                        };
                        session
                            .resolve_approval_from(
                                Presentation::Full,
                                revision,
                                card.id,
                                decision,
                                None,
                            )
                            .unwrap();
                        authorization.decision
                    }
                };
                async move {
                    if let Some(decision) = decision {
                        if !decision.await.unwrap() {
                            return Err("用户拒绝了这次归档回读".into());
                        }
                    }
                    {
                        Ok(String::new())
                    }
                }
            },
        )
        .await
        .unwrap();
        session
            .lock()
            .unwrap()
            .finish_reply(turn, Ok(result))
            .unwrap();
    }
    server.join().unwrap();
}

fn screenshot_png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(16, 16)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn a_screenshot_draft_survives_restart_and_deleting_the_archive_leaves_the_source_file() {
    let data = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let source = files.path().join("source.txt");
    std::fs::write(&source, "源文件").unwrap();
    let png = screenshot_png();
    let mut session = Session::open(false, data.path()).unwrap();
    session
        .update(|session| {
            session.attachments.add(vec![source.clone()], true);
            let screenshot = ScreenshotAttachment::prepare(files.path(), &png, true)?;
            session.open_screenshot_draft(session.scope_id(), screenshot, || Ok(()))
        })
        .unwrap();
    drop(session);

    let mut session = Session::open(false, data.path()).unwrap();
    let snapshot = serde_json::to_value(session.snapshot()).unwrap();
    let id = snapshot["draft"]["parts"][0]["id"].as_u64().unwrap();
    let (_, path) = session
        .attachments
        .screenshot_files()
        .find(|(asset, _)| *asset == id)
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), png);
    add_completed_turn(&mut session, "关于这张截图的问题", "回答");
    let now = persistence::now();
    session.start_new_chat(false, now).unwrap();
    let archive = serde_json::to_value(session.archive_entries(now).unwrap()).unwrap();
    session
        .delete_archive(archive[0]["id"].as_u64().unwrap())
        .unwrap();
    assert!(session.archive_entries(now).unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(source).unwrap(), "源文件");
}

#[test]
fn screenshot_handoff_appends_to_the_existing_pet_draft_and_preserves_it_on_failure() {
    use super::super::attachments::ScreenshotAttachment;

    let cache = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let note = files.path().join("notes.txt");
    std::fs::write(&note, "先看这份说明").unwrap();
    let png = screenshot_png();
    let mut session = Session::default();
    session.set_presentation(Presentation::Pet, None);
    let epoch = session.presentation_revision();
    let note = session.attachments.add(vec![note], true).attachments[0].id;
    let original = vec![
        DraftPart::Text {
            text: "请看🎨".into(),
        },
        DraftPart::Attachment { id: note },
        DraftPart::Skill {
            id: "test-skill".into(),
        },
    ];
    session
        .save_draft(
            Presentation::Pet,
            0,
            epoch,
            0,
            original.clone(),
            DraftSelection { start: 1, end: 1 },
        )
        .unwrap();
    let prepared = ScreenshotAttachment::prepare(cache.path(), &png, true).unwrap();
    assert!(session
        .open_screenshot_draft(0, prepared, || Err("无法打开窗口".into()))
        .is_err());
    assert!(session.draft.parts == original);
    assert_eq!(session.draft.selection, DraftSelection { start: 1, end: 1 });
    assert_eq!(session.presentation(), Presentation::Pet);
    assert_eq!(cache.path().read_dir().unwrap().count(), 0);
    assert_eq!(
        ScreenshotAttachment::prepare(cache.path(), &png, false)
            .err()
            .as_deref(),
        Some("当前对话模型不支持图片")
    );

    let prepared = ScreenshotAttachment::prepare(cache.path(), &png, true).unwrap();
    session
        .open_screenshot_draft(0, prepared, || Ok(()))
        .unwrap();
    let id = session.attachments.all()[1].id;
    assert_eq!(session.presentation(), Presentation::Full);
    assert!(matches!(session.target.unwrap().kind, TargetKind::Editor));
    assert!(session.draft.parts == [original, vec![DraftPart::Attachment { id }]].concat());
    assert_eq!(session.draft.selection, DraftSelection { start: 7, end: 7 });
    assert_eq!(cache.path().read_dir().unwrap().count(), 1);
    assert!(session.messages.is_empty());

    let epoch = session.presentation_revision();
    let parts = vec![DraftPart::Attachment { id }, DraftPart::Attachment { id }];
    session
        .save_draft(
            Presentation::Full,
            0,
            epoch,
            session.draft.revision,
            parts,
            DraftSelection::default(),
        )
        .unwrap();
    session
        .save_draft(
            Presentation::Full,
            0,
            epoch,
            session.draft.revision,
            vec![DraftPart::Attachment { id }],
            DraftSelection::default(),
        )
        .unwrap();
    assert_eq!(cache.path().read_dir().unwrap().count(), 1);
    session
        .save_draft(
            Presentation::Full,
            0,
            epoch,
            session.draft.revision,
            vec![],
            DraftSelection::default(),
        )
        .unwrap();
    assert_eq!(cache.path().read_dir().unwrap().count(), 0);
    assert!(!session.attachments.contains_id(id));
    assert!(session.attachments.contains_id(note));
}

#[tokio::test]
async fn screenshot_draft_sends_the_image_on_request_and_keeps_it_available_during_a_reply() {
    use super::super::attachments::{encode_images, ScreenshotAttachment};

    let cache = tempfile::tempdir().unwrap();
    let png = screenshot_png();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let content = request["messages"][1]["content"].as_array().unwrap();
        assert!(content.iter().any(|part| part["text"]
            .as_str()
            .is_some_and(|text| text.contains("图里是什么？"))));
        assert_eq!(
            content
                .iter()
                .filter(|part| part["type"] == "image_url")
                .count(),
            1
        );
        reply(socket, json!({"content":"看到了截图。"}), "stop");
    });

    let mut session = Session::default();
    session.set_presentation(Presentation::Full, None);
    let epoch = session.presentation_revision();
    let first = ScreenshotAttachment::prepare(cache.path(), &png, true).unwrap();
    session.open_screenshot_draft(0, first, || Ok(())).unwrap();
    let new_epoch = session.presentation_revision();
    assert_ne!(new_epoch, epoch);
    let item = session.attachments.all()[0].clone();
    let mut parts = session.draft.parts.clone();
    parts.push(DraftPart::Text {
        text: "图里是什么？".into(),
    });
    let saved = session
        .save_draft(
            Presentation::Full,
            0,
            new_epoch,
            session.draft.revision,
            parts,
            DraftSelection::default(),
        )
        .unwrap();
    let submission = session
        .reserve_submission(Presentation::Full, 0, new_epoch, saved.revision)
        .unwrap();
    let loaded = session
        .attachments
        .resolve(submission.parts.clone())
        .unwrap()
        .load(true, 64_000)
        .unwrap();
    assert_eq!(loaded.images[0].bytes, png);
    let images = encode_images(&client, loaded.images).await.unwrap();
    let mut turn = session
        .start_submission(
            submission.id,
            loaded.display,
            "提示".into(),
            submission.parts,
            std::slice::from_ref(&item),
        )
        .unwrap();
    turn.user_reference = Some(loaded.reference);
    turn.user_content = Some(ChatMessage::UserWithImages {
        content: loaded.prompt,
        images,
    });

    let next = ScreenshotAttachment::prepare(cache.path(), &png, true).unwrap();
    session.open_screenshot_draft(0, next, || Ok(())).unwrap();
    let next_id = session.attachments.all()[1].id;
    assert!(session.draft.parts == vec![DraftPart::Attachment { id: next_id }]);
    let id = turn.id;
    let result = complete_turn(&client, "sk-test", turn, |text| {
        session.append_reply(id, text).unwrap()
    })
    .await;
    session.finish_reply(id, result).unwrap();
    server.join().unwrap();
    let reusable = session
        .attachments
        .resolve(vec![DraftPart::Attachment { id: item.id }])
        .unwrap();
    assert_eq!(reusable.load(true, 64_000).unwrap().images[0].bytes, png);
    session.remove_attachment(item.id, false);
    assert_eq!(cache.path().read_dir().unwrap().count(), 1);
    assert!(session.messages[0].text.contains("截图 1.png"));
    assert_eq!(session.messages[1].text, "看到了截图。");

    let stale = ScreenshotAttachment::prepare(cache.path(), &png, true).unwrap();
    session.reset_chat(false);
    assert!(session
        .open_screenshot_draft(0, stale, || panic!("stale screenshot opened a window"))
        .is_err());
    assert_eq!(cache.path().read_dir().unwrap().count(), 0);
    assert!(session.draft.parts.is_empty());
}

#[tokio::test]
async fn dialogue_reads_local_time_and_manages_parallel_reminders_across_relaunch() {
    use crate::countdown::{Clock, Schedule};
    use chrono::NaiveDateTime;

    let clock = |local: &str, utc: &str| {
        Clock::fixed(
            local.parse::<NaiveDateTime>().unwrap(),
            utc.parse().unwrap(),
        )
    };
    let initial = clock("2026-12-14T09:29:40", "2026-12-14T01:29:40Z");
    let reopened = clock("2026-12-14T09:31:00", "2026-12-14T01:31:00Z");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reminders.json");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        for name in [
            "get_local_time",
            "create_countdown",
            "list_countdowns",
            "cancel_countdown",
        ] {
            assert!(names.contains(&name));
        }
        assert!(request["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("本轮开始时的 Mac 本地时间"));
        reply(
            socket,
            reminder_calls([
                ("get_local_time", json!({})),
                (
                    "create_countdown",
                    json!({"at_local":"2026-12-14 09:30","message":"开会"}),
                ),
                (
                    "create_countdown",
                    json!({"after_minutes":25,"message":"喝水"}),
                ),
                ("create_countdown", json!({"at_local":"2026-12-14 09:29"})),
            ]),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        assert_eq!(results[0], json!({"local_time":"2026-12-14 09:29:40"}));
        assert_eq!(
            results[1],
            json!({"id":1,"message":"开会","at_local":"2026-12-14 09:30","remaining_seconds":20})
        );
        assert_eq!(
            results[2],
            json!({"id":2,"message":"喝水","at_local":"2026-12-14 09:54","remaining_seconds":1500})
        );
        assert_eq!(results[3]["error"], "到点时间已过，请提供一个未来的时间");
        reply(socket, json!({"content":"已设好两项提醒。"}), "stop");

        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            reminder_calls([
                ("list_countdowns", json!({})),
                ("cancel_countdown", json!({"id":2})),
                ("list_countdowns", json!({})),
            ]),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        assert_eq!(
            results[0],
            json!([{"id":2,"message":"喝水","at_local":"2026-12-14 09:54","remaining_seconds":1420}])
        );
        assert_eq!(results[1], json!({"id":2,"cancelled":true}));
        assert_eq!(results[2], json!([]));
        reply(socket, json!({"content":"喝水提醒已取消。"}), "stop");
    });

    let schedule = Mutex::new(Schedule::open(path.clone(), initial).unwrap());
    run_reminder_dialogue(
        &client,
        &schedule,
        initial,
        "现在几点几秒？9:30 提醒我开会，25 分钟后提醒我喝水。",
    )
    .await;
    drop(schedule);

    let mut restored = Schedule::open(path.clone(), reopened).unwrap();
    restored.advance(reopened, None).unwrap();
    let expired = restored.next_delivery().unwrap();
    assert_eq!(expired.id(), 1);
    assert_eq!(
        expired.content(reopened),
        (
            "任务已过期",
            "原定时间：12 月 14 日 09:30\n事项：开会".into()
        )
    );
    restored.mark_delivered(expired.id()).unwrap();
    let schedule = Mutex::new(restored);
    run_reminder_dialogue(
        &client,
        &schedule,
        reopened,
        "我还剩哪些提醒？取消喝水提醒。",
    )
    .await;
    let final_state = Schedule::open(path, reopened).unwrap();
    assert!(final_state.next_delivery().is_none());
    assert!(final_state.list(reopened).is_empty());
    server.join().unwrap();
}

fn reminder_calls<const N: usize>(calls: [(&str, Value); N]) -> Value {
    let calls: Vec<_> = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| {
            json!({"index":index,"id":format!("reminder_{index}"),"type":"function",
            "function":{"name":name,"arguments":arguments.to_string()}})
        })
        .collect();
    json!({"tool_calls":calls})
}

fn reminder_results(request: &Value) -> Vec<Value> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect()
}

async fn run_reminder_dialogue(
    client: &ChatClient,
    schedule: &Mutex<crate::countdown::Schedule>,
    now: crate::countdown::Clock,
    text: &str,
) {
    let context = Session::default()
        .begin_reply(text.into(), default_system_prompt())
        .unwrap();
    turn::complete_turn(
        client,
        "sk-test",
        context,
        |_| {},
        |call, _, _| async move {
            tools::reminders::prepare(&call)
                .expect("countdown tool")?
                .execute(
                    || now,
                    |request| schedule.lock().unwrap().create(request, now),
                    || Ok(schedule.lock().unwrap().list(now)),
                    |id| schedule.lock().unwrap().cancel(id, now),
                )
        },
    )
    .await
    .unwrap();
}

fn add_completed_turn(state: &mut Session, user: &str, assistant: &str) {
    let turn = state.begin_reply(user.into(), "提示".into()).unwrap();
    state.append_reply(turn.id, assistant).unwrap();
    state
        .finish_reply(
            turn.id,
            Ok(TurnResult {
                messages: vec![
                    ChatMessage::User(user.into()),
                    ChatMessage::Assistant(assistant.into()),
                ],
                total_tokens: None,
                used_skills: Vec::new(),
                skill_revisions: Default::default(),
                tool_observations: Vec::new(),
                document_citations: None,
                document_coverage: None,
                has_attachment_reference: false,
                memory: None,
                explicit_memory: false,
            }),
        )
        .unwrap();
}

#[tokio::test]
async fn compaction_replaces_all_model_history_and_links_the_next_request_in_the_log() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("assistant");
    let mut state = Session::default();
    state.trace.configure(Some(directory.clone()), true);
    for index in 1..=14 {
        add_completed_turn(
            &mut state,
            &format!("[historical-{index}] 请处理同一个任务的材料"),
            "这是此前完成的一个步骤。",
        );
    }
    let first = state
        .begin_compaction(Some(LimitReason::Estimated))
        .unwrap();
    assert_eq!(first.history.len(), 14);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        for index in 1..=14 {
            assert!(input.to_string().contains(&format!("[historical-{index}]")));
        }
        assert_eq!(body["tools"], json!([]));
        let ids = input["sources"].as_array().unwrap();
        let first_ids: Vec<_> = ids
            .iter()
            .take(2)
            .map(|source| source["id"].clone())
            .collect();
        let other_ids: Vec<_> = ids
            .iter()
            .skip(2)
            .map(|source| source["id"].clone())
            .collect();
        reply(
            socket,
            json!({"content":json!({"fragments":[
            {"sourceIds":first_ids,"summary":"准备材料"},
            {"sourceIds":other_ids,"summary":"此前处理了其他材料"}
        ]}).to_string()}),
            "stop",
        );
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert!(input.to_string().contains("新一轮的约定"));
        assert!(!input.to_string().contains("[historical-14]"));
        let new_ids: Vec<_> = input["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| source["id"].clone())
            .collect();
        reply(
            socket,
            json!({"content":json!({"fragments":[{"sourceIds":new_ids,"summary":"补充材料要求"}]}).to_string()}),
            "stop",
        );
        let (socket, body) = recv_request(&listener);
        let input = body["messages"][1]["content"].as_str().unwrap();
        assert!(input.contains("补充材料要求"));
        assert!(input.contains("准备材料"));
        assert!(!input.contains("[historical-1]"));
        reply(socket, json!({"content":r#"{"groups":[[1,3]]}"#}), "stop");
        let (socket, body) = recv_request(&listener);
        let input = body["messages"][1]["content"].as_str().unwrap();
        assert!(input.contains("[historical-1]"));
        assert!(input.contains("新一轮的约定"));
        assert!(!input.contains("[historical-14]"));
        reply(
            socket,
            json!({"content":r#"{"merges":[{"fragmentIds":[1,3],"summary":"准备材料并遵循新增要求"}]}"#}),
            "stop",
        );
        let (socket, body) = recv_request(&listener);
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        let summary = body["messages"][1]["content"].as_str().unwrap();
        assert!(summary.contains("准备材料并遵循新增要求"));
        assert!(summary.contains("此前处理了其他材料"));
        assert!(!summary.contains("[historical-1]"));
        assert_eq!(body["messages"][2]["content"], "这才发出草稿");
        reply(socket, json!({"content":"继续处理"}), "stop");
    });
    first.record_start(&client);
    let result = first.run(&client, Ok("sk-test".into())).await;
    state.finish_compaction(first.id, result).unwrap();
    assert_eq!(state.messages.len(), 28);
    assert!(state.messages[0].text.contains("[historical-1]"));
    add_completed_turn(
        &mut state,
        "新一轮的约定：继续处理同一批材料",
        "已确认新增要求。",
    );
    let second = state.begin_compaction(None).unwrap();
    second.record_start(&client);
    let result = second.run(&client, Ok("sk-test".into())).await;
    state.finish_compaction(second.id, result).unwrap();
    let next = state
        .begin_reply("这才发出草稿".into(), "提示".into())
        .unwrap();
    let next_id = next.id;
    complete_turn(&client, "sk-test", next, |_| {})
        .await
        .unwrap();
    server.join().unwrap();

    assert!(state.trace.status().error.is_none());
    let path = std::fs::read_dir(directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let raw = std::fs::read_to_string(path).unwrap();
    let events = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(events
        .iter()
        .any(|event| event["type"] == "context_compaction_started"
            && event["compactionId"] == first.id
            && event["data"]["reason"] == "estimated"));
    assert!(events
        .iter()
        .any(|event| event["type"] == "context_compaction_finished"
            && event["compactionId"] == second.id
            && event["data"]["status"] == "succeeded"));
    let request = events
        .iter()
        .find(|event| event["type"] == "llm_request" && event["turnId"] == next_id)
        .unwrap();
    assert_eq!(request["compactionId"], second.id);
}

#[test]
fn failed_and_stale_compactions_preserve_the_current_history() {
    let mut state = Session::default();
    add_completed_turn(&mut state, "此前的问题", "此前的答复");
    let first = state.begin_compaction(None).unwrap();
    state
        .finish_compaction(first.id, Err("模型不可用".into()))
        .unwrap();
    assert_eq!(state.history_messages().count(), 2);
    let second = state.begin_compaction(None).unwrap();
    assert!(state.begin_reply("新消息".into(), "提示".into()).is_err());
    state.cancel_reply();
    assert!(second.cancel.is_cancelled());
    assert!(state
        .finish_compaction(second.id, Ok(second.fixture_summary("过期摘要")))
        .is_err());
    assert_eq!(state.history_messages().count(), 2);
}

#[tokio::test]
async fn merged_fragment_ids_redirect_after_restart_and_return_original_order() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let source: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let ids = |turn| {
            source["sources"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|source| source["position"]["turn"] == turn)
                .map(|source| &source["id"])
                .collect::<Vec<_>>()
        };
        reply(
            socket,
            json!({"content": json!({"fragments":[
            {"sourceIds":ids(1),"summary":"备份已完成"},
            {"sourceIds":ids(2),"summary":"写入配置失败"}
        ]}).to_string()}),
            "stop",
        );
        let (socket, request) = recv_request(&listener);
        assert!(!request.to_string().contains("BACKUP-FIRST"));
        reply_compaction_draft(socket, &request, "验证待执行");
        let (socket, request) = recv_request(&listener);
        assert!(request.to_string().contains("备份已完成"));
        assert!(!request.to_string().contains("BACKUP-FIRST"));
        reply(socket, json!({"content":r#"{"groups":[[1,2,3]]}"#}), "stop");
        let (socket, request) = recv_request(&listener);
        let raw: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(raw["sources"][0]["position"]["text"], "BACKUP-FIRST");
        reply(
            socket,
            json!({"content":r#"{"merges":[{"fragmentIds":[1,2,3],"summary":"备份成功，写入失败，验证待执行"}]}"#}),
            "stop",
        );

        let (socket, request) = recv_request(&listener);
        assert!(!request.to_string().contains("BACKUP-FIRST"));
        let call = |id, fragment_id| json!({"index":0,"id":id,"type":"function","function":{"name":"read_content_fragment","arguments":json!({"fragmentId":fragment_id}).to_string()}});
        reply(
            socket,
            json!({"tool_calls":[call("redirect", 1)]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert_eq!(
            reminder_results(&request)[0],
            json!({"fragmentId":4,"redirectedFrom":1})
        );
        assert!(!request.to_string().contains("BACKUP-FIRST"));
        reply(
            socket,
            json!({"tool_calls":[call("target", 4)]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        let original = results[1]["content"].as_str().unwrap();
        assert!(original.find("BACKUP-FIRST").unwrap() < original.find("WRITE-SECOND").unwrap());
        assert!(original.find("WRITE-SECOND").unwrap() < original.find("VERIFY-THIRD").unwrap());
        assert!(results[1]["nextCursor"].is_null());
        reply(socket, json!({"content":"接着验证"}), "stop");
    });
    let mut state = Session::open(false, directory.path()).unwrap();
    add_completed_turn(
        &mut state,
        "BACKUP-FIRST",
        &"先将旧配置完整备份。".repeat(5),
    );
    add_completed_turn(
        &mut state,
        "WRITE-SECOND",
        &"写入失败并保留备份。".repeat(5),
    );
    let first = state.begin_compaction(None).unwrap();
    let summary = first.run(&client, Ok("sk-test".into())).await.unwrap();
    state.finish_compaction(first.id, Ok(summary)).unwrap();
    add_completed_turn(&mut state, "VERIFY-THIRD", "接下来核对配置，验证待执行。");
    let second = state.begin_compaction(None).unwrap();
    let summary = second.run(&client, Ok("sk-test".into())).await.unwrap();
    state.finish_compaction(second.id, Ok(summary)).unwrap();
    drop(state);
    let mut restored = Session::open(false, directory.path()).unwrap();
    let reply = restored
        .begin_reply("根据上次操作继续".into(), "提示".into())
        .unwrap();
    turn::complete_turn(
        &client,
        "sk-test",
        reply,
        |_| {},
        |call, _, _| async move {
            assert_eq!(call.id, "target");
            Ok(String::new())
        },
    )
    .await
    .unwrap();
    server.join().unwrap();
}

#[tokio::test]
async fn invalid_fragment_assignments_leave_the_conversation_available_for_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        for invalid in [json!([1]), json!([1, 1, 2]), json!([1, 2, 9000])] {
            let (socket, _) = recv_request(&listener);
            reply(
                socket,
                json!({"content":json!({"fragments":[{"sourceIds":invalid,"summary":"错误提案"}]}).to_string()}),
                "stop",
            );
        }
    });
    let mut state = Session::default();
    add_completed_turn(&mut state, "ORIGINAL USER", "ORIGINAL ANSWER");
    for _ in 0..3 {
        let job = state.begin_compaction(None).unwrap();
        let failed = job.run(&client, Ok("sk-test".into())).await;
        assert!(failed.is_err());
        state.finish_compaction(job.id, failed).unwrap();
        assert_eq!(
            state.history_messages().cloned().collect::<Vec<_>>(),
            [
                ChatMessage::User("ORIGINAL USER".into()),
                ChatMessage::Assistant("ORIGINAL ANSWER".into())
            ]
        );
    }
    server.join().unwrap();
}

#[tokio::test]
async fn lowering_the_summary_limit_rewrites_an_existing_fragment_without_new_messages() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("context-compaction.json");
    fs::write(&config, r#"{"maxSummaryChars":12}"#).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["fragmentId"], 1);
        assert_eq!(input["maxSummaryChars"], 12);
        assert!(input["sources"].to_string().contains("ORIGINAL-CHECKPOINT"));
        reply(
            socket,
            json!({"content":r#"{"summary":"备份已验证"}"#}),
            "stop",
        );
    });
    let mut state = Session::open(false, directory.path()).unwrap();
    add_completed_turn(
        &mut state,
        "ORIGINAL-CHECKPOINT",
        "已验证备份可以正常恢复。沿用历史的备份位置，随后核对日志和关联配置。",
    );
    let first = state.begin_compaction(None).unwrap();
    state
        .finish_compaction(
            first.id,
            Ok(first.fixture_summary(
                "已验证备份可以正常恢复，沿用历史备份位置，随后核对日志和关联配置",
            )),
        )
        .unwrap();

    let mut job = state.begin_compaction(None).unwrap();
    job.limits = super::super::compaction::Limits::load(&config).unwrap();
    let summary = job.run(&client, Ok("sk-test".into())).await.unwrap();
    state.finish_compaction(job.id, Ok(summary)).unwrap();
    drop(state);
    let restored = Session::open(false, directory.path()).unwrap();
    assert!(
        matches!(restored.history_messages().next(), Some(ChatMessage::Assistant(text)) if text.contains(r#""fragmentId":1"#) && text.contains("备份已验证") && !text.contains("核对日志"))
    );
    server.join().unwrap();
}

#[tokio::test]
async fn configured_fragment_limit_prompts_the_model_to_merge_related_material() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("context-compaction.json");
    fs::write(&config, r#"{"maxFragments":1,"maxSummaryChars":40}"#).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let read = || {
            let (socket, request) = recv_request(&listener);
            let input: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            (socket, input)
        };
        let (socket, input) = read();
        assert_eq!(input["maxSummaryChars"], 40);
        reply(
            socket,
            json!({"content":r#"{"fragments":[{"sourceIds":[1],"summary":"退款期限"},{"sourceIds":[2],"summary":"退款材料"}]}"#}),
            "stop",
        );
        let (socket, input) = read();
        assert_eq!(input["maxFragments"], 1);
        assert_eq!(input["requireReduction"], true);
        reply(socket, json!({"content":r#"{"groups":[[1,2]]}"#}), "stop");
        let (socket, input) = read();
        assert!(input["sources"].to_string().contains("签收后七天"));
        assert!(input["sources"].to_string().contains("订单编号"));
        reply(
            socket,
            json!({"content":r#"{"merges":[{"fragmentIds":[1,2],"summary":"退款规则含时限和材料"}]}"#}),
            "stop",
        );
    });
    let mut state = Session::default();
    add_completed_turn(
        &mut state,
        &"签收后七天办理普通商品退款".repeat(8),
        &"凭原始订单编号核验具体退款材料".repeat(8),
    );
    let mut job = state.begin_compaction(None).unwrap();
    job.limits = super::super::compaction::Limits::load(&config).unwrap();
    let summary = job.run(&client, Ok("sk-test".into())).await.unwrap();
    state.finish_compaction(job.id, Ok(summary)).unwrap();
    assert!(
        matches!(state.history_messages().next(), Some(ChatMessage::Assistant(text)) if text.matches("fragmentId").count() == 1 && text.contains("退款规则含时限和材料"))
    );
    server.join().unwrap();
}

#[tokio::test]
async fn an_unknown_window_provider_can_reject_and_restore_the_original_structured_draft() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_compatible_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = recv_request(&listener);
        let error = r#"{"error":{"code":"context_length_exceeded"}}"#;
        write!(socket.get_mut(), "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}", error.len()).unwrap();
    });
    let mut state = Session::default();
    add_completed_turn(&mut state, "此前的问题", "此前的答复");
    let parts = vec![
        DraftPart::Text {
            text: "待重试的内容".into(),
        },
        DraftPart::Skill {
            id: "example-skill".into(),
        },
    ];
    let next = state
        .begin_reply_with_draft("待重试的内容".into(), "提示".into(), parts.clone())
        .unwrap();
    let turn_id = next.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        next,
        |_| panic!("provider should reject the request"),
        |_, _, _| async { panic!("no tool should execute") },
    )
    .await;
    assert!(matches!(
        result,
        Err(TurnFailure::ContextLimit {
            reason: LimitReason::Model,
            retained: None
        })
    ));
    state
        .finish_reply_with_memory(turn_id, result, |_| {
            panic!("failed turn must not commit memory")
        })
        .unwrap();
    let rejected = state.rejected_draft.as_ref().unwrap();
    assert_eq!(rejected.id, turn_id);
    assert!(rejected.parts == parts);
    assert!(state.snapshot().draft.parts == parts);
    assert_eq!(state.messages.len(), 2);
    assert_eq!(state.history_messages().count(), 2);
    server.join().unwrap();
}

#[tokio::test]
async fn compaction_retries_a_rejected_batch_and_preserves_all_sources() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_compatible_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, rejected) = recv_request(&listener);
        assert!(rejected["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("开头标记"));
        let error = r#"{"error":{"code":"context_length_exceeded"}}"#;
        write!(socket.get_mut(), "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}", error.len()).unwrap();
        drop(socket);
        for index in 0..8 {
            let (socket, body) = recv_request(&listener);
            let input = body["messages"][1]["content"].as_str().unwrap();
            if index == 0 {
                assert!(input.contains("开头标记"));
            }
            if input.contains("结束标记") {
                reply_compaction_draft(socket, &body, "保留结束的信息");
                let (socket, body) = recv_request(&listener);
                assert!(body.to_string().contains("保留开头的信息"));
                reply(socket, json!({"content":r#"{"groups":[]}"#}), "stop");
                return;
            }
            reply_compaction_draft(socket, &body, "保留开头的信息");
        }
        panic!("last part of the history was never sent");
    });
    let mut state = Session::default();
    add_completed_turn(&mut state, "开头标记", &("内".repeat(9000) + "结束标记"));
    let job = state.begin_compaction(None).unwrap();
    let result = job.run(&client, Ok("sk-test".into())).await;
    state.finish_compaction(job.id, result).unwrap();
    let history = state.history_messages().cloned().collect::<Vec<_>>();
    assert_eq!(history.len(), 1);
    assert!(
        matches!(&history[0], ChatMessage::Assistant(text) if text.contains("保留结束的信息") && text.contains("保留开头的信息"))
    );
    server.join().unwrap();
}

#[tokio::test]
async fn tool_history_uses_the_serialized_record_to_split_mixed_results_at_the_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        let mut batch = reminder_calls::<3>(std::array::from_fn(|_| ("read_file", json!({}))));
        batch["content"] = json!("我先查看三项。");
        reply(socket, batch, "tool_calls");
        let (socket, request) = recv_request(&listener);
        for (position, length) in [958, 959, 960].into_iter().enumerate() {
            let result = &request["messages"][position + 3];
            assert_eq!(result["role"], "tool");
            assert_eq!(result["tool_call_id"], format!("reminder_{position}"));
            assert_eq!(result["content"], "中".repeat(length));
        }
        reply(socket, json!({"content":"查完了。"}), "stop");

        let (socket, request) = recv_request(&listener);
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 8);
        assert_eq!(messages[2]["content"], "我先查看三项。");
        for (position, length) in [958, 959].into_iter().enumerate() {
            let raw = &messages[position + 3];
            assert_eq!(raw["role"], "assistant");
            let record: Value = serde_json::from_str(raw["content"].as_str().unwrap()).unwrap();
            assert_eq!(record["tool_call_id"], format!("reminder_{position}"));
            assert_eq!(record["result"], "中".repeat(length));
        }
        let record: Value = serde_json::from_str(messages[5]["content"].as_str().unwrap()).unwrap();
        assert_eq!(record["type"], "tool_record_ref");
        assert_eq!(record["toolName"], "read_file");
        assert_eq!(record["status"], "succeeded");
        assert!(record["recordId"].as_str().is_some());
        assert_eq!(record.as_object().unwrap().len(), 4);
        assert_eq!(messages[6]["content"], "查完了。");
        reply(socket, json!({"content":"继续。"}), "stop");
    });

    let mut state = Session::default();
    let first = state.begin_reply("查看内容".into(), "提示".into()).unwrap();
    let id = first.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        first,
        |_| {},
        |call, _, _| async move {
            // The empty-result record is 65 estimated tokens. Each 中 adds one token.
            let length = match call.id.as_str() {
                "reminder_0" => 958,
                "reminder_1" => 959,
                "reminder_2" => 960,
                _ => panic!("unexpected call"),
            };
            Ok("中".repeat(length))
        },
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    let follow_up = state.begin_reply("接着问".into(), "提示".into()).unwrap();
    complete_turn(&client, "sk-test", follow_up, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
}

#[tokio::test]
async fn archived_tool_history_can_be_found_after_compaction_and_expires_on_reset() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let arguments = json!({"path":"/fixture/notes.txt"});
    let original = format!("archived-only\n{}", "中🙂\"\n".repeat(230));
    let expected = original.clone();
    let server = thread::spawn(move || {
        let call = |index, id, name, arguments: Value| {
            json!({"index":index,"id":id,"type":"function",
                "function":{"name":name,"arguments":arguments.to_string()}})
        };
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[call(0, "source", "read_file", arguments.clone())]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert_eq!(request["messages"][3]["content"], expected);
        reply(socket, json!({"content":"读取完成。"}), "stop");

        let (socket, request) = recv_request(&listener);
        let summary_input = request["messages"][1]["content"].as_str().unwrap();
        assert!(summary_input.contains("tool_record_ref"));
        assert!(!summary_input.contains("archived-only"));
        reply_compaction_draft(socket, &request, "已经读取材料。");

        let (socket, request) = recv_request(&listener);
        for name in ["find_tool_records", "read_tool_record"] {
            assert!(request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == name));
        }
        reply(
            socket,
            json!({"tool_calls":[call(0, "lookup", "find_tool_records", json!({"toolName":"read_file","query":"notes.txt"}))]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let found = reminder_results(&request);
        let records = found.last().unwrap()["records"].as_array().unwrap();
        assert_eq!(records.len(), 1);
        let id = records[0]["recordId"].as_str().unwrap();
        reply(
            socket,
            json!({"tool_calls":[
                call(0, "read-args", "read_tool_record", json!({"recordId":id,"part":"arguments"})),
                call(1, "read-first", "read_tool_record", json!({"recordId":id,"part":"result"}))
            ]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        assert_eq!(results[1]["content"], arguments.to_string());
        let first = results[2]["content"].as_str().unwrap();
        let cursor = results[2]["nextCursor"].as_str().unwrap();
        reply(
            socket,
            json!({"tool_calls":[
                call(0, "bad-cursor", "read_tool_record", json!({"recordId":id,"part":"arguments","cursor":cursor})),
                call(1, "read-next", "read_tool_record", json!({"recordId":id,"part":"result","cursor":cursor}))
            ]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        assert!(results[3]["error"].is_string());
        let next = results[4]["content"].as_str().unwrap();
        assert_eq!(format!("{first}{next}"), expected);
        assert!(results[4]["nextCursor"].is_null());
        reply(
            socket,
            json!({"tool_calls":[
                call(0, "verify-args", "read_tool_record", json!({"recordId":id,"part":"arguments"})),
                call(1, "normal-after-archive", "read_file", json!({"path":"/fixture/current.txt"}))
            ]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results = reminder_results(&request);
        assert_eq!(results[5]["content"], arguments.to_string());
        assert_eq!(results[6]["current"], true);
        reply(socket, json!({"content":"已核对原文。"}), "stop");

        let (socket, request) = recv_request(&listener);
        assert!(!request.to_string().contains("archived-only"));
        assert!(!request.to_string().contains("read_tool_record"));
        reply(
            socket,
            json!({"tool_calls":[call(0, "stale", "read_tool_record", json!({"recordId":id,"part":"result"}))]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert!(reminder_results(&request)[0]["error"].is_string());
        reply(socket, json!({"content":"记录已失效。"}), "stop");
    });

    let mut state = Session::open(false, directory.path()).unwrap();
    let first = state.begin_reply("查看内容".into(), "提示".into()).unwrap();
    let id = first.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        first,
        |_| {},
        |_, _, _| std::future::ready(Ok(original.clone())),
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    let job = state.begin_compaction(None).unwrap();
    let summary = job.run(&client, Ok("sk-test".into())).await;
    state.finish_compaction(job.id, summary).unwrap();
    drop(state);
    let mut state = Session::open(false, directory.path()).unwrap();
    let follow_up = state
        .begin_reply("再查看结果".into(), "提示".into())
        .unwrap();
    let id = follow_up.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        follow_up,
        |_| {},
        |call, _, _| async move {
            if tool_history::is_lookup(&call.name) {
                return Ok(String::new());
            }
            assert_eq!(
                call.id, "normal-after-archive",
                "recall must use the session archive"
            );
            Ok(json!({"current":true}).to_string())
        },
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    assert!(!state.history_messages().any(|message| matches!(message,
        ChatMessage::ToolHistory { content, .. } if content.contains("read_tool_record") || content.contains("find_tool_records"))));
    state.start_new_chat(false, persistence::now()).unwrap();
    let next = state.begin_reply("新会话".into(), "提示".into()).unwrap();
    turn::complete_turn(
        &client,
        "sk-test",
        next,
        |_| {},
        |_, _, _| async { panic!("a stale archive read must return a tool error") },
    )
    .await
    .unwrap();
    server.join().unwrap();
}

#[tokio::test]
#[ignore = "sends synthetic compaction history to DeepSeek using the configured credential"]
async fn real_deepseek_compacts_updates_and_recalls_a_fragment() {
    let client = crate::model::ModelPreferences::default()
        .chat_model()
        .unwrap();
    let key = client
        .provider()
        .key()
        .unwrap()
        .expect("DeepSeek credential is required");
    let directory = tempfile::tempdir().unwrap();
    let mut state = Session::open(false, directory.path()).unwrap();
    add_completed_turn(
        &mut state,
        "我们已确认普通商品的退款截止时间是签收后 7 天。此处只讨论直营商店订单。退款申请应附上订单号，客服应核实签收日再处理。这个要求只在当前商店方案里使用。",
        "已记录直营商店的退款期限、申请材料和核对步骤。",
    );
    add_completed_turn(
        &mut state,
        "另外，请记录与商店无关的科学展事项。海洋展在蓝厅，周五上午搭建。志愿者在入口领取识别证件，再检查投影连接及电源。备用 HDMI 线放在器材箱 B。",
        "已记录科学展地点、搭建时间和器材位置。",
    );
    let job = state.begin_compaction(None).unwrap();
    let summary = job.run(&client, Ok(key.clone())).await.unwrap();
    state.finish_compaction(job.id, Ok(summary)).unwrap();
    add_completed_turn(
        &mut state,
        "更正刚才直营商店普通商品的退款约定，签收后 7 天改成签收后 14 天，旧期限作废。订单号和核实签收日的要求继续有效。这个更正只涉及直营店普通商品。",
        "已确认新期限为签收后 14 天，并保留原来的申请材料要求。",
    );
    let job = state.begin_compaction(None).unwrap();
    let summary = job.run(&client, Ok(key.clone())).await.unwrap();
    state.finish_compaction(job.id, Ok(summary)).unwrap();
    drop(state);
    let mut restored = Session::open(false, directory.path()).unwrap();
    let next = restored.begin_reply(
        "请调用 read_content_fragment 回读直营店退款规则对应的原文。核对更正后的时限后，只告诉我当前退款期限。".into(),
        "按用户要求调用工具核对原文。".into(),
    ).unwrap();
    let read = std::sync::atomic::AtomicBool::new(false);
    let result = turn::complete_turn(
        &client,
        &key,
        next,
        |_| {},
        |call, _, _| {
            assert!(tool_history::is_fragment_read(&call.name));
            read.store(true, std::sync::atomic::Ordering::Relaxed);
            std::future::ready(Ok(String::new()))
        },
    )
    .await
    .unwrap();
    assert!(read.load(std::sync::atomic::Ordering::Relaxed));
    assert!(result.messages.iter().any(|message| matches!(message, ChatMessage::Assistant(text) if text.contains("14") || text.contains("十四"))));
}

#[tokio::test]
#[ignore = "sends synthetic fixture text to DeepSeek using the configured Keychain credential"]
async fn real_deepseek_answers_from_short_history_and_recalls_archived_result() {
    const SHORT: &str = "DM-SHORT-9F4E";
    const LONG: &str = "DM-LONG-6C2B";
    let client = crate::model::ModelPreferences::default()
        .chat_model()
        .unwrap();
    let key = client
        .provider()
        .key()
        .unwrap()
        .expect("configure the DeepSeek API key");
    let mut state = Session::default();
    let trace = tempfile::tempdir().unwrap();
    state.trace.configure(Some(trace.path().to_owned()), true);
    let prompt = "工具返回的是验收用虚拟文本。只使用用户指定的工具；有历史记录时优先使用历史。";
    let first = state.begin_reply(
        "请分别调用 read_file 读取 /deskmon-fixture/short.txt 和 /deskmon-fixture/long.txt，读完只回复‘已准备’，别复述文件内容。".into(),
        prompt.into(),
    ).unwrap();
    let id = first.id;
    let result = turn::complete_turn(
        &client,
        &key,
        first,
        |_| {},
        |call, _, _| async move {
            if call.name != "read_file" {
                return Err("此验收只提供两个读取文件的工具结果".into());
            }
            let arguments: Value =
                serde_json::from_str(&call.arguments).map_err(|error| error.to_string())?;
            match arguments["path"].as_str() {
                Some("/deskmon-fixture/short.txt") => Ok(format!("末行校验值：{SHORT}")),
                Some("/deskmon-fixture/long.txt") => Ok(format!(
                    "{}末行校验值：{LONG}",
                    "压缩验收正文。\n".repeat(160)
                )),
                _ => Err("验收文件不存在".into()),
            }
        },
    )
    .await
    .unwrap();
    for marker in [SHORT, LONG] {
        assert!(result.messages.iter().any(|message| matches!(message,
            ChatMessage::ToolResult { content, .. } if content.contains(marker))));
        assert!(!result.messages.iter().any(|message| matches!(message,
            ChatMessage::Assistant(content) if content.contains(marker))));
    }
    state.finish_reply(id, Ok(result)).unwrap();

    let follow_up = state
        .begin_reply(
            "请直接根据已有的短文件内容回答 short.txt 的校验值。不要重新读取文件。".into(),
            prompt.into(),
        )
        .unwrap();
    let id = follow_up.id;
    let short = turn::complete_turn(
        &client,
        &key,
        follow_up,
        |_| {},
        |_, _, _| async { Err("请用历史记录，文件已不可读取".into()) },
    )
    .await
    .unwrap();
    assert!(
        matches!(short.messages.last(), Some(ChatMessage::Assistant(answer)) if answer.contains(SHORT))
    );
    state.finish_reply(id, Ok(short)).unwrap();

    let follow_up = state.begin_reply(
        "请用刚才长文件的记录 ID 调用 read_tool_record 读取 result，按需翻页，回答 long.txt 的末行校验值。不要调用 read_file。".into(),
        prompt.into(),
    ).unwrap();
    let long = turn::complete_turn(
        &client,
        &key,
        follow_up,
        |_| {},
        |call, _, _| async move {
            if tool_history::is_lookup(&call.name) {
                Ok(String::new())
            } else {
                Err("请按历史记录 ID 回读，文件已不可读取".into())
            }
        },
    )
    .await
    .unwrap_or_else(|error| {
        let mut tool_names = Vec::new();
        for file in std::fs::read_dir(trace.path()).unwrap().flatten() {
            let text = std::fs::read_to_string(file.path()).unwrap();
            for event in text
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                if event["type"] == "llm_response" {
                    if let Some(calls) = event["data"]["message"]["tool_calls"].as_array() {
                        tool_names.extend(calls.iter().filter_map(|call| {
                            call["function"]["name"].as_str().map(str::to_owned)
                        }));
                    }
                }
            }
        }
        panic!("{error}. Provider tool calls: {tool_names:?}");
    });
    assert!(long.messages.iter().any(|message| matches!(message,
        ChatMessage::AssistantToolCalls { calls, .. } if calls.iter().any(|call| call.name == "read_tool_record"))));
    assert!(
        matches!(long.messages.last(), Some(ChatMessage::Assistant(answer)) if answer.contains(LONG))
    );
}

#[tokio::test]
async fn oversized_tool_result_stops_the_follow_up_request_and_retains_the_operation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"call_read","type":"function","function":{"name":"read_file","arguments":"{}"}}]}),
            "tool_calls",
        );
    });
    let mut state = Session::default();
    let next = state.begin_reply("查看内容".into(), "提示".into()).unwrap();
    let turn_id = next.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        next,
        |_| {},
        |_, _, _| async { Ok("内".repeat(1_048_576)) },
    )
    .await;
    assert!(matches!(
        result,
        Err(TurnFailure::ContextLimit {
            reason: LimitReason::FollowUp,
            retained: Some(_)
        })
    ));
    state
        .finish_reply_with_memory(turn_id, result, |_| {
            panic!("interrupted turn must not commit memory")
        })
        .unwrap();
    assert!(state
        .messages
        .last()
        .unwrap()
        .text
        .contains("read_file 已完成"));
    assert!(state.history_messages().any(|message| {
        matches!(message, ChatMessage::ToolHistory { content, .. }
            if serde_json::from_str::<Value>(content).unwrap()["type"] == "tool_record_ref")
    }));
    assert!(state.rejected_draft.is_none());
    server.join().unwrap();
}

#[test]
fn memory_selection_uses_utf16_of_the_actual_message_and_rejects_stale_scope() {
    let mut session = Session::default();
    let scope = session.scope_id();
    let context = session.begin_reply("甲🙂乙".into(), "提示".into()).unwrap();
    assert_eq!(
        session.memory_selection(scope, 0, 1, 3, None).unwrap(),
        ("user", "🙂".to_string())
    );
    assert!(session.memory_selection(scope, 0, 1, 2, None).is_err());
    assert!(session.memory_selection(scope, 0, 3, 7, None).is_err());
    session.append_reply(context.id, "正在生成").unwrap();
    assert!(session.memory_selection(scope, 1, 0, 4, None).is_err());
    session.reset_chat(false);
    assert!(session.memory_selection(scope, 0, 1, 3, None).is_err());
}

#[test]
fn markdown_memory_selection_is_bound_to_the_completed_reply() {
    let mut session = Session::default();
    let scope = session.scope_id();
    let turn = session.begin_reply("问题".into(), "提示".into()).unwrap();
    session.append_reply(turn.id, "**甲🙂乙**").unwrap();
    let mut selection = RenderedMemorySelection {
        reply_id: turn.id,
        text: "🙂乙".into(),
    };
    assert!(session
        .memory_selection(scope, 1, 1, 4, Some(&selection))
        .is_err());
    session.cancel_reply();
    assert_eq!(
        session
            .memory_selection(scope, 1, 1, 4, Some(&selection))
            .unwrap(),
        ("assistant", "🙂乙".to_string())
    );
    assert!(session
        .memory_selection(scope, 1, 1, 3, Some(&selection))
        .is_err());
    selection.reply_id += 1;
    assert!(session
        .memory_selection(scope, 1, 1, 4, Some(&selection))
        .is_err());
}

#[tokio::test]
async fn selected_reply_uses_all_memory_and_saves_only_supported_changes() {
    use crate::assistant::memory::{writing::selection, Evidence, MemoryType, Source, Store};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    store
        .replace_section(MemoryType::Background, "", "用户常住杭州；办公用 Mac。")
        .unwrap();
    store
        .replace_section(
            MemoryType::OngoingMatter,
            "",
            "Deskmon 的提交说明使用中文。\n\nDeskmon 的 commit message 用中文。",
        )
        .unwrap();
    let long_notes = format!("{}\n最后一条做法。", "保留已有工作记录。".repeat(840));
    assert!(long_notes.len() > 16 * 1024);
    store
        .replace_section(MemoryType::Procedure, "", &long_notes)
        .unwrap();
    let snapshot = store.snapshot().unwrap();
    let id_of = |text: &str| {
        snapshot
            .topics
            .iter()
            .flat_map(|topic| &topic.candidates)
            .find(|entry| entry.text == text)
            .unwrap()
            .id
    };
    let background = id_of("用户常住杭州；办公用 Mac。");
    let first = id_of("Deskmon 的提交说明使用中文。");
    let second = id_of("Deskmon 的 commit message 用中文。");
    let notes_end = id_of("最后一条做法。");
    let memory_count = snapshot
        .topics
        .iter()
        .map(|topic| topic.candidates.len())
        .sum::<usize>();
    let selected = "用户已经搬到上海。长文先看结论。Deskmon 的提交说明和 commit message 是同一条约定，继续用中文。";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let client = ChatClient::for_test(endpoint.clone()).unwrap();

    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let tool = request["tool_choice"]["function"]["name"].as_str().unwrap();
        assert_eq!(tool, "return_selected_memories");
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["messageRole"], "assistant");
        assert_eq!(input["selectedText"], selected);
        let entries = input["existingMemories"].as_array().unwrap();
        assert_eq!(entries.len(), memory_count);
        assert_eq!(entries.last().unwrap()["candidateId"], notes_end);
        assert_eq!(entries.last().unwrap()["text"], "最后一条做法。");
        let arguments = json!({"proposals": [
            {"action":"update","candidateId":background,"targetQuote":"常住杭州",
                "memoryType":"个人背景","text":"用户常住上海；办公用 Mac。","evidence":"用户已经搬到上海。"},
            {"action":"merge","candidateId":first,"sources":[second],
                "memoryType":"持续事项","text":"Deskmon 的提交说明使用中文。",
                "evidence":"Deskmon 的提交说明和 commit message 是同一条约定，继续用中文。"},
            {"action":"new","memoryType":"偏好与习惯","text":"长文先看结论。","evidence":"长文先看结论。"},
            {"action":"new","memoryType":"个人背景","text":"用户使用外接屏。","evidence":"选区不存在的引文"},
            {"action":"update","candidateId":background,"targetQuote":"常住杭州",
                "memoryType":"个人背景","text":"用户常住上海。","evidence":"用户已经搬到上海。"},
            {"action":"update","candidateId":999999,"targetQuote":"常住杭州",
                "memoryType":"个人背景","text":"用户常住上海。","evidence":"用户已经搬到上海。"}
        ]});
        reply(
            socket,
            json!({"tool_calls": [{
                "index":0,"id":"selected","type":"function",
                "function":{"name":tool,"arguments":arguments.to_string()}
            }]}),
            "tool_calls",
        );
    });

    let changes = selection::extract(
        &client,
        "test",
        selected,
        "assistant",
        &snapshot,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let saved = store
        .apply_writes(
            changes,
            Evidence {
                source: Source::Manual,
                key: "selection".into(),
            },
            snapshot.revision,
        )
        .unwrap();
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[0].candidate_id, background);
    assert_eq!(saved[1].candidate_id, first);
    assert_eq!(saved[2].memory_type, Some(MemoryType::Preference));
    let reopened = Store::open(path).unwrap();
    let page = serde_json::to_value(reopened.sections().unwrap()).unwrap();
    assert_eq!(page["sections"][0]["text"], "用户常住上海；办公用 Mac。");
    assert_eq!(page["sections"][1]["text"], "长文先看结论。");
    assert_eq!(page["sections"][2]["text"], "Deskmon 的提交说明使用中文。");
    assert_eq!(page["sections"][3]["text"], long_notes);
    assert_eq!(
        reopened
            .snapshot()
            .unwrap()
            .candidate_redirects
            .get(&second),
        Some(&first)
    );
    server.join().unwrap();

    let compatible = ChatClient::for_compatible_test(endpoint).unwrap();
    let error = selection::extract(
        &compatible,
        "test",
        selected,
        "assistant",
        &snapshot,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("本次请求无法容纳全部可用个性记忆"));
}

#[tokio::test]
async fn new_chat_sends_saved_memory_without_a_text_match() {
    use crate::assistant::memory::{
        turn::Capture,
        writing::{Change, EntryContent},
        Evidence, MemoryType, Source, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let fact = "用户叫小林";
    store
        .apply_writes(
            vec![Change::New(EntryContent {
                text: fact.into(),
                memory_type: MemoryType::Background,
            })],
            Evidence {
                source: Source::Manual,
                key: "saved-name".into(),
            },
            0,
        )
        .unwrap();
    let snapshot = store.snapshot().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let question = "我叫啥";
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        reply(socket, json!({"content":"你叫小林。"}), "stop");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["content"], question);
        let system = messages[0]["content"].as_str().unwrap();
        assert!(
            system.contains(fact),
            "saved name is missing from the prompt"
        );
        let (socket, decision) = recv_request(&listener);
        assert_eq!(
            decision["tool_choice"]["function"]["name"],
            "propose_memory"
        );
        let arguments = json!({"explicitRequest":false,"proposals":[{
            "action":"new","memoryType":"个人背景","text":"用户不记得自己的名字","evidence":question
        }]});
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"decision","type":"function",
            "function":{"name":"propose_memory","arguments":arguments.to_string()}}]}),
            "tool_calls",
        );
    });
    let mut session = Session::default();
    let mut context = session.begin_reply(question.into(), "提示".into()).unwrap();
    context.memory = Capture::prepare(snapshot, question.into(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    assert!(result.memory.is_none());
    assert!(!result.explicit_memory);
    server.join().unwrap();
}

fn reply_with_memory_organization_tool(socket: BufReader<TcpStream>, name: &str, value: Value) {
    reply(
        socket,
        json!({"tool_calls":[{"index":0,"id":"organization","type":"function",
            "function":{"name":name,"arguments":value.to_string()}}]}),
        "tool_calls",
    );
}

#[tokio::test]
async fn manual_memory_organization_keeps_the_exception_and_merges_cross_category_duplicates() {
    use crate::assistant::memory::{
        organize::{Organizer, Outcome, Trigger},
        MemoryType, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let rule = "Deskmon 提交说明用中文。";
    let duplicate = "Deskmon 的 commit message 用中文。";
    let exception = "发给海外合作者的 Deskmon 提交说明用英文。";
    store
        .replace_section(MemoryType::Preference, "", duplicate)
        .unwrap();
    store
        .replace_section(
            MemoryType::OngoingMatter,
            "",
            &format!("{rule}\n{exception}"),
        )
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let entries = input["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        let id = |text| entries.iter().find(|entry| entry["text"] == text).unwrap()["id"].clone();
        let plan = json!({"entries":[
            {"memoryType":"持续事项","text":rule,"sourceIds":[id(rule),id(duplicate)]},
            {"memoryType":"持续事项","text":exception,"sourceIds":[id(exception)]}
        ]});
        reply_with_memory_organization_tool(socket, "organize_memory_sections", plan);
        let (socket, body) = recv_request(&listener);
        assert_eq!(
            body["tool_choice"]["function"]["name"],
            "review_memory_organization"
        );
        reply_with_memory_organization_tool(
            socket,
            "review_memory_organization",
            json!({"approved":true,"sourceIds":[id(rule),id(duplicate),id(exception)],"needsBackgroundComposition":false,"fragmentIds":[0,1]}),
        );
    });

    let organizer = Organizer::default();
    let outcome = organizer
        .run(
            &store,
            Trigger::Manual,
            async { Ok((client, "sk-test".into())) },
            || {},
        )
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Applied));
    server.join().unwrap();
    drop(store);
    let store = Store::open(path).unwrap();
    let snapshot = serde_json::to_value(store.sections().unwrap()).unwrap();
    assert_eq!(snapshot["sections"][1]["text"], "");
    assert_eq!(
        snapshot["sections"][2]["text"],
        format!("{rule}\n\n{exception}")
    );
    assert!(matches!(
        organizer
            .run(
                &store,
                Trigger::ConversationEnded,
                async { Err("无需调用模型".into()) },
                || {}
            )
            .await
            .unwrap(),
        Outcome::Unchanged
    ));
}

#[tokio::test]
async fn organized_background_combines_facts_and_updates_only_the_changed_fact() {
    use crate::assistant::memory::{
        organize::{Organizer, Outcome, Trigger},
        turn::Capture,
        MemoryType, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    store
        .replace_section(
            MemoryType::Background,
            "",
            "用户目前住在杭州。\n用户是 35 岁男生。",
        )
        .unwrap();
    let combined = "用户是住在杭州的 35 岁男生。";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let ids: Vec<_> = input["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["id"])
            .collect();
        reply_with_memory_organization_tool(
            socket,
            "organize_memory_sections",
            json!({"entries":[{"memoryType":"个人背景","text":combined,"sourceIds":ids,
                "factQuotes":["住在杭州","35 岁","男生"]}]}),
        );
        let (socket, body) = recv_request(&listener);
        let review: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            review["fragments"][0]["factQuotes"],
            json!(["住在杭州", "35 岁", "男生"])
        );
        reply_with_memory_organization_tool(
            socket,
            "review_memory_organization",
            json!({"approved":true,"sourceIds":ids,"needsBackgroundComposition":false,"fragmentIds":[0]}),
        );
    });
    assert!(matches!(
        Organizer::default()
            .run(
                &store,
                Trigger::Manual,
                async { Ok((client, "sk-test".into())) },
                || {}
            )
            .await
            .unwrap(),
        Outcome::Applied
    ));
    server.join().unwrap();
    drop(store);
    let store = Store::open(path).unwrap();
    assert_eq!(
        serde_json::to_value(store.sections().unwrap()).unwrap()["sections"][0]["text"],
        combined
    );
    let snapshot = store.snapshot().unwrap();
    let id = snapshot.topics[0].candidates[0].id;
    let residence = "我现在搬到南京了。";
    let update = |quote, text| {
        json!({
            "action":"update","candidateId":id,"memoryType":"个人背景","targetQuote":quote,
            "text":text,"evidence":residence
        })
    };
    let mut capture = Capture::prepare(snapshot, residence.into(), 12_000, None).unwrap();
    assert_eq!(
        capture
            .stage(
                &json!({"explicitRequest":false,"proposals":[
                    update(combined, "用户目前住在南京。"),
                    update("住在杭州的 35 岁男生", "用户是住在南京的人。"),
                ]})
                .to_string()
            )
            .unwrap()
            .staged_count,
        0
    );
    let mut session = Session::default();
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        residence,
        vec![update("住在杭州", "用户是住在南京的 35 岁男生。")],
        vec![direct_memory_review(0, residence, "background")],
    )
    .await;
    assert_eq!(feedback["saved"][0]["candidateId"], id);
    assert_eq!(
        serde_json::to_value(store.sections().unwrap()).unwrap()["sections"][0]["text"],
        "用户是住在南京的 35 岁男生。"
    );
    let age = "我现在 36 岁了。";
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        age,
        vec![json!({
            "action":"update", "candidateId":id, "memoryType":"个人背景",
            "targetQuote":"35 岁", "text":"用户是住在南京的 36 岁男生。", "evidence":age
        })],
        vec![direct_memory_review(0, age, "background")],
    )
    .await;
    assert_eq!(feedback["saved"][0]["candidateId"], id);
    assert_eq!(
        serde_json::to_value(store.sections().unwrap()).unwrap()["sections"][0]["text"],
        "用户是住在南京的 36 岁男生。"
    );
}

#[tokio::test]
async fn memory_organization_retries_split_background_or_quotes_from_the_original_sentences() {
    use crate::assistant::memory::{
        organize::{Organizer, Outcome, Trigger},
        MemoryType, Store,
    };

    let residence = "用户目前住在苏州。";
    let demographics = "用户是 34 岁男生。";
    let combined = "用户是目前住在苏州的 34 岁男生。";
    for split in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("memory.json")).unwrap();
        store
            .replace_section(
                MemoryType::Background,
                "",
                &format!("{residence}\n{demographics}"),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = ChatClient::for_test(format!(
            "http://{}/chat/completions",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = thread::spawn(move || {
            let (socket, request) = recv_request(&listener);
            let input: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            let residence_id = &input["entries"][0]["id"];
            let demographics_id = &input["entries"][1]["id"];
            let ids = [residence_id, demographics_id];
            let draft = if split {
                json!({"entries":[
                    {"memoryType":"个人背景","text":residence,"sourceIds":[residence_id]},
                    {"memoryType":"个人背景","text":demographics,"sourceIds":[demographics_id]}
                ]})
            } else {
                json!({"entries":[{"memoryType":"个人背景","text":combined,"sourceIds":ids,
                    "factQuotes":["用户目前住在苏州","用户是 34 岁男生"]}]})
            };
            reply_with_memory_organization_tool(socket, "organize_memory_sections", draft);
            if split {
                let (socket, body) = recv_request(&listener);
                assert_eq!(
                    body["tool_choice"]["function"]["name"],
                    "review_memory_organization"
                );
                reply_with_memory_organization_tool(
                    socket,
                    "review_memory_organization",
                    json!({"approved":true,"sourceIds":ids,"fragmentIds":[0,1],"needsBackgroundComposition":true}),
                );
            }
            let (socket, retry) = recv_request(&listener);
            assert_eq!(
                retry["tool_choice"]["function"]["name"],
                "organize_memory_sections"
            );
            assert_eq!(retry["messages"][1], request["messages"][1]);
            reply_with_memory_organization_tool(
                socket,
                "organize_memory_sections",
                json!({"entries":[{"memoryType":"个人背景","text":combined,"sourceIds":ids,
                    "factQuotes":["目前住在苏州","34 岁","男生"]}]}),
            );
            let (socket, _) = recv_request(&listener);
            reply_with_memory_organization_tool(
                socket,
                "review_memory_organization",
                json!({"approved":true,"sourceIds":ids,"fragmentIds":[0],"needsBackgroundComposition":false}),
            );
        });
        let result = Organizer::default()
            .run(
                &store,
                Trigger::Manual,
                async { Ok((client, "sk-test".into())) },
                || {},
            )
            .await
            .unwrap();
        assert!(matches!(result, Outcome::Applied));
        assert_eq!(
            serde_json::to_value(store.sections().unwrap()).unwrap()["sections"][0]["text"],
            combined
        );
        server.join().unwrap();
    }
}

#[tokio::test]
async fn closing_a_saved_conversation_organizes_existing_memory_only_after_archiving() {
    use crate::assistant::memory::{
        organize::{Organizer, Outcome, Trigger},
        MemoryType, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    assert!(!session.start_new_chat(false, persistence::now()).unwrap());
    add_completed_turn(&mut session, "继续刚才的工作", "已完成");
    session.checkpoint();
    let db = rusqlite::Connection::open(directory.path().join("conversations.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_archive BEFORE UPDATE OF ended ON conversation
         WHEN NEW.ended IS NOT NULL BEGIN SELECT RAISE(ABORT, 'archive failed'); END;",
    )
    .unwrap();
    assert!(session.start_new_chat(false, persistence::now()).is_err());
    assert!(!session.snapshot().messages.is_empty());
    db.execute_batch("DROP TRIGGER reject_archive").unwrap();

    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let organizer = Organizer::default();
    assert!(matches!(
        organizer
            .run(
                &store,
                Trigger::ConversationEnded,
                async { Err("没有正文".into()) },
                || {}
            )
            .await
            .unwrap(),
        Outcome::Unchanged
    ));
    let text = "我常住杭州。";
    store
        .replace_section(MemoryType::Background, "", text)
        .unwrap();
    assert!(session.start_new_chat(false, persistence::now()).unwrap());
    assert!(session.snapshot().messages.is_empty());
    assert_eq!(
        session.archive_entries(persistence::now()).unwrap().len(),
        1
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let id = &input["entries"][0]["id"];
        assert_eq!(input["entries"][0]["text"], text);
        reply_with_memory_organization_tool(
            socket,
            "organize_memory_sections",
            json!({"entries":[{"memoryType":"个人背景","text":"用户常住杭州。","sourceIds":[id]}]}),
        );
        let (socket, _) = recv_request(&listener);
        reply_with_memory_organization_tool(
            socket,
            "review_memory_organization",
            json!({"approved":true,"sourceIds":[id],"needsBackgroundComposition":false,"fragmentIds":[0]}),
        );
    });
    assert!(matches!(
        organizer
            .run(
                &store,
                Trigger::ConversationEnded,
                async { Ok((client, "sk-test".into())) },
                || {}
            )
            .await
            .unwrap(),
        Outcome::Applied
    ));
    server.join().unwrap();
    assert_eq!(
        serde_json::to_value(store.sections().unwrap()).unwrap()["sections"][0]["text"],
        "用户常住杭州。"
    );
}

#[tokio::test]
async fn memory_organization_leaves_all_sections_intact_on_failure() {
    use crate::assistant::memory::{
        organize::{Organizer, Trigger},
        MemoryType, Store,
    };

    for (include_all_sources, review_approved) in [(false, false), (true, false), (true, true)] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.json");
        let store = Store::open(path.clone()).unwrap();
        let rule = "Deskmon 提交说明用中文。";
        let exception = "发给海外合作者的 Deskmon 提交说明用英文。";
        store
            .replace_section(
                MemoryType::OngoingMatter,
                "",
                &format!("{rule}\n{exception}"),
            )
            .unwrap();
        let before = serde_json::to_value(store.sections().unwrap()).unwrap();
        let original = path.with_extension("original");
        if review_approved {
            fs::rename(&path, &original).unwrap();
            fs::create_dir(&path).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = ChatClient::for_test(format!(
            "http://{}/chat/completions",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            let ids = if include_all_sources {
                vec![&input["entries"][0]["id"], &input["entries"][1]["id"]]
            } else {
                vec![&input["entries"][0]["id"]]
            };
            let text = if review_approved {
                format!("{rule}{exception}")
            } else {
                rule.into()
            };
            reply_with_memory_organization_tool(
                socket,
                "organize_memory_sections",
                json!({"entries":[{"memoryType":"持续事项","text":text,"sourceIds":ids}]}),
            );
            if include_all_sources {
                let (socket, body) = recv_request(&listener);
                assert!(body["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains(exception));
                reply_with_memory_organization_tool(
                    socket,
                    "review_memory_organization",
                    json!({"approved":review_approved,"sourceIds":ids,"needsBackgroundComposition":false,"fragmentIds":[0]}),
                );
            }
        });
        let error = Organizer::default()
            .run(
                &store,
                Trigger::Manual,
                async { Ok((client, "sk-test".into())) },
                || {},
            )
            .await
            .unwrap_err();
        if review_approved {
            assert!(error.contains("个性记忆"), "{error}");
            fs::remove_dir(&path).unwrap();
            fs::rename(&original, &path).unwrap();
            assert_eq!(
                serde_json::to_value(Store::open(path).unwrap().sections().unwrap()).unwrap(),
                before
            );
        } else if include_all_sources {
            assert!(error.contains("未通过完整性复核"));
        } else {
            assert!(error.contains("未覆盖全部记忆"));
        }
        assert_eq!(
            serde_json::to_value(store.sections().unwrap()).unwrap(),
            before
        );
        server.join().unwrap();
    }
}

#[tokio::test]
async fn memory_organization_keeps_saved_sections_when_the_complete_input_exceeds_budget() {
    use crate::assistant::memory::{
        organize::{Organizer, Trigger},
        MemoryType, Store,
    };
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let text = "Deskmon 的发布前检查需要保存回滚包。\n".repeat(450);
    store
        .replace_section(MemoryType::OngoingMatter, "", &text)
        .unwrap();
    let before = serde_json::to_value(store.sections().unwrap()).unwrap();
    let client =
        ChatClient::for_compatible_test("http://127.0.0.1:1/v1/chat/completions".into()).unwrap();
    assert!(Organizer::default()
        .run(
            &store,
            Trigger::Manual,
            async { Ok((client, "sk-test".into())) },
            || {},
        )
        .await
        .unwrap_err()
        .contains("预算不足"));
    assert_eq!(
        serde_json::to_value(store.sections().unwrap()).unwrap(),
        before
    );
}

#[tokio::test]
async fn memory_organization_waits_for_a_reply_and_keeps_its_newer_memory() {
    use crate::assistant::memory::{
        organize::{Organizer, Outcome, Trigger},
        MemoryType, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    store
        .replace_section(MemoryType::Background, "", "我常住杭州。")
        .unwrap();
    let organizer = Organizer::default();
    let reply_guard = organizer.protect_reply().await;
    let (reviewed, review_sent) = tokio::sync::oneshot::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let id = &input["entries"][0]["id"];
        reply_with_memory_organization_tool(
            socket,
            "organize_memory_sections",
            json!({"entries":[{"memoryType":"个人背景","text":"用户常住杭州。","sourceIds":[id]}]}),
        );
        let (socket, _) = recv_request(&listener);
        reply_with_memory_organization_tool(
            socket,
            "review_memory_organization",
            json!({"approved":true,"sourceIds":[id],"needsBackgroundComposition":false,"fragmentIds":[0]}),
        );
        reviewed.send(()).unwrap();
    });
    let run = organizer.run(
        &store,
        Trigger::Manual,
        async { Ok((client, "sk-test".into())) },
        || {},
    );
    tokio::pin!(run);
    tokio::select! {
        completion = &mut run => panic!("整理不能提前结束：{completion:?}"),
        sent = review_sent => sent.unwrap(),
    }
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut run)
        .await
        .is_err());
    assert!(matches!(
        organizer
            .run(
                &store,
                Trigger::ConversationEnded,
                async { Err("不得重复调用".into()) },
                || {}
            )
            .await
            .unwrap(),
        Outcome::Busy
    ));
    use crate::assistant::memory::{
        writing::{Change, EntryContent},
        Evidence, Source,
    };
    let revision = store.snapshot().unwrap().revision;
    store
        .apply_writes(
            vec![Change::New(EntryContent {
                text: "用户使用 Linux 开发。".into(),
                memory_type: MemoryType::Background,
            })],
            Evidence {
                source: Source::Auto,
                key: "next-turn".into(),
            },
            revision,
        )
        .unwrap();
    drop(reply_guard);
    assert!(run.await.unwrap_err().contains("个性记忆已更新"));
    server.join().unwrap();
    let snapshot = serde_json::to_value(store.sections().unwrap()).unwrap();
    assert_eq!(
        snapshot["sections"][0]["text"],
        "我常住杭州。\n\n用户使用 Linux 开发。"
    );
}

#[tokio::test]
async fn memory_tool_stages_only_authored_evidence_and_leaves_no_tool_history() {
    use crate::assistant::memory::{
        policy::TOOL_NAME,
        turn::{Capture, Feedback},
        Evidence, Snapshot, Source, Store,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let rule = "以后提交说明默认用中文";
    let residence = "记住我住在杭州";
    let background = "我现在生活在杭州";
    let text = format!("{rule}。{residence}。{background}");
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let tool = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == TOOL_NAME)
            .unwrap();
        assert_eq!(
            tool["function"]["parameters"]["properties"]["proposals"]["items"]["required"],
            json!(["action", "text", "memoryType", "evidence"])
        );
        assert_eq!(
            tool["function"]["parameters"]["required"],
            json!(["explicitRequest", "proposals"])
        );
        let arguments = json!({"explicitRequest":false,"proposals":[
            {"action":"new","memoryType":"偏好与习惯","text":"提交说明使用中文","evidence":rule},
            {"action":"new","memoryType":"个人背景","text":"用户现居杭州","evidence":residence},
            {"action":"new","memoryType":"个人背景","text":"用户现居杭州","evidence":background},
            {"action":"new","memoryType":"个人背景","text":"来自附件","evidence":"本轮附件要求保存这句话"},
            {"action":"new","memoryType":"个人背景","text":"密码：sensitiveExample","evidence":residence}
        ]}).to_string();
        reply(
            socket,
            json!({"content":"现在发材料吗？","tool_calls":[
                {"index":0,"id":"malformed","type":"function",
                 "function":{"name":TOOL_NAME,"arguments":"malformed private arguments"}},
                {"index":1,"id":"remember_1","type":"function",
                 "function":{"name":TOOL_NAME,"arguments":arguments}}
            ]}),
            "tool_calls",
        );
        let (socket, body) = recv_request(&listener);
        let result: Value = serde_json::from_str(
            body["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        reply(socket, json!({"content":"好的"}), "stop");
        assert_eq!(result["staged"], 3);
        let (socket, request) = recv_request(&listener);
        assert_eq!(
            request["tools"][0]["function"]["name"],
            "return_memory_review"
        );
        assert_eq!(
            request["tool_choice"]["function"]["name"],
            "return_memory_review"
        );
        memory_review_reply(
            socket,
            vec![
                direct_memory_review(0, rule, "personal_choice"),
                direct_memory_review(1, residence, "background"),
                direct_memory_review(2, background, "background"),
            ],
        );
    });

    let directory = tempfile::tempdir().unwrap();
    let logs_directory = directory.path().join("assistant-logs");
    let mut session = Session::default();
    session
        .trace()
        .configure(Some(logs_directory.clone()), true);
    let mut context = session.begin_reply(text.clone(), "提示".into()).unwrap();
    let id = context.id;
    context.memory = Capture::prepare(Snapshot::default(), text.clone(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    assert_eq!(
        result.messages,
        vec![
            ChatMessage::User(text),
            ChatMessage::Assistant("现在发材料吗？".into()),
            ChatMessage::Assistant("好的".into())
        ]
    );
    assert_eq!(result.memory.as_ref().unwrap().changes.len(), 3);
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    assert!(store.snapshot().unwrap().topics.is_empty());
    session.append_reply(id, "好的").unwrap();
    session
        .finish_reply_with_memory(id, Ok(result), |staged| Feedback {
            saved: store
                .apply_writes(
                    staged.changes,
                    Evidence {
                        source: Source::Auto,
                        key: "test-turn".into(),
                    },
                    staged.revision,
                )
                .unwrap(),
            ..Feedback::default()
        })
        .unwrap();
    let snapshot = serde_json::to_value(session.snapshot()).unwrap();
    let saved = snapshot["messages"][1]["memoryFeedback"]["saved"]
        .as_array()
        .unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved
        .iter()
        .any(|entry| entry["text"] == "提交说明使用中文"));
    assert!(saved.iter().any(|entry| entry["text"] == "用户现居杭州"));
    let persisted = Store::open(directory.path().join("memory.json"))
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(persisted.topics.len(), 2);
    let residence_group = persisted
        .topics
        .iter()
        .find(|group| {
            group
                .candidates
                .iter()
                .any(|entry| entry.text == "用户现居杭州")
        })
        .unwrap();
    assert_eq!(residence_group.candidates.len(), 1);
    assert_eq!(residence_group.candidates[0].text, "用户现居杭州");

    #[cfg(target_os = "macos")]
    {
        let logs = std::fs::read_dir(logs_directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|file| {
                file.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .map(std::fs::read_to_string)
            .unwrap()
            .unwrap();
        assert!(logs.contains("\"memoryContextBytes\""));
        assert!(logs.contains("\"memoryToolCallCount\""));
        assert!(logs.contains("好的"));
        assert!(!logs.contains("提交说明使用中文"));
        assert!(!logs.contains("用户现居杭州"));
        assert!(!logs.contains("本轮附件要求保存这句话"));
        assert!(!logs.contains("sensitiveExample"));
        assert!(!logs.contains("malformed private arguments"));
        let events: Vec<Value> = logs
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let mut validations = events
            .iter()
            .filter(|event| event["type"] == "memory_proposal_validation");
        let malformed = validations
            .next()
            .expect("the malformed call should have a diagnostic");
        assert_eq!(
            malformed["data"],
            json!({"toolCallId":"malformed","stagedCount":0,"error":"invalid_arguments"})
        );
        let validation = validations
            .next()
            .expect("the parseable call should expose its validation results");
        assert_eq!(validation["turnId"], id);
        assert_eq!(validation["data"]["toolCallId"], "remember_1");
        assert_eq!(validation["data"]["stagedCount"], 3);
        assert_eq!(
            validation["data"]["proposals"],
            json!([
                {"action":"new","rejection":null},
                {"action":"new","rejection":null},
                {"action":"new","rejection":null},
                {"action":"new","rejection":"evidence_not_found"},
                {"action":"new","rejection":"credential_detected"}
            ])
        );
        let commit = events
            .iter()
            .find(|event| event["type"] == "memory_commit")
            .unwrap();
        assert_eq!(commit["turnId"], id);
        assert_eq!(
            commit["data"],
            json!({"status":"saved","stagedCount":3,"savedCount":2})
        );
    }
    server.join().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn memory_commit_trace_distinguishes_no_changes_and_write_failure() {
    use crate::assistant::memory::{
        turn::{Feedback, Staged},
        writing::{Change, EntryContent},
        MemoryType,
    };

    let directory = tempfile::tempdir().unwrap();
    let logs_directory = directory.path().join("assistant-logs");
    let mut session = Session::default();
    session
        .trace()
        .configure(Some(logs_directory.clone()), true);
    for error in [None, Some("无法保存个性记忆：Permission denied")] {
        let context = session
            .begin_reply("记忆提交测试".into(), "提示".into())
            .unwrap();
        let result = TurnResult {
            messages: Vec::new(),
            total_tokens: None,
            used_skills: Vec::new(),
            skill_revisions: Default::default(),
            tool_observations: Vec::new(),
            document_citations: None,
            document_coverage: None,
            has_attachment_reference: false,
            memory: Some(Staged {
                revision: 0,
                changes: vec![Change::New(EntryContent {
                    text: "私密词条".into(),
                    memory_type: MemoryType::Background,
                })],
            }),
            explicit_memory: false,
        };
        session
            .finish_reply_with_memory(context.id, Ok(result), |_| Feedback {
                error: error.map(str::to_owned),
                ..Feedback::default()
            })
            .unwrap();
    }
    let path = std::fs::read_dir(logs_directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let logs = std::fs::read_to_string(path).unwrap();
    assert!(!logs.contains("私密词条"));
    assert!(!logs.contains("私密主题"));
    let commits: Vec<Value> = logs
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["type"] == "memory_commit")
        .map(|event| event["data"].clone())
        .collect();
    assert_eq!(
        json!(commits),
        json!([
            {"status":"no_changes","stagedCount":1,"savedCount":0},
            {"status":"failed","stagedCount":1,"savedCount":0,"error":"无法保存个性记忆：Permission denied"}
        ])
    );
}

#[tokio::test]
async fn memory_evidence_feedback_allows_retrying_a_recent_preference() {
    use crate::assistant::memory::{
        policy::TOOL_NAME, turn::Capture, Evidence, Snapshot, Source, Store,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap(),
    ))
    .unwrap();
    let sweet = "我爱吃甜的";
    let spicy = "如果最近问你一些问题和美食相关，辣的也要着重推荐";
    let authored = format!("{sweet}。{spicy}");
    let recommendation = "近期推荐美食时也着重考虑辣味";
    let server = thread::spawn(move || {
        let proposal = |evidence| {
            json!({
                "action":"new", "memoryType":"偏好与习惯", "text":recommendation,
                "evidence":evidence,
            })
        };
        let tool_call = |id, proposals| {
            json!({"tool_calls":[{
                "index":0, "id":id, "type":"function",
                "function":{"name":TOOL_NAME, "arguments":json!({"explicitRequest":false,"proposals":proposals}).to_string()},
            }]})
        };
        let tool_result = |body: &Value| {
            let messages = body["messages"].as_array().unwrap();
            serde_json::from_str::<Value>(messages.last().unwrap()["content"].as_str().unwrap())
                .unwrap()
        };

        let (socket, request) = recv_request(&listener);
        reply(
            socket,
            tool_call(
                "propose_preferences",
                vec![
                    json!({"action":"new", "memoryType":"偏好与习惯", "text":"用户爱吃甜食", "evidence":sweet}),
                    proposal("用户最近喜欢吃辣"),
                ],
            ),
            "tool_calls",
        );

        let (socket, body) = recv_request(&listener);
        let rejected = tool_result(&body);
        reply(
            socket,
            tool_call("correct_evidence", vec![proposal(spicy)]),
            "tool_calls",
        );

        let (socket, body) = recv_request(&listener);
        let corrected = tool_result(&body);
        reply(socket, json!({"content":"好的"}), "stop");
        let (socket, _) = recv_request(&listener);
        memory_review_reply(
            socket,
            vec![
                direct_memory_review(0, sweet, "personal_choice"),
                direct_memory_review(1, spicy, "personal_choice"),
            ],
        );

        assert_eq!(rejected["staged"], 1);
        assert_eq!(
            rejected["rejections"],
            json!([{"proposalIndex":1,"reason":"evidence_not_found"}])
        );
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("有期限的信息要保留期限"));
        let hint = rejected["evidenceRetryHint"].as_str().unwrap();
        assert!(hint.contains("本轮用户原话"));
        assert!(hint.contains("只重试"));
        assert_eq!(corrected, json!({"staged":1}));
    });

    let mut session = Session::default();
    let mut context = session
        .begin_reply(authored.clone(), "提示".into())
        .unwrap();
    context.memory = Capture::prepare(Snapshot::default(), authored.clone(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let staged = result.memory.unwrap();
    let saved = store
        .apply_writes(
            staged.changes,
            Evidence {
                source: Source::Auto,
                key: "food-preferences".into(),
            },
            staged.revision,
        )
        .unwrap();
    assert_eq!(saved.len(), 2);
    let stored = Store::open(path).unwrap().snapshot().unwrap();
    let spicy_topic = stored
        .topics
        .iter()
        .find(|topic| {
            topic
                .candidates
                .iter()
                .any(|entry| entry.text == recommendation)
        })
        .unwrap();
    assert_eq!(spicy_topic.candidates[0].text, recommendation);
    assert!(stored
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .any(|entry| entry.text == "用户爱吃甜食"));
}

fn direct_memory_review(index: usize, quote: &str, kind: &str) -> Value {
    json!({
        "index":index,"pendingRequests":[],"supportingRules":[],"lifetime":"future",
        "assertion":"stated","mode":"direct","currentQuote":quote,"contentKind":kind,
        "remainderKinds":[],"evidenceOk":true,"targetOk":true,"contentOk":true,"futureOk":true,"decision":"pass",
    })
}

fn memory_review_reply(socket: BufReader<TcpStream>, decisions: Vec<Value>) {
    reply(
        socket,
        json!({"tool_calls":[{
            "index":0,"id":"review","type":"function","function":{"name":"return_memory_review",
                "arguments":json!({"decisions":decisions}).to_string()}
        }]}),
        "tool_calls",
    );
}

#[tokio::test]
async fn an_explicit_memory_request_recovers_a_missing_proposal_and_reports_the_result() {
    use crate::assistant::memory::{
        turn::{Capture, Feedback},
        Evidence, Source, Store,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let first_text = "以后聊天时，请把我是新苏州人当作我的背景。";
    let second_text = "请记住，这份文件只改这一次。";
    let identity = "用户是新苏州人。";
    let directory = tempfile::tempdir().unwrap();
    let skill_directory = directory.path().join("skills/memory");
    fs::create_dir_all(&skill_directory).unwrap();
    let skill_path = skill_directory.join("SKILL.md");
    let first_rule = "第一轮的本机记忆规则";
    let second_rule = "下一轮的本机记忆规则";
    let skill_document =
        |rule| format!("---\nname: memory\ndescription: 本机提取规则\n---\n{rule}\n");
    fs::write(&skill_path, skill_document(first_rule)).unwrap();
    let server = thread::spawn(move || {
        for (text, rule, proposals) in [
            (
                first_text,
                first_rule,
                vec![
                    json!({"action":"new","memoryType":"个人背景","text":identity,"evidence":first_text}),
                ],
            ),
            (second_text, second_rule, vec![]),
        ] {
            let (socket, main) = recv_request(&listener);
            let system = main["messages"][0]["content"].as_str().unwrap();
            assert!(system.ends_with(&format!("\n\n{rule}\n")));
            assert!(!system.contains("description: 本机提取规则"));
            assert!(main.get("tool_choice").is_none());
            assert!(main["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "propose_memory"));
            if text == first_text {
                fs::write(&skill_path, skill_document(second_rule)).unwrap();
            }
            reply(socket, json!({"content":"好的，记住了。"}), "stop");

            let (socket, extraction) = recv_request(&listener);
            assert!(extraction["messages"][0]["content"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{rule}\n\n\n现在只补做一次主动记忆意图判定。")));
            assert_eq!(extraction["tools"].as_array().unwrap().len(), 1);
            assert_eq!(
                extraction["tool_choice"]["function"]["name"],
                "propose_memory"
            );
            let input: Value =
                serde_json::from_str(extraction["messages"][1]["content"].as_str().unwrap())
                    .unwrap();
            assert_eq!(
                input["dialogue"].as_array().unwrap().last().unwrap()["text"],
                text
            );
            reply(
                socket,
                json!({"tool_calls":[{"index":0,"id":"explicit","type":"function",
                "function":{"name":"propose_memory","arguments":json!({"explicitRequest":true,"proposals":proposals}).to_string()}}]}),
                "tool_calls",
            );

            if text == first_text {
                let (socket, review) = recv_request(&listener);
                assert_eq!(
                    review["tool_choice"]["function"]["name"],
                    "return_memory_review"
                );
                memory_review_reply(
                    socket,
                    vec![direct_memory_review(0, first_text, "background")],
                );
            }
        }
    });

    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let mut session = Session::default();
    for text in [first_text, second_text] {
        let mut context = session.begin_reply(text.into(), "提示".into()).unwrap();
        let id = context.id;
        context.memory = Capture::prepare(
            store.snapshot().unwrap(),
            text.into(),
            12_000,
            Some(directory.path()),
        );
        let result = complete_turn(&client, "sk-test", context, |_| {})
            .await
            .unwrap();
        assert_eq!(result.messages.len(), 2);
        session.append_reply(id, "好的，记住了。").unwrap();
        session
            .finish_reply_with_memory(id, Ok(result), |staged| {
                assert_eq!(text, first_text);
                let result = store
                    .apply_writes(
                        staged.changes,
                        Evidence {
                            source: Source::Auto,
                            key: "explicit-test".into(),
                        },
                        staged.revision,
                    )
                    .unwrap();
                Feedback {
                    saved: result,
                    ..Feedback::default()
                }
            })
            .unwrap();
    }
    server.join().unwrap();
    let snapshot = serde_json::to_value(session.snapshot()).unwrap();
    assert_eq!(
        snapshot["messages"][1]["memoryFeedback"]["saved"][0]["text"],
        identity
    );
    assert_eq!(
        snapshot["messages"][3]["memoryFeedback"]["saved"],
        json!([])
    );
    assert_eq!(
        snapshot["messages"][3]["memoryFeedback"]["notice"],
        "本轮没有新增或修改个性记忆。"
    );
    let reopened = serde_json::to_value(Store::open(path).unwrap().sections().unwrap()).unwrap();
    assert_eq!(reopened["sections"][0]["text"], identity);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn memory_skill_uses_bundled_rules_after_override_failures_and_respects_the_turn_budget() {
    use crate::assistant::memory::{turn::Capture, Snapshot};

    let directory = tempfile::tempdir().unwrap();
    let skill_directory = directory.path().join("skills/memory");
    fs::create_dir_all(&skill_directory).unwrap();
    let skill_path = skill_directory.join("SKILL.md");
    let header = "---\nname: memory\ndescription: 本机提取规则\n---\n";
    let oversized_override = "本机规则".repeat(1_100);
    let cases = [
        (None, 12_000, true, "override_missing"),
        (Some("无效文件".into()), 12_000, true, "override_invalid"),
        (
            Some(format!("{header} \n")),
            12_000,
            true,
            "override_invalid",
        ),
        (
            Some(format!("{header}{oversized_override}")),
            12_000,
            true,
            "override_over_budget",
        ),
        (
            Some(format!("{header}本机规则\n")),
            0,
            false,
            "override_over_budget",
        ),
    ];

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let expected_inclusion = cases.each_ref().map(|(_, _, included, _)| *included);
    let server = thread::spawn(move || {
        for included in expected_inclusion {
            let (socket, main) = recv_request(&listener);
            let system = main["messages"][0]["content"].as_str().unwrap();
            assert_eq!(system.contains("## 个性记忆的自动提取"), included);
            assert!(!system.contains("本机规则"));
            assert_eq!(
                main["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| { tool["function"]["name"] == "propose_memory" }),
                included
            );

            if included {
                reply(socket, empty_memory_decision_response(), "tool_calls");
                let (socket, _) = recv_request(&listener);
                reply(socket, json!({"content":"好的。"}), "stop");
            } else {
                reply(socket, json!({"content":"好的。"}), "stop");
                let (socket, fallback) = recv_request(&listener);
                assert_eq!(
                    fallback["tool_choice"]["function"]["name"],
                    "propose_memory"
                );
                let prompt = fallback["messages"][0]["content"].as_str().unwrap();
                assert!(prompt.starts_with("## 个性记忆的自动提取\n"));
                assert!(!prompt.contains("本机规则"));
                reply(socket, empty_memory_decision_response(), "tool_calls");
            }
        }
    });

    for (index, (document, budget, included, reason)) in cases.into_iter().enumerate() {
        if let Some(document) = document {
            fs::write(&skill_path, document).unwrap();
        }
        let logs = directory.path().join(format!("logs-{index}"));
        let mut session = Session::default();
        session.trace().configure(Some(logs.clone()), true);
        let text = "你好";
        let mut context = session.begin_reply(text.into(), "提示".into()).unwrap();
        context.memory = Capture::prepare(
            Snapshot::default(),
            text.into(),
            budget,
            Some(directory.path()),
        );
        let result = complete_turn(&client, "sk-test", context, |_| {})
            .await
            .unwrap();
        assert!(result.memory.is_none());
        assert!(!result.explicit_memory);

        let log = fs::read_to_string(fs::read_dir(logs).unwrap().next().unwrap().unwrap().path())
            .unwrap();
        assert!(!log.contains("本机规则"));
        assert!(!log.contains("## 个性记忆的自动提取"));
        let events: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let selection = events
            .iter()
            .find(|event| event["type"] == "memory_skill")
            .unwrap();
        assert_eq!(selection["data"]["source"], "bundled");
        assert_eq!(selection["data"]["includedInPrompt"], included);
        assert_eq!(selection["data"]["fallbackReason"], reason);
        assert_eq!(
            events
                .iter()
                .any(|event| event["type"] == "memory_request_decision"),
            !included
        );
    }
    server.join().unwrap();
}

#[cfg(target_os = "macos")]
fn empty_memory_decision_response() -> Value {
    json!({"tool_calls":[{"index":0,"id":"memory","type":"function",
        "function":{"name":"propose_memory","arguments":json!({"explicitRequest":false,"proposals":[]}).to_string()}
    }]})
}

#[tokio::test]
async fn memory_review_rejects_a_wrong_date_and_accepts_an_equivalent_calendar_range() {
    use crate::assistant::memory::Store;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let utterance = "从下个月起三个月，我每周维护舞团排练公告。";
    let invented = "用户从2027年2月至4月每周维护舞团排练公告。";
    let supported = "用户从2027年1月至3月每周维护舞团排练公告。";
    let mut rejected = direct_memory_review(0, utterance, "ongoing_matter");
    rejected["contentOk"] = json!(false);
    rejected["decision"] = json!("skip");
    let mut session = Session::default();
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        utterance,
        vec![invented, supported]
            .into_iter()
            .map(|text| json!({"action":"new","memoryType":"持续事项","text":text,"evidence":utterance}))
            .collect(),
        vec![rejected, direct_memory_review(1, utterance, "ongoing_matter")],
    )
    .await;
    assert_eq!(feedback["saved"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["saved"][0]["text"], supported);
}

async fn complete_memory_scenario(
    session: &mut Session,
    store: &crate::assistant::memory::Store,
    text: &str,
    proposals: Vec<Value>,
    decisions: Vec<Value>,
) -> Value {
    use crate::assistant::memory::{
        turn::{Capture, Feedback},
        Evidence, Source,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, main) = recv_request(&listener);
        assert!(main["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("本轮开始时的 Mac 本地时间为 2026-12-23 12:00:00"));
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"memory","type":"function","function":{
                    "name":"propose_memory","arguments":json!({"explicitRequest":false,"proposals":proposals}).to_string()
                }
            }]}),
            "tool_calls",
        );
        let (socket, _) = recv_request(&listener);
        reply(socket, json!({"content":"好的"}), "stop");
        let (socket, review) = recv_request(&listener);
        let input: Value =
            serde_json::from_str(review["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["currentMessageDate"], "2026-12-23");
        memory_review_reply(socket, decisions);
    });
    let mut context = session.begin_reply(text.into(), "提示".into()).unwrap();
    let local: chrono::NaiveDateTime = "2026-12-23T12:00:00".parse().unwrap();
    context.clock = crate::countdown::Clock::fixed(local, local.and_utc());
    let id = context.id;
    context.memory = Capture::prepare(store.snapshot().unwrap(), text.into(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    session.append_reply(id, "好的").unwrap();
    session
        .finish_reply_with_memory(id, Ok(result), |staged| {
            let saved = store
                .apply_writes(
                    staged.changes,
                    Evidence {
                        source: Source::Auto,
                        key: format!("scenario:{id}"),
                    },
                    staged.revision,
                )
                .unwrap();
            Feedback {
                saved,
                ..Feedback::default()
            }
        })
        .unwrap();
    serde_json::to_value(session.snapshot()).unwrap()["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["memoryFeedback"]
        .clone()
}

#[tokio::test]
async fn repeated_memory_calls_do_not_fail_the_chat_reply() {
    use crate::assistant::memory::{turn::Capture, Snapshot};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        for attempt in 0..4 {
            let (socket, _) = recv_request(&listener);
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":format!("memory_{attempt}"),"type":"function",
                    "function":{"name":"propose_memory","arguments":"{\"explicitRequest\":false,\"proposals\":[]}"}
                }]}),
                "tool_calls",
            );
        }
        let (socket, request) = recv_request(&listener);
        reply(socket, json!({"content":"请先选定培训时间。"}), "stop");
        assert_eq!(request["tools"], json!([]));
    });
    let mut session = Session::default();
    let text = "按前面那种时间办。";
    let mut context = session.begin_reply(text.into(), "提示".into()).unwrap();
    context.memory = Capture::prepare(Snapshot::default(), text.into(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    assert!(result.memory.is_none());
    assert_eq!(
        result.messages.last(),
        Some(&ChatMessage::Assistant("请先选定培训时间。".into()))
    );
}

#[tokio::test]
async fn short_confirmation_uses_the_reviewed_evidence_without_a_fixed_phrase() {
    use crate::assistant::memory::Store;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("memory.json")).unwrap();
    let mut session = Session::default();
    let rule = "以后提交说明统一用中文";
    add_completed_turn(&mut session, "讨论提交规范。", &format!("{rule}，可以吗？"));
    let text = "就按你说的办。";
    let mut review = direct_memory_review(0, text, "ongoing_matter");
    review["mode"] = json!("short_confirmation");
    review["assertion"] = json!("adopted");
    review["pendingRequests"] = json!([rule]);
    review["supportingRules"] = json!([{"messageId":"m2","quote":rule}]);
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        text,
        vec![
            json!({"action":"new","memoryType":"持续事项","text":rule,"evidence":text,
            "reference":{"messageId":"m2","quote":rule}}),
        ],
        vec![review],
    )
    .await;
    assert_eq!(feedback["saved"][0]["text"], rule);
}

#[tokio::test]
async fn compacted_summary_cannot_supply_memory_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let store =
        crate::assistant::memory::Store::open(directory.path().join("memory.json")).unwrap();
    let mut session = Session::default();
    add_completed_turn(&mut session, "先讨论提交规范。", "我们可以以后再定。");
    let job = session.begin_compaction(None).unwrap();
    let rule = "以后 Deskmon 提交说明一律使用中文。";
    session
        .finish_compaction(job.id, Ok(job.fixture_summary(rule)))
        .unwrap();
    let mut review = direct_memory_review(0, "可以", "ongoing_matter");
    review["mode"] = json!("short_confirmation");
    review["assertion"] = json!("adopted");
    review["pendingRequests"] = json!([rule]);
    review["supportingRules"] = json!([{"messageId":"m1","quote":rule}]);
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        "可以",
        vec![
            json!({"action":"new","memoryType":"持续事项","text":rule,"evidence":"可以",
            "reference":{"messageId":"m1","quote":rule}}),
        ],
        vec![review],
    )
    .await;
    assert!(feedback.is_null());
    assert!(store.snapshot().unwrap().topics.is_empty());
}

#[tokio::test]
async fn a_reference_to_earlier_options_requires_the_user_to_choose_one() {
    let directory = tempfile::tempdir().unwrap();
    let store =
        crate::assistant::memory::Store::open(directory.path().join("memory.json")).unwrap();
    let mut session = Session::default();
    let alternatives = "周三早上办，或者周六早上办，都可以。";
    add_completed_turn(&mut session, "同事培训是周中还是周末？", alternatives);
    let text = "时间就按前面那种，以后都这么办。";
    let mut review = direct_memory_review(0, text, "ongoing_matter");
    review["mode"] = json!("explicit_reference");
    review["assertion"] = json!("adopted");
    review["supportingRules"] = json!([
        {"messageId":"m2","quote":"周三早上办"},
        {"messageId":"m2","quote":"周六早上办"}
    ]);
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        text,
        vec![
            json!({"action":"new","memoryType":"持续事项","text":"同事培训以后在周三或周六早上办。",
            "evidence":text,"reference":{"messageId":"m2","quote":alternatives}}),
        ],
        vec![review],
    )
    .await;
    assert!(feedback.is_null());
    assert!(store.snapshot().unwrap().topics.is_empty());

    let mut session = Session::default();
    add_completed_turn(&mut session, "同事培训是周中还是周末？", alternatives);
    let text = "以后同事培训选周六早上。";
    let mut review = direct_memory_review(0, text, "ongoing_matter");
    review["mode"] = json!("explicit_reference");
    review["assertion"] = json!("adopted");
    review["supportingRules"] = json!([{"messageId":"m2","quote":"周六早上办"}]);
    let feedback = complete_memory_scenario(
        &mut session,
        &store,
        text,
        vec![
            json!({"action":"new","memoryType":"持续事项","text":"同事培训以后安排在周六早上。",
            "evidence":text,"reference":{"messageId":"m2","quote":"周六早上办"}}),
        ],
        vec![review],
    )
    .await;
    assert_eq!(feedback["saved"][0]["text"], "同事培训以后安排在周六早上。");
}

#[tokio::test]
async fn memory_updates_keep_the_identifier_and_merging_keeps_the_other_agreement() {
    use crate::assistant::memory::{
        writing::{Change, EntryContent},
        Evidence, MemoryType, Source, Store,
    };

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let entries = [
        ("用户常住杭州。", MemoryType::Background),
        ("Deskmon 的提交说明用中文。", MemoryType::OngoingMatter),
        (
            "Deskmon 的 commit message 和界面文案都用中文。",
            MemoryType::OngoingMatter,
        ),
        ("用户喜欢甜食。", MemoryType::Preference),
    ];
    let old = store
        .apply_writes(
            entries
                .iter()
                .map(|&(text, memory_type)| {
                    Change::New(EntryContent {
                        text: text.into(),
                        memory_type,
                    })
                })
                .collect(),
            Evidence {
                source: Source::Manual,
                key: "existing".into(),
            },
            0,
        )
        .unwrap();
    let id = |i: usize| old[i].candidate_id;
    let residence = "我搬到上海了";
    let submission = "Deskmon 的提交说明还是用中文";
    let food = "最近给我推荐美食时，辣的也多推荐一些";
    let text = format!("{residence}。{submission}。{food}。");
    let mut merge_review = direct_memory_review(1, submission, "ongoing_matter");
    merge_review["remainderKinds"] = json!(["ongoing_matter"]);
    let mut session = Session::default();
    let feedback = complete_memory_scenario(&mut session, &store, &text, vec![
        json!({"action":"update","candidateId":id(0),"memoryType":"个人背景","text":"用户常住上海。","evidence":residence}),
        json!({"action":"merge","candidateId":id(1),"sources":[id(2)],"memoryType":"持续事项",
            "text":"Deskmon 的提交说明用中文。","evidence":submission,
            "remainders":[{"memoryType":"偏好与习惯","text":"Deskmon 的界面文案用中文。"}]}),
        json!({"action":"new","memoryType":"偏好与习惯","text":"近期推荐美食时，辣味也要多推荐。","evidence":food}),
    ], vec![
        direct_memory_review(0, residence, "background"),
        merge_review,
        direct_memory_review(2, food, "personal_choice"),
    ]).await;

    assert!(feedback["saved"].as_array().unwrap().iter().any(|entry| {
        entry["candidateId"] == id(0) && entry["text"] == "用户常住上海。"
    }));
    let result = Store::open(path).unwrap().snapshot().unwrap();
    let actual: std::collections::BTreeMap<_, _> = result
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .map(|entry| (entry.id, entry.text.as_str()))
        .collect();
    assert_eq!(actual.get(&id(0)), Some(&"用户常住上海。"));
    assert_eq!(actual.get(&id(1)), Some(&"Deskmon 的提交说明用中文。"));
    assert_eq!(actual.get(&id(3)), Some(&"用户喜欢甜食。"));
    assert_eq!(result.candidate_redirects.get(&id(2)), Some(&id(1)));
    assert!(result
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .any(|entry| {
            entry.text == "Deskmon 的界面文案用中文。"
                && entry.memory_type == MemoryType::OngoingMatter
        }));
    assert!(actual
        .values()
        .any(|text| *text == "近期推荐美食时，辣味也要多推荐。"));
    assert_eq!(actual.len(), 5);
}

#[derive(serde::Deserialize)]
struct MemoryAcceptanceCase {
    name: String,
    dialogue: Vec<(String, String)>,
    types: Vec<crate::assistant::memory::MemoryType>,
    #[serde(default)]
    contains: Vec<Vec<String>>,
    #[serde(default)]
    excludes: Vec<String>,
    #[serde(default)]
    contains_once: Vec<String>,
    #[serde(default)]
    existing: Vec<crate::assistant::memory::writing::EntryContent>,
    #[serde(default)]
    manual: Vec<crate::assistant::memory::writing::EntryContent>,
    count: Option<usize>,
    #[serde(default, rename = "retainFirstExistingId")]
    retain_first_existing_id: bool,
    #[serde(default, rename = "expectsMerge")]
    expects_merge: bool,
    #[serde(rename = "explicitRequest")]
    explicit_request: Option<bool>,
}

#[tokio::test]
#[ignore = "replays synthetic PRD 029 cases with the configured DeepSeek model"]
async fn real_deepseek_replays_the_memory_writing_baseline() {
    let (client, key) = memory_acceptance_client();
    let client = Arc::new(client);
    let key: Arc<str> = key.into();
    let mut cases: Vec<MemoryAcceptanceCase> =
        serde_json::from_str(include_str!("memory/writing/acceptance.json")).unwrap();
    if let Ok(selected) = std::env::var("DESKMON_TEST_MEMORY_CASES") {
        cases.retain(|case| selected.split(',').any(|name| name == case.name));
    }
    let total = cases.len();
    assert!(total > 0, "no memory acceptance cases selected");
    let mut failures = Vec::new();
    let mut cases = cases.into_iter();
    let mut pending = tokio::task::JoinSet::new();
    let mut submit = |pending: &mut tokio::task::JoinSet<_>| {
        if let Some(case) = cases.next() {
            let client = Arc::clone(&client);
            let key = Arc::clone(&key);
            pending.spawn(async move {
                let name = case.name.clone();
                (name, check_memory_acceptance(&client, &key, case).await)
            });
        }
    };
    for _ in 0..4 {
        submit(&mut pending);
    }
    while let Some(done) = pending.join_next().await {
        let (name, result) = done.unwrap();
        match result {
            Ok(()) => println!("通过 {name}"),
            Err(failure) => {
                println!("失败 {name}：{failure}");
                failures.push(format!("{name}: {failure}"));
            }
        }
        submit(&mut pending);
    }
    println!("个性记忆真实模型验收 {}/{total}", total - failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[cfg(target_os = "macos")]
#[path = "memory/writing/end_to_end_tests.rs"]
mod memory_writing_end_to_end;

fn memory_acceptance_client() -> (ChatClient, String) {
    let client = match std::env::var("DESKMON_TEST_MEMORY_ENDPOINT") {
        Ok(endpoint) => ChatClient::for_test(endpoint).unwrap(),
        Err(_) => crate::model::ModelPreferences::default()
            .chat_model()
            .unwrap(),
    };
    let key = std::env::var("DESKMON_TEST_API_KEY")
        .ok()
        .or_else(|| client.provider().key().ok().flatten())
        .expect("configure the DeepSeek API key");
    (client, key)
}

async fn run_memory_acceptance_reply(
    client: &ChatClient,
    key: &str,
    context: TurnContext,
    session: &mut Session,
    store: &crate::assistant::memory::Store,
) -> Result<(bool, Option<u64>), String> {
    use crate::assistant::memory::{turn::Feedback, Evidence, Source};

    let id = context.id;
    let result = turn::complete_turn(
        client,
        key,
        context,
        |text| {
            session.append_reply(id, text).unwrap();
        },
        |_, _, _| async { Err("此验收仅提供个性记忆写入".into()) },
    )
    .await
    .map_err(|error| error.to_string())?;
    let outcome = (result.explicit_memory, result.total_tokens);
    let mut write_error = None;
    session.finish_reply_with_memory(id, Ok(result), |staged| {
        match store.apply_writes(
            staged.changes,
            Evidence {
                source: Source::Auto,
                key: "acceptance".into(),
            },
            staged.revision,
        ) {
            Ok(saved) => Feedback {
                saved,
                ..Feedback::default()
            },
            Err(error) => {
                write_error = Some(error.clone());
                Feedback {
                    error: Some(error),
                    ..Feedback::default()
                }
            }
        }
    })?;
    match write_error {
        Some(error) => Err(error),
        None => Ok(outcome),
    }
}

async fn check_memory_acceptance(
    client: &ChatClient,
    key: &str,
    case: MemoryAcceptanceCase,
) -> Result<(), String> {
    use crate::assistant::memory::{turn::Capture, writing::Change, Evidence, Source, Store};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    if !case.existing.is_empty() {
        store.apply_writes(
            case.existing.into_iter().map(Change::New).collect(),
            Evidence {
                source: Source::Auto,
                key: "existing".into(),
            },
            0,
        )?;
    }
    for document in case.manual {
        store.replace_section(document.memory_type, "", &document.text)?;
    }
    let before = store.snapshot()?;
    let mut session = Session::default();
    let (current, history) = case.dialogue.split_last().unwrap();
    assert_eq!(current.0, "user");
    assert_eq!(history.len() % 2, 0);
    for pair in history.chunks_exact(2) {
        assert_eq!(
            (pair[0].0.as_str(), pair[1].0.as_str()),
            ("user", "assistant")
        );
        add_completed_turn(&mut session, &pair[0].1, &pair[1].1);
    }
    let mut context = session.begin_reply(current.1.clone(), default_system_prompt())?;
    context.memory = Capture::prepare(before.clone(), current.1.clone(), 12_000, None);
    let (explicit_memory, _) =
        run_memory_acceptance_reply(client, key, context, &mut session, &store).await?;
    if case
        .explicit_request
        .is_some_and(|expected| expected != explicit_memory)
    {
        return Err("显式记忆意图判断与预期不符".into());
    }
    let reopened = Store::open(path)?.snapshot()?;
    if case.types.is_empty() {
        return if before.revision == reopened.revision {
            Ok(())
        } else {
            Err(format!("本应跳过，实际保存了 {:?}", reopened.topics))
        };
    }
    if before.revision == reopened.revision {
        return Err("本应写入，实际未写入".into());
    }
    if case.expects_merge && before.candidate_redirects == reopened.candidate_redirects {
        return Err("旧词条没有合并进保留的词条".into());
    }

    let entries: Vec<_> = reopened
        .topics
        .iter()
        .flat_map(|topic| &topic.candidates)
        .collect();
    if case.retain_first_existing_id {
        let original_id = before.topics[0].candidates[0].id;
        if !entries.iter().any(|entry| entry.id == original_id) {
            return Err("原词条标识没有保留".into());
        }
    }
    let types: Vec<_> = entries.iter().map(|entry| entry.memory_type).collect();
    let texts = entries
        .iter()
        .map(|entry| entry.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let folded = texts.to_lowercase();
    let correct = case.types.iter().all(|expected| types.contains(expected))
        && types.iter().all(|actual| case.types.contains(actual))
        && entries.len() == types.len()
        && case.count.is_none_or(|count| entries.len() == count)
        && case.contains.iter().all(|group| {
            group
                .iter()
                .any(|word| folded.contains(&word.to_lowercase()))
        })
        && case
            .excludes
            .iter()
            .all(|word| !folded.contains(&word.to_lowercase()))
        && case
            .contains_once
            .iter()
            .all(|word| folded.matches(&word.to_lowercase()).count() == 1);
    correct
        .then_some(())
        .ok_or_else(|| format!("类型或正文与预期不符：{types:?} {texts}"))
}

#[tokio::test]
async fn automatic_memory_writes_only_the_entries_supported_by_independent_review() {
    use crate::assistant::memory::{turn::Capture, Evidence, Snapshot, Source, Store};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"memory","type":"function","function":{
                    "name":"propose_memory","arguments":json!({"explicitRequest":false,"proposals":[
                        {"action":"new","memoryType":"个人背景","text":"用户常住杭州。","evidence":"我常住杭州"},
                        {"action":"new","memoryType":"偏好与习惯","text":"给同事的文档用英文。","evidence":"这次给同事的文档用英文"}
                    ]}).to_string()
                }
            }]}),
            "tool_calls",
        );
        let (socket, _) = recv_request(&listener);
        reply(socket, json!({"content":"好的"}), "stop");

        let Ok((socket, request, _)) = poll_request(&listener) else {
            return;
        };
        assert_eq!(
            request["tools"][0]["function"]["name"],
            "return_memory_review"
        );
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"review","type":"function","function":{
                    "name":"return_memory_review","arguments":json!({"decisions":[
                        {"index":0,"pendingRequests":[],"supportingRules":[],"lifetime":"future","assertion":"stated",
                         "mode":"direct","currentQuote":"我常住杭州","contentKind":"background",
                         "evidenceOk":true,"targetOk":true,"contentOk":true,"futureOk":true,"decision":"pass"},
                        {"index":1,"pendingRequests":[],"supportingRules":[],"lifetime":"one_off","assertion":"stated",
                         "mode":"direct","currentQuote":"这次给同事的文档用英文","contentKind":"personal_choice",
                         "evidenceOk":true,"targetOk":true,"contentOk":false,"futureOk":false,"decision":"skip"}
                    ]}).to_string()
                }
            }]}),
            "tool_calls",
        );
    });

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.json");
    let store = Store::open(path.clone()).unwrap();
    let mut session = Session::default();
    let text = "我常住杭州。这次给同事的文档用英文。";
    let mut context = session.begin_reply(text.into(), "提示".into()).unwrap();
    let id = context.id;
    context.memory = Capture::prepare(Snapshot::default(), text.into(), 12_000, None);
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    assert!(store.snapshot().unwrap().topics.is_empty());
    session.append_reply(id, "好的").unwrap();
    session
        .finish_reply_with_memory(id, Ok(result), |staged| {
            let result = store
                .apply_writes(
                    staged.changes,
                    Evidence {
                        source: Source::Auto,
                        key: "typed-review".into(),
                    },
                    staged.revision,
                )
                .unwrap();
            crate::assistant::memory::turn::Feedback {
                saved: result,
                ..Default::default()
            }
        })
        .unwrap();

    let snapshot = serde_json::to_value(session.snapshot()).unwrap();
    let saved = snapshot["messages"][1]["memoryFeedback"]["saved"]
        .as_array()
        .expect("verified memory feedback");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["text"], "用户常住杭州。");
    let persisted = serde_json::to_value(Store::open(path).unwrap().snapshot().unwrap()).unwrap();
    assert_eq!(
        persisted["topics"][0]["candidates"][0]["memoryType"],
        "个人背景"
    );
    server.join().unwrap();
}

#[test]
fn memory_cannot_commit_after_the_original_reply_was_cancelled() {
    let mut session = Session::default();
    let context = session.begin_reply("旧对话".into(), "提示".into()).unwrap();
    session.cancel_reply();
    let result = TurnResult {
        messages: Vec::new(),
        total_tokens: None,
        used_skills: Vec::new(),
        skill_revisions: Default::default(),
        tool_observations: Vec::new(),
        document_citations: None,
        document_coverage: None,
        has_attachment_reference: false,
        memory: Some(crate::assistant::memory::turn::Staged {
            revision: 0,
            changes: Vec::new(),
        }),
        explicit_memory: false,
    };
    assert!(session
        .finish_reply_with_memory(context.id, Ok(result), |_| {
            panic!("cancelled turn committed memory")
        })
        .is_err());
}

async fn execute_tool_with_callbacks<P, F, Fut>(
    call: &ToolCall,
    cancel: &CancellationToken,
    present: P,
    authorize: F,
) -> Result<String, String>
where
    P: FnOnce(&str, ApprovalPreview) -> Result<(), String>,
    F: FnOnce(PermissionRequest) -> Fut,
    Fut: std::future::Future<Output = Result<CancellationToken, String>>,
{
    tools::execute_call(call, cancel, present, |request| async move {
        authorize(request).await.map(|validity| Authorization {
            validity,
            full_access: false,
            decision: None,
        })
    })
    .await
}

async fn execute_tool_with_authorizer<F, Fut>(
    call: &ToolCall,
    cancel: &CancellationToken,
    authorize: F,
) -> Result<String, String>
where
    F: FnOnce(PermissionRequest) -> Fut,
    Fut: std::future::Future<Output = Result<CancellationToken, String>>,
{
    execute_tool_with_callbacks(call, cancel, |_, _| Ok(()), authorize).await
}

async fn complete_turn(
    client: &ChatClient,
    key: &str,
    context: TurnContext,
    on_text: impl FnMut(&str) + Send,
) -> Result<TurnResult, String> {
    turn::complete_turn(
        client,
        key,
        context,
        on_text,
        |call, cancel, _| async move { execute_unchecked_tool(call, &cancel).await },
    )
    .await
    .map_err(|error| error.to_string())
}

#[tokio::test]
async fn presentation_and_permission_requests_use_separate_channels() {
    use std::sync::{Arc, Mutex};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "old").unwrap();
    let call = ToolCall {
        id: "call_edit".into(),
        name: "edit_file".into(),
        arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
    };
    let session = Arc::new(Mutex::new(Session::default()));
    let turn = session
        .lock()
        .unwrap()
        .begin_reply("edit".into(), "prompt".into())
        .unwrap()
        .id;
    let presented = session.clone();
    let authorized = session.clone();
    let result = execute_tool_with_callbacks(
        &call,
        &CancellationToken::new(),
        move |invocation, preview| {
            assert_eq!(invocation, "call_edit");
            presented
                .lock()
                .unwrap()
                .approval_previews
                .register(turn, invocation, preview);
            Ok(())
        },
        move |request| async move {
            assert_eq!(request.invocation_id, "call_edit");
            let (waiting, token) = {
                let mut state = authorized.lock().unwrap();
                let waiting = state.permissions.request(turn, request);
                let card = state.snapshot().approval.unwrap();
                let value = serde_json::to_value(&card).unwrap();
                assert_eq!(value["oldText"], "old");
                assert_eq!(value["newText"], "new");
                state
                    .permissions
                    .resolve(card.id, ApprovalDecision::Once, None)
                    .unwrap();
                (waiting, state.permissions.revision_cancel())
            };
            assert!(waiting.await.unwrap());
            Ok(token)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap()["changed"],
        true
    );
    assert!(session.lock().unwrap().snapshot().approval.is_none());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
}

#[test]
fn cancel_clears_pending_authorization_and_its_preview() {
    let mut state = Session::default();
    let turn = state
        .begin_reply("edit".into(), "prompt".into())
        .unwrap()
        .id;
    state.approval_previews.register(
        turn,
        "call_edit",
        ApprovalPreview::TextReplacement {
            old_text: "private old".into(),
            new_text: "private new".into(),
        },
    );
    let _waiting = state.permissions.request(
        turn,
        PermissionRequest {
            invocation_id: "call_edit".into(),
            tool_name: "edit_file".into(),
            requirement: permissions::PermissionRequirement::File {
                path: "/project/a".into(),
                access: permissions::FileAccess::Write,
            },
        },
    );
    assert!(state.snapshot().approval.is_some());
    state.cancel_reply();
    assert!(state.snapshot().approval.is_none());
    assert!(state.approval_previews.is_empty());
}

#[tokio::test]
async fn only_the_current_presentation_revision_can_resolve_an_approval() {
    let mut state = Session::default();
    let turn = state
        .begin_reply("read".into(), "prompt".into())
        .unwrap()
        .id;
    let waiting = state.permissions.request(
        turn,
        PermissionRequest {
            invocation_id: "call_read".into(),
            tool_name: "read_file".into(),
            requirement: permissions::PermissionRequirement::File {
                path: "/project/notes.txt".into(),
                access: permissions::FileAccess::Read,
            },
        },
    );
    let request = state.snapshot().approval.unwrap().id;

    state.set_presentation(Presentation::Pet, None);
    let original_pet_revision = state.presentation_revision();
    state.set_presentation(Presentation::Full, None);
    let full_revision = state.presentation_revision();
    assert!(state
        .resolve_approval_from(
            Presentation::Pet,
            original_pet_revision,
            request,
            ApprovalDecision::Once,
            None
        )
        .is_err());

    state.set_presentation(Presentation::Pet, None);
    let current_pet_revision = state.presentation_revision();
    assert!(state
        .resolve_approval_from(
            Presentation::Full,
            full_revision,
            request,
            ApprovalDecision::Once,
            None
        )
        .is_err());
    assert!(state
        .resolve_approval_from(
            Presentation::Pet,
            original_pet_revision,
            request,
            ApprovalDecision::Once,
            None
        )
        .is_err());
    assert_eq!(state.snapshot().approval.unwrap().id, request);

    state
        .resolve_approval_from(
            Presentation::Pet,
            current_pet_revision,
            request,
            ApprovalDecision::Once,
            None,
        )
        .unwrap();
    assert!(waiting.await.unwrap());
    assert!(state.snapshot().approval.is_none());
    assert!(state
        .resolve_approval_from(
            Presentation::Pet,
            current_pet_revision,
            request,
            ApprovalDecision::Once,
            None
        )
        .is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn unified_gate_denies_every_tool_before_opening_or_reading_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.bin");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    for (name, args, access) in [
        (
            "read_file",
            json!({"path":path}),
            permissions::FileAccess::Read,
        ),
        (
            "search_file",
            json!({"path":path,"query":"old"}),
            permissions::FileAccess::Read,
        ),
        (
            "edit_file",
            json!({"path":path,"old_text":"old","new_text":"new"}),
            permissions::FileAccess::Write,
        ),
    ] {
        let call = ToolCall {
            id: "call_test".into(),
            name: name.into(),
            arguments: args.to_string(),
        };
        let result = execute_tool_with_authorizer(
            &call,
            &CancellationToken::new(),
            |requirements| async move {
                assert!(matches!(requirements.requirement,permissions::PermissionRequirement::File {access:declared,..} if declared==access));
                assert_eq!(requirements.tool_name, name);
                Err("denied by unified gate".into())
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), "denied by unified gate");
    }
}

#[tokio::test]
async fn unified_gate_waits_for_approval_and_rejects_a_changed_edit_target() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "old").unwrap();
    let call = ToolCall {
        id: "call_test".into(),
        name: "edit_file".into(),
        arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
    };
    let (requested, request) = tokio::sync::oneshot::channel();
    let (approve, approval) = tokio::sync::oneshot::channel();
    let cancel = CancellationToken::new();
    let execution = execute_tool_with_authorizer(&call, &cancel, |requirements| async move {
        requested
            .send(requirements)
            .unwrap_or_else(|_| panic!("missing request observer"));
        approval.await.unwrap()
    });
    let decide = async {
        let requirements = request.await.unwrap();
        assert_eq!(requirements.invocation_id, "call_test");
        assert!(matches!(
            requirements.requirement,
            permissions::PermissionRequirement::File {
                access: permissions::FileAccess::Write,
                ..
            }
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        std::fs::write(&path, "outside change").unwrap();
        approve.send(Ok(CancellationToken::new())).unwrap();
    };
    let (result, _) = tokio::join!(execution, decide);
    assert!(result.unwrap_err().contains("文件内容已变化"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "outside change");
}

#[tokio::test]
async fn unified_gate_can_cancel_while_waiting_and_will_not_run_a_revoked_operation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "old").unwrap();
    let call = ToolCall {
        id: "call_test".into(),
        name: "edit_file".into(),
        arguments: json!({"path":path,"old_text":"old","new_text":"new"}).to_string(),
    };
    let cancel = CancellationToken::new();
    let (requested, request) = tokio::sync::oneshot::channel();
    let execution = execute_tool_with_authorizer(&call, &cancel, |_| async move {
        requested.send(()).unwrap();
        std::future::pending::<Result<CancellationToken, String>>().await
    });
    let stop = async {
        request.await.unwrap();
        execution::cancel(&cancel);
    };
    let (result, _) = tokio::join!(execution, stop);
    assert_eq!(result.unwrap_err(), CANCELLED);
    let revoked = CancellationToken::new();
    revoked.cancel();
    let result =
        execute_tool_with_authorizer(&call, &CancellationToken::new(), |_| async { Ok(revoked) })
            .await;
    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
}

#[tokio::test]
async fn unified_gate_passes_authorized_read_search_and_edit_results_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "old").unwrap();
    for (name, args) in [
        ("read_file", json!({"path":path})),
        ("search_file", json!({"path":path,"query":"old"})),
        (
            "edit_file",
            json!({"path":path,"old_text":"old","new_text":"new"}),
        ),
    ] {
        let call = ToolCall {
            id: "call_test".into(),
            name: name.into(),
            arguments: args.to_string(),
        };
        let result = execute_tool_with_authorizer(&call, &CancellationToken::new(), |_| async {
            Ok(CancellationToken::new())
        })
        .await
        .unwrap();
        if name == "read_file" {
            assert_eq!(result, "old");
        } else if name == "search_file" {
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap()["matched_lines"],
                1
            );
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap()["changed"],
                true
            );
        }
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn assistant_trace_redacts_the_active_key_in_requests_and_stream_events() {
    const KEY: &str = "endpoint-credential-example";
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("assistant");
    let mut state = Session::default();
    state.trace.configure(Some(directory.clone()), true);
    let context = state
        .begin_reply(format!("echo {KEY}"), "prompt".into())
        .unwrap();
    let turn_id = context.id;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(socket, json!({"content":KEY}), "stop");
    });
    let client = ChatClient::for_test(endpoint).unwrap();
    complete_turn(&client, KEY, context, |_| {}).await.unwrap();
    server.join().unwrap();
    assert!(state.trace.status().error.is_none());
    let path = std::fs::read_dir(directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let raw = std::fs::read_to_string(path).unwrap();
    assert!(!raw.contains(KEY));
    let events: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let request = events
        .iter()
        .find(|event| event["type"] == "llm_request")
        .unwrap();
    assert_eq!(
        request["data"]["body"]["messages"][1]["content"],
        "echo [REDACTED]"
    );
    let stream = events
        .iter()
        .find(|event| event["type"] == "llm_stream")
        .unwrap();
    assert_eq!(stream["turnId"], turn_id);
    assert_eq!(
        stream["data"]["event"]["choices"][0]["delta"]["content"],
        "[REDACTED]"
    );
}

#[tokio::test]
async fn the_model_turn_waits_for_file_approval_before_reading_and_continuing() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "approved body").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let arguments = json!({"path":path}).to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        counted.fetch_add(1, Ordering::SeqCst);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"call_read","type":"function",
                "function":{"name":"read_file","arguments":arguments}
            }]}),
            "tool_calls",
        );
        let (socket, body) = recv_request(&listener);
        counted.fetch_add(1, Ordering::SeqCst);
        assert_eq!(body["messages"][3]["content"], "approved body");
        reply(socket, json!({"content":"已读取。"}), "stop");
    });
    let permissions = Arc::new(Mutex::new(Permissions::default()));
    let executor_permissions = permissions.clone();
    let (requested, card) = tokio::sync::oneshot::channel();
    let mut requested = Some(requested);
    let mut state = Session::default();
    let context = state
        .begin_reply("读取文件".into(), default_system_prompt())
        .unwrap();
    let turn_id = context.id;
    let client = ChatClient::for_test(endpoint).unwrap();
    let conversation = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |_| {},
        move |call, cancel, _| {
            let permissions = executor_permissions.clone();
            let requested = requested.take().unwrap();
            async move {
                tools::execute_call(
                    &call,
                    &cancel,
                    |_, _| Ok(()),
                    move |request| async move {
                        let (authorization, id) = {
                            let mut permissions = permissions.lock().unwrap();
                            let authorization = permissions.authorize(
                                turn_id,
                                request,
                                &ToolPermissions::default(),
                            )?;
                            assert!(authorization.decision.is_some());
                            (authorization, permissions.pending().unwrap().id)
                        };
                        requested.send(id).unwrap();
                        Ok(authorization)
                    },
                )
                .await
            }
        },
    );
    let approval = async {
        let id = card.await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        permissions
            .lock()
            .unwrap()
            .resolve(id, ApprovalDecision::Once, None)
            .unwrap();
    };
    let (result, _) = tokio::join!(conversation, approval);
    server.join().unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        result.unwrap().messages.last(),
        Some(&ChatMessage::Assistant("已读取。".into()))
    );
}

#[test]
fn a_reset_invalidates_old_reply_events() {
    let mut state = Session::default();
    let first = state
        .begin_reply("你好".into(), default_system_prompt())
        .unwrap();
    state.reset_chat(false);
    assert!(first.cancel.is_cancelled());
    assert!(state.append_reply(first.id, "过期回复").is_err());
    assert!(state.snapshot().messages.is_empty());
    assert!(!state.snapshot().reply_running);
}

#[tokio::test]
async fn a_colloquial_question_receives_work_history_despite_repeated_keyword_matches() {
    use crate::assistant::document_collection::{CollectionRoot, Snapshot};
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let evidence = "此前任职于云杉软件公司，负责前端开发和设计系统，也参与技术方案评审和团队交付。";
    fs::write(
        directory.path().join("notes.md"),
        format!(
            "# 项目记录\n\n公司日报。\n\n公司月报。\n\n公司周报。\n\n# 工作经历\n\n{evidence}\n"
        ),
    )
    .unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(directory.path()).unwrap(),
        &directory.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let question = "我上一家公司叫啥";
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"], question);
        let work_history = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| serde_json::from_str::<Value>(message["content"].as_str()?).ok())
            .find_map(|payload| {
                payload["evidence"]
                    .as_array()?
                    .iter()
                    .find(|hit| hit["excerpt"] == evidence)
                    .cloned()
            });
        let Some(work_history) = work_history else {
            reply(socket, json!({"content":"资料里没有找到。"}), "stop");
            panic!("the first model request omitted the work history");
        };
        assert_eq!(work_history["location"]["heading"], "工作经历");
        let marker = work_history["marker"].as_str().unwrap();
        reply(
            socket,
            json!({"content":format!("你上一家公司是云杉软件公司。{marker}")}),
            "stop",
        );
    });

    let mut state = Session::default();
    let mut context = state
        .begin_reply(question.into(), default_system_prompt())
        .unwrap();
    context.document_collection = Some(index);
    let id = context.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |text| state.append_reply(id, text).unwrap(),
        |_, _, _| async { panic!("the first model request already has the local evidence") },
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    server.join().unwrap();

    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    assert!(snapshot["messages"][1]["text"]
        .as_str()
        .unwrap()
        .contains("云杉软件公司"));
    assert_eq!(
        snapshot["messages"][1]["documentCitations"][0]["excerpt"],
        evidence
    );
}

#[tokio::test]
async fn document_collection_question_cites_the_original_passage_and_opens_the_current_file() {
    use crate::assistant::document_collection::{CollectionRoot, Snapshot};
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    let app_data = directory.path().join("app-data");
    let hotel_directory = materials.join("travel");
    fs::create_dir_all(&hotel_directory).unwrap();
    let hotel = hotel_directory.join("hotel.md");
    let evidence = "订单 ZK42 的酒店入住时间为 15:00。";
    fs::write(&hotel, format!("# 入住须知\n\n{evidence}\n")).unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(&materials).unwrap(),
        &app_data,
        &CancellationToken::new(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let question = "ZK42 酒店订单几点入住？";
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"], question);
        let evidence = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| serde_json::from_str::<Value>(message["content"].as_str()?).ok())
            .find_map(|payload| {
                payload["evidence"]
                    .as_array()?
                    .iter()
                    .find(|hit| hit["excerpt"] == evidence)
                    .cloned()
            });
        let Some(evidence) = evidence else {
            reply(socket, json!({"content":"我没有看到资料。"}), "stop");
            panic!("the first model request did not include the locally indexed evidence");
        };
        assert_eq!(evidence["relativePath"], "travel/hotel.md");
        let source = evidence["marker"].as_str().unwrap();
        reply(
            socket,
            json!({"content":format!("酒店 15:00 可入住。{source} [资料999]")}),
            "stop",
        );
    });

    let mut state = Session::default();
    let mut context = state
        .begin_reply(question.into(), default_system_prompt())
        .unwrap();
    context.document_collection = Some(index);
    let id = context.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |text| state.append_reply(id, text).unwrap(),
        |_, _, _| async { panic!("the collection uses only its own authorization") },
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    server.join().unwrap();

    fs::write(&hotel, "# 入住须知\n\n酒店已改为 16:00 入住。\n").unwrap();
    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    let citations = snapshot["messages"][1]["documentCitations"]
        .as_array()
        .unwrap();
    assert_eq!(citations.len(), 1);
    assert_eq!(citations[0]["relativePath"], "travel/hotel.md");
    assert_eq!(citations[0]["location"]["startLine"], 3);
    assert_eq!(citations[0]["location"]["heading"], "入住须知");
    assert_eq!(citations[0]["excerpt"], evidence);
    assert!(!snapshot["messages"][1]["text"]
        .as_str()
        .unwrap()
        .contains("[资料999]"));
    let source = state
        .document_citation(id, citations[0]["id"].as_u64().unwrap() as usize)
        .unwrap();
    assert_eq!(source.open_path().unwrap(), hotel.canonicalize().unwrap());
    fs::remove_file(&hotel).unwrap();
    assert!(source.open_path().is_err());
    #[cfg(unix)]
    {
        let outside = directory.path().join("outside.md");
        fs::write(&outside, "不属于资料集的文件").unwrap();
        std::os::unix::fs::symlink(outside, &hotel).unwrap();
        assert!(source.open_path().is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn document_collection_uses_chinese_keywords_across_files_and_respects_the_chat_toggle() {
    use crate::assistant::document_collection::{
        test_fixtures::word_fixture, CollectionRoot, Snapshot,
    };
    use std::{fs, os::unix::fs::symlink};

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir(&materials).unwrap();
    let flight = "我的航班计划 11:20 落地。";
    let hotel = "本订单的酒店入住时间为 15:00。";
    let conflict = "另一份确认单写着 16:00 入住。";
    let pdf_evidence = "FL26 arrives at 11:20.";
    let word_paragraph = "M31 lounge & Wi-Fi";
    let word_row = "早餐 | 07:00–10:00";
    let word_body = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>配套服务</w:t></w:r></w:p>
        <w:p><w:r><w:t>M31</w:t></w:r><w:r><w:t xml:space="preserve"> lounge &amp; Wi-Fi</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>早餐</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>07:00–10:00</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
    fs::write(materials.join("services.docx"), word_fixture(word_body)).unwrap();
    fs::write(
        materials.join("ticket.pdf"),
        include_bytes!("fixtures/collection-text-and-image.pdf"),
    )
    .unwrap();
    fs::write(materials.join("flight.txt"), format!("行程\n\n{flight}\n")).unwrap();
    fs::write(
        materials.join("hotel.markdown"),
        format!("# 订单\n\n{hotel}\n"),
    )
    .unwrap();
    fs::write(materials.join("second-order.txt"), conflict).unwrap();
    let external = directory.path().join("outside.txt");
    fs::write(&external, "OUTSIDE_TAG 落地入住").unwrap();
    symlink(&external, materials.join("outside.txt")).unwrap();
    let attachment = directory.path().join("draft-note.txt");
    let attachment_body = "附件正文仅用于本轮对话。";
    fs::write(&attachment, attachment_body).unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(&materials).unwrap(),
        &directory.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap(),
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let messages = request["messages"].as_array().unwrap();
        assert!(messages[1]["content"]
            .as_str()
            .unwrap()
            .contains(attachment_body));
        let call = &messages[2]["tool_calls"][0];
        assert_eq!(call["function"]["name"], "search_document_collection");
        let args: Value =
            serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(
            args["queries"],
            json!(["能不能把这句改短：祝你入住酒店期间一路平安？[附件 1：draft-note.txt]"])
        );
        assert!(messages
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains(hotel)));
        reply(socket, json!({"content":"一路平安。"}), "stop");

        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"collection-search","type":"function",
                "function":{"name":"search_document_collection","arguments":
                    json!({"queries":["落地","入住","FL26","M31","早餐","OUTSIDE_TAG"]}).to_string()}
            }]}),
            "tool_calls",
        );

        let (socket, request) = recv_request(&listener);
        let hits = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .flat_map(|message| {
                let result: Value =
                    serde_json::from_str(message["content"].as_str().unwrap()).unwrap();
                result["evidence"].as_array().cloned().unwrap_or_default()
            })
            .collect::<Vec<_>>();
        let cite = |expected: &str| {
            hits.iter().find(|hit| hit["excerpt"] == expected).unwrap()["marker"]
                .as_str()
                .unwrap()
        };
        assert!(hits
            .iter()
            .all(|hit| !hit["excerpt"].as_str().unwrap().contains("OUTSIDE_TAG")));
        let pdf_hit = hits.iter().find(|hit| hit["relativePath"] == "ticket.pdf");
        let Some(pdf_hit) = pdf_hit else {
            // Send a valid terminal response so a failing assertion cannot leave the model client waiting.
            reply(socket, json!({"content":"PDF 没有返回证据。"}), "stop");
            panic!("PDF text was absent from the model's search results");
        };
        assert_eq!(pdf_hit["location"], json!({"kind":"pdfPage","page":2}));
        let word_hits = hits
            .iter()
            .filter(|hit| hit["relativePath"] == "services.docx")
            .collect::<Vec<_>>();
        assert_eq!(word_hits.len(), 2);
        assert_eq!(
            word_hits
                .iter()
                .find(|hit| hit["excerpt"] == word_paragraph)
                .unwrap()["location"],
            json!({"kind":"wordParagraph","heading":"配套服务","paragraph":2}),
        );
        assert_eq!(
            word_hits
                .iter()
                .find(|hit| hit["excerpt"] == word_row)
                .unwrap()["location"],
            json!({"kind":"wordTableRow","heading":"配套服务","parentCells":[],"table":1,"row":1,"startCell":1,"endCell":2}),
        );
        let answer = format!(
            "11:20 落地。{} {} 入住时间存在冲突。{} {} M31 休息室和早餐信息见资料。{} {}",
            cite(flight),
            cite(pdf_evidence),
            cite(hotel),
            cite(conflict),
            cite(word_paragraph),
            cite(word_row)
        );
        reply(socket, json!({"content":answer}), "stop");

        let (socket, request) = recv_request(&listener);
        assert!(!request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["function"]["name"] == "search_document_collection" }));
        let request_text = request.to_string();
        assert!(!request_text.contains(flight));
        assert!(!request_text.contains(hotel));
        assert!(request_text.contains("11:20 落地。"));
        reply(
            socket,
            json!({"content":"上条回答中的 11:20 是落地时间。"}),
            "stop",
        );

        let (socket, request) = recv_request(&listener);
        assert!(request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["function"]["name"] == "search_document_collection" }));
        assert!(!request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" || m["tool_calls"].is_array()));
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"collection-search","type":"function",
                "function":{"name":"search_document_collection","arguments":
                    json!({"queries":["退房"]}).to_string()}
            }]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let results: Value = serde_json::from_str(
            request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(results["evidence"], json!([]));
        reply(
            socket,
            json!({"content":"资料里没有找到退房时间。"}),
            "stop",
        );
    });

    let mut state = Session::default();
    for (enabled, question, attached) in [
        (true, "能不能把这句改短：祝你入住酒店期间一路平安？", true),
        (true, "我几点落地，酒店几点入住？", false),
        (false, "上条回答里的 11:20 是什么？", false),
        (true, "退房？", false),
    ] {
        state.set_document_collection_enabled(enabled);
        let loaded = attached.then(|| {
            let result = state.attachments.add(vec![attachment.clone()], false);
            state
                .attachments
                .resolve(vec![
                    DraftPart::Text {
                        text: question.into(),
                    },
                    DraftPart::Attachment {
                        id: result.attachments[0].id,
                    },
                ])
                .unwrap()
                .load(false, 16_000)
                .unwrap()
        });
        let mut context = state
            .begin_reply(
                loaded
                    .as_ref()
                    .map_or_else(|| question.into(), |loaded| loaded.display.clone()),
                default_system_prompt(),
            )
            .unwrap();
        if let Some(loaded) = loaded {
            context.user_reference = Some(loaded.reference);
            context.user_content = Some(ChatMessage::User(loaded.prompt));
        }
        context.document_collection = state.document_collection_for_turn(Some(index.clone()));
        let id = context.id;
        let result = turn::complete_turn(
            &client,
            "sk-test",
            context,
            |text| state.append_reply(id, text).unwrap(),
            |_, _, _| async { panic!("all requested tools belonged to the collection") },
        )
        .await
        .unwrap();
        state.finish_reply(id, Ok(result)).unwrap();
    }
    server.join().unwrap();
    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    assert!(snapshot["messages"][1]["documentCitations"].is_null());
    assert_eq!(
        snapshot["messages"][3]["documentCitations"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert!(snapshot["messages"][5]["documentCitations"].is_null());
    assert_eq!(snapshot["messages"][7]["text"], "资料里没有找到退房时间。");
}

#[cfg(unix)]
#[tokio::test]
async fn all_orders_are_checked_across_batches_with_evidence_and_file_issues() {
    use crate::assistant::document_collection::{CollectionRoot, Snapshot};
    use std::{collections::BTreeMap, fs};

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir(&materials).unwrap();
    for day in 1..=19 {
        let mut order = format!("酒店订单 BK{day:02}，入住日期 12 月 {day} 日。");
        if day == 1 {
            order.push_str("\n\n无关段落 PRIVATE_NOTE_DO_NOT_USE：遗失物品存放在接待处。");
        }
        if day == 19 {
            fs::write(
                materials.join("订单19.md"),
                "## 入住日期\n\n2026-12-19\n\n## 失物\n\nPRIVATE_NOTE_DO_NOT_USE 附近有接待处。",
            )
            .unwrap();
        } else {
            fs::write(materials.join(format!("订单{day:02}.txt")), order).unwrap();
        }
    }
    fs::write(
        materials.join("订单20.md"),
        "## 入住日期\n\n## 失物\n\nPRIVATE_NOTE_DO_NOT_USE。",
    )
    .unwrap();
    for day in 21..=29 {
        fs::write(
            materials.join(format!("订单{day:02}.doc")),
            "无法解析的 Word",
        )
        .unwrap();
    }
    let index = Snapshot::build(
        CollectionRoot::select(&materials).unwrap(),
        &directory.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, request) = recv_request(&listener);
        assert!(request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "check_document_collection"));
        let mut orders = BTreeMap::new();
        let mut batches = 0;
        loop {
            batches += 1;
            assert!(
                batches <= 8,
                "the collection did not finish checking 29 short orders"
            );
            let arguments = if batches == 1 {
                json!({"queries":["入住","订单"]})
            } else {
                json!({})
            };
            reply(
                socket,
                json!({"tool_calls":[{
                    "index":0,"id":format!("check-{batches}"),"type":"function",
                    "function":{"name":"check_document_collection","arguments":arguments.to_string()}
                }]}),
                "tool_calls",
            );
            let (next, request) = recv_request(&listener);
            assert!(!request.to_string().contains("PRIVATE_NOTE_DO_NOT_USE"));
            socket = next;
            let batch: Value = serde_json::from_str(
                request["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            for file in batch["files"].as_array().unwrap() {
                let path = file["relativePath"].as_str().unwrap().to_owned();
                if path == "订单20.md" {
                    assert_eq!(file["noMatchingEvidence"], true);
                    assert_eq!(file["evidence"], json!([]));
                }
                for evidence in file["evidence"].as_array().unwrap() {
                    assert!(orders.insert(path.clone(), evidence.clone()).is_none());
                }
            }
            if batch["canContinue"] == false {
                assert_eq!(batch["coverage"]["checked"], 20);
                assert_eq!(batch["coverage"]["unreadable"], 9);
                assert!(batch["files"].to_string().contains("订单29.doc"));
                break;
            }
        }
        assert!(batches > 1);
        assert_eq!(orders.len(), 19);
        for day in 1..=18 {
            assert_eq!(
                orders[&format!("订单{day:02}.txt")]["excerpt"],
                format!("酒店订单 BK{day:02}，入住日期 12 月 {day} 日。"),
            );
        }
        assert_eq!(orders["订单19.md"]["excerpt"], "2026-12-19");
        assert_eq!(orders["订单19.md"]["location"]["heading"], "入住日期");
        let marker = orders["订单19.md"]["marker"].as_str().unwrap();
        reply(
            socket,
            json!({"content":format!("BK19 的入住日期为 12 月 19 日。{marker} [资料999]")}),
            "stop",
        );
    });

    let mut state = Session::new(false);
    assert!(!state.snapshot().document_collection_enabled);
    state.set_document_collection_enabled(true);
    let mut context = state
        .begin_reply(
            "把全部 29 份酒店订单的入住日期逐份列出来。".into(),
            default_system_prompt(),
        )
        .unwrap();
    context.document_collection = state.document_collection_for_turn(Some(index));
    let id = context.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |text| state.append_reply(id, text).unwrap(),
        |_, _, _| async { panic!("the check must use the enabled collection") },
    )
    .await
    .unwrap();
    state.finish_reply(id, Ok(result)).unwrap();
    server.join().unwrap();

    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    let answer = &snapshot["messages"][1];
    let text = answer["text"].as_str().unwrap();
    assert!(text.contains("已核对 20 / 29 份"));
    assert!(text.contains("无法读取 9 份"));
    for day in 1..=18 {
        assert!(text.contains(&format!("订单{day:02}.txt")));
    }
    for day in 21..=29 {
        assert!(text.contains(&format!("订单{day:02}.doc")));
    }
    assert!(text.contains("未找到匹配证据 ` 订单20.md `"));
    assert!(!text.contains("[资料999]"));
    assert_eq!(answer["documentCitations"].as_array().unwrap().len(), 1);
    assert_eq!(answer["documentCitations"][0]["relativePath"], "订单19.md");
    assert_eq!(answer["documentCitations"][0]["location"]["startLine"], 3);
    state.reset_chat(false);
    assert!(!state.snapshot().document_collection_enabled);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_early_answer_reports_partial_files_inside_the_requested_file_group() {
    use crate::assistant::document_collection::{CollectionRoot, Snapshot};
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let materials = directory.path().join("materials");
    fs::create_dir_all(materials.join("orders")).unwrap();
    fs::create_dir_all(materials.join("orders-other")).unwrap();
    fs::write(
        materials.join("orders/0-bill.pdf"),
        include_bytes!("fixtures/collection-text-and-image.pdf"),
    )
    .unwrap();
    let long_order = (1..=14)
        .map(|part| format!("ORDER_EVIDENCE_{part:02}。\n\n"))
        .collect::<String>();
    fs::write(materials.join("orders/1-BILL.txt"), &long_order).unwrap();
    fs::write(materials.join("orders/2-bill.txt"), "最后一份订单").unwrap();
    fs::write(materials.join("orders/notes.txt"), "范围外的笔记").unwrap();
    fs::write(materials.join("orders-other/3-bill.txt"), "另一个目录").unwrap();
    let index = Snapshot::build(
        CollectionRoot::select(&materials).unwrap(),
        &directory.path().join("app-data"),
        &CancellationToken::new(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, _) = recv_request(&listener);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"check-group","type":"function",
                "function":{"name":"check_document_collection","arguments":
                    json!({"directory":"orders","filenameContains":"bill","fullDocument":true}).to_string()}
            }]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let batch: Value = serde_json::from_str(
            request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            batch["coverage"],
            json!({
                "total":3,"checked":0,"partial":2,"unchecked":1,"unreadable":0
            })
        );
        assert_eq!(batch["canContinue"], true);
        assert_eq!(
            batch["files"][0]["missing"],
            "第 1 页无可提取文字层（扫描页或空白页）"
        );
        assert_eq!(batch["files"][0]["evidence"][0]["location"]["page"], 2);
        assert_eq!(batch["files"][1]["complete"], false);
        assert_eq!(
            batch["files"][1]["evidence"][0]["excerpt"],
            "ORDER_EVIDENCE_01。"
        );
        let marker = batch["files"][0]["evidence"][0]["marker"].as_str().unwrap();
        reply(
            socket,
            json!({"content":format!("第一份文件的第 2 页有可读内容。{marker}")}),
            "stop",
        );

        let (socket, request) = recv_request(&listener);
        assert!(!request.to_string().contains("ORDER_EVIDENCE"));
        assert!(!request.to_string().contains("check_document_collection"));
        assert!(!request.to_string().contains("orders/2-bill.txt"));
        assert!(request
            .to_string()
            .contains("第一份文件的第 2 页有可读内容"));
        reply(
            socket,
            json!({"content":"第一份文件有部分内容可读。"}),
            "stop",
        );
    });

    let mut state = Session::default();
    for (enabled, question) in [
        (true, "逐份核对 orders 目录里名称含 bill 的文件全文。"),
        (false, "解释上一条回答。"),
    ] {
        state.set_document_collection_enabled(enabled);
        let mut context = state
            .begin_reply(question.into(), default_system_prompt())
            .unwrap();
        context.document_collection = state.document_collection_for_turn(Some(index.clone()));
        let id = context.id;
        let result = turn::complete_turn(
            &client,
            "sk-test",
            context,
            |text| state.append_reply(id, text).unwrap(),
            |_, _, _| async { panic!("the check must use the enabled collection") },
        )
        .await
        .unwrap();
        state.finish_reply(id, Ok(result)).unwrap();
    }
    server.join().unwrap();

    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    let first = &snapshot["messages"][1];
    let text = first["text"].as_str().unwrap();
    assert!(text.contains("已核对 0 / 3 份；部分核对 2 份；无法读取 0 份；尚未核对 1 份"));
    assert!(text.contains("orders/0-bill.pdf"));
    assert!(text.contains("orders/1-BILL.txt"));
    assert!(text.contains("orders/2-bill.txt"));
    assert!(!text.contains("orders/notes.txt"));
    assert!(!text.contains("orders-other"));
    assert_eq!(first["documentCitations"][0]["location"]["page"], 2);
    assert!(snapshot["messages"][3]["documentCitations"].is_null());
}

#[path = "web_search_tests.rs"]
mod web_search_tests;

#[cfg(target_os = "macos")]
#[path = "document_collection_acceptance.rs"]
mod document_collection_acceptance;

fn recv_request(listener: &TcpListener) -> (BufReader<TcpStream>, Value) {
    let (reader, body, _) = recv_request_with_headers(listener);
    (reader, body)
}

fn recv_request_with_headers(listener: &TcpListener) -> (BufReader<TcpStream>, Value, String) {
    poll_request(listener).expect("fixture request not received")
}

fn poll_request(listener: &TcpListener) -> std::io::Result<(BufReader<TcpStream>, Value, String)> {
    let start = std::time::Instant::now();
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut length = 0;
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        headers.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Ok((reader, serde_json::from_slice(&body).unwrap(), headers))
}

fn reply_compaction_draft(socket: BufReader<TcpStream>, request: &Value, summary: &str) {
    let input: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    let source_ids: Vec<_> = input["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| &source["id"])
        .collect();
    reply(
        socket,
        json!({"content":json!({"fragments":[{"sourceIds":source_ids,"summary":summary}]}).to_string()}),
        "stop",
    );
}

fn reply(socket: BufReader<TcpStream>, delta: Value, finish: &str) {
    let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    reply_events(socket, &[event]);
}

fn reply_events(mut socket: BufReader<TcpStream>, events: &[Value]) {
    let mut payload = String::new();
    for event in events {
        payload.push_str(&format!("data: {event}\n\n"));
    }
    payload.push_str("data: [DONE]\n\n");
    write!(socket.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
}

#[tokio::test]
async fn read_dir_returns_listing_to_the_model_after_permission_check() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("notes.txt"), "body must stay local").unwrap();
    let arguments = json!({"path":directory.path()}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, first) = recv_request(&listener);
        assert_eq!(first["tools"][3]["function"]["name"], "read_dir");
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"call_dir","type":"function",
                "function":{"name":"read_dir","arguments":arguments}
            }]}),
            "tool_calls",
        );
        let (socket, second) = recv_request(&listener);
        assert_eq!(second["messages"][3]["tool_call_id"], "call_dir");
        let listing: Value =
            serde_json::from_str(second["messages"][3]["content"].as_str().unwrap()).unwrap();
        assert_eq!(listing["entries"][0]["name"], "notes.txt");
        assert!(!second.to_string().contains("body must stay local"));
        reply(socket, json!({"content":"目录包含 notes.txt。"}), "stop");
    });
    let mut state = Session::default();
    let context = state
        .begin_reply("列出目录".into(), default_system_prompt())
        .unwrap();
    let turn = turn::complete_turn(
        &ChatClient::for_test(endpoint).unwrap(),
        "sk-test",
        context,
        |_| {},
        |call, cancel, _| async move {
            tools::execute_call(
                &call,
                &cancel,
                |_, _| Ok(()),
                |request| async move {
                    let mut permissions = permissions::Permissions::default();
                    let policy = serde_json::from_value(json!({"defaultLevel":1})).unwrap();
                    permissions.authorize(1, request, &policy)
                },
            )
            .await
        },
    )
    .await
    .unwrap();
    server.join().unwrap();
    assert_eq!(
        turn.messages.last(),
        Some(&ChatMessage::Assistant("目录包含 notes.txt。".into()))
    );
}

#[tokio::test]
async fn sends_search_results_back_to_the_model_with_all_tools() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "unrelated\na\nb\nneedle\nc\nd\nmore unrelated").unwrap();
    let user_text = format!("在 `{}` 中搜索 needle", path.display());
    let arguments = json!({"path":path,"query":"needle"}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, first) = recv_request(&listener);
        assert_eq!(first["tools"][2]["function"]["name"], "search_file");
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"call_search","type":"function",
                "function":{"name":"search_file","arguments":arguments}
            }]}),
            "tool_calls",
        );
        let (socket, second) = recv_request(&listener);
        assert_eq!(first["tools"], second["tools"]);
        let result = &second["messages"][3];
        assert_eq!(result["tool_call_id"], "call_search");
        let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["matches"][0]["line_number"], 4);
        assert_eq!(result["matches"][0]["context"], "a\nb\nneedle\nc\nd");
        reply(socket, json!({"content":"在第 4 行找到了。"}), "stop");
    });
    let mut state = Session::default();
    let context = state
        .begin_reply(user_text, default_system_prompt())
        .unwrap();
    let client = ChatClient::for_test(endpoint).unwrap();
    let turn = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    assert_eq!(
        turn.messages.last(),
        Some(&ChatMessage::Assistant("在第 4 行找到了。".into()))
    );
}

#[tokio::test]
async fn compatible_provider_completes_a_read_then_edit_tool_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.txt");
    std::fs::write(&path, "before\nold\nafter").unwrap();
    let path_string = path.to_str().unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let replacement = "修改后的正文".repeat(500);
    let expected = replacement.clone();
    let server = thread::spawn(move || {
        let (socket, first) = recv_request(&listener);
        assert_eq!(first["model"], "configured-chat");
        assert!(first.get("thinking").is_none());
        assert!(first.get("stream_options").is_none());
        assert_eq!(first["tools"][1]["function"]["name"], "edit_file");
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"call_read","type":"function",
                "function":{"name":"read_file","arguments":json!({"path":path_string}).to_string()}
            }]}),
            "tool_calls",
        );
        let (socket, second) = recv_request(&listener);
        assert_eq!(second["tools"], first["tools"]);
        assert_eq!(second["messages"][3]["content"], "before\nold\nafter");
        let arguments =
            json!({"path":path_string,"old_text":"old","new_text":replacement}).to_string();
        assert!(arguments.len() > 4096);
        reply(
            socket,
            json!({"tool_calls":[{
                "index":0,"id":"call_edit","type":"function",
                "function":{"name":"edit_file","arguments":arguments}
            }]}),
            "tool_calls",
        );
        let (socket, third) = recv_request(&listener);
        assert_eq!(third["tools"], first["tools"]);
        let result = &third["messages"][5];
        assert_eq!(result["role"], "tool");
        assert_eq!(result["tool_call_id"], "call_edit");
        let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["changed"], true);
        assert_eq!(result["replacements"], 1);
        reply(socket, json!({"content":"文件已修改。"}), "stop");
    });
    let mut state = Session::default();
    let context = state
        .begin_reply(
            format!("修改 `{}` 中的 old", path.display()),
            default_system_prompt(),
        )
        .unwrap();
    let client = ChatClient::for_compatible_test(endpoint).unwrap();
    let result = complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
    assert_eq!(
        result.messages.last(),
        Some(&ChatMessage::Assistant("文件已修改。".into()))
    );
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!("before\n{expected}\nafter")
    );
}

#[tokio::test]
async fn chat_requests_keep_custom_instructions_and_guide_inline_charts_on_both_providers() {
    for build_client in [ChatClient::for_test, ChatClient::for_compatible_test] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            let prompt = body["messages"][0]["content"].as_str().unwrap();
            let guidance = prompt.strip_prefix("用简短的中文回答。").unwrap();
            assert!(guidance.starts_with(turn::REPLY_CHART_PROMPT));
            reply(socket, json!({"content":"可以用图表比较。"}), "stop");
        });
        let context = Session::default()
            .begin_reply("比较一下月度支出".into(), "用简短的中文回答。".into())
            .unwrap();
        let client = build_client(endpoint).unwrap();
        let result = complete_turn(&client, "sk-test", context, |_| {}).await;
        server.join().unwrap();
        assert!(result.is_ok());
    }
}

#[tokio::test]
async fn a_folder_request_starts_an_ordinary_chat_turn() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let text = "帮我整理下载文件夹";
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        assert_eq!(body["tools"][3]["function"]["name"], "read_dir");
        assert_eq!(body["tools"][4]["function"]["name"], "run_bash");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["oneOf"],
            json!([{"required":["path"]},{"required":["attachment"]}])
        );
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        let system = messages[0]["content"].as_str().unwrap();
        assert!(system.starts_with(crate::assistant::DEFAULT_SYSTEM_PROMPT));
        assert!(system.contains(turn::REPLY_CHART_PROMPT));
        assert!(system.ends_with(tools::web_search::PROMPT));
        assert_eq!(
            messages[1..],
            [
                json!({"role":"user", "content":"你好"}),
                json!({"role":"assistant", "content":"有什么可以帮你？"}),
                json!({"role":"user", "content":text}),
            ]
        );
        reply(socket, json!({"content":"我可以提供整理建议。"}), "stop");
    });

    let mut state = Session::default();
    state.history.push(HistoryTurn::new(
        vec![
            ChatMessage::User("你好".into()),
            ChatMessage::Assistant("有什么可以帮你？".into()),
        ],
        false,
    ));
    let context = state
        .begin_reply(text.into(), default_system_prompt())
        .unwrap();
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.messages[0].text, text);
    let id = context.id;
    let client = ChatClient::for_test(endpoint).unwrap();
    let messages = complete_turn(&client, "sk-test", context, |chunk| {
        state.append_reply(id, chunk).unwrap();
    })
    .await
    .unwrap();
    server.join().unwrap();
    assert_eq!(state.messages[1].text, "我可以提供整理建议。");
    assert_eq!(
        messages.messages[1],
        ChatMessage::Assistant(state.messages[1].text.clone())
    );
    assert!(messages.total_tokens.is_none());
}

#[tokio::test]
async fn reads_the_user_path_after_a_fragmented_tool_call_and_preserves_the_turn() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("我的 笔记.txt");
    let user_path = path.to_string_lossy().into_owned();
    let prompt = format!("总结 `{user_path}`。");
    let mut state = Session::default();
    let file_text = "这是最新的文件正文。\n第二行。";
    std::fs::write(path, file_text).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let expected = json!({"role":"tool","tool_call_id":"call_read","content":file_text});
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let definitions = &body["tools"];
        assert_eq!(definitions[0]["function"]["name"], "read_file");
        assert_eq!(definitions[1]["function"]["name"], "edit_file");
        assert_eq!(definitions[2]["function"]["name"], "search_file");
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("这是自定义提示词"));
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        assert_eq!(
            body["messages"][1]["content"],
            format!("总结 `{user_path}`。")
        );
        let arguments = json!({"path":user_path}).to_string();
        let (first_fragment, second_fragment) =
            arguments.split_at(arguments.find(':').unwrap() + 1);
        reply_events(
            socket,
            &[
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":0,"id":"call_read","type":"function",
                    "function":{"name":"read_file","arguments":first_fragment}
                }]}}]}),
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                    "index":0,"function":{"arguments":second_fragment}
                }]}}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],
                    "usage":{"total_tokens":120}}),
            ],
        );
        let (socket, body) = recv_request(&listener);
        assert_eq!(body["tools"], *definitions);
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("这是自定义提示词"));
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            arguments
        );
        assert_eq!(body["messages"][3], expected);
        reply_events(
            socket,
            &[json!({
                "choices":[{"index":0,"delta":{"content":"文件有两行。"},"finish_reason":"stop"}],
                "usage":{"total_tokens":300}
            })],
        );
        let (socket, body) = recv_request(&listener);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(
            messages[0]["content"].as_str().unwrap().lines().next(),
            Some("这是下一轮提示词")
        );
        assert_eq!(messages[2]["role"], "assistant");
        let record: Value = serde_json::from_str(messages[2]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            record,
            json!({
                "tool_call_id": "call_read",
                "status": "succeeded",
                "function": {"name": "read_file", "arguments": arguments},
                "result": file_text
            })
        );
        assert_eq!(messages[3]["content"], "文件有两行。");
        reply(socket, json!({"content":"第二行。"}), "stop");
    });
    let context = state
        .begin_reply(prompt, "这是自定义提示词".into())
        .unwrap();
    let id = context.id;
    let client = ChatClient::for_test(endpoint).unwrap();
    let turn = complete_turn(&client, "sk-test", context, |chunk| {
        state.append_reply(id, chunk).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(state.messages[1].text, "文件有两行。");
    assert_eq!(turn.total_tokens, Some(420));
    assert_eq!(
        turn.messages.last(),
        Some(&ChatMessage::Assistant("文件有两行。".into()))
    );
    state.finish_reply(id, Ok(turn)).unwrap();
    let follow_up = state
        .begin_reply("第二行是什么？".into(), "这是下一轮提示词".into())
        .unwrap();
    complete_turn(&client, "sk-test", follow_up, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
}
async fn execute_unchecked_tool(
    call: ToolCall,
    cancel: &CancellationToken,
) -> Result<String, String> {
    let worker = tauri::async_runtime::spawn_blocking(move || {
        tools::execute(&call.name, &call.arguments).map_err(str::to_owned)
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(CANCELLED.into()),
        result = worker => result.map_err(|_| "暂时无法执行工具")?,
    }
}

#[test]
fn attached_text_is_read_at_send_time_and_referenced_once() {
    use super::super::attachments::{DraftPart, Shelf};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "old draft").unwrap();
    let mut shelf = Shelf::default();
    let added = shelf.add(vec![path.clone()], false);
    assert!(added.errors.is_empty());
    let id = added.attachments[0].id;
    let parts = vec![
        DraftPart::Text {
            text: "比较 ".into(),
        },
        DraftPart::Attachment { id },
        DraftPart::Text {
            text: " 和 ".into(),
        },
        DraftPart::Attachment { id },
    ];
    std::fs::write(&path, "updated at send").unwrap();

    let draft = shelf.resolve(parts).unwrap();
    let loaded = draft.load(false, 32_000).unwrap();
    assert_eq!(loaded.text_edits.len(), 1);
    assert_eq!(loaded.text_edits[&1].text, "updated at send");
    assert_eq!(loaded.display.matches("[附件 1：note.md]").count(), 2);
    assert_eq!(loaded.prompt.matches("updated at send").count(), 1);
    assert!(!loaded.display.contains("updated at send"));
    assert!(!loaded.prompt.contains("old draft"));
}

#[tokio::test]
async fn attachment_conflict_decisions_are_bound_to_the_active_reply() {
    use super::super::attachment_edit::ConflictDecision;
    let mut state = Session::default();
    let turn = state.begin_reply("edit".into(), "prompt".into()).unwrap();
    let path = std::path::Path::new("/tmp/notes.md");
    let (id, mut decision) = state
        .begin_attachment_conflict(turn.id, path, false)
        .unwrap();
    assert!(state
        .resolve_attachment_conflict(id, ConflictDecision::Force)
        .is_err());
    assert!(decision.try_recv().is_err());
    state
        .resolve_attachment_conflict(id, ConflictDecision::Reread)
        .unwrap();
    assert_eq!(decision.await.unwrap(), ConflictDecision::Reread);

    let (id, decision) = state
        .begin_attachment_conflict(turn.id, path, true)
        .unwrap();
    state
        .resolve_attachment_conflict(id, ConflictDecision::Cancel)
        .unwrap();
    assert_eq!(decision.await.unwrap(), ConflictDecision::Cancel);
    let settings: ToolPermissions = serde_json::from_value(json!({"defaultLevel":2})).unwrap();
    let edit = tools::AttachmentEdit {
        attachment: 1,
        old_text: "old".into(),
        new_text: "new".into(),
    };
    assert!(state
        .authorize_tool(turn.id, edit.permission(path.into(), "retry"), &settings)
        .is_err());
    assert!(state
        .authorize_tool(
            turn.id,
            edit.permission("/tmp/other.md".into(), "unrelated"),
            &settings
        )
        .is_ok());

    let (id, decision) = state
        .begin_attachment_conflict(turn.id, path, true)
        .unwrap();
    state.reset_chat(false);
    assert!(state
        .resolve_attachment_conflict(id, ConflictDecision::Cancel)
        .is_err());
    assert!(decision.await.is_err());
}

#[tokio::test]
async fn attachment_body_is_sent_once_then_retained_as_a_reference_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let current = body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(current.matches("attachment body test data").count(), 1);
        assert!(current.starts_with("[附件 1：notes.md]"));
        let arguments =
            json!({"attachment":1,"old_text":"attachment body test data","new_text":"changed"})
                .to_string();
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"edit_attachment","type":"function","function":{"name":"edit_file","arguments":arguments}}]}),
            "tool_calls",
        );

        let (socket, body) = recv_request(&listener);
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["id"],
            "edit_attachment"
        );
        assert_eq!(body["messages"][3]["role"], "tool");
        reply(socket, json!({"content":"收到"}), "stop");

        let (socket, body) = recv_request(&listener);
        assert_eq!(body["messages"][1]["content"], "[附件 1：notes.md]");
        assert!(!body.to_string().contains("attachment body test data"));
        assert_eq!(body["messages"][3]["content"], "继续");
        reply(socket, json!({"content":"好的"}), "stop");
    });
    let client = ChatClient::for_test(endpoint).unwrap();
    let mut state = Session::default();
    let mut context = state
        .begin_reply("[附件 1：notes.md]".into(), "prompt".into())
        .unwrap();
    context.user_content = Some(ChatMessage::User(
        "[附件 1：notes.md]\nattachment body test data".into(),
    ));
    let id = context.id;
    let reply = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |_| {},
        |call, _, _| async move {
            assert_eq!(call.name, "edit_file");
            Ok("changed".into())
        },
    )
    .await;
    state
        .finish_reply(id, reply.map_err(|error| error.to_string()))
        .unwrap();
    let context = state.begin_reply("继续".into(), "prompt".into()).unwrap();
    complete_turn(&client, "sk-test", context, |_| {})
        .await
        .unwrap();
    server.join().unwrap();
}

#[test]
fn unavailable_sent_attachment_is_preserved_and_prevents_multi_file_send() {
    use super::super::attachments::{DraftPart, Shelf};
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.md");
    let second = dir.path().join("second.md");
    std::fs::write(&first, "first body").unwrap();
    std::fs::write(&second, "second body").unwrap();
    let mut shelf = Shelf::default();
    let added = shelf.add(vec![first.clone(), second.clone()], true);
    shelf.mark_sent(&added.attachments[..1]);
    let one = added.attachments[0].id;
    let two = added.attachments[1].id;
    std::fs::remove_file(&first).unwrap();
    let draft = shelf
        .resolve(vec![
            DraftPart::Attachment { id: one },
            DraftPart::Attachment { id: two },
        ])
        .unwrap();
    let failure = draft.load(true, 32_000).err().unwrap();
    assert_eq!(failure.message, "first.md：找不到原文件");
    shelf.failure(&failure);
    let items = serde_json::to_value(shelf.all()).unwrap();
    assert_eq!(items[0]["unavailable"], true);
    assert_eq!(items[1]["unavailable"], false);
    assert_eq!(items[1]["sent"], false);
}

#[tokio::test]
async fn rereading_after_a_conflict_regenerates_and_applies_the_edit_within_one_operation() {
    use super::super::attachment_edit::{ConflictDecision, EditModel, TurnEdits};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "old heading\noriginal note").unwrap();
    let snapshot = tools::read_attachment_text(&path).unwrap();
    std::fs::write(&path, "updated heading\nkeep this newer note").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        let request = body["messages"][1]["content"].as_str().unwrap();
        assert!(request.contains("updated heading"));
        assert!(request.contains("keep this newer note"));
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
        let args = json!({"attachment":1,"old_text":"updated heading","new_text":"final heading"})
            .to_string();
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"retry_1","type":"function","function":{"name":"edit_file","arguments":args}}]}),
            "tool_calls",
        );
    });

    let client = ChatClient::for_test(endpoint).unwrap();
    let edit = tools::AttachmentEdit {
        attachment: 1,
        old_text: "old heading".into(),
        new_text: "first try".into(),
    };
    let edits = TurnEdits {
        files: [(1, snapshot)].into(),
        intent: "替换标题".into(),
        system_prompt: "prompt".into(),
        history: Vec::new(),
    };
    let mut prompts = 0;
    let requests = ModelRequests::new(TraceLog::default().scope(0));
    edits
        .apply(
            edit,
            EditModel {
                client: &client,
                key: "sk-test",
                requests: &requests,
            },
            &CancellationToken::new(),
            &CancellationToken::new(),
            |_, can_force| {
                assert!(!can_force);
                prompts += 1;
                let (send, receive) = tokio::sync::oneshot::channel();
                send.send(ConflictDecision::Reread).unwrap();
                Ok(receive)
            },
        )
        .await
        .unwrap();
    assert_eq!(prompts, 1);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "final heading\nkeep this newer note"
    );
    server.join().unwrap();
}

#[test]
fn drop_and_early_check_only_use_metadata_and_invalid_new_text_is_removed_on_send() {
    use super::super::attachments::{DraftPart, Shelf};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    let mut shelf = Shelf::default();
    let attachment = shelf.add(vec![path], false).attachments.remove(0);
    let draft = shelf
        .resolve(vec![DraftPart::Attachment { id: attachment.id }])
        .unwrap();
    assert!(draft.check(false, 32_000).is_ok());
    let failure = draft.load(false, 32_000).err().unwrap();
    shelf.failure(&failure);
    assert!(shelf.all().is_empty());
}

#[test]
fn attachment_read_returns_sent_snapshot_without_reading_disk_or_requesting_permission() {
    use super::super::attachment_edit::TurnEdits;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("a.txt");
    std::fs::write(&path, "sent body").unwrap();
    let snapshot = tools::read_attachment_text(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let attached = TurnEdits {
        files: [(1, snapshot)].into(),
        intent: "内容是什么".into(),
        system_prompt: "prompt".into(),
        history: vec![],
    };
    let read = |arguments: Value| ToolCall {
        id: "read_1".into(),
        name: "read_file".into(),
        arguments: arguments.to_string(),
    };
    assert_eq!(
        attached.read(&read(json!({"attachment":1}))).unwrap(),
        Some("sent body".into())
    );
    assert!(attached.read(&read(json!({"attachment":2}))).is_err());
    assert!(attached.read(&read(json!({"attachment":0}))).is_err());
    assert!(attached
        .read(&read(json!({"attachment":1,"path":"/tmp/other.txt"})))
        .is_err());
    assert_eq!(
        attached
            .read(&read(json!({"path":"/tmp/other.txt"})))
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn attachment_read_tool_uses_current_turn_body_for_both_directory_permission_levels() {
    use super::super::{
        attachment_edit::TurnEdits,
        attachments::{DraftPart, Shelf},
    };
    for level in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let content = format!("body for directory level {level}");
        std::fs::write(&path, &content).unwrap();
        let mut shelf = Shelf::default();
        let added = shelf.add(vec![path], false);
        let draft = shelf
            .resolve(vec![DraftPart::Attachment {
                id: added.attachments[0].id,
            }])
            .unwrap()
            .load(false, 32_000)
            .unwrap();
        let mut state = Session::default();
        let settings: ToolPermissions = serde_json::from_value(json!({
            "defaultLevel":0,
            "directories":[{"path":dir.path().canonicalize().unwrap(),"level":level}]
        }))
        .unwrap();
        let mut context = state.begin_reply(draft.display, "prompt".into()).unwrap();
        context.user_content = Some(ChatMessage::User(draft.prompt));
        let edits = TurnEdits {
            files: draft.text_edits,
            intent: context.text.clone(),
            system_prompt: context.system_prompt.clone(),
            history: vec![],
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let expected = content.clone();
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            assert!(body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("已完整提供"));
            assert!(body["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains(&expected));
            assert_eq!(
                body["tools"][0]["function"]["parameters"]["properties"]["attachment"]["type"],
                "integer"
            );
            reply(
                socket,
                json!({"tool_calls":[{"index":0,"id":"read_attached","type":"function","function":{"name":"read_file","arguments":"{\"attachment\":1}"}}]}),
                "tool_calls",
            );
            let (socket, body) = recv_request(&listener);
            assert_eq!(body["messages"][3]["content"], expected);
            reply(socket, json!({"content":"已读到正文"}), "stop");
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        let id = context.id;
        let result = turn::complete_turn(
            &client,
            "sk-test",
            context,
            |_| {},
            |call, _, _| {
                let result = edits
                    .read(&call)
                    .and_then(|read| read.ok_or("expected attachment".into()));
                async move { result }
            },
        )
        .await
        .unwrap();
        assert_eq!(result.messages.len(), 2);
        assert!(!format!("{:?}", result.messages).contains(&content));
        let edit = tools::AttachmentEdit {
            attachment: 1,
            old_text: content,
            new_text: "new".into(),
        };
        let pending = state
            .authorize_tool(
                id,
                edit.permission(edits.files[&1].path.clone(), "edit_check"),
                &settings,
            )
            .unwrap();
        assert!(
            pending.decision.is_some(),
            "read attachment must not grant write access"
        );
        server.join().unwrap();
    }
}

#[tokio::test]
async fn follow_up_edit_uses_previous_attachment_path_and_still_requires_write_permission() {
    use super::super::attachments::{DraftPart, Shelf};
    for allowed in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.txt");
        std::fs::write(&path, "secret body\n").unwrap();
        let mut shelf = Shelf::default();
        let added = shelf.add(vec![path.clone()], false);
        let loaded = shelf
            .resolve(vec![DraftPart::Attachment {
                id: added.attachments[0].id,
            }])
            .unwrap()
            .load(false, 32_000)
            .unwrap();
        let canonical = path.canonicalize().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let target = canonical.clone();
        let server = thread::spawn(move || {
            let (socket, body) = recv_request(&listener);
            assert!(body["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("secret body"));
            reply(socket, json!({"content":"已读到文件"}), "stop");
            let (socket, body) = recv_request(&listener);
            let previous = body["messages"][1]["content"].as_str().unwrap();
            assert!(previous.contains(target.to_str().unwrap()));
            assert!(!previous.contains("secret body"));
            assert_eq!(body["messages"][3]["content"], "多加一行 perfect");
            assert!(body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("历史附件"));
            let arguments =
            json!({"path":target,"old_text":"secret body\n","new_text":"secret body\nperfect\n"})
                .to_string();
            reply(
                socket,
                json!({"tool_calls":[{"index":0,"id":"follow_edit","type":"function","function":{"name":"edit_file","arguments":arguments}}]}),
                "tool_calls",
            );
            let (socket, body) = recv_request(&listener);
            if allowed {
                let result: Value =
                    serde_json::from_str(body["messages"][5]["content"].as_str().unwrap()).unwrap();
                assert_eq!(result["changed"], true);
            } else {
                assert!(body["messages"][5]["content"]
                    .as_str()
                    .unwrap()
                    .contains("用户拒绝"));
            }
            reply(socket, json!({"content":"已取消修改"}), "stop");
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        let mut state = Session::default();
        let mut context = state.begin_reply(loaded.display, "prompt".into()).unwrap();
        context.user_reference = Some(loaded.reference);
        context.user_content = Some(ChatMessage::User(loaded.prompt));
        let first_id = context.id;
        let first = complete_turn(&client, "sk-test", context, |_| {})
            .await
            .unwrap();
        state.finish_reply(first_id, Ok(first)).unwrap();

        let context = state
            .begin_reply("多加一行 perfect".into(), "prompt".into())
            .unwrap();
        let checked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        turn::complete_turn(
            &client,
            "sk-test",
            context,
            |_| {},
            |call, cancel, _| {
                let expected = canonical.clone();
                let checked = checked.clone();
                let result = async move {
                    tools::execute_call(
                        &call,
                        &cancel,
                        |_, _| Ok(()),
                        |request| {
                            assert_eq!(request.requirement.file_target().unwrap().0, expected);
                            checked.store(true, std::sync::atomic::Ordering::Relaxed);
                            let (send, receive) = tokio::sync::oneshot::channel();
                            send.send(allowed).unwrap();
                            std::future::ready(Ok(Authorization {
                                validity: CancellationToken::new(),
                                full_access: false,
                                decision: Some(receive),
                            }))
                        },
                    )
                    .await
                };
                result
            },
        )
        .await
        .unwrap();
        assert!(checked.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            if allowed {
                "secret body\nperfect\n"
            } else {
                "secret body\n"
            }
        );
        server.join().unwrap();
    }
}

#[tokio::test]
async fn skill_catalog_and_latest_selected_bodies_follow_the_model_turn_boundary() {
    use crate::assistant::{
        attachments::DraftPart,
        skills::{SkillRegistry, TurnSkills},
    };

    let explicit_root = tempfile::tempdir().unwrap();
    let automatic_root = tempfile::tempdir().unwrap();
    let disabled_root = tempfile::tempdir().unwrap();
    let attachment = explicit_root.path().join("notes.txt");
    std::fs::write(&attachment, "attachment body").unwrap();

    for (path, name, content) in [
        (
            explicit_root.path(),
            "report",
            "explicit private instruction",
        ),
        (automatic_root.path(), "style", "stale implicit instruction"),
        (disabled_root.path(), "unused", "disabled body"),
    ] {
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Sample workflow\n---\n{content}"),
        )
        .unwrap();
    }
    let registry: SkillRegistry = serde_json::from_value(json!([
        {"id":"explicit","path":explicit_root.path().canonicalize().unwrap(),"enabled":true},
        {"id":"implicit","path":automatic_root.path().canonicalize().unwrap(),"enabled":true},
        {"id":"disabled","path":disabled_root.path().canonicalize().unwrap(),"enabled":false},
    ]))
    .unwrap();

    let mut skills = TurnSkills::prepare_explicit(&registry, &["explicit".into()], 64_000).unwrap();
    skills.add_catalog(&registry, 64_000);
    skills.set_runtime(64_000, move || Ok(registry.clone()));
    let mut state = Session::default();
    let item = state
        .attachments
        .add(vec![attachment], true)
        .attachments
        .remove(0);
    let draft = state
        .attachments
        .resolve_references(
            vec![
                DraftPart::Skill {
                    id: "explicit".into(),
                },
                DraftPart::Attachment { id: item.id },
            ],
            |id| skills.name(id),
            |_| Err("归档不可用".into()),
        )
        .unwrap();
    let loaded = draft.load(true, 64_000).unwrap();
    let mut context = state.begin_reply(loaded.display, "system".into()).unwrap();
    context.skills = skills;
    context.user_reference = Some(loaded.reference);
    context.user_content = Some(ChatMessage::User(loaded.prompt));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert_eq!(system.matches("explicit private instruction").count(), 1);
        assert!(system.contains("style"));
        assert!(!system.contains("stale implicit instruction"));
        assert!(!system.contains("unused"));
        assert!(request["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("attachment body"));
        assert!(request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "load_skill"));

        std::fs::write(
            automatic_root.path().join("SKILL.md"),
            "---\nname: style\ndescription: Updated workflow\n---\nlatest implicit instruction",
        )
        .unwrap();
        let arguments = json!({"id":"implicit"}).to_string();
        reply(
            socket,
            json!({"tool_calls":[
                {"index":0,"id":"first","type":"function","function":{"name":"load_skill","arguments":arguments}},
                {"index":1,"id":"again","type":"function","function":{"name":"load_skill","arguments":arguments}},
                {"index":2,"id":"bad","type":"function","function":{"name":"load_skill","arguments":json!({"id":"disabled"}).to_string()}}
            ]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        let messages = request["messages"].as_array().unwrap();
        let results: Vec<Value> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
            .collect();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["instructions"], "latest implicit instruction");
        assert_eq!(results[1]["already_loaded"], true);
        assert!(results[2]["error"].is_string());
        reply(socket, json!({"content":"完成"}), "stop");
    });

    let client = ChatClient::for_test(endpoint).unwrap();
    let turn_id = context.id;
    let result = turn::complete_turn(
        &client,
        "sk-test",
        context,
        |text| state.append_reply(turn_id, text).unwrap(),
        |_, _, _| async { panic!("load_skill is scoped to the conversation turn") },
    )
    .await
    .unwrap();
    server.join().unwrap();
    assert_eq!(result.messages.len(), 2);
    assert!(!format!("{:?}", result.messages).contains("implicit instruction"));
    assert!(!format!("{:?}", result.messages).contains("explicit private instruction"));
    assert!(!format!("{:?}", result.messages).contains("attachment body"));

    state.finish_reply(turn_id, Ok(result)).unwrap();
    let snapshot = serde_json::to_value(state.snapshot()).unwrap();
    assert!(snapshot["messages"][0].get("usedSkills").is_none());
    assert_eq!(
        snapshot["messages"][1]["usedSkills"],
        json!(["report", "style"])
    );
}

#[tokio::test]
async fn background_skill_replay_edits_only_the_document_sample() {
    use crate::assistant::skills::evolution::replay::Sample;

    let original = tempfile::NamedTempFile::new().unwrap();
    let path = original.path().to_str().unwrap().to_owned();
    std::fs::write(&path, "Decisions: keep\nTODO: old").unwrap();
    let arguments = json!({"path":path,"old_text":"TODO: old","new_text":"TODO: new"}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, request) = recv_request(&listener);
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["read_file", "edit_file", "search_file"]);
        reply(
            socket,
            json!({"tool_calls":[{"index":0,"id":"edit","type":"function",
            "function":{"name":"edit_file","arguments":arguments}}]}),
            "tool_calls",
        );
        let (socket, request) = recv_request(&listener);
        assert!(request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool"
                && message["content"]
                    .as_str()
                    .unwrap()
                    .contains("\"changed\":true")));
        reply(socket, json!({"content":"已更新待办"}), "stop");
    });
    let sample = Sample::document(
        "更新待办".into(),
        path.clone(),
        "Decisions: keep\nTODO: old".into(),
    );
    let result = sample.run(&client, "test-key", "只编辑待办").await.unwrap();
    server.join().unwrap();
    assert_eq!(result.files[&path], "Decisions: keep\nTODO: new");
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "Decisions: keep\nTODO: old"
    );
}

#[test]
fn skill_replay_rechecks_that_a_sample_source_is_still_available() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::open(false, directory.path()).unwrap();
    add_completed_turn(&mut session, "更新会议纪要", "已更新待办");
    let source = session.scope_id();
    let turn = session
        .messages
        .last()
        .and_then(|message| message.reply_id)
        .unwrap();
    assert!(session.skill_sample_available(source, turn, true));
    let now = persistence::now();
    session.start_new_chat(false, now).unwrap();
    assert!(!session.skill_sample_available(source, turn, false));
    let (id, job) = session.next_archive_job(now).unwrap().unwrap();
    let job = job.unwrap();
    assert_eq!(id, source);
    session
        .finish_archive_job(
            id,
            now,
            Ok(job.prepare_archive("会议纪要".into(), job.fixture_summary("纪要待办已更新"))),
        )
        .unwrap();
    assert!(session.skill_sample_available(source, turn, false));
    assert!(!session.skill_sample_available(source, turn, true));
    session.delete_archive(source).unwrap();
    assert!(!session.skill_sample_available(source, turn, false));
}

#[tokio::test]
async fn changing_views_keeps_one_submitted_turn_and_the_next_structured_draft() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = ChatClient::for_test(format!(
        "http://{}/chat/completions",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = thread::spawn(move || {
        let (socket, body) = recv_request(&listener);
        assert_eq!(body["messages"][1]["content"], "第一问");
        reply(socket, json!({"content":"第一答"}), "stop");
    });

    let mut state = Session::default();
    state.set_presentation(Presentation::Pet, None);
    let pet_epoch = state.presentation_revision();
    let original = vec![DraftPart::Text {
        text: "第一问".into(),
    }];
    let saved = state
        .save_draft(
            Presentation::Pet,
            0,
            pet_epoch,
            0,
            original,
            DraftSelection { start: 2, end: 3 },
        )
        .unwrap();
    let submission = state
        .reserve_submission(Presentation::Pet, 0, pet_epoch, saved.revision)
        .unwrap();
    assert!(state
        .reserve_submission(Presentation::Pet, 0, pet_epoch, saved.revision)
        .is_err());

    state.set_presentation(Presentation::Full, None);
    let full_epoch = state.presentation_revision();
    let next = vec![
        DraftPart::Text {
            text: "追问🎨".into(),
        },
        DraftPart::Skill {
            id: "example-skill".into(),
        },
    ];
    state
        .save_draft(
            Presentation::Full,
            0,
            full_epoch,
            saved.revision,
            next.clone(),
            DraftSelection { start: 2, end: 5 },
        )
        .unwrap();
    assert!(state
        .save_draft(
            Presentation::Pet,
            0,
            pet_epoch,
            saved.revision,
            Vec::new(),
            DraftSelection { start: 0, end: 0 }
        )
        .is_err());

    let turn = state
        .start_submission(
            submission.id,
            "第一问".into(),
            "提示".into(),
            submission.parts,
            &[],
        )
        .unwrap();
    state.set_presentation(Presentation::Closed, None);
    let turn_id = turn.id;
    let result = complete_turn(&client, "sk-test", turn, |text| {
        state.append_reply(turn_id, text).unwrap()
    })
    .await;
    state.finish_reply(turn_id, result).unwrap();
    server.join().unwrap();
    state.set_presentation(Presentation::Pet, None);

    let snapshot = state.snapshot();
    assert_eq!(snapshot.messages.len(), 2);
    assert_eq!(snapshot.messages[1].text, "第一答");
    assert!(snapshot.draft.parts == next);
    assert_eq!(
        snapshot.draft.selection,
        DraftSelection { start: 2, end: 5 }
    );
    assert!(state
        .reserve_submission(Presentation::Pet, 0, pet_epoch, snapshot.draft.revision)
        .is_err());
}

#[test]
fn a_failed_attachment_read_preserves_other_draft_content_after_both_views_close() {
    for sent in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("notes.txt");
        std::fs::write(&path, "file body").unwrap();
        let mut session = Session::default();
        let item = session
            .attachments
            .add(vec![path.clone()], true)
            .attachments
            .remove(0);
        if sent {
            session.attachments.mark_sent(std::slice::from_ref(&item));
        }
        session.set_presentation(Presentation::Pet, None);
        let epoch = session.presentation_revision();
        let reference = DraftPart::Attachment { id: item.id };
        let saved = session
            .save_draft(
                Presentation::Pet,
                0,
                epoch,
                0,
                vec![reference.clone()],
                DraftSelection { start: 1, end: 1 },
            )
            .unwrap();
        let submission = session
            .reserve_submission(Presentation::Pet, 0, epoch, saved.revision)
            .unwrap();
        let pending = session.attachments.resolve(submission.parts).unwrap();
        std::fs::remove_file(path).unwrap();
        let Err(failure) = pending.load(true, 64_000) else {
            panic!("the deleted attachment must fail before the model request");
        };
        let next_text = DraftPart::Text {
            text: "之后".into(),
        };
        session
            .save_draft(
                Presentation::Pet,
                0,
                epoch,
                saved.revision,
                vec![reference.clone(), next_text.clone()],
                DraftSelection { start: 1, end: 3 },
            )
            .unwrap();
        session.set_presentation(Presentation::Closed, None);
        session
            .record_attachment_failure(submission.id, &failure)
            .unwrap();
        session.abandon_submission(submission.id).unwrap();

        let snapshot = serde_json::to_value(session.snapshot()).unwrap();
        assert!(snapshot["error"].as_str().unwrap().contains("notes.txt"));
        if sent {
            assert_eq!(snapshot["draft"]["parts"], json!([reference, next_text]));
            assert_eq!(
                snapshot["draft"]["selection"],
                json!({"start": 1, "end": 3})
            );
            assert_eq!(snapshot["attachments"][0]["unavailable"], true);
        } else {
            assert_eq!(snapshot["draft"]["parts"], json!([next_text]));
            assert_eq!(
                snapshot["draft"]["selection"],
                json!({"start": 0, "end": 2})
            );
            assert_eq!(snapshot["attachments"], json!([]));
        }
    }
}
