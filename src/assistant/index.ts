import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  DOCUMENT_COLLECTION_CHANGED, getDocumentCollectionChatState,
  type DocumentCollectionChatState,
} from "../documentCollectionClient";
import { AttachmentShelf, type AddAttachmentsResult, type Attachment, type AttachmentConflict } from "./attachments";
import { DraftComposer } from "./composer";
import {
  CONVERSATION_STATE_EVENT, PRESENTATION_HANDOFF_EVENT, PRESENTATION_RESUME_EVENT,
  ConversationDraft, completePresentationHandoff,
  type ApprovalCard, type BashApproval, type ContextUsage, type ConversationSnapshot,
  type ConversationTarget, type DraftCheck, type Message, type PresentationHandoff,
} from "./conversation";
import { renderDocumentCitations } from "./document-collection";
import { attachmentIds, prepareDraft, sameDraft, type DraftPart } from "./draft";
import { AssistantMemory } from "./memory";
import { MarkdownReplies } from "./markdown";
import { listSkills, SKILLS_CHANGED_EVENT } from "./skills";
import { renderWebSearches } from "./web-search";
import "./styles.css";
import { sessionPermissionDescription, type SessionPermissionGrant } from "./permissions";

export function mountAssistant(root: HTMLElement): void {
  const controller = new AssistantController(root);
  void controller.start();
}

class AssistantController {
  private snapshot: ConversationSnapshot | null = null;
  private operation: string | null = null;
  private feedback: string | null = null;
  private approvalId: number | null = null;
  private grantsKey = "";
  private attachments: Attachment[] = [];
  private attachmentKey = "";
  private conflictKey = "";
  private readonly pendingAttachmentItems = new Map<number, Attachment>();
  private readonly removingAttachments = new Set<number>();
  private readonly unreferencedAttachments = new Set<number>();
  private dropQueue = Promise.resolve();
  private pendingDrops = 0;
  private checkingDraft = 0;
  private checkTimer: number | undefined;
  private checkFeedback: string | null = null;
  private estimatedUsage: ContextUsage | null = null;
  private exactUsage: ContextUsage | null = null;
  private restoredDraftId: number | null = null;
  private skillListRequest = 0;
  private skillListError: string | null = null;
  private readingAttachments = false;
  private pendingTarget: ConversationTarget | null = null;
  private documentCollection: DocumentCollectionChatState | null = null;

  private readonly sessionPermissions = element("details", "assistant-session-permissions");
  private readonly sessionSummary = element("summary", "", "本会话授权 (0)");
  private readonly sessionList = element("div", "assistant-session-list");
  private readonly stream = element("div", "assistant-stream");
  private readonly error = element("p", "assistant-error");
  private readonly keyPrompt = element("section", "assistant-key-prompt");
  private readonly keyCopy = element("p", "");
  private readonly messages = element("section", "assistant-messages");
  private readonly openLink = (url: string) => {
    void openUrl(url).catch(() => {
      this.feedback = "无法在默认浏览器中打开链接。";
      this.renderError();
    });
  };
  private readonly markdown = new MarkdownReplies(this.messages, {
    openLink: this.openLink,
    copyCode: text => invoke<void>("assistant_copy_reply_code", { text }),
  }, render => {
    const followingReply = this.isFollowingReply();
    render();
    if (!this.revealTarget() && followingReply) this.scrollToReply();
  });
  private readonly memory = new AssistantMemory(this.messages, () => this.snapshot);
  private readonly approval = element("section", "assistant-approval");
  private readonly conflict = element("section", "assistant-approval");
  private readonly emptyState = element("p", "assistant-empty");
  private readonly replyStatus = element("p", "assistant-reply-status");
  private readonly composer = element("form", "assistant-composer");
  private readonly editor = new DraftComposer(
    previous => this.draftChanged(previous),
    () => void this.submit(),
    () => this.sharedDraft.selectionChanged(),
  );
  private readonly sharedDraft = new ConversationDraft("full", this.editor, error => {
    this.feedback = error;
    this.renderError();
  });
  private readonly shelf = new AttachmentShelf(
    id => this.editor.insertAttachment(id), id => void this.removeAttachment(id, false),
  );
  private readonly collectionShelf = element("div", "assistant-document-collection");
  private readonly collectionToggle = action("资料集", "assistant-shelf-insert");
  private readonly collectionStatus = element("span", "");
  private readonly inputHint = element("small", "assistant-hint");
  private readonly attachmentStatus = element("small", "assistant-hint assistant-attachment-status");
  private readonly contextStatus = element("small", "assistant-hint assistant-context-status");
  private readonly send = action("发送", "assistant-primary");
  private readonly compact = action("压缩上下文");
  private readonly restore = action("恢复上次草稿");
  private readonly stopReply = action("停止回复");
  private readonly reset = action("新建对话");
  private readonly openSettings = action("打开模型服务设置");

  constructor(root: HTMLElement) {
    root.className = "assistant-root";
    const shell = element("div", "assistant-shell");
    const header = element("header", "assistant-header");
    const title = element("div", "settings-title-block");
    const mark = element("span", "settings-app-mark");
    mark.setAttribute("aria-hidden", "true");
    title.append(mark, element("h1", "", "AI 对话"));
    const headerActions = element("div", "assistant-actions");
    headerActions.append(this.memory.selectionButton, this.memory.openButton, this.reset);
    header.append(title, headerActions);

    this.keyPrompt.append(this.keyCopy, this.openSettings);
    this.error.setAttribute("role", "alert");

    this.messages.setAttribute("aria-label", "对话记录");
    this.replyStatus.setAttribute("role", "status");
    this.approval.tabIndex = -1;
    this.conflict.tabIndex = -1;
    this.stream.setAttribute("role", "region");
    this.stream.setAttribute("aria-label", "对话内容");
    this.stream.tabIndex = 0;
    this.approval.hidden = true;
    this.approval.setAttribute("aria-label", "工具操作授权");
    this.conflict.hidden = true;
    this.conflict.setAttribute("aria-label", "附件修改冲突");
    this.stream.append(this.emptyState, this.messages, this.memory.manualFeedback, this.approval, this.conflict, this.replyStatus);
    const workspace = element("section", "assistant-workspace");
    this.sessionPermissions.append(this.sessionSummary, this.sessionList);
    this.collectionStatus.setAttribute("role", "status");
    this.collectionShelf.append(this.collectionToggle, this.collectionStatus);
    workspace.append(this.keyPrompt, this.sessionPermissions, this.stream, this.shelf.root, this.collectionShelf);

    this.send.type = "submit";

    const composerBar = element("div", "assistant-composer-bar");
    this.inputHint.textContent = "Enter 发送 · Shift + Enter 换行 · @ 选择 Skill 或附件";
    this.inputHint.id = "assistant-input-hint";
    this.attachmentStatus.setAttribute("role", "status");
    this.attachmentStatus.hidden = true;
    this.contextStatus.setAttribute("role", "status");
    const composerActions = element("div", "assistant-actions");
    composerActions.append(this.restore, this.stopReply, this.compact, this.send);
    const composerHints = element("div", "assistant-composer-hints");
    composerHints.append(this.contextStatus, this.inputHint, this.attachmentStatus);
    composerBar.append(composerHints, composerActions);
    this.composer.append(this.error, this.editor.root, composerBar);
    shell.append(header, workspace, this.composer);
    root.append(shell, this.memory.dialog);

    this.composer.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.submit();
    });
    this.stopReply.addEventListener("click", () => void this.run("assistant_stop_reply"));
    this.reset.addEventListener("click", () => void this.resetChat());
    this.compact.addEventListener("click", () => void this.run("assistant_compact", {
      estimatedLimit: Boolean((this.exactUsage ?? this.estimatedUsage)?.blocked),
    }));
    this.restore.addEventListener("click", () => this.restoreRejectedDraft());
    this.collectionToggle.addEventListener("click", () => {
      const snapshot = this.snapshot;
      if (snapshot) void this.run("assistant_set_document_collection_enabled", {
        scopeId: snapshot.scopeId, enabled: !snapshot.documentCollectionEnabled,
      });
    });
    this.openSettings.addEventListener("click", () => void this.run("assistant_open_settings"));
    this.render();
  }

  async start(): Promise<void> {
    try {
      await Promise.all([
        listen<ConversationSnapshot>(CONVERSATION_STATE_EVENT, ({ payload }) => this.accept(payload)),
        listen<PresentationHandoff>(PRESENTATION_HANDOFF_EVENT, ({ payload }) => void this.handoff(payload)),
        listen<number>(PRESENTATION_RESUME_EVENT, ({ payload }) => {
          this.sharedDraft.resume(payload);
          this.editor.focus();
        }),
        listen(SKILLS_CHANGED_EVENT, () => void this.refreshSkills()),
        listen(DOCUMENT_COLLECTION_CHANGED, () => void this.refreshDocumentCollection()),
        getCurrentWebview().onDragDropEvent(({ payload }) => {
          this.composer.classList.toggle("is-dropping", payload.type === "enter" || payload.type === "over");
          if (payload.type === "drop") this.dropAttachments(payload.paths);
        }),
      ]);
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    }
    await Promise.all([this.refresh(), this.refreshSkills(), this.refreshDocumentCollection()]);
    this.scheduleDraftCheck();
    window.addEventListener("focus", () => {
      this.exactUsage = null;
      void this.refresh().then(() => this.scheduleDraftCheck());
      void this.refreshSkills();
      void this.refreshDocumentCollection();
    });
  }

  private async refreshDocumentCollection(): Promise<void> {
    const status = await getDocumentCollectionChatState().catch(() => null);
    if (!status || (this.documentCollection && status.revision <= this.documentCollection.revision)) return;
    this.documentCollection = status;
    this.exactUsage = null;
    this.scheduleDraftCheck();
    this.renderControls();
  }

  private async refreshSkills(): Promise<void> {
    const request = ++this.skillListRequest;
    try {
      const entries = await listSkills();
      if (request !== this.skillListRequest) return;
      this.editor.setSkills(entries);
      this.skillListError = null;
      if (this.editor.draft.some(part => part.type === "skill")) this.scheduleDraftCheck();
    } catch (error) {
      if (request !== this.skillListRequest) return;
      this.skillListError = `无法读取 Skill 列表。${String(error)}`;
    }
    this.renderError();
  }

  private dropAttachments(paths: string[]): void {
    if (!paths.length || this.snapshot?.presentation !== "full") return;
    const origin = this.editor.dropTarget();
    const scope = this.snapshot?.scopeId;
    this.pendingDrops += 1;
    this.renderControls();
    this.dropQueue = this.dropQueue.then(async () => {
      if (scope !== undefined && scope !== this.snapshot?.scopeId) return;
      try {
        const result = await invoke<AddAttachmentsResult>("assistant_add_attachments", { paths });
        if (scope !== undefined && scope !== this.snapshot?.scopeId) return;
        for (const item of result.attachments) {
          if (!this.snapshot?.attachments?.some(existing => existing.id === item.id)) {
            this.pendingAttachmentItems.set(item.id, item);
          }
        }
        this.syncAttachments();
        this.editor.insertDropped(result.attachments.map(item => item.id), origin);
        this.feedback = result.errors.length ? result.errors.join("\n") : null;
        this.renderError();
        const refreshed = await this.refresh();
        if (refreshed && scope === this.snapshot?.scopeId) {
          for (const item of result.attachments) this.pendingAttachmentItems.delete(item.id);
          this.syncAttachments();
        }
      } catch (error) {
        if (scope !== undefined && scope !== this.snapshot?.scopeId) return;
        this.feedback = String(error);
        this.renderError();
      }
    }).finally(() => {
      this.pendingDrops -= 1;
      this.renderControls();
      this.removeUnusedAttachments();
    });
  }

  private async refresh(): Promise<boolean> {
    try {
      this.accept(await invoke<ConversationSnapshot>("assistant_snapshot"));
      return true;
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
      return false;
    }
  }

  private async handoff(request: PresentationHandoff): Promise<void> {
    let ready = false;
    try {
      await this.dropQueue;
      await this.sharedDraft.release(request.presentationRevision);
      ready = true;
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    }
    await completePresentationHandoff(request, ready).catch(error => {
      this.feedback = String(error);
      this.renderError();
    });
  }

  private accept(snapshot: ConversationSnapshot): void {
    const previous = this.snapshot;
    if (previous && snapshot.revision <= previous.revision) return;

    const followingReply = this.isFollowingReply();
    const scopeChanged = previous && previous.scopeId !== snapshot.scopeId;
    this.snapshot = snapshot;
    if (scopeChanged) {
      this.memory.resetChat();
      this.markdown.clear();
      this.messages.replaceChildren();
      this.attachments = [];
      this.pendingAttachmentItems.clear();
      this.removingAttachments.clear();
      this.unreferencedAttachments.clear();
      this.restoredDraftId = null;
      this.pendingTarget = null;
    }
    this.syncAttachments();
    this.sharedDraft.accept(snapshot);
    if (snapshot.rejectedDraft && sameDraft(snapshot.draft.parts, snapshot.rejectedDraft.parts)) {
      this.restoredDraftId = snapshot.rejectedDraft.id;
    }
    if (snapshot.presentation === "full" && snapshot.targetRevision !== previous?.targetRevision) {
      this.feedback = null;
      this.pendingTarget = snapshot.target ?? (previous?.presentation !== "full" ? { kind: "editor" } : null);
    } else if (snapshot.presentation !== "full") {
      this.pendingTarget = null;
    }
    if (scopeChanged || snapshot.contextRevision !== previous?.contextRevision
      || snapshot.providerName !== previous?.providerName || snapshot.keyConfigured !== previous?.keyConfigured
      || snapshot.documentCollectionEnabled !== previous?.documentCollectionEnabled) {
      this.exactUsage = null;
      this.scheduleDraftCheck();
    }

    const messagesChanged = snapshot.messages.length !== previous?.messages.length ||
      snapshot.messages.some((message, index) => {
        const old = previous?.messages[index];
        return message.text !== old?.text || message.completed !== old?.completed || message.replyId !== old?.replyId ||
          message.totalTokens !== old?.totalTokens || message.webSearches?.length !== old?.webSearches?.length
          || message.documentCitations?.length !== old?.documentCitations?.length;
      });
    this.render();
    if (this.revealTarget()) return;
    if (scopeChanged) {
      this.stream.scrollTop = 0;
    } else if ((messagesChanged || snapshot.approval?.id !== previous?.approval?.id
      || snapshot.attachmentConflict?.id !== previous?.attachmentConflict?.id) && followingReply) {
      this.scrollToReply();
    }
  }

  private async submit(): Promise<void> {
    if (this.send.disabled || this.editor.isComposing) return;
    const parts = prepareDraft(this.editor.draft);
    const version = this.editor.version;
    const scope = this.snapshot?.scopeId;
    this.editor.focus();
    this.readingAttachments = attachmentIds(parts).size > 0;
    this.cancelDraftCheck();
    await this.run<ContextUsage | null>("assistant_send", () => this.sharedDraft.flush(), usage => {
      if (!usage) return true;
      if (this.snapshot?.scopeId === scope && this.editor.version === version) this.exactUsage = usage;
      return false;
    });
    this.readingAttachments = false;
    this.scheduleDraftCheck();
    this.removeUnusedAttachments();
    this.renderControls();
  }

  private async resetChat(): Promise<void> {
    const hasDraft = prepareDraft(this.editor.draft).length > 0;
    await this.run("assistant_reset", { confirmDraft: hasDraft && this.hasContextLimit() });
  }

  private restoreRejectedDraft(): void {
    const rejected = this.snapshot?.rejectedDraft;
    if (this.snapshot?.presentation !== "full" || !rejected || this.restoredDraftId === rejected.id || this.editor.isComposing) return;
    const current = prepareDraft(this.editor.draft);
    if (sameDraft(current, rejected.parts)) {
      this.restoredDraftId = rejected.id;
      return;
    }
    this.restoredDraftId = rejected.id;
    this.editor.restoreDraft(current.length ? [...rejected.parts, { type: "text", text: "\n\n" }, ...current] : rejected.parts);
  }

  private draftChanged(previous: readonly DraftPart[]): void {
    this.sharedDraft.changed();
    this.exactUsage = null;
    this.estimatedUsage = null;
    const current = attachmentIds(this.editor.draft);
    for (const id of attachmentIds(previous)) {
      if (!current.has(id) && this.attachments.some(item => item.id === id && !item.sent)) {
        this.unreferencedAttachments.add(id);
      }
    }
    this.scheduleDraftCheck();
    this.renderControls();
    this.removeUnusedAttachments();
  }

  private syncAttachments(): void {
    const confirmed = this.snapshot?.attachments ?? [];
    for (const item of confirmed) this.pendingAttachmentItems.delete(item.id);
    this.attachments = [...confirmed, ...this.pendingAttachmentItems.values()];
    const key = JSON.stringify([this.attachments, [...this.removingAttachments]]);
    if (this.attachmentKey === key) return;
    this.attachmentKey = key;
    this.editor.setAttachments(this.attachments, this.removingAttachments);
    this.renderControls();
    this.scheduleDraftCheck();
  }

  private removeUnusedAttachments(): void {
    if (this.snapshot?.presentation !== "full" || this.operation === "assistant_send" || this.pendingDrops) return;
    const current = attachmentIds(this.editor.draft);
    for (const id of this.unreferencedAttachments) {
      this.unreferencedAttachments.delete(id);
      if (!current.has(id) && this.attachments.some(item => item.id === id && !item.sent)) {
        void this.sharedDraft.flush().then(() => this.removeAttachment(id, true)).catch(() => {});
      }
    }
  }

  private async removeAttachment(id: number, onlyUnsent: boolean): Promise<void> {
    const scope = this.snapshot?.scopeId;
    if (scope === undefined || this.removingAttachments.has(id) || this.operation === "assistant_send") return;
    this.removingAttachments.add(id);
    this.syncAttachments();
    try {
      await invoke<void>("assistant_remove_attachment", { id, onlyUnsent });
      if (scope !== this.snapshot?.scopeId) return;
      this.pendingAttachmentItems.delete(id);
      await this.refresh();
    } catch (error) {
      if (scope !== this.snapshot?.scopeId) return;
      this.feedback = String(error);
      this.renderError();
    } finally {
      if (scope === this.snapshot?.scopeId) {
        this.removingAttachments.delete(id);
        this.syncAttachments();
        this.renderControls();
      }
    }
  }

  private cancelDraftCheck(): void {
    this.checkingDraft += 1;
    window.clearTimeout(this.checkTimer);
    this.checkFeedback = null;
    this.renderError();
  }

  private scheduleDraftCheck(): void {
    this.cancelDraftCheck();
    const parts = prepareDraft(this.editor.draft);
    if (this.snapshot?.presentation !== "full" || this.operation === "assistant_send") return;
    const checkId = this.checkingDraft;
    this.checkTimer = window.setTimeout(() => void this.checkDraft(checkId, parts), 180);
  }

  private async checkDraft(checkId: number, parts: DraftPart[]): Promise<void> {
    let check: DraftCheck | undefined;
    let error: string | null = null;
    try {
      check = await invoke<DraftCheck>("assistant_check_draft", { parts });
    } catch (reason) {
      error = String(reason);
    }
    if (checkId !== this.checkingDraft) return;
    this.checkFeedback = check?.error ?? error;
    this.estimatedUsage = check?.context ?? null;
    this.renderError();
    this.renderControls();
  }

  private async run<T = void>(
    command: string,
    args?: Record<string, unknown> | (() => Promise<Record<string, unknown>>),
    acceptResult?: (value: T) => boolean,
  ): Promise<boolean> {
    if (this.operation) return false;
    this.operation = command;
    this.feedback = null;
    this.renderControls();
    this.renderError();
    try {
      const result = await invoke<T>(command, typeof args === "function" ? await args() : args);
      if (acceptResult && !acceptResult(result)) return false;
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
    setText(this.keyCopy, `先在偏好设置的「模型服务」里配置 ${this.providerName()} API Key。`);
    this.emptyState.hidden = Boolean(snapshot && (!snapshot.keyConfigured || snapshot.messages.length));
    setText(this.emptyState, snapshot ? "输入消息开始对话。" : "正在读取对话…");
    const reply = snapshot?.attachmentConflict ? "等待处理附件修改冲突…"
      : snapshot?.approval?.kind === "webSearch" ? "等待网页搜索授权…"
      : snapshot?.approval ? "等待文件授权…" : "正在回复…";
    setText(this.replyStatus, snapshot?.replyRunning ? reply : "");
    this.replyStatus.classList.toggle("is-responding", Boolean(snapshot?.replyRunning));
    this.renderMessages(snapshot?.messages ?? []);
    this.renderApproval(snapshot?.approval ?? null);
    this.renderAttachmentConflict(snapshot?.attachmentConflict ?? null);
    this.renderSessionPermissions(snapshot?.sessionGrants ?? []);
    this.renderControls();
    this.renderError();
  }

  private providerName(): string {
    return this.snapshot?.providerName ?? "模型服务";
  }

  private renderAttachmentConflict(conflict: AttachmentConflict | null): void {
    this.conflict.hidden = !conflict;
    const key = JSON.stringify(conflict);
    if (key === this.conflictKey) return;
    this.conflictKey = key;
    this.conflict.replaceChildren();
    if (!conflict) return;
    const controls = element("div", "assistant-actions");
    const choices = [["reread", "重新读取"], ["cancel", "取消修改"]];
    if (conflict.canForce) choices.unshift(["force", "强制覆盖"]);
    for (const [decision, label] of choices) {
      const button = action(label);
      button.addEventListener("click", () => void this.run(
        "assistant_resolve_attachment_conflict", { id: conflict.id, decision },
      ));
      controls.append(button);
    }
    this.conflict.append(
      element("h2", "", "附件已发生变化"),
      element("p", "assistant-approval-path", conflict.path),
      controls,
    );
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
    if (card.kind === "bash") {
      this.renderBashApproval(card.id, card.bash);
      return;
    }
    if (card.kind === "webSearch") {
      this.renderWebSearchApproval(card.id, card.webSearch);
      return;
    }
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

  private renderBashApproval(id: number, command?: BashApproval): void {
    this.approval.replaceChildren(element("h2", "", "Bash 命令授权"));
    const actions = element("div", "assistant-actions");
    const addAction = (decision: string, label: string) => {
      const button = action(label);
      button.addEventListener("click", () => void this.run("assistant_resolve_approval", { approvalId: id, decision }));
      actions.append(button);
    };
    addAction("deny", "拒绝");
    if (command) {
      this.approval.append(
        element("p", "assistant-approval-path", `工作目录 ${command.cwd}`),
        element("pre", "assistant-bash-command", command.command),
      );
      const directoryList = element("ul", "assistant-bash-scopes");
      for (const directory of command.directories) {
        directoryList.append(element("li", "assistant-approval-path",
          `${directory.access === 2 ? "读写" : "只读"} · ${directory.path}`));
      }
      if (directoryList.childElementCount) this.approval.append(directoryList);
      this.approval.append(element("p", "", command.network ? "本次命令申请联网。" : "本次命令在断网沙箱中运行。"));
      addAction("once", "允许本次");
      if (command.directories.length) addAction("sessionBash", "允许本次并保存会话目录授权");
    } else {
      this.approval.append(element("p", "", "无法显示命令详情，请拒绝后重新发起。"));
    }
    this.approval.append(actions);
  }

  private renderWebSearchApproval(id: number, search: ApprovalCard["webSearch"]): void {
    this.approval.replaceChildren(element("h2", "", "网页搜索授权"));
    const actions = element("div", "assistant-actions");
    const decisions = [["deny", "拒绝"]];
    if (search) {
      this.approval.append(
        element("p", "", `本次查询词将发送给 ${search.provider}。`),
        element("p", "assistant-approval-path", search.query),
      );
      decisions.push(["once", "允许本次"]);
    } else {
      this.approval.append(element("p", "", "无法显示查询详情，请拒绝后重新发起。"));
    }
    for (const [decision, label] of decisions) {
      const button = action(label);
      button.addEventListener("click", () => void this.run("assistant_resolve_approval", { approvalId: id, decision }));
      actions.append(button);
    }
    this.approval.append(actions);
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
    this.sessionList.append(element("p", "assistant-hint", "0–2 级下，文件会话规则覆盖持久设置。撤销授权会停止当前回复。"));
    for (const grant of grants) {
      const row = element("div", "assistant-session-rule");
      const copy = element("div", "");
      copy.append(element("p", "assistant-approval-path", grant.path),
        element("small", "assistant-hint", sessionPermissionDescription(grant)));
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
          element("div", "assistant-message-text"),
          element("div", "assistant-web-searches"),
          element("div", "assistant-document-citations"),
          element("p", "assistant-message-usage"),
          element("div", "assistant-memory-message-feedback"),
        );
        this.messages.append(article);
      }
      article.classList.toggle("assistant-message-user", message.role === "user");
      const entry = article as HTMLElement;
      if (message.replyId === undefined) delete entry.dataset.replyId;
      else entry.dataset.replyId = String(message.replyId);
      entry.tabIndex = -1;
      setText(article.children[0], message.role === "user" ? "你" : this.providerName());
      const body = article.children[1] as HTMLElement;
      body.classList.toggle("assistant-message-markdown", message.replyId !== undefined);
      if (message.replyId === undefined) {
        setText(body, message.text);
      } else {
        this.markdown.update(body, message.text);
      }
      const searches = message.role === "assistant" ? message.webSearches ?? [] : [];
      renderWebSearches(article.children[2] as HTMLElement, searches, this.openLink);
      const citations = message.documentCitations ?? [];
      renderDocumentCitations(article.children[3] as HTMLElement, citations, message.replyId);
      const showUsage = message.role === "assistant" && Boolean(message.completed);
      const usage = article.children[4] as HTMLElement;
      const tokenUsage = message.totalTokens == null
        ? "本次 token 用量未返回"
        : `本次消耗 ${message.totalTokens.toLocaleString("en-US")} tokens`;
      const skills = message.usedSkills?.length ? ` · Skill：${message.usedSkills.join("、")}` : "";
      setText(usage, tokenUsage + skills);
      usage.hidden = !showUsage;
      this.memory.renderFeedback(article.children[5] as HTMLElement, message.memoryFeedback);
      (article as HTMLElement).hidden = !message.text && !showUsage && !searches.length && !citations.length;
    });
  }

  private revealTarget(): boolean {
    const target = this.pendingTarget;
    if (!target) return false;
    switch (target.kind) {
      case "editor":
        this.editor.focus();
        break;
      case "approval":
      case "conflict": {
        const approval = target.kind === "approval";
        const id = approval ? this.snapshot?.approval?.id : this.snapshot?.attachmentConflict?.id;
        if (id === undefined || id !== target.id) {
          this.feedback = "该请求已结束。";
          this.renderError();
        } else {
          this.focusTarget(approval ? this.approval : this.conflict);
        }
        break;
      }
      case "expiredRequest":
        this.feedback = "该请求已结束。";
        this.renderError();
        break;
      case "citations":
      case "reply": {
        const message = [...this.messages.querySelectorAll<HTMLElement>("[data-reply-id]")]
          .find(article => article.dataset.replyId === String(target.id));
        if (!message || message.hidden) return true;
        const citations = message.querySelector<HTMLElement>(".assistant-document-citations");
        this.focusTarget(target.kind === "citations" && citations && !citations.hidden ? citations : message);
        break;
      }
    }
    this.pendingTarget = null;
    return true;
  }

  private focusTarget(target: HTMLElement): void {
    target.tabIndex = -1;
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: "start" });
  }

  private isFollowingReply(): boolean {
    if (this.messages.contains(document.activeElement)) return false;
    if (this.stream.scrollHeight - this.stream.scrollTop - this.stream.clientHeight < 48) return true;
    const bounds = this.stream.getBoundingClientRect();
    const bottom = this.replyStatus.getBoundingClientRect().bottom;
    return bottom >= bounds.top && bottom <= bounds.bottom + 48;
  }

  private scrollToReply(): void {
    const next = this.snapshot?.attachmentConflict ? this.conflict : this.snapshot?.approval ? this.approval : this.replyStatus;
    next.scrollIntoView({ block: "nearest" });
  }

  private renderError(): void {
    const error = this.feedback ?? this.snapshot?.error ?? this.checkFeedback ?? this.skillListError;
    setText(this.error, error ?? "");
    this.error.hidden = !error;
  }

  private hasContextLimit(): boolean {
    return Boolean((this.exactUsage ?? this.estimatedUsage)?.blocked || this.snapshot?.contextLimit);
  }

  private renderControls(): void {
    const snapshot = this.snapshot;
    const busy = Boolean(this.operation) || Boolean(snapshot?.submitting);
    const draft = prepareDraft(this.editor.draft);
    const usage = this.exactUsage ?? this.estimatedUsage;
    const rejected = snapshot?.rejectedDraft;
    const modelBlocked = Boolean(snapshot?.contextLimit && (!rejected || sameDraft(draft, rejected.parts)));
    this.send.disabled = snapshot?.presentation !== "full" || !snapshot.keyConfigured || snapshot.replyRunning || snapshot.compacting || busy || this.pendingDrops > 0
      || Boolean(usage?.blocked) || modelBlocked
      || !draft.length || draft.some(part => part.type === "attachment" && this.removingAttachments.has(part.id));
    this.compact.hidden = !snapshot?.canCompact && !this.hasContextLimit();
    this.compact.disabled = !snapshot?.keyConfigured || !snapshot.canCompact || snapshot.replyRunning || snapshot.compacting || busy;
    this.restore.hidden = !rejected || rejected.id === this.restoredDraftId;
    this.restore.disabled = busy;
    const contextMessage = snapshot?.compacting ? "正在压缩上下文…"
      : usage?.draftTooLarge ? "本轮输入超过发送门槛，请缩短草稿或移除附件。"
      : modelBlocked && !snapshot?.canCompact ? "本轮请求超过模型容量，请缩短草稿或移除附件。"
      : modelBlocked ? "本轮请求超过模型上下文容量，请压缩上下文或新建对话。"
      : usage?.blocked ? "预计输入已达模型上下文上限的 85%，请压缩上下文或新建对话。"
      : usage?.limit === null ? "模型上限未知" : "";
    this.contextStatus.hidden = !contextMessage;
    this.contextStatus.classList.toggle("is-blocked", Boolean(usage?.blocked || modelBlocked));
    setText(this.contextStatus, contextMessage);
    this.attachmentStatus.hidden = !this.readingAttachments && !this.pendingDrops;
    setText(this.attachmentStatus, this.readingAttachments ? "正在读取附件…" : "正在添加附件…");
    this.shelf.render(this.attachments, this.removingAttachments, this.readingAttachments || this.operation === "assistant_send");
    const collection = this.documentCollection;
    this.collectionShelf.hidden = !collection?.configured;
    this.collectionToggle.setAttribute("aria-pressed", String(Boolean(snapshot?.documentCollectionEnabled)));
    this.collectionToggle.disabled = !snapshot || busy;
    setText(this.collectionStatus, collection?.availability === "updating" ? "资料集更新中"
      : collection?.availability === "unavailable" ? "资料集暂不可用" : "");
    this.stopReply.hidden = !snapshot?.replyRunning && !snapshot?.compacting && !snapshot?.submitting;
    setText(this.stopReply, snapshot?.compacting ? "取消压缩" : "停止回复");
    this.stopReply.disabled = busy;
    this.reset.disabled = !snapshot || busy;
    this.openSettings.disabled = busy;
    this.approval.querySelectorAll("button, select").forEach(control => { (control as HTMLButtonElement | HTMLSelectElement).disabled = busy; });
    this.conflict.querySelectorAll("button").forEach(button => { button.disabled = busy; });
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
