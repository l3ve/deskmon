import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import "./styles.css";
import type { PermissionLevel, SessionPermissionGrant } from "./permissions";

const PATH_QUOTES = [
  ['"', '"'],
  ["`", "`"],
  ["'", "'"],
  ["“", "”"],
  ["‘", "’"],
  ["「", "」"],
  ["『", "』"],
] as const;

interface Message {
  role: "user" | "assistant";
  text: string;
  totalTokens?: number | null;
  completed?: boolean;
}

interface Snapshot {
  revision: number;
  scopeId: number;
  keyConfigured: boolean;
  providerName: string | null;
  messages: Message[];
  replyRunning: boolean;
  error: string | null;
  approval?: ApprovalCard | null;
  sessionGrants?: SessionPermissionGrant[];
}

interface ApprovalCard {
  id: number;
  toolName: string;
  kind: "fileRead" | "fileEdit" | "directoryRead";
  path: string;
  oldText: string | null;
  newText: string | null;
  requiredLevel: PermissionLevel;
  directories: string[];
}

export function mountAssistant(root: HTMLElement): void {
  const controller = new AssistantController(root);
  void controller.start();
}

export function appendDroppedFilePaths(draft: string, paths: readonly string[]): string {
  if (paths.length === 0) return draft;

  const lines = paths.map(path => {
    if (/\p{Cc}/u.test(path)) throw new Error("文件路径包含无法插入的字符");
    if (!/\s/u.test(path)) return path;

    const quotes = PATH_QUOTES.find(([, closing]) => !path.includes(closing));
    if (!quotes) throw new Error("文件路径包含无法插入的字符");
    return `${quotes[0]}${path}${quotes[1]}`;
  });
  const separator = draft && !draft.endsWith("\n") ? "\n" : "";
  return `${draft}${separator}${lines.join("\n")}`;
}

class AssistantController {
  private snapshot: Snapshot | null = null;
  private operation: string | null = null;
  private feedback: string | null = null;
  private composing = false;
  private draftVersion = 0;
  private approvalId: number | null = null;
  private grantsKey = "";

  private readonly sessionPermissions = element("details", "assistant-session-permissions");
  private readonly sessionSummary = element("summary", "", "本会话授权 (0)");
  private readonly sessionList = element("div", "assistant-session-list");
  private readonly stream = element("div", "assistant-stream");
  private readonly error = element("p", "assistant-error");
  private readonly keyPrompt = element("section", "assistant-key-prompt");
  private readonly keyCopy = element("p", "");
  private readonly messages = element("section", "assistant-messages");
  private readonly approval = element("section", "assistant-approval");
  private readonly emptyState = element("p", "assistant-empty");
  private readonly replyStatus = element("p", "assistant-reply-status");
  private readonly input = element("textarea", "assistant-input");
  private readonly inputHint = element("small", "assistant-hint");
  private readonly send = action("发送", "assistant-primary");
  private readonly stopReply = action("停止回复");
  private readonly reset = action("新建对话");
  private readonly openSettings = action("打开偏好设置");

  constructor(root: HTMLElement) {
    root.className = "assistant-root";
    const shell = element("div", "assistant-shell");
    const header = element("header", "assistant-header");
    const title = element("div", "settings-title-block");
    const mark = element("span", "settings-app-mark");
    mark.setAttribute("aria-hidden", "true");
    title.append(mark, element("h1", "", "AI 对话"));
    header.append(title, this.reset);

    this.keyPrompt.append(this.keyCopy, this.openSettings);
    this.error.setAttribute("role", "alert");

    this.messages.setAttribute("aria-label", "对话记录");
    this.replyStatus.setAttribute("role", "status");
    this.stream.setAttribute("role", "region");
    this.stream.setAttribute("aria-label", "对话内容");
    this.stream.tabIndex = 0;
    this.approval.hidden = true;
    this.approval.setAttribute("aria-label", "文件操作授权");
    this.stream.append(this.emptyState, this.messages, this.approval, this.replyStatus);
    const workspace = element("section", "assistant-workspace");
    this.sessionPermissions.append(this.sessionSummary, this.sessionList);
    workspace.append(this.keyPrompt, this.sessionPermissions, this.stream);

    const composer = element("form", "assistant-composer");
    this.input.rows = 3;
    this.input.spellcheck = false;
    this.input.placeholder = "输入消息，或拖入文件插入路径";
    this.input.setAttribute("aria-label", "消息");
    this.input.setAttribute("aria-describedby", "assistant-input-hint");
    this.send.type = "submit";

    const composerBar = element("div", "assistant-composer-bar");
    this.inputHint.textContent = "Enter 发送 · Shift + Enter 换行";
    this.inputHint.id = "assistant-input-hint";
    const composerActions = element("div", "assistant-actions");
    composerActions.append(this.stopReply, this.send);
    composerBar.append(this.inputHint, composerActions);
    composer.append(this.error, this.input, composerBar);
    shell.append(header, workspace, composer);
    root.append(shell);

    this.input.addEventListener("input", () => {
      this.draftVersion += 1;
      this.renderControls();
    });
    this.input.addEventListener("compositionstart", () => { this.composing = true; });
    this.input.addEventListener("compositionend", () => { this.composing = false; });
    this.input.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.shiftKey || event.metaKey
        || event.ctrlKey || event.altKey || event.isComposing || event.keyCode === 229 || this.composing) return;
      event.preventDefault();
      void this.submit();
    });
    composer.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.submit();
    });
    this.stopReply.addEventListener("click", () => void this.run("assistant_stop_reply"));
    this.reset.addEventListener("click", () => void this.run("assistant_reset"));
    this.openSettings.addEventListener("click", () => void this.run("assistant_open_settings"));
    this.render();
  }

  async start(): Promise<void> {
    try {
      await Promise.all([
        listen<Snapshot>("deskmon-assistant-state", ({ payload }) => this.accept(payload)),
        getCurrentWebview().onDragDropEvent(({ payload }) => {
          if (payload.type === "drop") this.appendDroppedPaths(payload.paths);
        }),
      ]);
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    }
    await this.refresh();
    window.addEventListener("focus", () => void this.refresh());
  }

  private appendDroppedPaths(paths: string[]): void {
    try {
      const draft = appendDroppedFilePaths(this.input.value, paths);
      if (draft === this.input.value) return;
      this.input.value = draft;
      this.input.dispatchEvent(new Event("input"));
      this.input.focus();
      this.input.setSelectionRange(draft.length, draft.length);
      this.feedback = null;
    } catch (error) {
      this.feedback = error instanceof Error ? error.message : String(error);
    }
    this.renderError();
  }

  private async refresh(): Promise<void> {
    try {
      this.accept(await invoke<Snapshot>("assistant_snapshot"));
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    }
  }

  private accept(snapshot: Snapshot): void {
    const previous = this.snapshot;
    if (previous && snapshot.revision <= previous.revision) return;

    const atEnd = this.stream.scrollHeight - this.stream.scrollTop - this.stream.clientHeight < 48;
    const streamBounds = this.stream.getBoundingClientRect();
    const replyBottom = this.replyStatus.getBoundingClientRect().bottom;
    const followingReply = replyBottom >= streamBounds.top && replyBottom <= streamBounds.bottom + 48;
    const scopeChanged = previous && previous.scopeId !== snapshot.scopeId;
    this.snapshot = snapshot;
    if (scopeChanged) {
      this.input.value = "";
      this.draftVersion += 1;
    }

    const messagesChanged = snapshot.messages.length !== previous?.messages.length ||
      snapshot.messages.some((message, index) => {
        const old = previous?.messages[index];
        return message.text !== old?.text || message.completed !== old?.completed ||
          message.totalTokens !== old?.totalTokens;
      });
    this.render();
    if (scopeChanged) {
      this.stream.scrollTop = 0;
    } else if ((messagesChanged || snapshot.approval?.id !== previous?.approval?.id) && (atEnd || followingReply)) {
      (snapshot.approval ? this.approval : this.replyStatus).scrollIntoView({ block: "nearest" });
    }
  }

  private async submit(): Promise<void> {
    if (this.send.disabled || this.composing) return;
    const draft = this.input.value;
    const version = this.draftVersion;
    this.input.focus();
    if (await this.run("assistant_send", { text: draft.trim() }) && this.draftVersion === version) {
      this.input.value = "";
      this.renderControls();
    }
  }

  private async run(command: string, args?: Record<string, unknown>): Promise<boolean> {
    if (this.operation) return false;
    this.operation = command;
    this.feedback = null;
    this.renderControls();
    this.renderError();
    try {
      await invoke<void>(command, args);
      if (command !== "assistant_open_settings") await this.refresh();
      return true;
    } catch (error) {
      this.feedback = String(error);
      return false;
    } finally {
      this.operation = null;
      this.renderControls();
      this.renderError();
    }
  }

  private render(): void {
    const snapshot = this.snapshot;
    this.keyPrompt.hidden = !snapshot || snapshot.keyConfigured;
    setText(this.keyCopy, `先在偏好设置里配置 ${this.providerName()} API Key。`);
    this.emptyState.hidden = Boolean(snapshot && (!snapshot.keyConfigured || snapshot.messages.length));
    setText(this.emptyState, snapshot ? "输入消息开始对话。" : "正在读取对话…");
    setText(this.replyStatus, snapshot?.replyRunning
      ? (snapshot.approval ? "等待文件授权…" : "正在回复…") : "");
    this.replyStatus.classList.toggle("is-responding", Boolean(snapshot?.replyRunning));
    this.renderMessages(snapshot?.messages ?? []);
    this.renderApproval(snapshot?.approval ?? null);
    this.renderSessionPermissions(snapshot?.sessionGrants ?? []);
    this.renderControls();
    this.renderError();
  }

  private providerName(): string {
    return this.snapshot?.providerName ?? "模型服务";
  }

  private renderApproval(card: ApprovalCard | null): void {
    this.approval.hidden = !card;
    if (!card) {
      this.approvalId = null;
      this.approval.replaceChildren();
      return;
    }
    if (this.approvalId === card.id) return;
    this.approvalId = card.id;
    const editing = card.kind === "fileEdit";
    const directoryRead = card.kind === "directoryRead";
    const title = directoryRead ? "目录读取授权" : editing ? "文件修改授权" : "文件读取授权";
    this.approval.replaceChildren(
      element("h2", "", title),
      element("p", "assistant-approval-tool", card.toolName),
      element("p", "assistant-approval-path", card.path),
    );
    if (editing) {
      const diff = element("div", "assistant-approval-diff");
      diff.append(
        element("p", "", "修改前"), element("pre", "assistant-diff-before", card.oldText ?? ""),
        element("p", "", "修改后"), element("pre", "assistant-diff-after", card.newText ?? ""),
      );
      this.approval.append(diff);
    } else {
      this.approval.append(element("p", "", `读取结果会发送给 ${this.providerName()}。`));
    }
    const capability = card.requiredLevel === 2 ? "读写" : "读取";
    this.approval.append(element("p", "assistant-approval-tool",
      `本会话授权为 ${card.requiredLevel} 级，覆盖匹配范围的持久设置。${card.requiredLevel === 2 ? "读写包含覆盖、清空内容及删除文件。" : "读取包含搜索文件和列出目录。"}`));
    const actions = element("div", "assistant-actions");
    const decisions = [["deny", "拒绝"], ["once", "允许本次"]];
    if (!directoryRead) decisions.push(["sessionFile", `本会话允许${capability}此文件`]);
    for (const [decision, label] of decisions) {
      const button = action(label);
      button.addEventListener("click", () => void this.run(
        "assistant_resolve_approval", { approvalId: card.id, decision },
      ));
      actions.append(button);
    }
    this.approval.append(actions);
    if (card.directories.length) {
      const directoryRow = element("div", "assistant-directory-approval");
      const label = element("label", "", "目录授权范围（包含子目录）");
      const directory = element("select", "assistant-permission-select");
      directory.id = "approval-directory-scope";
      label.htmlFor = directory.id;
      for (const path of card.directories) {
        const option = element("option", "", path);
        option.value = path;
        directory.append(option);
      }
      const allow = action(`本会话允许${capability}所选目录`);
      allow.addEventListener("click", () => void this.run("assistant_resolve_approval", {
        approvalId: card.id, decision: "sessionDirectory", directory: directory.value,
      }));
      directoryRow.append(label, directory, allow);
      this.approval.append(directoryRow);
    }
  }

  private renderSessionPermissions(grants: SessionPermissionGrant[]): void {
    const key = JSON.stringify(grants);
    if (this.grantsKey === key) return;
    this.grantsKey = key;
    this.sessionSummary.textContent = `本会话授权 (${grants.length})`;
    this.sessionList.replaceChildren();
    if (!grants.length) {
      this.sessionList.append(element("p", "assistant-hint", "暂无会话授权。"));
      return;
    }
    this.sessionList.append(element("p", "assistant-hint", "会话规则覆盖持久设置；撤销授权会停止当前回复。"));
    for (const grant of grants) {
      const row = element("div", "assistant-session-rule");
      const copy = element("div", "");
      copy.append(element("p", "assistant-approval-path", grant.path),
        element("small", "assistant-hint", `${grant.kind === "file" ? "文件" : "目录及子目录"} · ${grant.level} 级 · 覆盖持久设置`));
      const revoke = action("撤销");
      revoke.addEventListener("click", () => void this.run("assistant_revoke_permissions", { grantId: grant.id }));
      row.append(copy, revoke);
      this.sessionList.append(row);
    }
    const revokeAll = action("撤销全部会话授权");
    revokeAll.addEventListener("click", () => void this.run("assistant_revoke_permissions"));
    this.sessionList.append(revokeAll);
  }

  private renderMessages(messages: Message[]): void {
    this.messages.setAttribute("aria-busy", String(this.snapshot?.replyRunning ?? false));
    while (this.messages.children.length > messages.length) this.messages.lastElementChild?.remove();
    messages.forEach((message, index) => {
      let article = this.messages.children[index];
      if (!article) {
        article = element("article", "assistant-message");
        article.append(
          element("p", "assistant-message-author"),
          element("p", "assistant-message-text"),
          element("p", "assistant-message-usage"),
        );
        this.messages.append(article);
      }
      article.classList.toggle("assistant-message-user", message.role === "user");
      setText(article.children[0], message.role === "user" ? "你" : this.providerName());
      setText(article.children[1], message.text);
      const showUsage = message.role === "assistant" && Boolean(message.completed);
      const usage = article.children[2] as HTMLElement;
      setText(usage, message.totalTokens == null
        ? "本次 token 用量未返回"
        : `本次消耗 ${message.totalTokens.toLocaleString("en-US")} tokens`);
      usage.hidden = !showUsage;
      (article as HTMLElement).hidden = !message.text && !showUsage;
    });
  }

  private renderError(): void {
    const error = this.feedback ?? this.snapshot?.error;
    setText(this.error, error ?? "");
    this.error.hidden = !error;
  }

  private renderControls(): void {
    const snapshot = this.snapshot;
    const busy = Boolean(this.operation);
    this.send.disabled = !snapshot?.keyConfigured || snapshot.replyRunning || busy || !this.input.value.trim();
    this.stopReply.hidden = !snapshot?.replyRunning;
    this.stopReply.disabled = busy;
    this.reset.disabled = !snapshot || busy;
    this.openSettings.disabled = busy;
    this.approval.querySelectorAll("button, select").forEach(control => { (control as HTMLButtonElement | HTMLSelectElement).disabled = busy; });
    this.sessionPermissions.querySelectorAll("button").forEach(button => { button.disabled = busy; });
  }
}

function element<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function action(label: string, className = ""): HTMLButtonElement {
  const button = element("button", `ghost-button ${className}`, label);
  button.type = "button";
  return button;
}

function setText(node: Element, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}
