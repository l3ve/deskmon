# Deskmon PRD 索引

本目录按立项顺序保留 Deskmon 的需求文档。状态表示当前仓库事实；“被覆盖”只表示部分规则已经失效，不代表删除历史文档。

## 当前有效需求

| 编号 | 主题 | 当前状态 | 关系 |
| --- | --- | --- | --- |
| [001](001-tauri-mac-desktop-pet.md) | macOS 桌面像素宠物 | 已实现 | 桌宠基础仍有效；旧计时器与提醒规则由 011 覆盖 |
| [002](002-remember-clipboard-history.md) | 记忆力剪贴板历史 | 部分有效 | 临时历史继续有效；笔记本由[012 记忆链](012-memory-chain.md)替换 |
| [005](005-desktop-pet-animation-polish.md) | 桌宠动画节奏优化 | 已实现 | 七种状态和三档活动节奏继续有效 |
| [008](008-screenshot-annotation-editor.md) | 区域截图原地标注 | 已实现；新热键原生全流程待验收 | 覆盖 007 交互；全局启动入口见[快捷键设计](../superpowers/specs/2026-11-23-global-shortcuts-design.md)，截图提取见 [014](014-screenshot-ai-text-extraction.md) |
| [010](010-cursor-chase-interaction.md) | 鼠标追逐互动 | 已实现 | 当前调校基线仍需持续观察桌面手感 |
| [011](011-unified-pet-dialog-notifications.md) | 统一宠物提醒与单次倒计时 | 已实现 | 当前提醒、消息队列和倒计时的权威需求 |
| [012](012-memory-chain.md) | 记忆链 | 已迁移 Tauri 热键；原生全流程待验收 | 覆盖 002/003；旧版验收不代替迁移后的原生输入验收 |
| [013](013-ai-file-tool-permissions.md) | AI 文件工具权限 | 已实现并安装，真实审批流程待验收 | 权限等级、审批和撤销；主动附件读取与冲突重试由 [015](015-ai-conversation-attachments.md) 补充 |
| [014](014-screenshot-ai-text-extraction.md) | 截图 AI 文字提取 | 已实现并安装，真实识别与粘贴待验收 | 扩展 008 的截图工具栏、完成路径和剪贴板规则 |
| [015](015-ai-conversation-attachments.md) | AI 对话附件 | 已实现并安装，修复后的真实模型及原生流程待验收 | 附件交互、按轮读取、跨轮文件来源及写回冲突；补充 013 |
| [016](016-ai-skills-and-bash.md) | AI 对话 Skill 与 Bash 工具 | 已实现并覆盖安装，原生目录选择和真实模型端到端待验收 | 增加 Skill 管理与调用、通用 Bash 和全局 3 级权限，扩展 013 的工具权限与 015 的 `@` 入口 |

## 历史方案与被覆盖部分

| 编号 | 主题 | 当前状态 | 被覆盖内容 |
| --- | --- | --- | --- |
| [003](003-remember-variable-library.md) | 记忆力变量库 | 历史方案 | 变量库由[012 记忆链](012-memory-chain.md)替换 |
| [004](004-timer-finished-giant-celebration.md) | 倒计时结束巨型庆祝 | 历史方案 | 放大、居中、停留和缩回由 011 删除 |
| [006](006-lightweight-focus-timer.md) | 连续专注与休息流程 | 历史方案 | 多预设、休息、声音和流程卡片由 011 删除 |
| [007](007-macos-region-screenshot.md) | macOS 区域截图基础 | 部分有效 | 保存目录、命名和权限仍有效；交互流程由 008 覆盖 |
| [009](009-local-pet-notification-cli.md) | 本地宠物提醒 CLI | 部分有效 | CLI、IPC 和安装契约仍有效；中央展示与队列规则由 011 覆盖 |

## 阅读顺序

了解当前产品时，先读根目录 README，再读 012、011、008 和 002。桌宠基础行为按需补读 001、005 和 010。

AI 对话的文件授权见 013，附件交互、读取与后续修改见 015，截图上传与一键转写见 014。Skill、Bash 与全局「完全访问」见 016。

追溯方案演变时，再读 003、004、006、007 和 009。旧文档中的实现状态、菜单名称和视觉参数可能只代表当时版本。

## 维护规则

- 新 PRD 使用递增编号，不覆盖旧文件。
- 新方案改变旧规则时，在新旧 PRD 顶部写清覆盖关系。
- 实现、合并或废弃后及时更新状态，不让“待实现”长期残留。
- README 只描述当前能力，不承载完整需求推导。
- 工程执行结果写入 `.ai/logs/`，长期约束写入 `.ai/keypoint.md`。
