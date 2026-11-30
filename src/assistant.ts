import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./assistant.css";

interface Message {
  role: "user" | "assistant";
  text: string;
}

interface Snapshot {
  revision: number;
  scopeId: number;
  keyConfigured: boolean;
  messages: Message[];
  replyRunning: boolean;
  error: string | null;
}

export function mountAssistant(root: HTMLElement): void {
  const controller = new AssistantController(root);
  void controller.start();
}

class AssistantController {
  private snapshot: Snapshot | null = null;
  private operation: string | null = null;
  private feedback: string | null = null;
  private composing = false;
  private draftVersion = 0;

  private readonly stream = element("div", "assistant-stream");
  private readonly error = element("p", "assistant-error");
  private readonly keyPrompt = element("section", "assistant-key-prompt");
  private readonly messages = element("section", "assistant-messages");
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

    const keyCopy = element("p", "", "先在偏好设置里配置 DeepSeek API Key。");
    this.keyPrompt.append(keyCopy, this.openSettings);
    this.error.setAttribute("role", "alert");

    this.messages.setAttribute("aria-label", "对话记录");
    this.replyStatus.setAttribute("role", "status");
    this.stream.setAttribute("role", "region");
    this.stream.setAttribute("aria-label", "对话内容");
    this.stream.tabIndex = 0;
    this.stream.append(this.emptyState, this.messages, this.replyStatus);
    const workspace = element("section", "assistant-workspace");
    workspace.append(this.keyPrompt, this.stream);

    const composer = element("form", "assistant-composer");
    this.input.rows = 3;
    this.input.spellcheck = false;
    this.input.placeholder = "输入消息";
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
      await listen<Snapshot>("deskmon-assistant-state", ({ payload }) => this.accept(payload));
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    }
    await this.refresh();
    window.addEventListener("focus", () => void this.refresh());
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
      snapshot.messages.some((message, index) => message.text !== previous?.messages[index]?.text);
    this.render();
    if (scopeChanged) {
      this.stream.scrollTop = 0;
    } else if (messagesChanged && (atEnd || followingReply)) {
      this.replyStatus.scrollIntoView({ block: "nearest" });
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
    this.emptyState.hidden = Boolean(snapshot && (!snapshot.keyConfigured || snapshot.messages.length));
    setText(this.emptyState, snapshot ? "输入消息开始对话。" : "正在读取对话…");
    setText(this.replyStatus, snapshot?.replyRunning ? "正在回复…" : "");
    this.replyStatus.classList.toggle("is-responding", Boolean(snapshot?.replyRunning));
    this.renderMessages(snapshot?.messages ?? []);
    this.renderControls();
    this.renderError();
  }

  private renderMessages(messages: Message[]): void {
    this.messages.setAttribute("aria-busy", String(this.snapshot?.replyRunning ?? false));
    while (this.messages.children.length > messages.length) this.messages.lastElementChild?.remove();
    messages.forEach((message, index) => {
      let article = this.messages.children[index];
      if (!article) {
        article = element("article", "assistant-message");
        article.append(element("p", "assistant-message-author"), element("p", "assistant-message-text"));
        this.messages.append(article);
      }
      article.classList.toggle("assistant-message-user", message.role === "user");
      setText(article.children[0], message.role === "user" ? "你" : "DeepSeek");
      setText(article.children[1], message.text);
      (article as HTMLElement).hidden = !message.text;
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
