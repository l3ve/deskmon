use super::{
    credential,
    image_upload::{self, ImageLimits},
    AdapterFuture, ChatError, ChatMessage, ChatRequest, ChatTrace, Completion, ImageRequest,
    ImageRequestError, ModelAdapter, Provider, ToolCall, ToolDefinition, INVALID_SETTINGS,
};
use reqwest::{header::ACCEPT, redirect::Policy, StatusCode, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_TOOL_CALLS: usize = 4;
// An adapter can opt one tool into a larger batch. Its execution limit is independent.
const MAX_EXPANDED_TOOL_CALLS: usize = 32;
const MAX_TOOL_ARGUMENT_BYTES: usize = 128 * 1024;
const MALFORMED: &str = "返回了无法识别的数据";
const INCOMPLETE: &str = "回复意外中断，请重试";
const OVERSIZED: &str = "回复数据超过大小限制";
const SERVER_ERROR: &str = "服务未能完成回复，请重试";
const TIMED_OUT: &str = "回复超时，请重试";

pub(super) fn provider(
    configured: &str,
    screenshot_model: Option<&str>,
) -> Result<Provider, String> {
    let endpoint = parse_endpoint(configured)?;
    provider_at(&endpoint, endpoint.clone(), screenshot_model, true)
}

#[cfg(test)]
pub(super) fn test_provider(
    configured: &str,
    screenshot_model: Option<&str>,
    endpoint: Url,
) -> Result<Provider, String> {
    provider_at(
        &parse_endpoint(configured)?,
        endpoint,
        screenshot_model,
        false,
    )
}

fn provider_at(
    configured: &Url,
    endpoint: Url,
    screenshot_model: Option<&str>,
    https_only: bool,
) -> Result<Provider, String> {
    let mut host = configured.host_str().ok_or(INVALID_SETTINGS)?.to_owned();
    if let Some(port) = configured.port() {
        host.push_str(&format!(":{port}"));
    }
    let screenshot_model = screenshot_model.map(str::trim).map(str::to_owned);
    Ok(Provider {
        name: format!("Chat Completions（{host}）"),
        credential: credential::Item {
            service: "com.sansan.deskmon.chat-completions",
            account: configured.to_string(),
        },
        default_chat_model: None,
        default_screenshot_model: None,
        connect: Arc::new(move |name| {
            Ok(Box::new(Compatible {
                transport: Transport::new(endpoint.clone(), name, https_only)?,
                screenshot_model: screenshot_model.clone(),
            }))
        }),
    })
}

struct Compatible {
    transport: Transport,
    screenshot_model: Option<String>,
}

impl ModelAdapter for Compatible {
    fn attachment_image_limits(&self, model: &str, _image_count: usize) -> Option<ImageLimits> {
        // Treat the configured screenshot model as the endpoint's declared visual model.
        (self.screenshot_model.as_deref() == Some(model)).then(ImageLimits::default)
    }

    fn complete<'a>(
        &'a self,
        model: &'a str,
        request: ChatRequest<'a>,
    ) -> AdapterFuture<'a, Completion, ChatError> {
        Box::pin(
            self.transport
                .complete(request, None, |request| chat_body(model, request)),
        )
    }

    fn complete_image_json<'a>(
        &'a self,
        model: &'a str,
        key: &'a str,
        request: ImageRequest<'a>,
    ) -> AdapterFuture<'a, String, ImageRequestError> {
        Box::pin(async move {
            let url = image_upload::data_url(request.image, ImageLimits::default()).await?;
            let body = image_body(
                model,
                request.system,
                request.instruction,
                json!({"url":url}),
            );
            self.transport.complete_image(key, body).await
        })
    }
}

pub(super) struct Transport {
    http: reqwest::Client,
    endpoint: Url,
    name: String,
}

impl Transport {
    pub(super) fn new(endpoint: Url, name: &str, https_only: bool) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(45))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| format!("无法初始化 {name} 连接"))?;
        Ok(Self {
            http,
            endpoint,
            name: name.into(),
        })
    }

    fn provider_error(&self, detail: &str) -> String {
        format!("{} {detail}", self.name)
    }

    fn network_error(&self, error: reqwest::Error, fallback: impl FnOnce() -> String) -> String {
        if error.is_timeout() {
            self.provider_error(TIMED_OUT)
        } else {
            fallback()
        }
    }

    fn connection_error(&self, error: reqwest::Error) -> String {
        self.network_error(error, || {
            format!("无法连接 {}，请检查网络后重试", self.name)
        })
    }

    fn interrupted(&self, error: reqwest::Error) -> String {
        self.network_error(error, || self.provider_error(INCOMPLETE))
    }

    pub(super) async fn complete_image(
        &self,
        key: &str,
        body: Value,
    ) -> Result<String, ImageRequestError> {
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(key)
            .json(&body)
            .send()
            .await
            .map_err(|error| ImageRequestError::Request(self.connection_error(error)))?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status.as_u16() {
                400 | 413 | 422 => ImageRequestError::Rejected,
                _ => ImageRequestError::Request(self.provider_error(status_error(status))),
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| ImageRequestError::Request(self.interrupted(error)))?
        {
            if body.len() + chunk.len() > MAX_OUTPUT_BYTES {
                return Err(ImageRequestError::Request(self.provider_error(OVERSIZED)));
            }
            body.extend_from_slice(&chunk);
        }
        parse_image_completion(&body)
    }

    pub(super) async fn complete(
        &self,
        request: ChatRequest<'_>,
        expanded_batch_tool: Option<&'static str>,
        body: impl FnOnce(&ChatRequest<'_>) -> Value + Send,
    ) -> Result<Completion, ChatError> {
        let started = Instant::now();
        let trace = request.trace;
        let result = if request.cancel.is_cancelled() {
            Err(self.cancellation_error().into())
        } else {
            let body = body(&request);
            self.complete_stream(body, request, expanded_batch_tool)
                .await
        };
        if let Some(trace) = trace {
            match &result {
                Ok(completion) => trace("llm_response", &|| {
                    let finish = match completion {
                        Completion::Text { .. } => "stop",
                        Completion::ToolCalls { .. } => "tool_calls",
                    };
                    json!({
                        "elapsedMs": started.elapsed().as_millis(),
                        "finish_reason":finish,
                        "message":encode_message(&completion.message()),
                        "totalTokens":completion.total_tokens()
                    })
                }),
                Err(error) => {
                    let kind = if request_cancelled(error, &self.cancellation_error()) {
                        "llm_cancelled"
                    } else {
                        "llm_error"
                    };
                    trace(
                        kind,
                        &|| json!({"elapsedMs":started.elapsed().as_millis(),"message":error.to_string()}),
                    );
                }
            }
        }
        result
    }

    fn cancellation_error(&self) -> String {
        format!("已停止 {} 回复", self.name)
    }

    async fn complete_stream(
        &self,
        body: Value,
        request: ChatRequest<'_>,
        expanded_batch_tool: Option<&'static str>,
    ) -> Result<Completion, ChatError> {
        let ChatRequest {
            key,
            cancel,
            trace,
            on_text,
            ..
        } = request;
        if cancel.is_cancelled() {
            return Err(self.cancellation_error().into());
        }
        if let Some(trace) = trace {
            trace(
                "llm_request",
                &|| json!({"method":"POST","url":self.endpoint.as_str(),"body":body}),
            );
        }
        let request = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(key)
            .header(ACCEPT, "text/event-stream")
            .json(&body);

        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(self.cancellation_error().into()),
            result = request.send() => result.map_err(|err| self.connection_error(err))?,
        };
        if let Some(trace) = trace {
            trace("llm_http_response", &|| {
                json!({
                    "status":response.status().as_u16(),
                    "providerRequestId":response.headers().get("x-request-id").and_then(|id| id.to_str().ok())
                })
            });
        }
        let status = response.status();
        if !status.is_success() {
            if matches!(status.as_u16(), 400 | 413 | 422) {
                let mut body = Vec::new();
                loop {
                    let chunk = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(self.cancellation_error().into()),
                        chunk = response.chunk() => chunk,
                    };
                    let Ok(Some(chunk)) = chunk else { break };
                    if body.len() + chunk.len() > 64 * 1024 {
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                if serde_json::from_slice::<Value>(&body)
                    .ok()
                    .is_some_and(|value| context_error(&value["error"]))
                {
                    return Err(ChatError::ContextLimit);
                }
            }
            return Err(self.provider_error(status_error(status)).into());
        }

        let mut stream = Stream {
            trace,
            expanded_batch_tool,
            ..Stream::default()
        };
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(self.cancellation_error().into()),
                result = response.chunk() => result.map_err(|err| self.interrupted(err))?,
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
                return Err(self.cancellation_error().into());
            }
            if stream.context_limit {
                return Err(ChatError::ContextLimit);
            }
            if complete.map_err(|detail| self.provider_error(detail))? {
                break;
            }
        }
        stream
            .finish()
            .map_err(|detail| self.provider_error(detail).into())
    }
}

fn request_cancelled(error: &ChatError, cancellation_message: &str) -> bool {
    matches!(error, ChatError::Request(message) if message == cancellation_message)
}

fn context_error(error: &Value) -> bool {
    if ["code", "type"].iter().any(|field| {
        matches!(
            error[*field].as_str(),
            Some(
                "context_length_exceeded"
                    | "context_window_exceeded"
                    | "prompt_too_long"
                    | "input_too_long"
            )
        )
    }) {
        return true;
    }
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    message.contains("maximum context length")
        || message.contains("context window")
            && (message.contains("exceed") || message.contains("too long"))
}

pub(super) fn chat_body(model: &str, request: &ChatRequest<'_>) -> Value {
    let mut body = json!({"model":model,"stream":true});
    body["messages"] = Value::Array(request.messages.iter().map(encode_message).collect());
    body["tools"] = Value::Array(request.tools.iter().map(encode_tool).collect());
    if let Some(name) = request.required_tool {
        body["tool_choice"] = json!({"type":"function","function":{"name":name}});
    }
    body
}

pub(super) fn image_body(model: &str, system: &str, instruction: &str, image: Value) -> Value {
    json!({
        "model": model,
        "stream": false,
        "messages": [
            {"role":"system", "content": system},
            {"role":"user", "content":[
                {"type":"text","text":instruction},
                {"type":"image_url","image_url":image},
            ]},
        ],
    })
}

fn encode_message(message: &ChatMessage) -> Value {
    match message {
        ChatMessage::System(content) => json!({"role":"system","content":content}),
        ChatMessage::User(content) => json!({"role":"user","content":content}),
        ChatMessage::UserWithImages { content, images } => {
            let mut parts = vec![json!({"type":"text","text":content})];
            for image in images {
                parts.push(json!({"type":"text","text":image.label}));
                parts.push(json!({"type":"image_url","image_url":{"url":image.data_url}}));
            }
            json!({"role":"user","content":parts})
        }
        ChatMessage::Assistant(content) | ChatMessage::ToolHistory { content, .. } => {
            json!({"role":"assistant","content":content})
        }
        ChatMessage::AssistantToolCalls { content, calls } => {
            let calls = calls
                .iter()
                .map(|call| {
                    json!({
                        "id":call.id,
                        "type":"function",
                        "function":{"name":call.name,"arguments":call.arguments}
                    })
                })
                .collect();
            let mut message = json!({
                "role":"assistant",
                "content":(!content.is_empty()).then_some(content),
            });
            message["tool_calls"] = Value::Array(calls);
            message
        }
        ChatMessage::ToolResult {
            call_id, content, ..
        } => {
            json!({"role":"tool","tool_call_id":call_id,"content":content})
        }
    }
}

fn encode_tool(tool: &ToolDefinition) -> Value {
    json!({"type":"function","function":{
        "name":tool.name,"description":tool.description,"parameters":tool.parameters
    }})
}

fn parse_image_completion(body: &[u8]) -> Result<String, ImageRequestError> {
    let response: Value = serde_json::from_slice(body).map_err(|_| ImageRequestError::Malformed)?;
    let choice = &response["choices"][0];
    match choice["finish_reason"].as_str() {
        Some("stop") => {}
        Some("length") => return Err(ImageRequestError::Truncated),
        Some("content_filter") => return Err(ImageRequestError::Filtered),
        _ => return Err(ImageRequestError::Malformed),
    }
    choice["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or(ImageRequestError::Malformed)
}

fn parse_endpoint(raw: &str) -> Result<Url, &'static str> {
    const INVALID_ENDPOINT: &str =
        "模型服务需要完整的 HTTPS Chat Completions URL，且不能含用户信息、查询参数或片段";
    let raw = raw.trim();
    let (_, authority) = raw.split_once("://").ok_or(INVALID_ENDPOINT)?;
    let authority = authority
        .split(['/', '?', '#'])
        .next()
        .ok_or(INVALID_ENDPOINT)?;
    if authority.is_empty()
        || authority.contains('@')
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
    {
        return Err(INVALID_ENDPOINT);
    }
    let endpoint = Url::parse(raw).map_err(|_| INVALID_ENDPOINT)?;
    if endpoint.scheme() != "https"
        || !endpoint.has_host()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.path() == "/"
    {
        return Err(INVALID_ENDPOINT);
    }
    Ok(endpoint)
}

fn status_error(status: StatusCode) -> &'static str {
    match status.as_u16() {
        300..=399 => "服务返回了意外的重定向",
        400 | 422 => "未接受这次对话请求，请缩短输入后重试",
        401 | 403 => "API Key 无效或没有访问权限，请检查模型服务配置",
        402 => "账户余额不足，请充值后重试",
        408 | 504 => TIMED_OUT,
        413 => "请求内容超过大小限制，请缩短输入后重试",
        429 => "的请求频率或并发数已达上限，请稍后重试",
        503 => "服务繁忙，请稍后重试",
        _ => SERVER_ERROR,
    }
}

#[derive(Default)]
struct Stream<'a> {
    trace: Option<&'a ChatTrace<'a>>,
    expanded_batch_tool: Option<&'static str>,
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    received_bytes: usize,
    content: String,
    tool_calls: BTreeMap<usize, ToolCall>,
    finish_reason: Option<Finish>,
    done: bool,
    total_tokens: Option<u64>,
    context_limit: bool,
}

#[derive(Deserialize)]
struct Event {
    choices: Option<Vec<Choice>>,
    error: Option<Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    total_tokens: u64,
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
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToolType {
    Function,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<ToolType>,
    #[serde(default)]
    function: ToolFunctionDelta,
}

#[derive(Default, Deserialize)]
struct ToolFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

impl Stream<'_> {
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
            trace("llm_stream", &|| {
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
        if let Some(error) = event.error {
            self.context_limit = context_error(&error);
            return Err(SERVER_ERROR);
        }
        if let Some(usage) = event.usage {
            self.total_tokens = Some(usage.total_tokens);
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
            Some(Finish::Length) => return Err("回复超过长度限制，请缩短请求后重试"),
            Some(Finish::ContentFilter) => return Err("已停止生成此回复，请调整输入后重试"),
            Some(Finish::InsufficientSystemResource) => return Err(SERVER_ERROR),
            Some(Finish::Aborted) => return Err(INCOMPLETE),
            reason => self.finish_reason = reason,
        }
        for delta in choice.delta.tool_calls.into_iter().flatten() {
            self.append_tool_call(delta)?;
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

    fn append_tool_call(&mut self, delta: ToolCallDelta) -> Result<(), &'static str> {
        let max_calls = if self.expanded_batch_tool.is_some() {
            MAX_EXPANDED_TOOL_CALLS
        } else {
            MAX_TOOL_CALLS
        };
        if delta.index >= max_calls {
            return Err(OVERSIZED);
        }
        let ToolFunctionDelta { name, arguments } = delta.function;
        let call = match self.tool_calls.entry(delta.index) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                let ToolType::Function = delta.kind.ok_or(MALFORMED)?;
                entry.insert(ToolCall {
                    id: delta.id.filter(|id| !id.is_empty()).ok_or(MALFORMED)?,
                    name: name.filter(|name| !name.is_empty()).ok_or(MALFORMED)?,
                    arguments: String::new(),
                })
            }
            std::collections::btree_map::Entry::Occupied(entry) => {
                let call = entry.into_mut();
                if delta.id.is_some_and(|id| id != call.id)
                    || name.is_some_and(|name| name != call.name)
                {
                    return Err(MALFORMED);
                }
                call
            }
        };
        if let Some(arguments) = arguments {
            if call.arguments.len() + arguments.len() > MAX_TOOL_ARGUMENT_BYTES {
                return Err(OVERSIZED);
            }
            call.arguments.push_str(&arguments);
        }
        Ok(())
    }

    fn finish(self) -> Result<Completion, &'static str> {
        if !self.done {
            return Err(INCOMPLETE);
        }
        match self.finish_reason {
            Some(Finish::Stop) if self.tool_calls.is_empty() => Ok(Completion::Text {
                content: self.content,
                total_tokens: self.total_tokens,
            }),
            Some(Finish::ToolCalls) if !self.tool_calls.is_empty() => {
                let ordinary_calls = self
                    .tool_calls
                    .values()
                    .filter(|call| Some(call.name.as_str()) != self.expanded_batch_tool)
                    .count();
                if ordinary_calls > MAX_TOOL_CALLS {
                    return Err(OVERSIZED);
                }
                let mut ids = HashSet::new();
                if !self.tool_calls.keys().copied().eq(0..self.tool_calls.len())
                    || !self.tool_calls.values().all(|call| ids.insert(&call.id))
                {
                    return Err(MALFORMED);
                }
                Ok(Completion::ToolCalls {
                    content: self.content,
                    calls: self.tool_calls.into_values().collect(),
                    total_tokens: self.total_tokens,
                })
            }
            _ => Err(MALFORMED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Capability, ChatClient, ChatImage, ModelPreferences, PngImage, ScreenshotModel,
    };
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    const BODY: &str = concat!(
        ": keep-alive\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"你好 👋\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n",
        "data: [DONE]\r\n\r\n",
    );
    const TIMEOUT: Duration = Duration::from_secs(5);
    fn tools() -> [ToolDefinition; 1] {
        [ToolDefinition {
            name: "test",
            description: "Test tool",
            parameters: json!({"type":"object"}),
        }]
    }

    fn expected_tools() -> Value {
        json!([{"type":"function","function":{
            "name":"test","description":"Test tool","parameters":{"type":"object"}
        }}])
    }

    fn image_request(bytes: Vec<u8>, width: u32, height: u32) -> ImageRequest<'static> {
        ImageRequest {
            image: PngImage {
                bytes: Arc::new(bytes),
                width,
                height,
            },
            system: "系统指令",
            instruction: "图像请求",
        }
    }

    #[tokio::test]
    async fn compatible_chat_endpoint_receives_the_chat_model_and_standard_fields() {
        let (endpoint, server) = serve(|socket, headers, body| {
            assert!(headers.contains("authorization: Bearer compatible-test-key\r\n"));
            assert_eq!(
                body,
                json!({
                    "model": "configured-chat",
                    "messages": [{"role":"user","content":"测试"}],
                    "tools": expected_tools(),
                    "stream": true,
                })
            );
            respond(
                socket,
                "200 OK",
                BODY,
                "content-type: text/event-stream\r\n",
            );
        });
        let client = ChatClient::for_compatible_test(endpoint).unwrap();
        let completion = client
            .complete_with_context(
                "compatible-test-key",
                &[ChatMessage::User("测试".into())],
                &tools(),
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            completion.message(),
            ChatMessage::Assistant("你好 👋".into())
        );
    }

    #[tokio::test]
    async fn compatible_image_endpoint_receives_the_image_model_and_standard_fields() {
        let image_url = "data:image/png;base64,eA==";
        let (endpoint, server) = serve(move |socket, _, body| {
            assert_eq!(body["model"], "configured-vision");
            assert_eq!(body["stream"], false);
            assert_eq!(body["messages"][0]["content"], "系统指令");
            assert_eq!(body["messages"][1]["content"][0]["text"], "图像请求");
            assert_eq!(
                body["messages"][1]["content"][1],
                json!({
                    "type":"image_url","image_url":{"url":image_url}
                })
            );
            assert!(body.get("tools").is_none());
            assert!(body.get("thinking").is_none());
            assert!(body.get("response_format").is_none());
            assert!(body.get("max_tokens").is_none());
            respond(
                socket,
                "200 OK",
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"text\":\"截图原文\"}"}}]}"#,
                "content-type: application/json\r\n",
            );
        });
        let route = ModelPreferences::compatible_for_test()
            .test_route(&endpoint, Capability::Screenshot)
            .unwrap();
        let model = ScreenshotModel(route);
        let output = model
            .complete_image_json_with_key("key", image_request(vec![b'x'], 1, 1))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(output, r#"{"text":"截图原文"}"#);
    }

    #[tokio::test]
    async fn deepseek_encodes_a_standalone_image_request_and_returns_its_content() {
        use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};

        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[30, 60, 90].repeat(128 * 64),
                128,
                64,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        let (endpoint, server) = serve(|socket, headers, request| {
            assert!(headers
                .to_ascii_lowercase()
                .contains("authorization: bearer test-key"));
            assert_eq!(request["model"], "deepseek-flash");
            assert_eq!(request["stream"], false);
            assert_eq!(request["response_format"]["type"], "json_object");
            assert_eq!(request["thinking"], json!({"type":"disabled"}));
            assert_eq!(request["max_tokens"], 8192);
            assert!(request.get("tools").is_none());
            let messages = request["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 2);
            let image = &messages[1]["content"][1];
            assert_eq!(image["type"], "image_url");
            assert_eq!(image["image_url"]["detail"], "original");
            assert!(image["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/webp;base64,"));
            let response = json!({"choices":[{
                "finish_reason":"stop","message":{
                    "content":json!({"text":"    第一行\n  let x = 1;\n"}).to_string()
                }
            }]});
            respond(
                socket,
                "200 OK",
                &response.to_string(),
                "content-type: application/json\r\n",
            );
        });
        let route = ModelPreferences::default()
            .test_route(&endpoint, Capability::Screenshot)
            .unwrap();
        let model = ScreenshotModel(route);
        let content = model
            .complete_image_json_with_key("test-key", image_request(png, 128, 64))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            content,
            json!({"text":"    第一行\n  let x = 1;\n"}).to_string()
        );
    }

    #[test]
    fn encodes_user_attachment_images_as_ordered_content_parts() {
        let message = ChatMessage::UserWithImages {
            content: "比较两张图片".into(),
            images: vec![
                ChatImage {
                    label: "第一张".into(),
                    data_url: "data:image/png;base64,AA==".into(),
                },
                ChatImage {
                    label: "第二张".into(),
                    data_url: "data:image/jpeg;base64,AQ==".into(),
                },
            ],
        };
        assert_eq!(
            encode_message(&message),
            json!({"role":"user","content":[
                {"type":"text","text":"比较两张图片"},
                {"type":"text","text":"第一张"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},
                {"type":"text","text":"第二张"},
                {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,AQ=="}},
            ]})
        );
    }

    #[test]
    fn rejects_truncation_and_malformed_provider_envelopes() {
        let response = json!({"choices":[{
            "finish_reason":"length","message":{"content":"{\"text\":\"截断\"}"}
        }]});
        assert_eq!(
            parse_image_completion(response.to_string().as_bytes()),
            Err(ImageRequestError::Truncated)
        );
        let response = json!({"choices":[{
            "finish_reason":"stop","message":{"content":null}
        }]});
        assert_eq!(
            parse_image_completion(response.to_string().as_bytes()),
            Err(ImageRequestError::Malformed)
        );
    }

    #[test]
    fn retains_usage_on_the_final_content_chunk() {
        let mut stream = Stream::default();
        let data = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"完成\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"total_tokens\":120}}\n\n",
            "data: [DONE]\n\n",
        );
        stream.push(data.as_bytes(), &mut |_| {}).unwrap();
        let completion = stream.finish().unwrap();
        assert_eq!(completion.total_tokens(), Some(120));
        assert_eq!(completion.message(), ChatMessage::Assistant("完成".into()));
    }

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
        assert_eq!(
            stream.finish().unwrap().message(),
            ChatMessage::Assistant(text)
        );
    }

    #[test]
    fn an_expanded_batch_keeps_the_ordinary_limit_and_a_total_limit() {
        let parse =
            |ordinary: usize, expanded: usize| {
                let calls = (0..ordinary + expanded)
                .map(|index| json!({
                    "index":index,"id":format!("call-{index}"),"type":"function",
                    "function":{"name": if index < ordinary { "ordinary" } else { "expanded" }}
                }))
                .collect::<Vec<_>>();
                let event = json!({"choices":[{
                    "index":0,"delta":{"tool_calls":calls},"finish_reason":"tool_calls"
                }]});
                let input = format!("data: {event}\n\ndata: [DONE]\n\n");
                let mut stream = Stream {
                    expanded_batch_tool: Some("expanded"),
                    ..Stream::default()
                };
                stream.push(input.as_bytes(), &mut |_| {})?;
                stream.finish()
            };
        assert!(parse(4, 28).is_ok());
        assert!(matches!(parse(5, 1), Err(OVERSIZED)));
        assert!(matches!(parse(4, 29), Err(OVERSIZED)));
    }

    #[test]
    fn rejects_tool_calls_without_an_initial_id() {
        let payload = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}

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
        assert_eq!(malformation, "返回了无法识别的数据");
        let mut stream = Stream::default();
        let error = stream
            .push(
                b"data: {\"error\":{\"message\":\"sk-sensitive-example\"}}\n\n",
                &mut |_| {},
            )
            .unwrap_err();
        assert_eq!(error, "服务未能完成回复，请重试");
    }

    #[test]
    fn reports_length_limited_replies() {
        let mut stream = Stream::default();
        let payload = br#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}

"#;
        let error = stream.push(payload, &mut |_| {}).unwrap_err();
        assert_eq!(error, "回复超过长度限制，请缩短请求后重试");
    }

    #[test]
    fn rejects_a_stream_with_an_oversized_line_even_without_a_delimiter() {
        let mut stream = Stream::default();
        let error = stream
            .push(&vec![b'a'; 300 * 1024], &mut |_| {})
            .unwrap_err();
        assert_eq!(error, "回复数据超过大小限制");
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
                    "stream_options": { "include_usage": true },
                    "max_tokens": 8192,
                    "messages": [{"role": "user", "content": "测试"}],
                    "tools": expected_tools(),
                })
            );
            respond(
                socket,
                "200 OK",
                BODY,
                "content-type: text/event-stream\r\n",
            );
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        let messages = [ChatMessage::User("测试".into())];
        let cancel = CancellationToken::new();
        let mut emitted = String::new();
        let completion = client
            .complete_with_context(
                "sk-test-private",
                &messages,
                &tools(),
                &cancel,
                None,
                |part| emitted.push_str(part),
            )
            .await
            .unwrap();
        assert_eq!(
            completion.message(),
            ChatMessage::Assistant(emitted.clone())
        );
        assert_eq!(emitted, "你好 👋");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn cancels_after_the_first_event_while_the_body_is_open() {
        let events = std::sync::Mutex::new(Vec::new());
        let trace = |event, data: &dyn Fn() -> Value| {
            events.lock().unwrap().push((event, data()));
        };
        let (finished, wait) = std::sync::mpsc::channel();
        let (endpoint, server) = serve(move |socket, _, body| {
            assert_eq!(body["max_tokens"], 8192);
            assert_eq!(body["tools"], expected_tools());
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 20000\r\n\r\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"一\"}}}}]}}\n\n").unwrap();
            wait.recv_timeout(TIMEOUT).ok();
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        let cancel = CancellationToken::new();
        let mut emitted = String::new();
        let result = tokio::time::timeout(
            TIMEOUT,
            client.complete_with_context(
                "sk-test-private",
                &[],
                &tools(),
                &cancel,
                Some(&trace),
                |part| {
                    emitted.push_str(part);
                    cancel.cancel();
                },
            ),
        )
        .await;
        let _ = finished.send(());
        server.join().unwrap();
        assert_eq!(
            result.unwrap().unwrap_err().to_string(),
            "已停止 DeepSeek 回复"
        );
        assert_eq!(emitted, "一");
        let events = events.into_inner().unwrap();
        assert_eq!(events[2].0, "llm_stream");
        assert_eq!(events[2].1["event"]["choices"][0]["delta"]["content"], "一");
        assert_eq!(events[3].0, "llm_cancelled");
    }

    #[tokio::test]
    async fn maps_http_errors_without_echoing_the_body() {
        let (endpoint, server) = serve(|socket, _, _| {
            respond(socket, "401 Unauthorized", "sk-test-private", "");
        });
        let client = ChatClient::for_test(endpoint).unwrap();
        let error = client
            .complete_with_context(
                "sk-test-private",
                &[],
                &tools(),
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "DeepSeek API Key 无效或没有访问权限，请检查模型服务配置"
        );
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
        let client = ChatClient::for_test(endpoint).unwrap();
        let error = client
            .complete_with_context(
                "sk-test-private",
                &[],
                &tools(),
                &CancellationToken::new(),
                None,
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "DeepSeek 服务返回了意外的重定向");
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
