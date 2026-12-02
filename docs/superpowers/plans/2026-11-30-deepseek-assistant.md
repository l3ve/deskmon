# Deskmon AI 对话实施计划

> **For agentic workers:** Use Superpowers to execute and verify each task. Steps use checkbox syntax.

**目标**　交付直连 DeepSeek API 的多轮聊天，以及所选目录的预览、确认、执行和撤销。

**架构**　Rust 持有会话、授权、预览和批次状态。DeepSeek 客户端负责流式协议，文件模块负责本地读写，Tauri 窗口只发出用户命令并显示状态。

**设计**　[Deskmon AI 对话与文件夹整理](../specs/2026-11-30-deepseek-assistant-design.md)

## 1. 目录整理

- [x] 在 `src-tauri/src/assistant/files.rs` 补临时目录用例，覆盖 300/301、筛选、符号链接、无覆盖移动、重查、恢复和空目录。
- [x] 实现 `Folder::open`、`scan`、`plan`、`apply`、`undo`。文件扫描只生成顶层普通文件 ID 和必要元数据。确认后的计划使用目录句柄在 macOS 执行原子无覆盖移动。撤销记录只包含实际成功的移动和所创建目录的身份。
- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml assistant::files`。

## 2. DeepSeek 协议与钥匙串

- [x] 在 `src-tauri/src/assistant/deepseek.rs` 补 SSE 任意分片、多工具参数、截断和中断用例。
- [x] 实现 `Client::complete`，返回完整的助手文本及调用。固定官方 HTTPS 地址、`deepseek-flash` 和关闭思考模式。请求可停止，超时和 API 错误映射为用户可读消息。
- [x] 在 `src-tauri/src/assistant/credential.rs` 实现设置、状态和删除。通过 macOS 钥匙串保存 Key，API Key 永远不作为命令响应或日志内容。
- [x] 运行 `cargo test --manifest-path src-tauri/Cargo.toml assistant::deepseek`。

## 3. 会话、授权与批次

- [x] 在 `src-tauri/src/assistant/mod.rs` 补授权目录、旧请求失效、重复确认和操作互斥用例。
- [x] 实现 `assistant_snapshot`、`assistant_send`、`assistant_pick_folder`、`assistant_clear_folder`、`assistant_reset` 和 `assistant_stop_reply`。只有「思考方案」打开授权目录的扫描和计划工具。工具结果配对返回，流式事件通过 `deskmon-assistant-state` 投影。
- [x] 实现 `assistant_confirm`、`assistant_stop_batch` 和 `assistant_undo`。后端用预览 ID 和勾选项定位已确认路径，整理与撤销共用执行权。窗口隐藏、目录切换和新会话不改变已起动批次。结果与撤销记录独立于聊天。
- [x] 在 `src-tauri/src/lib.rs` 注册命令、菜单和对话窗口。核对命令窗口归属以及关窗隐藏行为。

## 4. 对话窗口与偏好设置

- [x] 在 `src/main.ts` 接入 `src/assistant.ts`。显示普通对话、选目录指引、「思考方案」、文件预览和批次结果。按文件身份保留取消勾选，旧事件不能覆盖新状态。
- [x] 在 `src/settings.ts` 增加 DeepSeek Key 配置，按本项目风格完善对话窗口和设置样式。
- [x] 通过模拟 IPC 的浏览器验证覆盖长文件名、模型输出纯文本、键盘操作、目录不可用、重复提交、进度和直接撤销。

## 5. 整体验证

- [x] 运行 `npm test`、`npm run build`、`cargo test --manifest-path src-tauri/Cargo.toml` 和 `cargo check --manifest-path src-tauri/Cargo.toml`。
- [x] 用模拟 API 和临时目录覆盖聊天、扫描、预览、确认、部分失败和撤销。
- [x] 完成独立代码审查，更新 README、要点与日志。
- [ ] 使用个人 API Key，在原生窗口验证钥匙串、真实请求、系统目录选择器和关窗重开。
