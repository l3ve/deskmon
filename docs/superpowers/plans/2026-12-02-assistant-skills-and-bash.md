# Deskmon Skill and Bash Implementation Plan

> **For agentic workers:** Use Superpowers test-driven development. Independent modules can be executed in parallel; integrate them on the current feature branch and review the complete change.

**Goal** 实现 PRD 016 的本地 Skill 登记、按轮加载和通用 Bash。

**Architecture** Skill 后端管理登记和读取，对话层编排候选与按需加载。Bash 工具声明执行所需的文件和网络能力，由通用工具流程统一授权，macOS 执行层负责沙箱与进程生命周期。设置及对话界面通过现有 Tauri 命令通信。

**Tech Stack** Rust、Tauri 2、TypeScript、Vitest、macOS Seatbelt。

**Spec** [PRD 016](../../prds/016-ai-skills-and-bash.md)。

## Global Constraints

- Skill 采用用户选择的源目录，读取时使用当前内容。自动匹配沿用当前对话模型。
- Bash 与 Skill 独立。工作目录由每次调用显式提供。
- 0–2 级沿用现有文件工具语义。Bash 支持多目录、只读和读写、按次联网；全局 3 级完全访问。
- 验收覆盖真实进程权限和现有文件、附件行为。

## Review Focus

- 文件夹仍在但 Skill 文件失效时，保留显式引用的草稿并报告条目。
- Skill 和附件混合出现时，既有拖放、光标和移除交互仍有效。
- Bash 的会话目录授权不能变成文件工具授权或持续联网授权。
- 受限 Bash 的子进程遵守父进程的权限；取消后进程可回收。
- 旧权限配置有效，目录不能设 3 级；关闭全局 3 级后恢复原规则。

## Task 1 · Skill 目录和本轮加载

- [x] 在 `src-tauri/src/assistant` 增加独立 Skill 模块，测试有效/错误 front matter、同名目录、源文件实时修改和失效恢复。
- [x] 为登记持久化及 Tauri 列表、导入、启停、移除和 Finder 命令建立测试及接口。前端 Skill 条目使用字符串标识、名称、描述、路径、启用及可用状态。
- [x] 在对话草稿中接受结构化 Skill 引用。测试发送前验证、显式多选、按需 `load_skill(id)`、同轮去重和正文预算。

## Task 2 · Skill 设置和 @ 入口

- [x] 在 `src/assistant/draft.ts` 为 Skill 和附件混合草稿写一项回归测试，复用输入框分组、键盘选择和原地引用交互。
- [x] 在 AI 偏好设置里添加 Skill 管理面板。用 Skill 变更事件及窗口前台刷新保持目录内容同步。
- [x] 运行 `npm test` 和 `npm run build`，随后检查管理、停用和多选的整条交互。

## Task 3 · 命令授权和界面

- [x] 在 `permissions.rs` 测试 3 级、Bash 多目录范围、会话授权隔离及按次联网；实现权限规则与已有配置的迁移。
- [x] 在通用工具注册表增加 `run_bash`，沿用单次授权与撤销，将批准的能力交给进程执行层。新增 Bash 审批卡及全局 3 级选项。
- [x] 验证未批准的命令没有启动，原有附件和文件审批保持可用。

## Task 4 · macOS 命令执行

- [x] 在平台层实现以明确工作目录启动 Bash，返回输出、退出码和限制状态。
- [x] 用临时目录与本地网络验证只读和读写多目录、读写越界、子进程继承、按次网络、完全访问、超时与取消。
- [x] 运行完整 Rust 和前端测试、生产前端构建、差异检查和原生可用性检查。更新 PRD 与项目日志，记录实机尚待验证的部分。

签名应用已覆盖安装并启动。原生界面连接超时，Finder 导入和真实模型端到端仍待实机验收。
