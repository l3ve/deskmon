import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Archive, ArrowUp, AtSign, BookOpen, Brain, createElement as createIcon, Gauge, Paperclip, Plus, Puzzle, Settings, Shield, Square } from "lucide";
import {
  DOCUMENT_COLLECTION_CHANGED, getDocumentCollectionChatState,
  type DocumentCollectionChatState,
} from "../documentCollectionClient";
import { ApprovalView, type ApprovalResponse } from "./approval";
import { ArchiveReferences, ConversationArchives } from "./archives";
import { AttachmentShelf, type AddAttachmentsResult, type Attachment, type AttachmentConflict } from "./attachments";
import { DraftComposer } from "./composer";
import { CompactionViewer } from "./compaction-viewer";
import {
  CONVERSATION_STATE_EVENT, PRESENTATION_HANDOFF_EVENT, PRESENTATION_RESUME_EVENT,
  ConversationDraft, completePresentationHandoff,
  type ContextUsage, type ConversationSnapshot,
  type ConversationTarget, type DraftCheck, type Message, type PresentationHandoff,
} from "./conversation";
import { renderDocumentCitations } from "./document-collection";
import { action, element, setActionIcon } from "./dom";
import { AssistantDrawer } from "./drawer";
import { attachmentIds, prepareDraft, sameDraft, type DraftPart } from "./draft";
import { AssistantMemory, MEMORY_ORGANIZATION_EVENT } from "./memory";
import { MemorySelection } from "./memory-selection";
import { MarkdownReplies } from "./markdown";
import { listSkills, SKILLS_CHANGED_EVENT } from "./skills";
import { AssistantSettingsPanel } from "./settings/assistantPanel";
import { AssistantSkillsPanel } from "./settings/assistantSkillsPanel";
import { renderWebSearches } from "./web-search";
import "./styles.css";
import { sessionPermissionDescription, type SessionPermissionGrant } from "./permissions";

const COMPACT_DISCLOSURE = "压缩时，需合并或更新的旧片段原文会发送给当前模型核对。";

export function mountAssistant(root: HTMLElement): void {
  const controller = new AssistantController(root);
  void controller.start();
}

class AssistantController {
  private snapshot: ConversationSnapshot | null = null;
  private operation: string | null = null;
  private feedback: string | null = null;
  private grantsKey = "";
  private attachments: Attachment[] = [];
  private attachmentKey = "";
  private conflictKey = "";
  private readonly pendingAttachmentItems = new Map<number, Attachment>();
  private readonly removingAttachments = new Set<number>();
  private readonly unreferencedAttachments = new Set<number>();
  private dropQueue = Promise.resolve();
  private pendingDrops = 0;
  private choosingAttachments = false;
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
  private sentTurn: { messageIndex: number; scrollTop?: number } | null = null;
  private documentCollection: DocumentCollectionChatState | null = null;

  private readonly drawer = new AssistantDrawer(() => this.openPendingRequest());
  private readonly agentSettings = new AssistantSettingsPanel();
  private readonly skillSettings = new AssistantSkillsPanel();
  private skillsStarted = false;
  private readonly settingsButton = action("Agent 设置");
  private readonly skillsButton = action("Skill 列表");
  private readonly permissionsButton = action("本会话授权");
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
    render();
    if (!this.revealTarget()) this.revealSentTurn();
  });
  private readonly memory = new AssistantMemory();
  private readonly memorySelection = new MemorySelection(
    this.messages,
    () => this.snapshot,
    (node, feedback) => this.memory.renderFeedback(node, feedback),
  );
  private readonly compactionViewer = new CompactionViewer();
  private readonly archives = new ConversationArchives(id => this.compactionViewer.open({ kind: "archive", id }));
  private readonly approval = new ApprovalView(response => this.resolveApproval(response));
  private readonly conflict = element("section", "assistant-approval");
  private readonly emptyState = element("p", "assistant-empty");
  private readonly replyStatus = element("p", "assistant-reply-status");
  private readonly composer = element("form", "assistant-composer");
  private readonly referencePopup = element("div", "assistant-reference-popup");
  private readonly editor = new DraftComposer(
    previous => this.draftChanged(previous),
    () => void this.submit(),
    () => this.sharedDraft.selectionChanged(),
    this.referencePopup,
  );
  private readonly archiveReferences = new ArchiveReferences(entries => {
    this.editor.setArchives(entries);
    this.archives.update(entries);
    this.compactionViewer.archivesChanged(entries);
    this.exactUsage = null;
    this.scheduleDraftCheck();
  }, error => {
    this.feedback = error;
    this.renderError();
  });
  private readonly sharedDraft = new ConversationDraft("full", this.editor, error => {
    this.feedback = error;
    this.renderError();
  });
  private readonly shelf = new AttachmentShelf(
    id => this.editor.insertAttachment(id), id => void this.removeAttachment(id, false),
  );
  private readonly collectionShelf = element("div", "assistant-document-collection");
  private readonly collectionToggle = action("资料集");
  private readonly attachButton = action("添加附件");
  private readonly referenceButton = action("插入引用");
  private readonly collectionStatus = element("span", "");
  private readonly inputHint = element("small", "assistant-hint");
  private readonly attachmentStatus = element("small", "assistant-hint assistant-attachment-status");
  private readonly contextStatus = element("small", "assistant-hint assistant-context-status");
  private readonly contextMenu = element("details", "assistant-context-menu");
  private readonly contextTrigger = element("summary", "assistant-context-trigger");
  private readonly contextPercent = element("small", "assistant-hint");
  private readonly compactDisclosure = element("small", "assistant-hint");
  private readonly send = action("发送", "assistant-primary");
  private readonly compact = action("压缩上下文");
  private readonly viewCompaction = action("查看压缩结果");
  private readonly restore = action("恢复上次草稿");
  private readonly stopReply = action("停止回复");
  private readonly reset = action("新建对话");
  private readonly resetAtLimit = action("新建对话");
  private readonly compactAtLimit = action("压缩上下文");
  private readonly contextRecovery = element("div", "assistant-actions");
  private readonly recoveryDisclosure = element("small", "assistant-hint");
  private readonly openSettings = action("打开模型服务设置");

  constructor(root: HTMLElement) {
    root.className = "assistant-root";
    const shell = element("div", "assistant-shell");
    const header = element("header", "assistant-header");
    header.setAttribute("aria-label", "AI 对话工具栏");
    const headerActions = element("div", "assistant-actions assistant-toolbar");
    for (const [button, label, icon] of [
      [this.archives.button, "对话归档", Archive],
      [this.memory.openButton, "个性记忆", Brain],
      [this.skillsButton, "Skill 列表", Puzzle],
      [this.permissionsButton, "本会话授权", Shield],
      [this.reset, "新建对话", Plus],
      [this.settingsButton, "Agent 设置", Settings],
    ] as const) {
      button.classList.add("assistant-icon-button");
      setActionIcon(button, label, icon);
      headerActions.append(button);
    }
    this.reset.classList.add("assistant-icon-accent");
    header.append(headerActions);
    const headerGroup = element("div", "");
    const selectionActions = element("div", "assistant-selection-actions");
    selectionActions.append(this.memorySelection.button, this.memorySelection.feedback);
    headerGroup.append(header, selectionActions);

    this.keyPrompt.append(this.keyCopy, this.openSettings);
    this.error.setAttribute("role", "alert");

    this.messages.setAttribute("aria-label", "对话记录");
    this.replyStatus.setAttribute("role", "status");
    this.conflict.tabIndex = -1;
    this.stream.setAttribute("role", "region");
    this.stream.setAttribute("aria-label", "对话内容");
    this.stream.tabIndex = 0;
    this.conflict.hidden = true;
    this.conflict.setAttribute("aria-label", "附件修改冲突");
    this.stream.append(this.emptyState, this.messages, this.approval.root, this.conflict, this.replyStatus);
    const workspace = element("section", "assistant-workspace");
    this.collectionStatus.setAttribute("role", "status");
    this.collectionShelf.append(this.collectionToggle, this.collectionStatus);
    workspace.append(this.keyPrompt, this.stream);

    this.send.type = "submit";

    const composerBar = element("div", "assistant-composer-bar");
    this.inputHint.textContent = "Enter 发送 · Shift + Enter 换行 · @ 选择引用";
    this.inputHint.id = "assistant-input-hint";
    this.inputHint.className = "assistant-visually-hidden";
    this.attachmentStatus.setAttribute("role", "status");
    this.attachmentStatus.hidden = true;
    this.contextStatus.setAttribute("role", "status");
    this.compactDisclosure.id = "assistant-compact-disclosure";
    this.compactDisclosure.textContent = COMPACT_DISCLOSURE;
    this.compact.setAttribute("aria-describedby", this.compactDisclosure.id);
    this.recoveryDisclosure.id = "assistant-recovery-disclosure";
    this.recoveryDisclosure.textContent = COMPACT_DISCLOSURE;
    this.compactAtLimit.setAttribute("aria-describedby", this.recoveryDisclosure.id);
    this.contextTrigger.setAttribute("aria-label", "上下文用量");
    this.contextPercent.id = "assistant-context-percent";
    this.contextTrigger.setAttribute("aria-describedby", this.contextPercent.id);
    this.contextTrigger.title = "上下文用量";
    this.contextTrigger.addEventListener("click", event => {
      if (this.contextTrigger.getAttribute("aria-disabled") === "true") event.preventDefault();
    });
    this.contextTrigger.append(createIcon(Gauge, { width: 16, height: 16, "aria-hidden": "true" }), this.contextPercent);
    const contextActions = element("div", "assistant-context-actions");
    contextActions.append(this.compact, this.viewCompaction, this.compactDisclosure);
    this.contextMenu.append(this.contextTrigger, contextActions);
    const composerActions = element("div", "assistant-actions assistant-composer-actions");
    composerActions.append(this.restore, this.contextMenu, this.stopReply, this.send);
    const composerHints = element("div", "assistant-composer-hints");
    this.contextRecovery.append(this.compactAtLimit, this.resetAtLimit);
    composerHints.append(this.contextStatus, this.contextRecovery, this.recoveryDisclosure, this.attachmentStatus);
    const inputActions = element("div", "assistant-actions assistant-input-actions");
    for (const [button, label, icon] of [
      [this.attachButton, "添加附件", Paperclip], [this.referenceButton, "插入引用", AtSign],
      [this.collectionToggle, "使用资料集", BookOpen], [this.send, "发送", ArrowUp],
      [this.stopReply, "停止回复", Square],
    ] as const) {
      button.classList.add("assistant-icon-button");
      setActionIcon(button, label, icon);
    }
    inputActions.append(this.attachButton, this.referenceButton, this.collectionShelf);
    composerBar.append(inputActions, composerActions);
    this.composer.append(this.inputHint, this.error, composerHints, this.archiveReferences.root,
      this.shelf.root, this.editor.root, this.referencePopup, composerBar);
    shell.append(headerGroup, workspace, this.composer);
    root.append(shell, this.memory.dialog, this.archives.dialog, this.compactionViewer.dialog, this.drawer.dialog);

    this.settingsButton.addEventListener("click", () => this.openAgentSettings());
    this.skillsButton.addEventListener("click", () => {
      this.drawer.open("Skill 列表", this.skillSettings.element, this.skillSettings.importButton);
      if (!this.skillsStarted) {
        this.skillsStarted = true;
        void this.skillSettings.start();
      }
    });
    this.permissionsButton.addEventListener("click", () => this.drawer.open("本会话授权", this.sessionList));
    this.attachButton.addEventListener("click", () => void this.chooseAttachments());
    this.referenceButton.addEventListener("click", () => this.editor.openReferencePicker());

    this.composer.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.submit();
    });
    this.stopReply.addEventListener("click", () => void this.run("assistant_stop_reply"));
    this.reset.addEventListener("click", () => void this.resetChat());
    this.resetAtLimit.addEventListener("click", () => void this.resetChat());
    const compact = () => {
      this.contextMenu.open = false;
      void this.run("assistant_compact", { estimatedLimit: Boolean((this.exactUsage ?? this.estimatedUsage)?.blocked) });
    };
    this.compact.addEventListener("click", compact);
    this.compactAtLimit.addEventListener("click", compact);
    this.viewCompaction.addEventListener("click", () => {
      this.contextMenu.open = false;
      if (this.snapshot?.compactionResultId != null) this.compactionViewer.open({ kind: "current", id: this.snapshot.scopeId });
    });
    this.restore.addEventListener("click", () => this.restoreRejectedDraft());
    this.collectionToggle.addEventListener("click", () => {
      const snapshot = this.snapshot;
      if (snapshot) void this.run("assistant_set_document_collection_enabled", {
        scopeId: snapshot.scopeId, enabled: !snapshot.documentCollectionEnabled,
      });
    });
    this.openSettings.addEventListener("click", () => this.openAgentSettings(true));
    this.render();
  }

  async start(): Promise<void> {
    try {
      await Promise.all([
        this.archiveReferences.start(),
        listen<ConversationSnapshot>(CONVERSATION_STATE_EVENT, ({ payload }) => this.accept(payload)),
        listen<PresentationHandoff>(PRESENTATION_HANDOFF_EVENT, ({ payload }) => void this.handoff(payload)),
        listen<number>(PRESENTATION_RESUME_EVENT, ({ payload }) => {
          this.sharedDraft.resume(payload);
          this.editor.focus();
        }),
        listen(SKILLS_CHANGED_EVENT, () => void this.refreshSkills()),
        listen(DOCUMENT_COLLECTION_CHANGED, () => void this.refreshDocumentCollection()),
        listen(MEMORY_ORGANIZATION_EVENT, () => this.memory.organizationChanged()),
        getCurrentWebview().onDragDropEvent(({ payload }) => {
          this.composer.classList.toggle("is-dropping", payload.type === "enter" || payload.type === "over");
          if (payload.type === "drop" && !this.drawer.dialog.open) this.dropAttachments(payload.paths);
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
      void this.archiveReferences.refresh();
      void this.compactionViewer.refresh();
    });
  }

  private openAgentSettings(focusModel = false): void {
    this.drawer.open("Agent 设置", this.agentSettings.element);
    this.agentSettings.open(focusModel);
  }

  private openPendingRequest(): void {
    const pending = this.snapshot?.approval;
    if (!pending || this.snapshot?.presentation !== "full") return;
    this.drawer.close();
    this.pendingTarget = { kind: "approval", id: pending.id };
    this.revealTarget();
  }

  private async chooseAttachments(): Promise<void> {
    if (this.choosingAttachments || this.snapshot?.presentation !== "full") return;
    const scope = this.snapshot.scopeId;
    this.choosingAttachments = true;
    this.renderControls();
    try {
      const paths = await invoke<string[]>("assistant_choose_attachments");
      if (scope === this.snapshot?.scopeId) this.dropAttachments(paths);
    } catch (error) {
      this.feedback = String(error);
      this.renderError();
    } finally {
      this.choosingAttachments = false;
      this.renderControls();
    }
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

    const hasNewRequest = (snapshot.approval && snapshot.approval.id !== previous?.approval?.id)
      || (snapshot.attachmentConflict && snapshot.attachmentConflict.id !== previous?.attachmentConflict?.id);
    const revealRequest = hasNewRequest && this.isFollowingReply();
    const scopeChanged = previous && previous.scopeId !== snapshot.scopeId;
    this.snapshot = snapshot;
    if (scopeChanged || snapshot.presentation !== "full") this.sentTurn = null;
    this.compactionViewer.currentChanged(snapshot.scopeId, snapshot.compactionResultId ?? null, snapshot.compacting);
    this.archiveReferences.update(snapshot.scopeId, snapshot.archiveReferences ?? []);
    if (scopeChanged) {
      this.memorySelection.reset();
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
      this.drawer.close();
    }
    if (scopeChanged || snapshot.contextRevision !== previous?.contextRevision
      || snapshot.providerName !== previous?.providerName || snapshot.keyConfigured !== previous?.keyConfigured
      || snapshot.documentCollectionEnabled !== previous?.documentCollectionEnabled) {
      this.exactUsage = null;
      if (scopeChanged || snapshot.providerName !== previous?.providerName) this.estimatedUsage = null;
      this.scheduleDraftCheck();
    }

    this.render();
    if (this.revealTarget()) return;
    if (scopeChanged) {
      this.stream.scrollTop = 0;
    } else if (revealRequest) {
      const request = snapshot.attachmentConflict ? this.conflict : this.approval.root;
      request.scrollIntoView({ block: "nearest" });
    } else {
      this.revealSentTurn();
    }
  }

  private async submit(): Promise<void> {
    const snapshot = this.snapshot;
    if (!snapshot || this.send.disabled || this.editor.isComposing) return;
    const parts = prepareDraft(this.editor.draft);
    const version = this.editor.version;
    const sentTurn = { messageIndex: snapshot.messages.length };
    this.sentTurn = sentTurn;
    this.editor.focus();
    this.readingAttachments = attachmentIds(parts).size > 0;
    this.cancelDraftCheck();
    const sent = await this.run<ContextUsage | null>("assistant_send", () => this.sharedDraft.flush(), usage => {
      if (!usage) return true;
      if (this.snapshot?.scopeId === snapshot.scopeId && this.editor.version === version) this.exactUsage = usage;
      return false;
    });
    if (!sent && this.sentTurn === sentTurn) this.sentTurn = null;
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
      await this.refresh();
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
    setText(this.keyCopy, `请配置 ${this.providerName()} API Key。`);
    this.emptyState.hidden = Boolean(snapshot && (!snapshot.keyConfigured || snapshot.messages.length));
    setText(this.emptyState, snapshot ? "输入消息开始对话。" : "正在读取对话…");
    const reply = snapshot?.attachmentConflict ? "等待处理附件修改冲突…"
      : snapshot?.approval?.kind === "webSearch" ? "等待网页搜索授权…"
      : snapshot?.approval?.kind === "conversationArchive" ? "等待对话归档回读授权…"
      : snapshot?.approval ? "等待文件授权…" : "正在回复…";
    setText(this.replyStatus, snapshot?.replyRunning ? reply : "");
    this.replyStatus.classList.toggle("is-responding", Boolean(snapshot?.replyRunning));
    this.renderMessages(snapshot?.messages ?? []);
    this.approval.update(snapshot?.approval ?? null, this.providerName());
    this.drawer.setPendingRequest(Boolean(snapshot?.approval));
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

  private resolveApproval(response: ApprovalResponse): void {
    const snapshot = this.snapshot;
    if (snapshot?.presentation !== "full" || snapshot.approval?.id !== response.approvalId) return;
    void this.run("assistant_resolve_approval", { ...response, presentationRevision: snapshot.presentationRevision });
  }

  private renderSessionPermissions(grants: SessionPermissionGrant[]): void {
    const key = JSON.stringify(grants);
    if (this.grantsKey === key) return;
    this.grantsKey = key;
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
    this.sentTurn = null;
    switch (target.kind) {
      case "modelService":
        this.openAgentSettings(true);
        break;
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
          this.drawer.close();
          this.focusTarget(approval ? this.approval.root : this.conflict);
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

  private revealSentTurn(): void {
    const { sentTurn, snapshot } = this;
    if (!sentTurn || !snapshot || snapshot.messages[sentTurn.messageIndex]?.role !== "user") return;
    if (this.drawer.dialog.open || (sentTurn.scrollTop !== undefined && Math.abs(this.stream.scrollTop - sentTurn.scrollTop) > 1)) {
      this.sentTurn = null;
      return;
    }

    const message = this.messages.children[sentTurn.messageIndex];
    const reply = snapshot.messages[sentTurn.messageIndex + 1];
    const replyBody = reply?.role === "assistant"
      ? this.messages.children[sentTurn.messageIndex + 1]?.querySelector<HTMLElement>(".assistant-message-text")
      : null;
    const preview = replyBody && (replyBody.childElementCount || replyBody.textContent?.trim()) ? replyBody : null;
    if (sentTurn.scrollTop === undefined || preview) {
      const viewport = this.stream.getBoundingClientRect();
      const start = message.getBoundingClientRect().top - viewport.top - 2;
      const status = snapshot.replyRunning ? this.replyStatus : message;
      let bottom = status.getBoundingClientRect().bottom;
      if (preview) {
        const bounds = preview.getBoundingClientRect();
        const lineHeight = Number.parseFloat(getComputedStyle(preview).lineHeight);
        bottom = Number.isFinite(lineHeight) ? bounds.top + 2 * lineHeight : bounds.bottom;
      }
      const end = bottom - viewport.bottom + 4;
      // Keep the end of an oversized message beside the start of the reply.
      this.stream.scrollTop += Math.max(end, Math.min(0, start));
      sentTurn.scrollTop = this.stream.scrollTop;
    }
    if (preview || (!snapshot.replyRunning && !reply?.text.trim())) this.sentTurn = null;
  }

  private isFollowingReply(): boolean {
    if (this.messages.contains(document.activeElement)) return false;
    if (this.stream.scrollHeight - this.stream.scrollTop - this.stream.clientHeight < 48) return true;
    const bounds = this.stream.getBoundingClientRect();
    const bottom = this.replyStatus.getBoundingClientRect().bottom;
    return bottom >= bounds.top && bottom <= bounds.bottom + 48;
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
    const contextBlocked = Boolean(usage?.blocked || modelBlocked);
    const usesArchives = Boolean(snapshot?.archiveReferences?.length || draft.some(part => part.type === "archive"));
    this.send.disabled = snapshot?.presentation !== "full" || !snapshot.keyConfigured || snapshot.replyRunning || snapshot.compacting || busy || this.pendingDrops > 0
      || contextBlocked
      || !draft.length || draft.some(part => part.type === "attachment" && this.removingAttachments.has(part.id));
    this.compact.hidden = !snapshot?.canCompact;
    this.compact.disabled = !snapshot?.keyConfigured || !snapshot.canCompact || snapshot.replyRunning || snapshot.compacting || busy;
    this.viewCompaction.hidden = snapshot?.compactionResultId == null;
    this.compactDisclosure.hidden = this.compact.hidden || this.compact.disabled;
    this.restore.hidden = !rejected || rejected.id === this.restoredDraftId;
    this.restore.disabled = busy;
    const contextPercent = usage?.limit && usage.limit > 0
      ? Math.floor(usage.estimatedTokens * 1000 / usage.limit) / 10
      : null;
    const hasContextActions = !this.compact.hidden || !this.viewCompaction.hidden;
    this.contextMenu.hidden = contextPercent === null && !hasContextActions;
    this.contextTrigger.setAttribute("aria-disabled", String(!hasContextActions));
    if (!hasContextActions) this.contextMenu.open = false;
    setText(this.contextPercent, contextPercent === null ? "上下文" : `${contextPercent}%`);
    const contextMessage = snapshot?.compacting ? "正在压缩上下文…"
      : usesArchives && contextBlocked ? "上下文容量不足，请缩短草稿、移除归档引用或压缩上下文。"
      : usage?.draftTooLarge ? "本轮输入超过发送门槛，请缩短草稿或移除附件。"
      : modelBlocked && !snapshot?.canCompact ? "本轮请求超过模型容量，请缩短草稿或移除附件。"
      : modelBlocked ? "本轮请求超过模型上下文容量，请压缩上下文或新建对话。"
      : usage?.blocked ? "预计输入已达模型上下文上限的 85%，请压缩上下文或新建对话。"
      : usage?.limit === null ? "模型上限未知" : "";
    this.contextStatus.hidden = !contextMessage;
    this.contextRecovery.hidden = !contextBlocked || Boolean(snapshot?.compacting);
    this.compactAtLimit.hidden = !snapshot?.canCompact;
    this.compactAtLimit.disabled = this.compact.disabled;
    this.recoveryDisclosure.hidden = this.contextRecovery.hidden || this.compactAtLimit.disabled;
    this.resetAtLimit.disabled = busy;
    this.contextStatus.classList.toggle("is-blocked", contextBlocked);
    setText(this.contextStatus, contextMessage);
    this.attachmentStatus.hidden = !this.readingAttachments && !this.pendingDrops;
    setText(this.attachmentStatus, this.readingAttachments ? "正在读取附件…" : "正在添加附件…");
    this.shelf.render(this.attachments, this.removingAttachments, this.readingAttachments || this.operation === "assistant_send");
    const collection = this.documentCollection;
    this.collectionShelf.hidden = !collection?.configured;
    this.collectionToggle.setAttribute("aria-pressed", String(Boolean(snapshot?.documentCollectionEnabled)));
    this.collectionToggle.disabled = !snapshot || busy;
    this.attachButton.disabled = snapshot?.presentation !== "full" || this.choosingAttachments;
    this.referenceButton.disabled = snapshot?.presentation !== "full";
    setText(this.collectionStatus, collection?.availability === "updating" ? "资料集更新中"
      : collection?.availability === "unavailable" ? "资料集暂不可用" : "");
    this.stopReply.hidden = !snapshot?.replyRunning && !snapshot?.compacting && !snapshot?.submitting;
    this.send.hidden = !this.stopReply.hidden;
    const stopLabel = snapshot?.compacting ? "取消压缩" : "停止回复";
    if (this.stopReply.getAttribute("aria-label") !== stopLabel) setActionIcon(this.stopReply, stopLabel, Square);
    this.stopReply.disabled = busy;
    this.reset.disabled = !snapshot || busy;
    this.openSettings.disabled = busy;
    this.approval.setDisabled(busy || snapshot?.presentation !== "full");
    this.conflict.querySelectorAll("button").forEach(button => { button.disabled = busy; });
    this.sessionList.querySelectorAll("button").forEach(button => { button.disabled = busy; });
  }
}

function setText(node: Element, text: string): void {
  if (node.textContent !== text) node.textContent = text;
}
