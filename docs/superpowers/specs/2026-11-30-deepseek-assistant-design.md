# Deskmon AI 对话

文件工具权限、审批和撤销规则见 [PRD 013](../../prds/013-ai-file-tool-permissions.md)。

下文的最近 12 轮规则属于初始设计，当前连续对话和历史压缩规则见 [PRD 018](../../prds/018-ai-context-compaction.md)。

## 目标

在 Deskmon 内用中文与 DeepSeek 进行多轮对话。

## 对话窗口

- 菜单栏与桌宠右键菜单提供「AI 对话」，打开同一个独立窗口。窗口提供消息列表、输入框、发送、停止和新建对话。
- 首次使用时提示去偏好设置配置个人 DeepSeek API Key。Key 通过 macOS 钥匙串保存，可在偏好设置替换或清除。配置界面只回读配置状态。
- 回复逐步显示。停止会结束当前模型请求，并保留已显示的消息。每次请求携带最近 12 个完整对话轮次，窗口保留当前会话的完整消息列表。
- 关窗只隐藏界面。Deskmon 运行期间，重新打开可继续当前对话。点击「新建对话」可开始空白会话。

## 实现

- Rust 后端管理会话并直连 DeepSeek Chat Completions API，使用固定的官方 HTTPS 地址和 `deepseek-flash` 模型，关闭思考模式。请求支持取消和超时。 [Chat Completions](https://api-docs.deepseek.com/api/create-chat-completion/)
- Tauri 应用层负责窗口、菜单和命令注册。前端显示会话状态，模型回复按纯文本渲染。
- 偏好设置可主动开启本地 [AI 对话日志](../../assistant-trace.md)，记录模型请求和流式响应。API Key 与 HTTP 认证头从日志数据中排除。

## 验收

- 能配置、替换和清除 API Key，并在同一窗口发送多轮消息、查看流式回复、停止回复及新建会话。网络、限流和凭据错误有对应反馈。
- 用模拟 API 验证多轮上下文、流式回复、取消和过期回复处理。有可用的个人 API Key 时，在原生窗口验证真实请求以及关窗重开后继续对话。
