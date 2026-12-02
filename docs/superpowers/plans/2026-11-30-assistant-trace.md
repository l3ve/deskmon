# AI 对话日志实施计划

> **For agentic workers:** Use Superpowers to verify each task. Track steps with checkboxes.

**目标**　提供默认关闭的本地 JSONL 日志，以便复盘 Deskmon 的模型请求、流式响应、工具调用和用户确认。

**数据格式**　每个对话一个文件。事件带 schemaVersion、timestamp、sequence、sessionId、turnId、requestId、type 和 data。工具事件带 tool_call_id，执行结果沿用生成预览的会话和轮次。日志以实际请求 JSON 与 SSE 事件为准。

- [x] 在 `src-tauri/src/assistant/trace.rs` 实现会话日志、开关和凭据过滤。验证默认关闭、关闭后停止写入、会话拆分、顺序及权限。
- [x] 在 `deepseek.rs` 和 `mod.rs` 记录发出的请求、SSE 事件、拼接结果、错误、取消、工具输入输出、预览、确认和执行结果。用本机模拟接口验收请求与后续 tool 消息的关联。
- [x] 在 `src-tauri/src/settings.rs`、`src-tauri/src/lib.rs` 和 `src/settings.ts` 接入持久化开关、状态和打开日志目录。验证旧设置默认为关闭。
- [x] 写简明格式说明，运行前端与 Rust 测试，打包、签名、覆盖安装并重新打开 Deskmon。
