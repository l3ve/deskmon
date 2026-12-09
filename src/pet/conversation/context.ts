import "./context.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview, type DragDropEvent } from "@tauri-apps/api/webview";
import type { AddAttachmentsResult } from "../../assistant/attachments";
import type { ConversationSnapshot, DraftCheck } from "../../assistant/conversation";
import { attachmentIds, prepareDraft, sameDraft, type DraftPart } from "../../assistant/draft";
import { listSkills, SKILLS_CHANGED_EVENT } from "../../assistant/skills";
import { BookOpen, createElement as createLucideElement, Plus } from "lucide";
import {
  DOCUMENT_COLLECTION_CHANGED, getDocumentCollectionChatState, type DocumentCollectionChatState,
} from "../../documentCollectionClient";
import type { DraftComposer } from "../../assistant/composer";

interface ContextOptions {
  snapshot(): ConversationSnapshot | null;
  refreshSnapshot(): Promise<void>;
  isInteractive(): boolean;
  flushDraft(): Promise<unknown>;
  focusConversation(): void;
  feedback(message: string): void;
  changed(): void;
}

export class PetConversationContext {
  private readonly plus = document.createElement("button");
  private readonly menu = document.createElement("div");
  private readonly addFile = document.createElement("button");
  private readonly reference = document.createElement("button");
  private readonly collectionChoice = document.createElement("button");
  private readonly collectionShortcut = document.createElement("button");
  private collection: DocumentCollectionChatState | null = null;
  private changingCollection = false;
  private filePicker: Promise<void> | null = null;
  private pendingAttachments = 0;
  private addQueue = Promise.resolve();
  private skillListRequest = 0;
  private validationKey = "";
  private validationTimer = 0;
  private validation: DraftCheck | null = null;
  private validationError = "";

  constructor(
    panel: HTMLElement,
    private readonly bar: HTMLElement,
    popovers: HTMLElement,
    private readonly editor: DraftComposer,
    private readonly options: ContextOptions,
  ) {
    this.plus.type = "button";
    this.plus.className = "pet-conversation-icon pet-conversation-plus";
    this.plus.setAttribute("aria-label", "更多输入选项");
    this.plus.setAttribute("aria-controls", "pet-conversation-input-options");
    this.plus.setAttribute("aria-haspopup", "menu");
    this.plus.setAttribute("aria-expanded", "false");
    this.plus.dataset.tooltip = "更多输入选项";
    this.plus.append(createLucideElement(Plus, { width: 19, height: 19 }));
    this.menu.className = "pet-conversation-options pet-conversation-popover";
    this.menu.id = "pet-conversation-input-options";
    this.menu.setAttribute("role", "menu");
    this.menu.setAttribute("aria-label", "更多输入选项");
    this.menu.dataset.petHitRegion = "";
    this.menu.hidden = true;
    for (const [item, label] of [
      [this.addFile, "添加附件"], [this.reference, "引用附件或 Skill"], [this.collectionChoice, "使用资料集"],
    ] as const) {
      item.type = "button";
      item.tabIndex = -1;
      item.textContent = label;
      item.setAttribute("role", "menuitem");
    }
    this.collectionChoice.setAttribute("role", "menuitemcheckbox");
    this.collectionShortcut.type = "button";
    this.collectionShortcut.className = "pet-conversation-icon pet-conversation-collection";
    this.collectionShortcut.setAttribute("aria-label", "使用资料集");
    this.collectionShortcut.append(createLucideElement(BookOpen, { width: 18, height: 18 }));
    this.menu.append(this.addFile, this.reference, this.collectionChoice);
    bar.prepend(this.plus);
    editor.root.after(this.collectionShortcut);
    this.renderCollection(false);
    popovers.append(this.menu);
    this.plus.addEventListener("click", () => {
      if (this.menu.hidden) this.showMenu();
      else this.dismiss();
    });
    this.plus.addEventListener("keydown", event => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      event.preventDefault();
      this.showMenu(event.key === "ArrowUp");
    });
    this.menu.addEventListener("keydown", event => this.onMenuKey(event));
    this.addFile.addEventListener("click", () => this.chooseAttachments());
    this.reference.addEventListener("click", () => {
      if (!this.options.isInteractive()) return;
      this.dismiss(false);
      this.editor.openReferencePicker();
    });
    this.collectionChoice.addEventListener("click", () => {
      this.dismiss();
      void this.toggleCollection();
    });
    this.collectionShortcut.addEventListener("click", () => void this.toggleCollection());
    panel.addEventListener("focusout", event => {
      if (!this.menu.hidden && event.relatedTarget instanceof Node
        && event.relatedTarget !== this.plus && !this.menu.contains(event.relatedTarget)) this.dismiss(false);
    });
    document.addEventListener("pointerdown", event => {
      if (!this.menu.hidden && event.target instanceof Node
        && !this.plus.contains(event.target) && !this.menu.contains(event.target)) this.dismiss();
    });
  }

  get hasOwnedDialog(): boolean { return this.filePicker !== null; }
  get attachmentBusy(): boolean { return this.hasOwnedDialog || this.pendingAttachments > 0; }
  get protectsAutoCollapse(): boolean {
    return this.attachmentBusy || this.bar.classList.contains("is-dropping");
  }
  get addingAttachments(): boolean { return this.pendingAttachments > 0; }
  get collectionBusy(): boolean { return this.changingCollection; }

  async start(): Promise<void> {
    await Promise.all([
      getCurrentWebview().onDragDropEvent(({ payload }) => this.onDragDrop(payload)),
      listen(SKILLS_CHANGED_EVENT, () => void this.refreshSkills()),
      listen(DOCUMENT_COLLECTION_CHANGED, () => void this.refreshCollection()),
    ]);
  }

  open(): void {
    void this.refreshSkills();
    void this.refreshCollection();
  }

  async settleAttachments(): Promise<void> {
    this.dismiss(false);
    await this.filePicker;
    await this.addQueue;
  }

  close(): void {
    this.dismiss(false);
    this.bar.classList.remove("is-dropping");
    window.clearTimeout(this.validationTimer);
    this.validationKey = "";
    this.validation = null;
    this.validationError = "";
  }

  renderCollection(sending: boolean): void {
    const snapshot = this.options.snapshot();
    const configured = Boolean(this.collection?.configured);
    const enabled = Boolean(snapshot?.documentCollectionEnabled && configured);
    const state = this.collection?.availability === "updating" ? "资料集更新中"
      : this.collection?.availability === "unavailable" ? "资料集暂不可用" : "";
    const disabled = !configured || !snapshot || snapshot.submitting || sending || this.changingCollection;
    this.collectionChoice.disabled = disabled;
    this.collectionChoice.setAttribute("aria-checked", String(enabled));
    this.collectionChoice.textContent = configured ? ["使用资料集", state].filter(Boolean).join(" · ")
      : "使用资料集 · 未配置";
    this.collectionShortcut.hidden = !configured;
    this.collectionShortcut.disabled = disabled;
    this.collectionShortcut.setAttribute("aria-pressed", String(enabled));
    this.collectionShortcut.dataset.tooltip = [enabled ? "资料集已开启" : "资料集已关闭", state]
      .filter(Boolean).join(" · ");
    this.collectionShortcut.setAttribute("aria-description", this.collectionShortcut.dataset.tooltip);
  }

  validateDraft(snapshot: ConversationSnapshot, sending: boolean) {
    const parts = prepareDraft(this.editor.draft);
    const canValidate = this.options.isInteractive() && snapshot.keyConfigured && parts.length > 0
      && !snapshot.compacting && !snapshot.replyRunning && !snapshot.submitting && !sending && !this.attachmentBusy;
    const key = !canValidate ? "" : JSON.stringify([
      snapshot.scopeId, snapshot.presentationRevision, snapshot.contextRevision, snapshot.providerName,
      snapshot.documentCollectionEnabled, this.collection?.revision, this.editor.version,
    ]);
    if (key !== this.validationKey) {
      this.validationKey = key;
      this.validation = null;
      this.validationError = "";
      window.clearTimeout(this.validationTimer);
      if (key) this.validationTimer = window.setTimeout(() => void this.checkDraft(snapshot, key, parts), 180);
    }
    const usage = this.validation?.context;
    const modelBlocked = Boolean(snapshot.contextLimit
      && (!snapshot.rejectedDraft || sameDraft(parts, snapshot.rejectedDraft.parts)));
    const blocked = Boolean(usage?.blocked || modelBlocked);
    const contextMessage = usage?.draftTooLarge ? "草稿超过当前对话的上下文容量，请缩短草稿或移除附件。"
      : blocked ? "本轮输入已达模型上下文容量，请在完整对话中继续。"
      : "";
    return {
      blocked,
      message: this.validationError || this.validation?.error || contextMessage,
      parts,
    };
  }

  private async checkDraft(snapshot: ConversationSnapshot, key: string, parts: DraftPart[]): Promise<void> {
    try {
      const result = await invoke<DraftCheck>("assistant_check_draft", { parts });
      if (this.validationKey !== key || !this.owns(snapshot)) return;
      this.validation = result;
    } catch (error) {
      if (this.validationKey !== key || !this.owns(snapshot)) return;
      this.validationError = String(error);
    }
    this.options.changed();
  }

  private async refreshCollection(): Promise<void> {
    const origin = this.options.snapshot();
    if (!origin || !this.options.isInteractive()) return;
    const status = await getDocumentCollectionChatState().catch(() => null);
    if (!status || !this.owns(origin) || (this.collection && status.revision <= this.collection.revision)) return;
    this.collection = status;
    this.options.changed();
  }

  private async toggleCollection(): Promise<void> {
    const origin = this.options.snapshot();
    if (!origin || !this.options.isInteractive() || this.collectionShortcut.disabled) return;
    this.changingCollection = true;
    this.options.changed();
    try {
      await invoke("assistant_set_document_collection_enabled", {
        scopeId: origin.scopeId,
        enabled: !origin.documentCollectionEnabled,
      });
      if (this.owns(origin)) await this.options.refreshSnapshot();
    } catch (error) {
      if (this.owns(origin)) this.options.feedback(String(error));
    } finally {
      this.changingCollection = false;
      this.options.changed();
    }
  }

  draftChanged(previous: readonly DraftPart[]): void {
    const snapshot = this.options.snapshot();
    if (!snapshot || snapshot.presentation !== "pet") return;
    const current = attachmentIds(this.editor.draft);
    const removed = [...attachmentIds(previous)].filter(id =>
      !current.has(id) && snapshot.attachments.some(item => item.id === id && !item.sent));
    if (removed.length) void this.removeUnusedAttachments(snapshot, removed);
  }

  dismiss(restoreFocus = true): void {
    if (this.menu.hidden) return;
    this.menu.hidden = true;
    this.plus.setAttribute("aria-expanded", "false");
    if (restoreFocus) this.editor.focus();
  }

  private async refreshSkills(): Promise<void> {
    const origin = this.options.snapshot();
    if (!origin || !this.options.isInteractive()) return;
    const request = ++this.skillListRequest;
    try {
      const entries = await listSkills();
      if (request === this.skillListRequest && this.owns(origin)) this.editor.setSkills(entries);
    } catch (error) {
      if (request === this.skillListRequest && this.owns(origin)) this.options.feedback(`无法读取 Skill 列表。${String(error)}`);
    }
  }

  private chooseAttachments(): void {
    if (!this.options.isInteractive() || this.filePicker) return;
    const snapshot = this.options.snapshot();
    if (!snapshot) return;
    const target = this.editor.dropTarget();
    this.filePicker = invoke<string[]>("assistant_choose_attachments")
      .then(paths => {
        if (this.owns(snapshot)) this.addAttachments(paths, snapshot, target);
      })
      .catch(error => {
        if (this.owns(snapshot)) this.options.feedback(String(error));
      })
      .finally(() => {
        this.filePicker = null;
        this.options.changed();
        if (this.options.isInteractive() && this.owns(snapshot)) this.editor.focus();
      });
    this.dismiss(false);
    this.options.changed();
  }

  private onDragDrop(payload: DragDropEvent): void {
    const snapshot = this.options.snapshot();
    const overBar = this.options.isInteractive() && !this.hasOwnedDialog && payload.type !== "leave"
      && this.containsDropPosition(payload.position);
    this.bar.classList.toggle("is-dropping", overBar && payload.type !== "drop");
    if (snapshot && overBar && payload.type === "drop" && payload.paths.length > 0) {
      this.options.focusConversation();
      this.addAttachments(payload.paths, snapshot, this.editor.dropTarget());
    }
  }

  private containsDropPosition(point: { x: number; y: number }): boolean {
    const rect = this.bar.getBoundingClientRect();
    // On macOS, Wry reports positions in WebView points, the same units as the DOM bounds.
    const { x, y } = point;
    return x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
  }

  private addAttachments(paths: string[], snapshot: ConversationSnapshot, target: ReturnType<DraftComposer["dropTarget"]>): void {
    if (!paths.length) return;
    this.pendingAttachments += 1;
    this.options.changed();
    this.addQueue = this.addQueue.then(async () => {
      if (!this.owns(snapshot)) return;
      try {
        const result = await invoke<AddAttachmentsResult>("assistant_add_attachments", { paths });
        if (!this.owns(snapshot)) return;
        await this.options.refreshSnapshot();
        if (!this.owns(snapshot)) return;
        this.editor.insertDropped(result.attachments.map(item => item.id), target);
        this.options.feedback(result.errors.join("\n"));
      } catch (error) {
        if (this.owns(snapshot)) this.options.feedback(String(error));
      }
    }).finally(() => {
      this.pendingAttachments -= 1;
      this.options.changed();
    });
  }

  private async removeUnusedAttachments(snapshot: ConversationSnapshot, removed: readonly number[]): Promise<void> {
    try {
      await this.options.flushDraft();
      if (!this.owns(snapshot)) return;
      const current = attachmentIds(this.editor.draft);
      for (const id of removed) {
        if (!current.has(id)) await invoke("assistant_remove_attachment", { id, onlyUnsent: true });
      }
    } catch (error) {
      if (this.owns(snapshot)) this.options.feedback(String(error));
    }
  }

  private owns(origin: ConversationSnapshot): boolean {
    const current = this.options.snapshot();
    return current?.presentation === "pet" && current.scopeId === origin.scopeId
      && current.presentationRevision === origin.presentationRevision;
  }

  private showMenu(last = false): void {
    if (!this.options.isInteractive()) return;
    this.menu.hidden = false;
    this.plus.setAttribute("aria-expanded", "true");
    const items = this.menuItems();
    items[last ? items.length - 1 : 0]?.focus();
  }

  private menuItems(): HTMLButtonElement[] {
    return [this.addFile, this.reference, this.collectionChoice].filter(item => !item.hidden && !item.disabled);
  }

  private onMenuKey(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      this.dismiss();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const items = this.menuItems();
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
      : (current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
  }
}
