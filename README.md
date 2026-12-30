# Deskmon

Deskmon 是一只常驻 macOS 桌面的像素小宠物，也是一个菜单栏工具。点一下桌宠就能问 Agent、查本地资料或设提醒，平时也可以用它截图、提取文字和顺序粘贴常用文本。

**macOS · Tauri 2 / Rust · TypeScript / Vite** · [从源码运行](#本地开发)

## 功能

以下界面图由当前分支的前端渲染，使用演示数据。

### 像素桌宠

![桌宠旁的紧凑对话，输入条提供附件、引用和资料集入口](docs/readme/pet-conversation.png)

桌宠会在设定区域内散步、休息，鼠标快速掠过时会短暂追逐。可以拖动、隐藏、置顶、暂停移动，也可以调整尺寸和活动节奏。左键单击打开桌宠对话，右键进入原生菜单。「移回活动区域」可以在菜单栏找回桌宠。

桌宠用 **Canvas 2D** 播放七种状态的像素帧图。TypeScript 状态机处理活动节奏、鼠标追逐和拖拽。Rust 负责透明 Tauri 窗口的位置和多显示器边界，紧凑对话展开时围绕桌宠原有的屏幕锚点布局。 [动画与交互](src/pet/) · [原生窗口与边界](src-tauri/src/pet/)

### AI 对话与本地资料集

![完整 AI 对话布局设计稿](docs/designs/ai-conversation/conversation.png)

单击桌宠可以就地提问，也可以从菜单栏选择「聊天」打开 AI 对话。两处共用同一会话和草稿。首次使用时，在 AI 对话右上角的「Agent 设置 → 模型服务」填入 API Key。默认使用 DeepSeek，也可以[切换兼容服务](#切换模型)。

- **对话**支持流式 Markdown、代码高亮、内嵌图表、停止回复和手动压缩上下文，并显示模型服务返回的 token 用量。
- **附件与工具**支持选择或拖入文本和图片、通过 `@` 引用已有附件或本地 Skill。从对话右上角的「Skill 列表」管理 Skill，从「本会话授权」查看和撤销临时权限。Agent 可按权限读取、搜索和编辑文件、运行 Bash，并在使用 DeepSeek 官方配置时发起网页搜索。
- **个性记忆**跨对话复用用户偏好和项目约定，可在「AI 对话 → 个性记忆」分别编辑四类记忆正文。
- **资料集**在「AI 对话 → Agent 设置 → 资料集」选择一个文件夹，打开输入区里的资料集开关后直接提问。支持 PDF 文字层、DOCX、Markdown 和纯文本，引用可展开查看原文和位置，也可以打开源文件。

Rust 通过模型适配器发送 **Chat Completions** 请求、解析 **SSE** 并处理工具调用。TypeScript 界面通过 Tauri 事件接收流式更新，交给 **Web Worker** 解析 Markdown。工具执行前经过统一权限检查，受限 Bash 使用 macOS **Seatbelt**。API Key 保存在 macOS 钥匙串。 [模型适配器](src-tauri/src/model/) · [Agent 实现](src-tauri/src/assistant/) · [工具权限与 Skill](docs/prds/016-ai-skills-and-bash.md)

资料集在本机用 **FSEvents** 监听目录变更，用 **SQLite FTS5 / BM25** 做关键词检索。按需下载量化版 **BGE-small-zh-v1.5** 后，由 **ONNX Runtime** 在本机编码，用余弦相似度召回相关片段。可选仅 BM25、仅向量或混合检索，混合模式通过 **RRF** 合并排名。每轮问答固定一个索引版本，检索命中的相关原文会交给所选模型服务。 [资料集实现](src-tauri/src/assistant/document_collection/) · [语义检索设计](docs/prds/022-ai-document-collection-semantic-search.md)

### 区域截图、标注与文字提取

![区域截图选区内的矩形和箭头标注，以及 AI 文字提取和保存按钮](docs/readme/screenshot-editor.png)

从菜单栏或桌宠右键选择「区域截图」，拖出选区后可以添加矩形、箭头和文字，支持撤销。点「保存」才会写出 PNG，默认存到桌面。在「偏好设置 → 区域截图」可改保存目录和录入全局快捷键。截图需要 macOS 屏幕录制权限。

框选后点「AI 文字提取」，识别完成后在其他应用按 `⌘V` 粘贴纯文本。Rust 调用 macOS 的 `screencapture` 捕获选区，前端用 **Canvas 2D** 合成标注。文字提取会把保持原始像素尺寸的未标注选区无损编码后发给所选模型，结果写入系统剪贴板。 [截图后端](src-tauri/src/screenshot/) · [标注实现](src/screenshot/) · [文字提取规则](docs/prds/014-screenshot-ai-text-extraction.md)

### 记忆链与剪贴板历史

![「回忆」中的记忆链列表、近期复制文本和粘贴顺序编辑器](docs/readme/memory-chain.png)

在菜单栏「回忆」中，把发布模板、常用回复或需要分次填写的字段存成一条记忆链。选择链后，在目标输入框连续按 `⌘V`，每次粘贴下一段，切换应用后也能继续。贴完、主动复制或闲置五分钟后结束取用。「记忆中」临时保存运行期间最近复制的 10 条纯文本。

记忆链用 **ChaCha20-Poly1305** 加密存到本机。取用期间，**Tauri 全局快捷键插件**临时注册 `⌘V`，Rust 通过 **NSPasteboard** 写入当前文本并跟踪剪贴板是否被用户接管，再用 **Core Graphics** 将粘贴事件定向发给前台应用。顺序粘贴需要 macOS 辅助功能权限。 [记忆链实现](src-tauri/src/remember/) · [交互规则](docs/prds/012-memory-chain.md)

### 内容对比

从菜单栏打开「内容对比」，在「原型对象」和「对比对象」两侧粘贴文字或拖入 UTF-8 文本文件。点击「对比」后，两侧按行对齐，具体变化逐字符高亮。可在差异片段之间跳转并复制原文。读取和比较在本机完成，关闭窗口后清空本次内容。 [对比规则](docs/prds/031-content-comparison.md)

### 倒计时、全局通知与本地 CLI

![左侧为倒计时全局通知，右侧为菜单栏「消息」中的倒计时和待处理请求](docs/readme/notifications.png)

- 问 Agent「现在几点」可以读取 Mac 的本地时间。对它说「25 分钟后提醒我喝水」或「明天 9:30 提醒我开会」，可以同时设多个提醒，并在菜单栏、桌宠右键或 Agent 对话中查询和取消。重开 Deskmon 会恢复未到点任务，退出或休眠期间错过的提醒会标出原定时间和事项。
- 倒计时、截图保存和本地 CLI 等事件可以走独立的全局通知。桌宠收起后也能看到，主显示器上可选五个位置。菜单栏「消息」可回看已收录的倒计时和仍有效的待处理请求。
- 在「偏好设置 → 命令行工具」安装 `deskmon` 后，可以在本机脚本里发送提醒。正文必填，标题可选。Deskmon 未运行时命令静默结束。

```bash
deskmon notify --title "Codex" --text "任务执行完成"
```

倒计时调度器把任务原子写入本机 JSON，并在 macOS 唤醒或应用重启时恢复。CLI 通过 **Unix Domain Socket** 把消息交给 Rust 通知队列。全局通知使用 **AppKit 非激活 NSPanel**，在普通应用上方展示并保留当前输入焦点。倒计时浮窗实际开始呈现后，调度器才确认投递。 [倒计时实现](src-tauri/src/countdown/) · [通知与 CLI 实现](src-tauri/src/notifications/) · [通知路由与回看规则](docs/prds/025-global-notifications.md)

## 本地开发

当前源码版本为 `0.1.0`。在 macOS 上准备 Node.js、npm、Rust 和 Tauri 所需的 Xcode Command Line Tools，然后从仓库根目录启动开发版。

```bash
npm install
npm run tauri dev
```

前端与 Rust 检查命令如下。

```bash
npm run build
npm test
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

执行 `npm run tauri -- build` 打包 macOS 应用。仓库配置使用 `Apple Development` 签名。打包后退出已打开的 Deskmon，覆盖安装并重新打开应用，再进行原生流程验收。

开发和打包命令会按架构准备并校验 ONNX Runtime，打包时将运行库签名后放进应用。模型权重由用户在资料集设置中按需下载。单独运行 Cargo 检查和测试无需准备运行库，验证真实语义模型可以先执行 `npm run prepare:semantic-runtime`。

### 切换模型

默认使用 DeepSeek，对话和截图文字提取都使用 `deepseek-flash`。两项能力共用当前服务的 API Key，可以分别指定模型。

<details>
<summary>配置兼容 Chat Completions 的 HTTPS 服务</summary>

退出 Deskmon，在 `~/Library/Application Support/com.sansan.deskmon/settings.json` 的现有 JSON 对象中添加或替换 `model` 字段，保留其他字段。

```json
{
  "model": {
    "provider": "chatCompletions",
    "endpoint": "https://api.example.com/v1/chat/completions",
    "chatModel": "your-chat-model",
    "screenshotModel": "your-vision-model"
  }
}
```

重开应用，在「AI 对话 → Agent 设置 → 模型服务」配置 API Key。兼容服务的凭据按完整端点保存在钥匙串。对话模型须支持 SSE 和工具调用，截图模型须支持内联 PNG 并按提示返回含 `text` 字段的 JSON。用兼容接口发送对话图片时，将两个模型字段设为同一个支持视觉的模型。只使用其中一项时，可以省略另一项的模型字段。

删除 `model` 字段可恢复默认配置。使用 DeepSeek 的其他模型时，将 `provider` 设为 `deepSeek`，按需填入模型字段。

</details>

## 文档与许可

- [文档导航](docs/README.md) · [需求索引](docs/prds/README.md) · [产品术语](GLOSSARY.md)
- [macOS 手工验收清单](docs/qa/v1-smoke-checklist.md) · [语义检索验收](docs/qa/document-collection-semantic-search-acceptance.md) · [AI 对话日志](docs/assistant-trace.md)
- [工程日志](.ai/logs/) · [长期关键决策](.ai/keypoint.md)

Deskmon 使用 [MIT License](LICENSE) 发布。
