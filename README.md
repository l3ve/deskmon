# Deskmon

Deskmon 是一只生活在 macOS 桌面上的像素小宠物，也是一组克制的本地效率工具。

它会在你划定的区域里活动、休息和追逐鼠标。倒计时、截图保存、文本取用和自动化提醒在本机运行。AI 对话和截图文字提取默认使用 DeepSeek，也支持配置兼容 Chat Completions 的服务。

> 当前版本为 `0.1.0`，仅面向 macOS。项目仍在开发阶段，暂未提供面向普通用户的正式安装包。

## 当前能力

### 桌面小宠物

- 使用透明无边框窗口显示淡紫白像素宠物。
- 支持拖拽、隐藏、暂停移动、置顶和一键移回活动区域。
- 可设置小、中、大三种尺寸，以及安静、标准、活泼三种活动节奏。
- 可限定活动区域，宠物会在可见工作区和自定义区域内活动。
- 鼠标在附近快速移动时，宠物会注意并短暂追逐；鼠标靠近准备操作时会主动停下。
- 右键宠物打开轻量原生菜单，左键单击不会触发操作。

### 倒计时提醒

- 在完整对话或桌宠对话里问「现在几点」，Agent 可读取 Mac 本地时间，精确到秒。
- 对 Agent 说「明天 9:30 提醒我开会」或「25 分钟后提醒我喝水」，可以同时创建多项提醒。
- 在菜单栏或桌宠右键查看剩余时间、逐项取消，也可以直接问 Agent。
- Deskmon 重开后恢复未到点任务。退出或休眠期间错过到点的任务会提示原定时间和事项。

### 统一宠物提醒

宠物可见时，倒计时完成、截图结果和本地 CLI 消息都会进入宠物旁的像素对话框。

消息严格按顺序显示，支持重复计数和最多四层叠卡。对话框出现时宠物保持原位置和常态尺寸；拖拽、悬停或截图期间会暂停或延迟展示。

宠物隐藏时，内部消息改用 macOS 系统通知。重新显示宠物后不会补播旧消息。

### 记忆链

从菜单栏「回忆」打开列表，或从桌宠右键的「回忆」直接选择记忆链。每条记忆链可以保存一段或多段文本，在编辑页按粘贴顺序添加、移除和排序。

选中一条链后，在目标输入框按系统 `⌘V`，每按一次粘贴下一段。切换 App 可以继续。最后一段贴完后剪贴板恢复为空。中途复制新内容会结束这轮，并保留刚复制的内容。五分钟没有继续粘贴也会结束这轮。

记忆链加密保存在本机，搜索只匹配名称和备注。顺序粘贴需要 macOS 辅助功能权限。「记忆中」临时保留最近复制的 10 条纯文本，链内取用的内容不会记录在这里。

首次运行新版时，旧笔记本和变量数据会被清空。

### 区域截图与标注

- 从菜单栏或宠物右键菜单进入覆盖层框选。
- 在原位置使用矩形、箭头和文字标注，并支持撤销。
- 只有点击保存才会生成最终 PNG；丢弃或在框选阶段按 `Escape` 不会留下文件。
- 默认保存到桌面，也可在设置中选择其他目录。
- 在设置的“区域截图”面板录入全局快捷键，可在其他应用中启动框选；初始不绑定，支持修改和清除，重启后保留。
- 快捷键需包含 `⌘`、`⌃` 或 `⌥`，支持字母、数字、方向键、空格及 F1–F12；`⌘V` 保留给记忆链。录入时按 `Escape` 取消。
- 框选后可点击「AI 文字提取」。Deskmon 向选定的模型服务发送未标注的原始选区，保留像素尺寸。DeepSeek 使用较小的无损 WebP 或 PNG，兼容服务使用 PNG。成功后关闭截图界面，将识别出的纯文本放入系统剪贴板，按 `⌘V` 可粘贴。
- 「文字已复制」提示显示识别结果，超过 80 个字符时显示前 80 个字符并加省略号。[截图 AI 文字提取 PRD](docs/prds/014-screenshot-ai-text-extraction.md)
- 识别失败或没有文字时保留选区。识别期间可按 `Escape` 或点击丢弃按钮取消。
- 需要 macOS 屏幕录制权限；Deskmon 使用稳定签名身份保持开发构建间的授权连续性。

### 本地提醒 CLI

在设置的“命令行工具”面板中，可以安装或更新 `/usr/local/bin/deskmon`：

```bash
deskmon notify --title "Codex" --text "任务执行完成"
```

`--text` 必填，`--title` 可选。Deskmon 未运行时命令会静默成功，不会自动启动应用；该接口仅用于当前 macOS 用户的本地调用。

### AI 对话

- 从菜单栏或桌宠右键打开「AI 对话」。在「偏好设置 → 通用 → 模型服务」配置 AI 对话与截图文字识别共用的 API Key，Deskmon 将它保存在 macOS 钥匙串。
- 在「偏好设置 → Agent」中编辑 System Prompt，点击保存后从下一轮对话生效，也可恢复默认。内容保存在本地。
- 输入消息即可发送，回复会逐步显示。可以停止回复或新建对话。Deskmon 运行期间，关闭窗口后重新打开可继续当前对话。
- Agent 可在回答中插入饼图和折线图。折线图支持多条线比较趋势。鼠标悬停或用键盘聚焦数据点，可查看原始数值。
- 当预计输入达到已知模型上下文上限的 85% 时，发送会暂停。点击发送旁的「压缩上下文」可以把当前模型历史汇总成一份摘要，并继续编辑草稿或回看原聊天记录。[上下文预算与压缩](docs/prds/018-ai-context-compaction.md)
- 每轮回复末尾显示模型服务返回的实际 token 消耗，合计该轮的全部模型请求。接口未返回完整统计时会显示用量未返回。
- 可以直接说「帮我分析 `~/Documents/我的笔记.md`」。文件工具接受绝对路径或 `~/` 路径。读取支持不超过 8 MiB 的 UTF-8 文本，正文会发给当前模型服务处理。文件正文和对话历史还须满足模型的上下文额度。
- 从 Finder 拖入 UTF-8 文本、PNG 或 JPEG，在光标处添加文件标签，并在对话上方显示附件。输入 `@` 或点击附件栏里的文件名可以再次引用，也可以只发附件。
- 每次点击发送时，Deskmon 读取本轮引用文件的最新内容，并将内容发给当前模型。附件栏只保留本地引用。对话历史保留附件名称和来源路径，后续要求修改时会定位原文件并检查权限。读取失败或超限时，Deskmon 会提示并停止整条消息发送。
- 在「偏好设置 → Agent → 资料集」选择一个本地目录，在 AI 对话中开关资料集。开启后可直接提问，Deskmon 在本机检索子目录中的 PDF 文字层、DOCX、Markdown 和纯文本，将相关原文交给当前模型服务，并在回答下保留可打开的资料引用。 [资料集 PRD](docs/prds/021-ai-document-collection.md)
- 资料集的「检索方式」可选仅 BM25、仅向量或混合检索。默认混合。点击「下载模型」并等待语义索引就绪后，可以用仅向量和仅 BM25 对照同一个问题。 [语义检索 PRD](docs/prds/022-ai-document-collection-semantic-search.md)
- 在「偏好设置 → Agent → Skill」中导入含有 `SKILL.md` 的本地文件夹，管理启停及源路径。对话可自动匹配 Skill，也可在 `@` 菜单里显式多选。
- 桌面助手可调用 Bash，命令工作目录和申请权限显示在审批卡。一次审批可包含多个目录和本次网络访问。
- 使用官方 DeepSeek 模型配置时，可以说「上网查一下最新版本」。网页搜索每轮最多 7 次，实际命中可在回复中展开查看。权限 0–2 级的搜索审批卡显示查询词和接收方。 [网页搜索 PRD](docs/prds/020-ai-web-search.md)
- 「偏好设置 → Agent → 工具权限」可设置全局等级和文件目录规则。0–2 级按工具所需权限审批。全局 3 级「完全访问」自动放行工具，Bash 可联网并使用当前系统账户的权限。[AI 文件工具权限 PRD](docs/prds/013-ai-file-tool-permissions.md) · [Skill 与 Bash PRD](docs/prds/016-ai-skills-and-bash.md)
- 「偏好设置 → Agent」可开启本地 AI 对话日志，记录模型请求和流式响应。[日志格式与排查示例](docs/assistant-trace.md)
- 在 AI 对话窗口打开「个性记忆」，可查看和管理跨对话使用的偏好、项目约定和事实。[个性记忆 PRD](docs/prds/017-ai-assistant-memory.md)

### 切换模型

先退出 Deskmon，再编辑 `~/Library/Application Support/com.sansan.deskmon/settings.json`。在现有 JSON 对象中添加或替换 `model` 字段，保留其他字段。重新打开后，在「偏好设置 → 通用 → 模型服务」配置对应服务的 API Key。兼容服务的 Key 按完整端点分别保存在钥匙串。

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

对话模型需要支持 SSE 流式回复和工具调用。截图模型需要接收内联 PNG，并按提示返回包含 `text` 字段的 JSON 文本。只使用其中一项时，可以省略另一项的模型字段。

使用兼容接口发送对话图片时，将 `chatModel` 和 `screenshotModel` 设为同一个支持视觉的模型。

省略整个 `model` 字段即使用 DeepSeek，两个模型均默认为 `deepseek-flash`。使用 DeepSeek 的其他模型时，将 `provider` 设为 `deepSeek`，按需填写 `chatModel` 和 `screenshotModel`。

## 使用入口

菜单栏提供完整控制：显示或隐藏宠物、暂停或恢复移动、移回活动区域、查看或取消倒计时、区域截图、AI 对话、回忆、设置和退出。

宠物右键菜单提供倒计时查看和取消、区域截图、AI 对话、回忆、暂停或恢复移动及隐藏宠物。内容管理、CLI 安装和活动区域配置都放在独立窗口中。

## 本地开发

需要 Node.js、npm、Rust 和可用的 macOS Tauri 开发环境。

全局快捷键由 Tauri Rust 插件统一管理；记忆链仅在取用会话中注册 `⌘V`。

安装依赖并启动开发版：

```bash
npm install
npm run tauri dev
```

运行前端检查和测试：

```bash
npm run build
npm test
```

运行 Rust 检查和测试：

```bash
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

打包 macOS 应用：

```bash
npm run tauri -- build
```

项目配置使用 `Apple Development` 签名。执行打包后，应按项目规则覆盖安装并重新打开应用，再完成真实桌面验收。
在 macOS 上，`npm run tauri dev` 和 `npm run tauri build` 会按构建架构准备并校验本地语义模型所需的 ONNX Runtime。打包时由 Tauri 签名并将运行库放入应用。模型权重由用户从资料集设置按需下载。直接运行 `cargo check` 或 `cargo test` 无需准备运行库。验证真实模型时，可先运行 `npm run prepare:semantic-runtime`。

## 文档

- [文档导航](docs/README.md)
- [需求文档索引](docs/prds/README.md)
- [V1 手工验收清单](docs/qa/v1-smoke-checklist.md)
- [资料集语义检索验收与复现](docs/qa/document-collection-semantic-search-acceptance.md)
- [工程日志](.ai/logs/)
- [长期关键决策](.ai/keypoint.md)

README 描述当前产品事实；PRD 保留需求形成与覆盖关系；工程日志保留每轮执行记录；关键决策用于约束后续实现。

## 许可

Deskmon 使用 [MIT License](LICENSE) 发布。
