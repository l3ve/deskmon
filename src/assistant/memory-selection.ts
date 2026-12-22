import { invoke } from "@tauri-apps/api/core";
import type { ConversationSnapshot } from "./conversation";
import { action, element } from "./dom";
import { displaysReply, markdownSelection } from "./markdown";
import { validMemorySelection, type MemoryFeedback } from "./memory-state";

type Chat = Pick<ConversationSnapshot, "scopeId" | "messages">;

interface ChatSelection {
  scopeId: number;
  messageIndex: number;
  start: number;
  end: number;
  rendered?: { replyId: number; text: string };
}

export class MemorySelection {
  readonly button = action("总结并记住");
  readonly feedback = element("div", "assistant-memory-message-feedback");
  private selection: ChatSelection | null = null;
  private summary: { selection: ChatSelection; canceling: boolean } | null = null;

  constructor(
    private readonly messages: HTMLElement,
    private readonly getChat: () => Chat | null,
    private readonly renderFeedback: (node: HTMLElement, feedback?: MemoryFeedback) => void,
  ) {
    this.feedback.hidden = true;
    this.feedback.setAttribute("role", "status");
    this.button.hidden = true;
    this.button.addEventListener("mousedown", event => event.preventDefault());
    this.button.addEventListener("blur", () => this.updateSelection());
    this.button.addEventListener("click", () => {
      if (this.summary) void this.cancel(this.summary);
      else void this.summarize();
    });
    document.addEventListener("selectionchange", () => this.updateSelection());
  }

  reset(): void {
    this.summary = null;
    this.selection = null;
    this.renderFeedback(this.feedback);
    this.updateButton();
  }

  private updateSelection(): void {
    const selection = window.getSelection();
    if (selection && !selection.isCollapsed && selection.rangeCount === 1) {
      const chat = this.getChat();
      this.selection = chat && chatSelection(this.messages, chat, selection.getRangeAt(0));
    } else if (document.activeElement !== this.button) {
      this.selection = null;
    }
    this.updateButton();
  }

  private updateButton(): void {
    this.button.hidden = !this.selection && !this.summary;
    this.button.disabled = Boolean(this.summary?.canceling);
    this.button.textContent = this.summary
      ? this.summary.canceling ? "正在取消…" : "取消总结"
      : "总结并记住";
  }

  private async summarize(): Promise<void> {
    this.updateSelection();
    const selection = this.selection;
    if (!selection || this.getChat()?.scopeId !== selection.scopeId) return;
    const work = { selection, canceling: false };
    this.summary = work;
    this.selection = null;
    window.getSelection()?.removeAllRanges();
    this.updateButton();
    this.renderFeedback(this.feedback, { saved: [], notice: "正在总结选区…" });
    try {
      const feedback = await invoke<MemoryFeedback>("assistant_memory_save_selection", { ...selection });
      if (this.summary === work) this.renderFeedback(this.feedback, feedback);
    } catch (error) {
      if (this.summary === work) {
        this.renderFeedback(this.feedback, { saved: [], error: `总结并记住失败。${String(error)}` });
      }
    } finally {
      if (this.summary === work) {
        this.summary = null;
        this.updateButton();
      }
    }
  }

  private async cancel(work: NonNullable<MemorySelection["summary"]>): Promise<void> {
    if (work.canceling) return;
    work.canceling = true;
    this.updateButton();
    try {
      const { scopeId, messageIndex, start, end } = work.selection;
      const canceled = await invoke<boolean>("assistant_memory_cancel_summarize", { scopeId, messageIndex, start, end });
      if (canceled || this.summary !== work) return;
    } catch (error) {
      if (this.summary !== work) return;
      this.renderFeedback(this.feedback, { saved: [], error: `未能取消总结。${String(error)}` });
    }
    work.canceling = false;
    this.updateButton();
  }
}

function chatSelection(messages: HTMLElement, chat: Chat, range: Range): ChatSelection | null {
  const body = messageBody(range.startContainer);
  const article = body?.parentElement;
  if (!body || body !== messageBody(range.endContainer) || article?.parentElement !== messages) return null;
  const messageIndex = Array.from(messages.children).indexOf(article);
  const message = chat.messages[messageIndex];
  if (!message || (message.role === "assistant" && !message.completed)) return null;
  const location = { scopeId: chat.scopeId, messageIndex };
  if (message.replyId !== undefined) {
    if (!displaysReply(body, message.text)) return null;
    const selected = markdownSelection(body, range);
    if (!selected) return null;
    const { start, end, text } = selected;
    return { ...location, start, end, rendered: { replyId: message.replyId, text } };
  }
  if (body.textContent !== message.text) return null;
  const prefix = document.createRange();
  prefix.selectNodeContents(body);
  prefix.setEnd(range.startContainer, range.startOffset);
  const start = prefix.toString().length;
  const offsets = validMemorySelection(message.text, start, start + range.toString().length);
  return offsets ? { ...location, ...offsets } : null;
}

function messageBody(node: Node): HTMLElement | null {
  return (node instanceof Element ? node : node.parentElement)?.closest<HTMLElement>(".assistant-message-text") ?? null;
}
