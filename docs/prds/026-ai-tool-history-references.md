# PRD 026 · AI 对话工具历史引用与回读

- **状态** 后端已实现。模拟模型集成测试及真实 DeepSeek 对话验收通过，已验证短记录直接使用和长记录分页回读。
- **创建日期** 2026-12-16。
- **规格 Issue** [Deskmon #62](https://github.com/l3ve/deskmon/issues/62)。
- **关联需求** 补充 [PRD 018 上下文预算与压缩](018-ai-context-compaction.md)中工具历史的组装规则。沿用 [PRD 013 文件工具权限](013-ai-file-tool-permissions.md)和 [PRD 015 对话附件](015-ai-conversation-attachments.md)的授权及跨轮保留范围。
- **后续覆盖** 工具记录随对话归档保存，回读归档前须逐次审批。本文的临时文件示例描述查询时使用的记录格式。 [PRD 028](028-ai-conversation-persistence-and-archive.md)

## 一次工具调用怎么进入历史

1. **本轮执行使用两条原始消息。** 模型发出一条含 `tool_calls` 的 `assistant` 消息，Deskmon 回传一条带相同调用 ID 的 `tool` 消息。[原始消息示例](#本轮的原始消息)
2. **本轮结束后合成一条 JSON 记录。** 把工具名、调用 ID、状态、参数和结果放进同一条记录。合并的是两条消息的结构，参数和结果保留原文。先应用现有的跨轮保留规则，再逐个调用做这一步。[压缩后的 JSON 示例](#未超过门槛的压缩记录)
3. **按合并后的 JSON 大小决定发什么。** **≤ 1,024 个估算 token** 时，直接把这条压缩后的 JSON 发到后续历史。**> 1,024 个估算 token** 时，将参数和结果写入当前会话的临时文件，后续历史只发引用。模型需要细节时，通过引用 ID 回读参数或结果。[超出门槛后的引用](#超出门槛后的历史引用)

## 消息数据结构

### 本轮的原始消息

单次 `read_file` 的工具调用和结果在本轮协议消息中分别是下面两项。

```json
[
  {
    "role": "assistant",
    "content": null,
    "tool_calls": [{
      "id": "call_17",
      "type": "function",
      "function": { "name": "read_file", "arguments": "{\"path\":\"/project/src/config.ts\"}" }
    }]
  },
  {
    "role": "tool",
    "tool_call_id": "call_17",
    "content": "export const PORT = 8080;\nexport const HOST = \"localhost\";\n"
  }
]
```

### 未超过门槛的压缩记录

上面的两条消息合并后得到下面这条 JSON。它在门槛以内，整个对象序列化成字符串，作为后续历史中一条普通 `assistant` 消息的 `content`。

```json
{
  "tool_call_id": "call_17",
  "status": "succeeded",
  "function": {
    "name": "read_file",
    "arguments": "{\"path\":\"/project/src/config.ts\"}"
  },
  "result": "export const PORT = 8080;\nexport const HOST = \"localhost\";\n"
}
```

- `tool_call_id` 和 `function.name` 为原工具调用的 ID 和名称，类型均为字符串。
- `status` 取 `succeeded` 或 `failed`，来自工具的执行结果。
- `function.arguments` 与 `result` 分别使用原工具参数字符串和原工具结果的 `content` 字符串。即使工具参数或结果本身是 JSON，也保留原字符串。

### 超出门槛后的历史引用

如果同样的 `read_file` 返回一份大文件，合并后的 JSON 就可能超过门槛。此时将 `function.arguments` 和 `result` 存入同一条本地工具记录，后续历史的 `assistant.content` 改为下方引用序列化成的字符串。引用告诉模型调用了哪个工具、是否成功。模型要核对路径、命令或实际结果时，用 `recordId` 回读相应字段。

```json
{
  "type": "tool_record_ref",
  "recordId": "tr_8f6ae5c9",
  "toolName": "read_file",
  "status": "succeeded"
}
```

- `recordId` 由 Deskmon 分配，是当前会话内唯一、稳定的字符串。重复执行同一工具和参数时，每次执行各自取得一个 ID。模型生成的工具调用 ID 继续用于普通工具消息配对。
- `toolName` 为原工具名。`status` 取 `succeeded` 或 `failed`，来自原调用的执行结果。

### 会话临时文件中的工具记录

每个会话使用独立的本地临时文件。文件按 JSON Lines 保存，一行一条记录。下面展开了上一节引用指向的记录，`result` 用占位文字表示实际保存的大文件正文。

```json
{
  "version": 1,
  "recordId": "tr_8f6ae5c9",
  "toolName": "read_file",
  "status": "succeeded",
  "arguments": "{\"path\":\"/project/src/config.ts\"}",
  "result": "原工具返回的完整文本"
}
```

`arguments` 和 `result` 分别保存原参数字符串和原工具结果字符串。即使内容本身是 JSON，两个字段也使用字符串。索引只保存记录定位和筛选所需的元数据。当前对话的持久化记录在重启后用于恢复索引，结束的对话工具记录随归档到期或手动删除。 [PRD 028](028-ai-conversation-persistence-and-archive.md)

## 计量与写入

- 门槛复用 [PRD 018](018-ai-context-compaction.md) 的文本估算规则，对合并后、作为 `content` 的紧凑 JSON 字符串计算 token，包括字段名、调用 ID、状态、工具名、参数、结果和 JSON 标点。外层消息开销计入整轮上下文预算。
- 同批调用各自判断门槛。压缩后的 JSON 和引用按原调用顺序进入后续历史，原助手消息里的回答正文保留一次。后续普通请求和手动压缩请求都使用这份历史，预算按实际内容计算。
- 本地工具记录及索引就绪后才发布对应引用。写入失败时使用合并后的 JSON，沿用现有预算和超限处理。聊天记录继续展示原有的用户消息和回答正文。

## 查找和回读

当前会话有工具记录时，普通对话请求提供以下两个工具，并告诉模型如何使用引用中的 `recordId`。

| 工具 | 参数 | 成功结果 |
| --- | --- | --- |
| `find_tool_records` | `toolName?: string`、`query?: string`、`cursor?: string`。至少提供工具名或查询词之一。 | `{ records: ToolRecordRef[], nextCursor: string \| null }`。`ToolRecordRef` 为上面的引用对象。 |
| `read_tool_record` | `recordId: string`、`part: "arguments" \| "result"`、`cursor?: string`。 | `{ recordId: string, part: "arguments" \| "result", content: string, nextCursor: string \| null }`。`content` 为所选字段的一段原文。 |

- 查找按 `toolName` 精确匹配工具名，按 `query` 在已有的 `arguments` 中匹配子串。两项均提供时，先按工具名筛选，再匹配参数。关键词查找会读取历史参数，因此与 `read_tool_record` 一样须先取得用户授权。找到多条记录时分页返回引用，参数和结果原文通过 `read_tool_record` 按 `recordId` 读取。 [PRD 028](028-ai-conversation-persistence-and-archive.md)
- 两种结果均走现有工具结果消息。首请求省略 `cursor`。`nextCursor` 为 `null` 表示到末页，否则用同一会话、同一查询或记录字段及返回的游标继续。按可用上下文预算分页，每页至多 1,024 个估算 token，分页后的原文可以按顺序拼回完整字段。
- 一轮对话内，查找和回读最多占用 8 个工具轮次，普通工具的轮次额度独立计数。
- 读取的是当时的记录快照。需要当前文件正文时，仍通过原文件读取工具和相应授权。无效 ID、失效游标或记录读不到时，返回现有的 `{ "error": "…" }` 工具错误结构。
- 查找和回读结果供当前轮使用，结束后通过原记录 ID 再次访问。分页正文不会再次生成历史工具记录。

## 手动压缩与诊断

- 手动压缩继续生成一份摘要。摘要提示词要求保留接续任务所需的记录 ID，即使摘要没有提到某条记录，当前会话的模型仍可按工具名或原参数中的文字查找。工具记录文件和索引的生命周期由会话管理。
- 调试日志沿用已有的工具结果和凭据脱敏规则。压缩后的 JSON 与回读原文遵循源工具的脱敏要求，引用与查找结果只包含允许进入模型历史的元数据。

## 验收

| 场景 | 预期结果 |
| --- | --- |
| 门槛边界 | 合并后的 JSON 估算为 1,023 或 1,024 时，直接发送这条压缩后的 JSON。估算为 1,025 时写入参数和结果并发出引用。覆盖参数和结果单算未过门槛、合并后的 JSON 过门槛的情况。 |
| 同批长短调用 | 本轮续发收到原始的配对消息。后续正常请求按原调用顺序发出压缩后的 JSON 与引用，回答正文出现一次。 |
| 分别回读参数和结果 | 两个字段可以独立读取。分页原文拼接后与保存的字段相同，覆盖中文、换行与转义字符。 |
| 不同工具与相同参数 | 文件工具和其他符合归档条件的工具使用同一格式。用原参数中的路径或查询词找到引用。两次相同调用可分别按各自的 ID 读回对应结果。 |
| 手动压缩 | 压缩请求使用精简后的历史。摘要省略某条记录 ID 后，仍可按工具名或原参数中的文字查找并回读。 |
| 会话隔离和归档失败 | 重启可恢复当前对话的工具记录，Agent 回读范围限于当前对话。归档失败时原历史可用。归档遵循现有跨轮保留和日志脱敏规则。 |
| 请求预算 | 草稿预检、发送校验和手动压缩都以实际进入请求的工具历史形态计量。 |
