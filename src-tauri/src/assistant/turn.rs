use super::{tools, trace::TraceContext};
use crate::model::{ChatClient, ChatMessage, Completion, ToolCall};
use serde_json::{json, Value};
use std::future::Future;
use tokio_util::sync::CancellationToken;

const MAX_TOOL_ROUNDS: u64 = 3;

pub(super) struct TurnResult {
    pub(super) messages: Vec<ChatMessage>,
    pub(super) total_tokens: Option<u64>,
}

pub(super) struct TurnContext {
    pub(super) id: u64,
    pub(super) trace: TraceContext,
    pub(super) text: String,
    pub(super) system_prompt: String,
    pub(super) history: Vec<ChatMessage>,
    pub(super) cancel: CancellationToken,
}

pub(super) async fn run<F, Fut>(
    context: TurnContext,
    connection: impl Future<Output = Result<(ChatClient, String), String>>,
    on_text: impl FnMut(&str) + Send,
    execute_tool: F,
) -> Result<TurnResult, String>
where
    F: FnMut(ToolCall, CancellationToken) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    let connection = connection.await;
    let trace = context.trace.clone();
    let user_trace = connection
        .as_ref()
        .map_or_else(|_| trace.clone(), |(_, key)| trace.with_secret(key));
    user_trace.record(
        "user_message",
        || json!({"role":"user","content":context.text}),
    );
    let cancel = context.cancel.clone();
    let result = match connection {
        Ok((client, key)) => complete_turn(&client, &key, context, on_text, execute_tool).await,
        Err(error) => Err(error),
    };
    if let Err(error) = &result {
        let event = if cancel.is_cancelled() {
            "turn_cancelled"
        } else {
            "turn_error"
        };
        trace.record(event, || json!({"message":error}));
    }
    result
}

pub(super) async fn complete_turn<F, Fut>(
    client: &ChatClient,
    key: &str,
    context: TurnContext,
    mut on_text: impl FnMut(&str) + Send,
    mut execute_tool: F,
) -> Result<TurnResult, String>
where
    F: FnMut(ToolCall, CancellationToken) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    let mut messages = vec![ChatMessage::System(context.system_prompt)];
    messages.extend(context.history);
    let turn_start = messages.len();
    messages.push(ChatMessage::User(context.text));

    let mut call_ids = std::collections::HashSet::new();
    let mut total_tokens = Some(0_u64);
    let trace = context.trace.with_secret(key);
    let tools = tools::definitions();
    for request_id in 1..=MAX_TOOL_ROUNDS + 1 {
        let request = trace.request(request_id);
        let record = |event, payload: &dyn Fn() -> Value| request.record(event, payload);
        let completion = client
            .complete(
                key,
                &messages,
                &tools,
                &context.cancel,
                Some(&record),
                &mut on_text,
            )
            .await?;
        messages.push(completion.message());
        total_tokens = total_tokens
            .zip(completion.total_tokens())
            .and_then(|(total, tokens)| total.checked_add(tokens));
        match completion {
            Completion::Text { .. } => {
                on_text("");
                return Ok(TurnResult {
                    messages: messages.split_off(turn_start),
                    total_tokens,
                });
            }
            Completion::ToolCalls { calls, .. } => {
                if request_id > MAX_TOOL_ROUNDS {
                    break;
                }
                if !calls.iter().all(|call| call_ids.insert(call.id.clone())) {
                    return Err(format!("{} 返回了重复的工具调用", client.provider().name()));
                }
                messages
                    .extend(execute_tools(calls, context.cancel.clone(), &mut execute_tool).await?);
            }
        }
    }
    Err("这轮对话的工具调用次数已达到上限".into())
}

async fn execute_tools<F, Fut>(
    calls: Vec<ToolCall>,
    cancel: CancellationToken,
    mut execute: F,
) -> Result<Vec<ChatMessage>, String>
where
    F: FnMut(ToolCall, CancellationToken) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    let mut messages = Vec::new();
    for call in calls {
        if cancel.is_cancelled() {
            return Err(tools::CANCELLED.into());
        }
        let call_id = call.id.clone();
        let result = execute(call, cancel.clone()).await;
        if cancel.is_cancelled() {
            return Err(tools::CANCELLED.into());
        }
        let content = result.unwrap_or_else(|error| json!({"error":error}).to_string());
        messages.push(ChatMessage::ToolResult { call_id, content });
    }
    Ok(messages)
}
