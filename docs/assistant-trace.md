# AI 对话日志

在 **AI 对话 → Agent 设置** 开启「AI 对话日志」，再发起需要排查的对话。点「打开日志目录」在 Finder 查看文件。macOS 默认位置为 `~/Library/Logs/com.sansan.deskmon/assistant/`。开关默认关闭，关闭后停止写入，已有文件可继续查看。

一个 `.jsonl` 文件对应一个对话。关窗再打开沿用同一个文件，新建对话后使用新文件。每行是一个完整 JSON 对象，便于从文件中间读取，或用脚本按事件类型筛选。

新文件按 `ai-log-年月日时分-会话标识.jsonl` 命名，例如 `ai-log-202611301604-9f728ce0f5f64f8a9758146dd51f0a23-0.jsonl`。文件名中的日期和时分取该对话首次写日志时的系统本地时间。

| 字段 | 用途 |
| --- | --- |
| `schemaVersion` | 当前为 `1` |
| `timestamp` | UTC 事件时间 |
| `sequence` | 在应用进程中的写入顺序 |
| `sessionId` | 对话标识，也用于日志文件名 |
| `turnId` | Deskmon 分配的对话轮次，会话级事件为 `null` |
| `requestId` | 本轮对话或本次压缩内的请求序号，从 `1` 开始。后续请求递增此编号。本地事件为 `null` |
| `compactionId` | 压缩操作的标识。压缩事件与随后使用该摘要的请求共享此值，普通对话可省略 |
| `type`、`data` | 事件类型和对应数据 |

普通对话通常包含 `turn_started`、`user_message`、`llm_request`、`llm_http_response`、若干 `llm_stream`、`llm_response` 和 `turn_completed`。每条 `llm_stream.data.event` 对应一条 SSE 的 `data` 事件。拼接后的消息写在 `llm_response.data.message`。失败和取消分别使用 `llm_error`、`llm_cancelled` 等事件。

如果已安装 `jq`，可以从一份日志抽出每次请求的完整结构：

```sh
jq -c 'select(.type == "llm_request") | {turnId, requestId, body: .data.body}' /path/to/conversation.jsonl
```

开启后，对话内容、模型请求和流式回复会保存在本机。模型调用 `read_file` 后，回传的文件正文会出现在本轮下一条 `llm_request` 的 `role: "tool"` 消息中。后续请求中的工具历史以普通 `assistant` 消息携带短记录 JSON 或 `tool_record_ref`。应用读取的模型服务 API Key 与 HTTP 认证头会从日志数据中排除。

个性记忆区和记忆工具的原始参数、证据、工具结果继续脱敏。网页搜索和资料集工具的原始参数、工具结果也在日志中脱敏。`memoryContextBytes` 表示请求中省略的记忆区大小，`memoryToolCallCount` 记录记忆工具调用数，`redactedToolDeltas` 记录脱敏的流片段数。普通消息和回答正文按原有规则记录，包括用户或模型在正文里写出的查询和链接。

工具历史的短记录沿用来源工具的脱敏规则。`find_tool_records` 和 `read_tool_record` 的参数与工具结果在日志中脱敏，归档的参数和结果保存在会话临时文件中。

排查自动记忆时，通过同一个 `turnId` 查看下列事件。

| 事件 | 如何判断 |
| --- | --- |
| `memory_skill` | `source` 表示所选正文来自 `local` 或 `bundled`。`includedInPrompt` 表示正文是否进入主请求。`fallbackReason` 记录本机覆盖的缺失、无效或超预算，`notIncludedReason` 记录所选正文放不进主请求的原因。主请求未带入正文时，主动意图补问仍可采用默认稿。 |
| `llm_request` / `llm_response` | 在请求的 `body.tools` 中查看是否提供 `propose_memory`。响应的 `memoryToolCallCount` 缺省表示未调用。 |
| `memory_proposal_validation` | `toolCallId` 对应模型调用。`explicitRequest` 是模型判定的主动保存意图。每条提案按提交顺序记录 `action`、已有词条的 `candidateId` 及 `rejection`。`rejection` 为 `null` 表示已暂存等待复核。格式错误以 `error` 记录。 |
| `memory_request_decision` | 对话模型漏交结构化判断时补问一次。记录 `explicitRequest`、候选校验结果及 `stagedCount`，或请求失败类别。完整提示、原话和模型输出保持私密。旧版同类事件叫 `memory_explicit_extraction`。 |
| `memory_review` | `proposed` 是候选数量，`accepted` 是复核后通过本地准入检查的数量。`status` 区分完成、请求失败、复核结果无效及无法构建请求。日志仅记录状态与计数，复核输入、证据和模型输出保持私密。 |
| `memory_commit` | 提交已暂存的提案时记录 `stagedCount`、`savedCount` 和 `status`。`saved` 表示有词条入库，`no_changes` 表示提交未产生新记录，`failed` 会附上本地提交错误。取消或模型回复失败可以对照 `cancel_requested`、`turn_cancelled` 或 `turn_error`。 |

`evidence_not_found` 表示本轮用户文本中找不到引用。`invalid_entry_reference` 表示提案的词条标识缺失、不可用或与操作类型不相符。旧日志可能保留 `topic`、`reaffirm` 以及当时的主题、词条和作用域拒绝原因。诊断事件只写入开启日志后的本机文件。

模型会在工具结果中收到被拒提案的序号和原因。找不到本轮引文时，结果附带重新摘录原话的提示。模型重提时，同一轮会出现另一条 `memory_proposal_validation`。完整工具结果继续按原规则脱敏。

```sh
jq -c 'select(.type == "memory_skill" or .type == "memory_proposal_validation" or .type == "memory_request_decision" or .type == "memory_review" or .type == "memory_commit") | {turnId, type, data}' /path/to/conversation.jsonl
```

## 资料集检索日志

资料集启用且本地前置检索命中时，首个 `llm_request` 会带有一对 `search_document_collection` 调用和工具消息，调用 ID 以 `deskmon-collection-` 开头。通过相同的 `tool_call_id` 可以核对配对关系。日志把工具消息的 `content` 记为 `null`，模型请求仍携带命中的原文。回答正文按常规规则记录。

## 上下文压缩日志

`context_compaction_started` 记录触发原因、模型、已知模型容量和压缩前估算。`context_compaction_response` 记录请求数、耗时、失败原因及压缩前后的 `beforeEstimatedTokens` 和 `afterEstimatedTokens`。`actualTotalTokens` 来自模型返回的用量，缺少用量时为 `null`。`context_compaction_finished` 的 `status` 表示摘要已提交（`succeeded`）、失败（`failed`）或取消（`cancelled`）。

压缩请求的 `turnId` 为 `null`。要检查压缩后模型收到的摘要，找到同一个 `compactionId` 下第一条带 `turnId` 的 `llm_request`，查看 `data.body.messages`。用于压缩的历史包含需脱敏的工具内容时，日志中的合成用户消息正文置为 `null`，并标记 `redactedCompactionInput`。现有对话日志、凭据脱敏和个性记忆脱敏规则同样适用。

```sh
jq -c 'select(.compactionId == 7) | {type, turnId, requestId, data}' /path/to/conversation.jsonl
```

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
