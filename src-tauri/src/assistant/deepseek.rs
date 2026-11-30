use super::trace::TraceContext;
use reqwest::{header::ACCEPT, redirect::Policy, StatusCode};
use serde::{de::IgnoredAny, Deserialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
const MAX_TOKENS: u32 = 8192;
const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const CANCELLED: &str = "已停止 DeepSeek 回复";
const MALFORMED: &str = "DeepSeek 返回了无法识别的数据";
const INCOMPLETE: &str = "DeepSeek 回复意外中断，请重试";
const OVERSIZED: &str = "DeepSeek 回复数据超过大小限制";
const SERVER_ERROR: &str = "DeepSeek 服务未能完成回复，请重试";
const TIMED_OUT: &str = "DeepSeek 回复超时，请重试";

pub(super) struct Client {
    http: reqwest::Client,
    endpoint: String,
}

impl Client {
    pub(super) fn new() -> Result<Self, String> {
        Self::build(ENDPOINT.into(), true)
    }

    #[cfg(test)]
    pub(super) fn for_test(endpoint: String) -> Result<Self, String> {
        Self::build(endpoint, false)
    }

    fn build(endpoint: String, https_only: bool) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(45))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| "无法初始化 DeepSeek 连接")?;
        Ok(Self { http, endpoint })
    }

    pub(super) async fn complete(
        &self,
        key: &str,
        messages: &[Value],
        cancel: &CancellationToken,
        trace: Option<&TraceContext>,
        on_text: impl FnMut(&str) + Send,
    ) -> Result<String, String> {
        let trace = trace.map(|trace| trace.with_secret(key));
        let started = Instant::now();
        let result = self
            .complete_stream(key, messages, cancel, trace.as_ref(), on_text)
            .await;
        if let Some(trace) = &trace {
            match &result {
                Ok(content) => trace.record("llm_response", || {
                    json!({
                        "elapsedMs": started.elapsed().as_millis(),
                        "finish_reason":"stop",
                        "message":{"role":"assistant","content":content}
                    })
                }),
                Err(error) => {
                    let kind = if error == CANCELLED {
                        "llm_cancelled"
                    } else {
                        "llm_error"
                    };
                    trace.record(
                        kind,
                        || json!({"elapsedMs":started.elapsed().as_millis(),"message":error}),
                    );
                }
            }
        }
        result
    }

    async fn complete_stream(
        &self,
        key: &str,
        messages: &[Value],
        cancel: &CancellationToken,
        trace: Option<&TraceContext>,
        mut on_text: impl FnMut(&str) + Send,
    ) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        let body = json!({
            "model": "deepseek-flash",
            "messages": messages,
            "thinking": { "type": "disabled" },
            "stream": true,
            "max_tokens": MAX_TOKENS,
        });
        if let Some(trace) = trace {
            trace.record(
                "llm_request",
                || json!({"method":"POST","url":self.endpoint,"body":body}),
            );
        }
        let request = self
            .http
            .post(&self.endpoint)
            .bearer_auth(key)
            .header(ACCEPT, "text/event-stream")
            .json(&body);

        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED.into()),
            result = request.send() => result.map_err(|err| network_error(err, "无法连接 DeepSeek，请检查网络后重试"))?,
        };
        if let Some(trace) = trace {
            trace.record("llm_http_response", || json!({
                "status":response.status().as_u16(),
                "providerRequestId":response.headers().get("x-request-id").and_then(|id| id.to_str().ok())
            }));
        }
        if !response.status().is_success() {
            return Err(status_error(response.status()).into());
        }

        let mut stream = Stream {
            trace: trace.cloned(),
            ..Stream::default()
        };
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(CANCELLED.into()),
                result = response.chunk() => result.map_err(|err| network_error(err, INCOMPLETE))?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            let complete = stream.push(&chunk, &mut |text| {
                if !cancel.is_cancelled() {
                    on_text(text);
                }
            });
            if cancel.is_cancelled() {
                return Err(CANCELLED.into());
            }
            if complete? {
                break;
            }
        }
        stream.finish().map_err(str::to_owned)
    }
}

fn network_error(error: reqwest::Error, fallback: &'static str) -> &'static str {
    if error.is_timeout() {
        TIMED_OUT
    } else {
        fallback
    }
}

fn status_error(status: StatusCode) -> &'static str {
    match status.as_u16() {
        300..=399 => "DeepSeek 服务返回了意外的重定向",
        400 | 422 => "DeepSeek 未接受这次对话请求，请缩短输入后重试",
        401 | 403 => "DeepSeek API Key 无效或没有访问权限，请检查偏好设置",
        402 => "DeepSeek 账户余额不足，请充值后重试",
        408 | 504 => TIMED_OUT,
        413 => "DeepSeek 请求内容超过大小限制，请缩短输入后重试",
        429 => "DeepSeek 的请求频率或并发数已达上限，请稍后重试",
        503 => "DeepSeek 服务繁忙，请稍后重试",
        _ => SERVER_ERROR,
    }
}

#[derive(Default)]
struct Stream {
    trace: Option<TraceContext>,
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    received_bytes: usize,
    content: String,
    finish_reason: Option<Finish>,
    done: bool,
}

#[derive(Deserialize)]
struct Event {
    choices: Option<Vec<Choice>>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Choice {
    index: usize,
    delta: Delta,
    finish_reason: Option<Finish>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Finish {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    InsufficientSystemResource,
    Aborted,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<Vec<IgnoredAny>>,
}

impl Stream {
    fn push(&mut self, bytes: &[u8], on_text: &mut impl FnMut(&str)) -> Result<bool, &'static str> {
        if self.done {
            return Ok(true);
        }
        self.received_bytes = self
            .received_bytes
            .checked_add(bytes.len())
            .ok_or(OVERSIZED)?;
        if self.received_bytes > MAX_STREAM_BYTES {
            return Err(OVERSIZED);
        }

        // Network chunks may split a UTF-8 character or a CRLF line ending.
        for segment in bytes.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
            if self.after_cr && segment == b"\n" {
                self.after_cr = false;
                continue;
            }
            let (line, ending) = match segment.split_last() {
                Some((ending @ (b'\r' | b'\n'), line)) => (line, Some(*ending)),
                _ => (segment, None),
            };
            self.after_cr = ending == Some(b'\r');
            if self.line.len() + line.len() > MAX_EVENT_BYTES {
                return Err(OVERSIZED);
            }
            self.line.extend_from_slice(line);
            if ending.is_some() {
                self.read_line(on_text)?;
                self.line.clear();
                if self.done {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn read_line(&mut self, on_text: &mut impl FnMut(&str)) -> Result<(), &'static str> {
        let line = std::str::from_utf8(&self.line).map_err(|_| MALFORMED)?;
        if line.is_empty() && !self.data.is_empty() {
            return self.read_event(on_text);
        }
        if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            if self.data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                return Err(OVERSIZED);
            }
            self.data.push_str(value);
            self.data.push('\n');
        }
        Ok(())
    }

    fn read_event(&mut self, on_text: &mut impl FnMut(&str)) -> Result<(), &'static str> {
        let data = self.data.trim_end_matches('\n');
        if let Some(trace) = &self.trace {
            trace.record("llm_stream", || {
                let event = serde_json::from_str::<Value>(data)
                    .unwrap_or_else(|_| Value::String(data.into()));
                json!({"event":event})
            });
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let event: Event = serde_json::from_str(data).map_err(|_| MALFORMED)?;
        self.data.clear();
        if event.error.is_some() {
            return Err(SERVER_ERROR);
        }
        let mut choices = event.choices.ok_or(MALFORMED)?;
        match choices.len() {
            0 => return Ok(()),
            1 => {}
            _ => return Err(MALFORMED),
        }
        let choice = choices.pop().ok_or(MALFORMED)?;
        if choice.index != 0 || self.finish_reason.is_some() {
            return Err(MALFORMED);
        }
        match choice.finish_reason {
            Some(Finish::Length) => return Err("DeepSeek 回复超过长度限制，请缩短请求后重试"),
            Some(Finish::ContentFilter) => {
                return Err("DeepSeek 已停止生成此回复，请调整输入后重试")
            }
            Some(Finish::InsufficientSystemResource) => return Err(SERVER_ERROR),
            Some(Finish::Aborted) => return Err(INCOMPLETE),
            Some(Finish::ToolCalls) => return Err(MALFORMED),
            reason => self.finish_reason = reason,
        }
        if choice
            .delta
            .tool_calls
            .is_some_and(|calls| !calls.is_empty())
        {
            return Err(MALFORMED);
        }
        if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
            if self.content.len() + text.len() > MAX_OUTPUT_BYTES {
                return Err(OVERSIZED);
            }
            self.content.push_str(&text);
            on_text(&text);
        }
        Ok(())
    }

    fn finish(self) -> Result<String, &'static str> {
        if !self.done {
            return Err(INCOMPLETE);
        }
        if !matches!(self.finish_reason, Some(Finish::Stop)) {
            return Err(MALFORMED);
        }
        Ok(self.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    const BODY: &str = concat!(
        ": keep-alive\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"你好 👋\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n",
        "data: [DONE]\r\n\r\n",
    );
    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn preserves_text_across_every_byte_boundary() {
        let mut stream = Stream::default();
        let mut text = String::new();
        for byte in BODY.as_bytes().chunks(1) {
            stream
                .push(byte, &mut |piece| text.push_str(piece))
                .unwrap();
        }
        assert_eq!(text, "你好 👋");
        assert_eq!(stream.finish().unwrap(), text);
    }

    #[test]
    fn rejects_unexpected_tool_calls() {
        let payload = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"scan","arguments":"{}"}}]}}]}

"#;
        let error = Stream::default().push(payload, &mut |_| {}).unwrap_err();
        assert_eq!(error, MALFORMED);
    }

    #[test]
    fn rejects_a_truncated_stream_with_a_finish_reason() {
        let mut stream = Stream::default();
        let truncated = BODY.split("data: [DONE]").next().unwrap();
        let mut emitted = String::new();
        assert!(!stream
            .push(truncated.as_bytes(), &mut |piece| emitted.push_str(piece))
            .unwrap());
        assert_eq!(emitted, "你好 👋");
        assert!(stream.finish().is_err());
    }

    #[test]
    fn rejects_a_done_marker_without_a_finish_reason() {
        let mut stream = Stream::default();
        let payload = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\ndata: [DONE]\n\n";
        assert!(stream.push(payload, &mut |_| {}).unwrap());
        assert!(stream.finish().is_err());
    }

    #[test]
    fn rejects_malformed_frames_without_echoing_provider_data() {
        let mut stream = Stream::default();
        let malformation = stream
            .push(b"data: [not-json sk-sensitive-example]\n\n", &mut |_| {})
            .unwrap_err();
        assert_eq!(malformation, "DeepSeek 返回了无法识别的数据");
        let mut stream = Stream::default();
        let error = stream
            .push(
                b"data: {\"error\":{\"message\":\"sk-sensitive-example\"}}\n\n",
                &mut |_| {},
            )
            .unwrap_err();
        assert_eq!(error, "DeepSeek 服务未能完成回复，请重试");
    }

    #[test]
    fn reports_length_limited_replies() {
        let mut stream = Stream::default();
        let payload = br#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}

"#;
        let error = stream.push(payload, &mut |_| {}).unwrap_err();
        assert_eq!(error, "DeepSeek 回复超过长度限制，请缩短请求后重试");
    }

    #[test]
    fn rejects_a_stream_with_an_oversized_line_even_without_a_delimiter() {
        let mut stream = Stream::default();
        let error = stream
            .push(&vec![b'a'; 300 * 1024], &mut |_| {})
            .unwrap_err();
        assert_eq!(error, "DeepSeek 回复数据超过大小限制");
    }

    #[tokio::test]
    async fn posts_request_settings_and_streams_text_over_http() {
        let (endpoint, server) = serve(move |socket, headers, body| {
            assert!(headers.starts_with("POST /chat/completions HTTP/1.1\r\n"));
            assert!(headers.contains("authorization: Bearer sk-test-private\r\n"));
            assert_eq!(
                body,
                json!({
                    "model": "deepseek-flash",
                    "thinking": {"type": "disabled"},
                    "stream": true,
                    "max_tokens": 8192,
                    "messages": [{"role": "user", "content": "测试"}],
                })
            );
            respond(
                socket,
                "200 OK",
                BODY,
                "content-type: text/event-stream\r\n",
            );
        });
        let client = Client::for_test(endpoint).unwrap();
        let messages = [json!({"role": "user", "content": "测试"})];
        let cancel = CancellationToken::new();
        let mut emitted = String::new();
        let content = client
            .complete("sk-test-private", &messages, &cancel, None, |part| {
                emitted.push_str(part)
            })
            .await
            .unwrap();
        assert_eq!(emitted, content);
        assert_eq!(emitted, "你好 👋");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn cancels_after_the_first_event_while_the_body_is_open() {
        let directory = tempfile::tempdir().unwrap();
        let log = crate::assistant::trace::TraceLog::default();
        let log_directory = directory.path().join("assistant");
        log.configure(Some(log_directory.clone()), cfg!(target_os = "macos"));
        let context = log.scope(0).turn(4).request(1);
        let (finished, wait) = std::sync::mpsc::channel();
        let (endpoint, server) = serve(move |socket, _, body| {
            assert_eq!(body["max_tokens"], 8192);
            assert!(body.get("tools").is_none());
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 20000\r\n\r\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"一\"}}}}]}}\n\n").unwrap();
            wait.recv_timeout(TIMEOUT).ok();
        });
        let client = Client::for_test(endpoint).unwrap();
        let cancel = CancellationToken::new();
        let mut emitted = String::new();
        let result = tokio::time::timeout(
            TIMEOUT,
            client.complete("sk-test-private", &[], &cancel, Some(&context), |part| {
                emitted.push_str(part);
                cancel.cancel();
            }),
        )
        .await;
        let _ = finished.send(());
        server.join().unwrap();
        assert_eq!(result.unwrap().unwrap_err(), "已停止 DeepSeek 回复");
        assert_eq!(emitted, "一");
        #[cfg(target_os = "macos")]
        {
            let path = std::fs::read_dir(log_directory)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let raw = std::fs::read_to_string(path).unwrap();
            assert!(!raw.contains("sk-test-private"));
            let events: Vec<Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(events[2]["type"], "llm_stream");
            assert_eq!(
                events[2]["data"]["event"]["choices"][0]["delta"]["content"],
                "一"
            );
            assert_eq!(events[3]["type"], "llm_cancelled");
            assert_eq!(events[3]["turnId"], 4);
        }
    }

    #[tokio::test]
    async fn maps_http_errors_without_echoing_the_body() {
        let (endpoint, server) = serve(|socket, _, _| {
            respond(socket, "401 Unauthorized", "sk-test-private", "");
        });
        let client = Client::for_test(endpoint).unwrap();
        let error = client
            .complete(
                "sk-test-private",
                &[],
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(error, "DeepSeek API Key 无效或没有访问权限，请检查偏好设置");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let (endpoint, server) = serve(|socket, _, _| {
            respond(
                socket,
                "307 Temporary Redirect",
                "",
                "location: /must-not-follow\r\n",
            );
        });
        let client = Client::for_test(endpoint).unwrap();
        let error = client
            .complete(
                "sk-test-private",
                &[],
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(error, "DeepSeek 服务返回了意外的重定向");
        server.join().unwrap();
    }

    fn serve(
        handler: impl FnOnce(&mut TcpStream, String, Value) + Send + 'static,
    ) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let thread = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut headers = String::new();
            loop {
                let old_len = headers.len();
                assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                if &headers[old_len..] == "\r\n" {
                    break;
                }
            }
            let len = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            handler(&mut socket, headers, serde_json::from_slice(&body).unwrap());
        });
        (endpoint, thread)
    }

    fn respond(socket: &mut TcpStream, status: &str, body: &str, headers: &str) {
        write!(
            socket,
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
        .unwrap();
    }
}
