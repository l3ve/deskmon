# AI 对话日志

在 **偏好设置 → AI 对话** 开启「AI 对话日志」，再发起需要排查的对话。点「打开日志目录」在 Finder 查看文件。macOS 默认位置为 `~/Library/Logs/com.sansan.deskmon/assistant/`。开关默认关闭，关闭后停止写入，已有文件可继续查看。

一个 `.jsonl` 文件对应一个对话。关窗再打开沿用同一个文件，新建对话后使用新文件。每行是一个完整 JSON 对象，便于从文件中间读取，或用脚本按事件类型筛选。

新文件按 `ai-log-年月日时分-会话标识.jsonl` 命名，例如 `ai-log-202611301604-9f728ce0f5f64f8a9758146dd51f0a23-0.jsonl`。文件名中的日期和时分取该对话首次写日志时的系统本地时间。

| 字段 | 用途 |
| --- | --- |
| `schemaVersion` | 当前为 `1` |
| `timestamp` | UTC 事件时间 |
| `sequence` | 在应用进程中的写入顺序 |
| `sessionId` | 对话标识，也用于日志文件名 |
| `turnId` | Deskmon 分配的对话轮次，会话级事件为 `null` |
| `requestId` | 本轮内的请求序号，从 `1` 开始。工具执行后发出的后续请求递增此编号。本地事件为 `null` |
| `type`、`data` | 事件类型和对应数据 |

普通对话通常包含 `turn_started`、`user_message`、`llm_request`、`llm_http_response`、若干 `llm_stream`、`llm_response` 和 `turn_completed`。每条 `llm_stream.data.event` 对应一条 SSE 的 `data` 事件。拼接后的消息写在 `llm_response.data.message`。失败和取消分别使用 `llm_error`、`llm_cancelled` 等事件。

如果已安装 `jq`，可以从一份日志抽出每次请求的完整结构：

```sh
jq -c 'select(.type == "llm_request") | {turnId, requestId, body: .data.body}' /path/to/conversation.jsonl
```

开启后，对话内容、模型请求和流式回复会保存在本机。模型调用 `read_file` 后，回传的文件正文会出现在下一条 `llm_request` 的 `role: "tool"` 消息中。应用读取的 DeepSeek API Key 与 HTTP 认证头会从日志数据中排除。

## 旧版文件夹整理日志

旧版有整理目录功能。在旧日志里，可以用 `data.tool_call_id` 关联 `tool_call` 和 `tool_result`。下一条请求的 `data.body.messages` 会包含上一条工具调用和对应的 `role: "tool"` 消息。预览、用户确认、移动和撤销也记录在产生方案的对话文件里。

例如，工具结果在日志中以结构化对象保存：

```json
{
  "schemaVersion": 1,
  "timestamp": "2026-11-30T07:30:00.000Z",
  "sequence": 12,
  "sessionId": "9f728ce0f5f64f8a9758146dd51f0a23-0",
  "turnId": 2,
  "requestId": 1,
  "type": "tool_result",
  "data": {
    "tool_call_id": "call_scan",
    "name": "scan_folder",
    "result": { "files": [{ "id": "file-1", "name": "截图示例.png", "extension": "png" }] }
  }
}
```

实际发出的下一次请求会把 `result` 序列化为 `role: "tool"` 消息里的字符串 `content`。可以在 `llm_request` 对照这两种结构。
