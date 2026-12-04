import { invoke } from "@tauri-apps/api/core";
import { displaysReply, markdownSelection } from "./markdown";
import {
  memoryScopeKey, reconcileMemoryFocus, resolveMemoryLink, scopedMemoryTopics, validMemorySelection,
  type MemoryAction, type MemoryCandidate, type MemoryDecision, type MemoryFeedback, type MemoryFocus,
  type MemoryOrganizationPreview, type MemorySaveResult, type MemoryScope, type MemoryScopeTarget,
  type MemorySnapshot, type MemoryTopic,
  type SavedMemory,
} from "./memory-state";
import "./memory.css";

interface ChatSelection {
  scopeId: number;
  messageIndex: number;
  start: number;
  end: number;
  rendered?: { replyId: number; text: string };
}

interface SummaryWork {
  selection: ChatSelection;
  canceling: boolean;
  failure: string | null;
}

interface MemoryChat {
  scopeId: number;
  messages: { role: "user" | "assistant"; text: string; completed?: boolean; replyId?: number }[];
}

type MemoryLink = Pick<SavedMemory, "topicId" | "candidateId">;

const DATE_FORMAT = new Intl.DateTimeFormat("zh-CN", { dateStyle: "medium", timeStyle: "short" });
const SOURCES = { auto: "自动记录", manual: "手动选取", edited: "手动编辑" };

export class AssistantMemory {
  readonly dialog = document.createElement("dialog");
  readonly openButton = button("个性记忆");
  readonly selectionButton = button("总结并记住");
  readonly manualFeedback = element("div", "assistant-memory-manual");
  private readonly notice = element("p", "assistant-memory-notice");
  private readonly pendingPanel = element("section", "assistant-memory-pending");
  private readonly scopePicker = document.createElement("select");
  private readonly topics = element("div", "assistant-memory-topics");
  private readonly details = element("section", "assistant-memory-details");
  private readonly undo = button("撤销删除");
  private readonly organize = button("整理记忆");
  private readonly undoOrganization = button("撤销整理");
  private readonly body = element("div", "assistant-memory-body");
  private readonly organizationPanel = element("section", "assistant-memory-organization");
  private organization: MemoryOrganizationPreview | null = null;
  private organizationRunning = false;
  private organizationApplying = false;
  private organizationGeneration = 0;
  private snapshot: MemorySnapshot | null = null;
  private focus: MemoryFocus = { scope: "global", topicId: null };
  private selection: ChatSelection | null = null;
  private pending: MemoryDecision[] = [];
  private manualSaved: SavedMemory[] = [];
  private mutationRunning = false;
  private summary: SummaryWork | null = null;
  private workGeneration = 0;
  private loadGeneration = 0;

  constructor(
    private readonly messages: HTMLElement,
    private readonly getChat: () => MemoryChat | null,
  ) {
    this.dialog.className = "assistant-memory-dialog";
    this.dialog.setAttribute("aria-labelledby", "assistant-memory-title");
    const header = element("div", "assistant-memory-header");
    const title = element("h2", "", "个性记忆");
    title.id = "assistant-memory-title";
    const close = button("关闭");
    close.addEventListener("click", () => {
      if (!this.organizationApplying) this.dialog.close();
    });
    this.dialog.addEventListener("cancel", event => {
      if (this.organizationApplying) event.preventDefault();
    });
    this.dialog.addEventListener("close", () => this.discardOrganization());
    header.append(title, close);

    const scopeLabel = field("作用域", this.scopePicker);
    this.scopePicker.addEventListener("change", () => {
      if (!this.snapshot) return;
      this.focus = reconcileMemoryFocus(this.snapshot, { scope: this.scopePicker.value, topicId: null });
      this.renderTopics();
      this.renderDetails();
      this.updateOrganizationControls();
    });
    const nav = element("nav", "assistant-memory-nav");
    nav.setAttribute("aria-label", "记忆主题");
    this.organize.title = "使用已配置的对话模型整理当前作用域的可用词条";
    this.organize.addEventListener("click", () => void this.startOrganization());
    nav.append(scopeLabel, this.organize, this.topics);
    this.body.append(nav, this.details);

    this.notice.setAttribute("role", "status");
    this.undo.addEventListener("click", () => void this.mutate({ type: "undo" }, "已撤销删除。"));
    const footer = element("div", "assistant-memory-footer");
    this.undoOrganization.addEventListener("click", () => {
      void this.mutate({ type: "undoOrganization" }, "已撤销整理。");
    });
    const footerActions = element("div", "assistant-memory-actions");
    footerActions.append(this.undo, this.undoOrganization);
    footer.append(this.notice, footerActions);
    this.pendingPanel.hidden = true;
    this.undo.hidden = true;
    this.organizationPanel.hidden = true;
    this.dialog.append(header, this.pendingPanel, this.body, this.organizationPanel, footer);
    this.updateOrganizationControls();
    this.openButton.addEventListener("click", () => void this.open());

    this.selectionButton.hidden = true;
    this.manualFeedback.hidden = true;
    this.manualFeedback.setAttribute("aria-live", "polite");
    this.selectionButton.addEventListener("mousedown", event => event.preventDefault());
    this.selectionButton.addEventListener("blur", () => this.updateSelection());
    this.selectionButton.addEventListener("click", () => {
      if (this.summary) void this.cancelSummary(this.summary);
      else void this.summarize();
    });
    document.addEventListener("selectionchange", () => this.updateSelection());
  }

  resetChat(): void {
    this.workGeneration++;
    this.pending = [];
    this.manualSaved = [];
    this.selection = null;
    this.summary = null;
    this.updateSelectionButton();
    this.showManualFeedback();
    this.renderPending();
  }

  renderFeedback(node: HTMLElement, feedback?: MemoryFeedback | null): void {
    const key = feedback ? JSON.stringify(feedback) : "";
    if (node.dataset.feedback === key) return;
    node.dataset.feedback = key;
    node.hidden = !feedback?.saved.length && !feedback?.error;
    node.replaceChildren();
    if (!feedback) return;
    this.appendSaved(node, feedback.saved);
    if (feedback.error) node.append(element("p", "assistant-memory-error", feedback.error));
    if (feedback.saved.length && this.dialog.open && this.snapshot && !this.mutationRunning &&
        !this.organization && !this.organizationRunning &&
        !this.details.querySelector("form") && !this.pending.length) {
      void this.open();
    }
  }

  private async open(saved?: MemoryLink): Promise<void> {
    if (!this.dialog.open) this.dialog.showModal();
    if (!this.snapshot) this.details.textContent = "正在读取记忆…";
    this.notice.textContent = "";
    const generation = ++this.loadGeneration;
    try {
      const snapshot = await invoke<MemorySnapshot>("assistant_memory_snapshot");
      if (generation === this.loadGeneration) this.acceptSnapshot(snapshot, saved);
    } catch (error) {
      if (generation !== this.loadGeneration) return;
      this.notice.textContent = `读取记忆失败。${String(error)}`;
      if (!this.snapshot) this.details.textContent = "";
    }
  }

  private acceptSnapshot(snapshot: MemorySnapshot, saved?: MemoryLink): void {
    if (this.snapshot && snapshot.revision < this.snapshot.revision) return;
    const target = saved && resolveMemoryLink(snapshot, saved);
    this.focus = reconcileMemoryFocus(snapshot, this.focus, this.snapshot, target?.topicId);
    this.snapshot = snapshot;
    this.scopePicker.replaceChildren(...snapshot.scopes.map(scope => option(memoryScopeKey(scope), scopeName(scope))));
    this.scopePicker.value = this.focus.scope;
    this.renderTopics();
    this.renderDetails();
    this.renderPending();
    this.undo.hidden = !snapshot.canUndo;
    this.updateOrganizationControls();

    if (target) {
      const card = this.details.querySelector<HTMLElement>(
        `[data-memory-candidate="${target.candidateId}"]`,
      );
      card?.focus();
      card?.scrollIntoView({ block: "nearest" });
    }
  }

  private updateOrganizationControls(): void {
    const previewing = this.organization !== null;
    const busy = this.organizationRunning || previewing || this.organizationApplying;
    const disabled = busy || this.mutationRunning;
    const hasAvailable = this.snapshot && scopedMemoryTopics(this.snapshot, this.focus.scope)
      .some(topic => topic.candidates.some(candidate => candidate.available));
    this.organize.disabled = disabled || !hasAvailable;
    this.undo.disabled = disabled;
    this.undoOrganization.hidden = !this.snapshot?.canUndoOrganization || previewing;
    this.undoOrganization.disabled = disabled;
    this.body.hidden = previewing;
    this.body.inert = busy;
    this.pendingPanel.inert = busy;
    this.organizationPanel.hidden = !previewing;
  }

  private async startOrganization(): Promise<void> {
    if (this.organize.disabled) return;
    const scope = this.snapshot?.scopes.find(item => memoryScopeKey(item) === this.focus.scope);
    if (!scope) return;
    const generation = ++this.organizationGeneration;
    this.organizationRunning = true;
    this.updateOrganizationControls();
    this.notice.textContent = `正在整理「${scopeName(scope)}」…`;
    try {
      const preview = await invoke<MemoryOrganizationPreview>("assistant_memory_organize", {
        projectId: scope.kind === "project" ? scope.id : null,
      });
      if (generation !== this.organizationGeneration || !this.dialog.open) {
        void this.releaseOrganization(preview.id);
        return;
      }
      if (!preview.before.length && !preview.after.length) {
        this.notice.textContent = "当前作用域暂无需要整理的词条。";
        return;
      }
      this.organization = preview;
      this.renderOrganization(scopeName(scope), preview);
      this.notice.textContent = "";
    } catch (error) {
      if (generation === this.organizationGeneration && this.dialog.open) {
        this.notice.textContent = `未能生成整理预览。${String(error)}`;
      }
    } finally {
      if (generation === this.organizationGeneration) {
        this.organizationRunning = false;
        this.updateOrganizationControls();
        if (this.organization) this.organizationPanel.querySelector<HTMLElement>("h3")?.focus();
      }
    }
  }

  private renderOrganization(scope: string, preview: MemoryOrganizationPreview): void {
    const heading = element("h3", "", `整理预览 · ${scope}`);
    heading.tabIndex = -1;
    const comparison = element("div", "assistant-memory-comparison");
    comparison.append(
      organizationColumn("整理前", preview.before),
      organizationColumn("整理后", preview.after, preview),
    );
    const actions = element("div", "assistant-memory-actions");
    const cancel = button("取消");
    const apply = button("应用整理");
    apply.classList.add("assistant-primary");
    cancel.addEventListener("click", () => {
      this.discardOrganization();
      this.notice.textContent = "已取消整理。";
      this.organize.focus();
    });
    apply.addEventListener("click", () => {
      cancel.disabled = true;
      apply.disabled = true;
      void this.applyOrganization(preview.id);
    });
    actions.append(cancel, apply);
    this.organizationPanel.replaceChildren(heading, comparison, actions);
  }

  private discardOrganization(): void {
    this.organizationGeneration++;
    this.organizationRunning = false;
    if (this.organization) void this.releaseOrganization(this.organization.id);
    this.organization = null;
    this.organizationPanel.replaceChildren();
    this.updateOrganizationControls();
  }

  private async releaseOrganization(id: string): Promise<void> {
    try {
      await invoke("assistant_memory_finish_organization", { id, apply: false });
    } catch {
      // Closing the preview keeps the stored memory intact even if the window is unavailable.
    }
  }

  private async applyOrganization(id: string): Promise<void> {
    if (this.organizationApplying) return;
    this.organizationApplying = true;
    this.notice.textContent = "正在应用整理…";
    try {
      this.acceptSnapshot(await invoke<MemorySnapshot>("assistant_memory_finish_organization", { id, apply: true }));
      this.notice.textContent = "已应用整理。";
    } catch (error) {
      this.notice.textContent = `未能应用整理。${String(error)}`;
      try {
        this.acceptSnapshot(await invoke<MemorySnapshot>("assistant_memory_snapshot"));
      } catch {
        // Preserve the error when a fresh snapshot is unavailable.
      }
    } finally {
      this.organizationApplying = false;
      this.discardOrganization();
      (this.undoOrganization.hidden ? this.organize : this.undoOrganization).focus();
    }
  }

  private renderTopics(): void {
    const topics = this.snapshot ? scopedMemoryTopics(this.snapshot, this.focus.scope) : [];
    this.topics.replaceChildren();
    for (const topic of topics) {
      const select = button(topicLabel(topic));
      select.classList.add("assistant-memory-topic");
      if (topic.id === this.focus.topicId) select.setAttribute("aria-current", "true");
      select.addEventListener("click", () => {
        this.focus.topicId = topic.id;
        this.topics.querySelector('[aria-current="true"]')?.removeAttribute("aria-current");
        select.setAttribute("aria-current", "true");
        this.renderDetails();
      });
      this.topics.append(select);
    }
    if (!topics.length) this.topics.append(element("p", "assistant-hint", "暂无记忆。"));
  }

  private renderDetails(): void {
    const topic = this.snapshot?.topics.find(item => item.id === this.focus.topicId);
    this.details.replaceChildren();
    if (!topic) {
      this.details.append(element("p", "assistant-hint", "保存的词条会显示在这里。"));
      return;
    }
    this.details.append(element("p", "assistant-hint", scopeName(topic.scope)),
      element("h3", "", topicLabel(topic)));
    if (!topic.candidates.length) {
      this.details.append(element("p", "assistant-hint", "暂无可编辑的词条。"));
    }
    for (const candidate of topic.candidates) this.details.append(this.candidate(topic, candidate));
    if (topic.revoked.length) {
      const history = element("details", "assistant-memory-history");
      history.append(element("summary", "", `已撤销 · ${topic.revoked.length}`));
      for (const candidate of topic.revoked) {
        history.append(element("p", "", candidate.text), element("p", "assistant-hint", meta(candidate)));
      }
      this.details.append(history);
    }
  }

  private candidate(topic: MemoryTopic, candidate: MemoryCandidate): HTMLElement {
    const article = element("article", "assistant-memory-candidate");
    article.dataset.memoryCandidate = String(candidate.id);
    article.tabIndex = -1;
    const display = candidate.available
      ? candidate.confidence === 0 ? "<1%" : `${candidate.confidence}%`
      : "0% · 已停用";
    const confidence = element("p", "assistant-memory-score", `置信度 ${display}`);
    const meter = document.createElement("meter");
    meter.max = 100;
    meter.value = candidate.confidence;
    meter.setAttribute("aria-label", "置信度");
    article.append(element("h4", "", candidate.text), confidence, meter, element("p", "assistant-hint", meta(candidate)));
    const editor = element("div", "assistant-memory-editor");
    const actions = element("div", "assistant-memory-actions");
    const edit = button("编辑");
    edit.addEventListener("click", () => {
      const text = document.createElement("textarea");
      text.rows = 3;
      text.required = true;
      text.value = candidate.text;
      this.configureEditor(editor, edit, "保存并替换", () => {
        const content = text.value.trim();
        if (!content) {
          text.setCustomValidity("请输入记忆内容。");
          text.reportValidity();
          return;
        }
        void this.mutate({ type: "replace", id: candidate.id, text: content }, "已替换记忆。");
      }, field("记忆内容", text), text);
      text.addEventListener("input", () => text.setCustomValidity(""));
    });
    const noOtherAvailable = topic.candidates.every(item => candidate.id === item.id || !item.available);
    const score = button(noOtherAvailable ? candidate.available ? "停用" : "启用" : "调整置信度");
    score.addEventListener("click", () => {
      if (noOtherAvailable) {
        void this.mutate({ type: "confidence", id: candidate.id, value: candidate.available ? 0 : 100 },
          candidate.available ? "已停用词条。" : "已启用词条。");
        return;
      }
      const input = document.createElement("input");
      input.type = "number";
      input.required = true;
      input.min = "0";
      input.max = "100";
      input.step = "1";
      input.value = String(candidate.confidence);
      this.configureEditor(editor, score, "保存置信度", () => {
        void this.mutate({ type: "confidence", id: candidate.id, value: input.valueAsNumber },
          "已调整置信度。");
      }, field("置信度（%）", input), input);
    });
    const move = button("移动作用域");
    move.addEventListener("click", () => {
      const currentScope = memoryScopeKey(topic.scope);
      const scopes = (this.snapshot?.scopes ?? []).filter(scope => memoryScopeKey(scope) !== currentScope);
      const picker = scopeEditor(scopes, "", true);
      const replace = document.createElement("input");
      replace.type = "checkbox";
      const controls = element("div", "assistant-memory-scope-editor");
      controls.append(picker.root, field("同时替换目标主题的其他候选", replace));
      this.configureEditor(editor, move, "移动词条", () => {
        const scope = picker.read();
        if (scope) void this.mutate(
          { type: replace.checked ? "moveReplace" : "move", id: candidate.id, scope },
          replace.checked ? "已移动并替换目标主题的候选。" : "已移动词条。",
        );
      }, controls, picker.select);
    });
    const remove = button("删除");
    remove.classList.add("assistant-memory-danger");
    remove.addEventListener("click", () => void this.mutate({ type: "delete", id: candidate.id }, "已删除词条。"));
    actions.append(edit, score, move, remove);
    article.append(actions, editor);
    return article;
  }

  private configureEditor(
    container: HTMLElement,
    trigger: HTMLElement,
    label: string,
    save: () => void,
    controls: HTMLElement,
    focus: HTMLElement,
  ): void {
    const form = document.createElement("form");
    const actions = element("div", "assistant-memory-actions");
    const cancel = button("取消");
    cancel.addEventListener("click", () => {
      form.remove();
      trigger.focus();
    });
    const submit = button(label);
    submit.type = "submit";
    submit.classList.add("assistant-primary");
    form.addEventListener("submit", event => {
      event.preventDefault();
      save();
    });
    actions.append(cancel, submit);
    form.append(controls, actions);
    container.replaceChildren(form);
    focus.focus();
  }

  private async mutate(action: MemoryAction, success: string): Promise<void> {
    if (!this.snapshot || this.mutationRunning || this.organization || this.organizationRunning) return;
    this.mutationRunning = true;
    this.updateOrganizationControls();
    const revision = this.snapshot.revision;
    this.notice.textContent = "正在保存…";
    try {
      const snapshot = await invoke<MemorySnapshot>("assistant_memory_mutate", { action, expectedRevision: revision });
      let follow: MemoryLink | undefined;
      if (action.type === "move" || action.type === "moveReplace") {
        const moved = snapshot.topics.find(topic => topic.candidates.some(candidate => candidate.id === action.id));
        if (moved) follow = { topicId: moved.id, candidateId: action.id };
      }
      this.acceptSnapshot(snapshot, follow);
      this.notice.textContent = success;
      this.focusAfterMutation(action);
    } catch (error) {
      this.notice.textContent = `未能更新记忆。${String(error)}`;
      try {
        const latest = await invoke<MemorySnapshot>("assistant_memory_snapshot");
        if (latest.revision > revision || action.type === "undoOrganization") {
          this.acceptSnapshot(latest);
        }
      } catch {
        // Keep the visible failure so the user can retry when storage is available.
      }
    } finally {
      this.mutationRunning = false;
      this.updateOrganizationControls();
    }
  }

  private focusAfterMutation(action: MemoryAction): void {
    if (action.type === "delete" && !this.undo.hidden) {
      this.undo.focus();
      return;
    }
    const candidate = "id" in action && this.details.querySelector<HTMLElement>(
      `[data-memory-candidate="${action.id}"]`,
    );
    if (candidate) {
      candidate.focus();
      return;
    }
    const selectedTopic = this.topics.querySelector<HTMLElement>('[aria-current="true"]');
    (selectedTopic ?? this.scopePicker).focus();
  }

  private updateSelection(): void {
    const selection = window.getSelection();
    if (!selection || selection.isCollapsed || selection.rangeCount !== 1) {
      if (document.activeElement !== this.selectionButton) this.selection = null;
      this.updateSelectionButton();
      return;
    }
    const chat = this.getChat();
    this.selection = chat && chatSelection(this.messages, chat, selection.getRangeAt(0));
    this.updateSelectionButton();
  }

  private updateSelectionButton(): void {
    const summary = this.summary;
    this.selectionButton.hidden = !this.selection && !summary;
    this.selectionButton.disabled = Boolean(summary?.canceling);
    this.selectionButton.textContent = summary ? summary.canceling ? "正在取消…" : "取消总结" : "总结并记住";
  }

  private async summarize(): Promise<void> {
    if (!this.selection || this.summary) return;
    const selection = this.selection;
    if (this.getChat()?.scopeId !== selection.scopeId) {
      this.resetChat();
      return;
    }
    const work: SummaryWork = { selection, canceling: false, failure: null };
    this.summary = work;
    this.manualSaved = [];
    this.updateSelectionButton();
    this.showManualFeedback("正在总结所选内容…");
    try {
      const result = await invoke<MemorySaveResult>("assistant_memory_summarize", { ...selection });
      if (this.summary !== work) return;
      this.summary = null;
      this.updateSelectionButton();
      this.collectPending(result.pending);
      this.collectSaved(result.saved);
      this.showManualFeedback(result.saved.length || this.pending.length ? undefined : "未提取到可保存的记忆。");
      if (this.pending.length) void this.open();
    } catch (error) {
      if (this.summary !== work) return;
      work.failure = String(error);
      if (work.canceling) return;
      this.summary = null;
      this.updateSelectionButton();
      this.showManualFeedback(`总结并记住失败。${work.failure}`);
    }
  }

  private async cancelSummary(work: SummaryWork): Promise<void> {
    if (work.canceling) return;
    work.canceling = true;
    this.updateSelectionButton();
    try {
      const { scopeId, messageIndex, start, end } = work.selection;
      const cancelled = await invoke<boolean>("assistant_memory_cancel_summarize", { scopeId, messageIndex, start, end });
      if (this.summary !== work) return;
      if (!cancelled) {
        work.canceling = false;
        if (work.failure !== null) {
          this.summary = null;
          this.showManualFeedback(`总结并记住失败。${work.failure}`);
        }
        this.updateSelectionButton();
        return;
      }
      this.summary = null;
      this.updateSelectionButton();
      this.showManualFeedback("已取消总结。");
    } catch (error) {
      if (this.summary !== work) return;
      work.canceling = false;
      if (work.failure !== null) this.summary = null;
      this.updateSelectionButton();
      this.showManualFeedback(`未能取消总结。${String(error)}`);
    }
  }

  private renderPending(): void {
    const pending = this.pending[0];
    this.pendingPanel.replaceChildren();
    this.pendingPanel.hidden = !pending || !this.snapshot;
    if (!pending || !this.snapshot) return;
    const picker = scopeEditor(this.snapshot.scopes, "", false);
    const form = document.createElement("form");
    const controls = element("div", "assistant-memory-actions");
    const skip = button("跳过");
    skip.addEventListener("click", () => void this.resolve(pending.id, null));
    const save = button("保存词条");
    save.type = "submit";
    save.classList.add("assistant-primary");
    form.addEventListener("submit", event => {
      event.preventDefault();
      const scope = picker.read();
      if (scope) void this.resolve(pending.id, scope);
    });
    controls.append(skip, save);
    form.append(picker.root, controls);
    this.pendingPanel.append(
      element("h3", "", `选择项目作用域 · ${this.pending.length} 条待处理`),
      element("p", "assistant-hint", pending.topic),
      element("p", "", pending.text),
      form,
    );
  }

  private async resolve(id: number, scope: MemoryScopeTarget | null): Promise<void> {
    if (this.mutationRunning) return;
    this.mutationRunning = true;
    const generation = this.workGeneration;
    this.notice.textContent = scope ? "正在保存…" : "正在跳过词条…";
    try {
      const result = await invoke<MemorySaveResult>("assistant_memory_resolve", { id, scope });
      if (generation !== this.workGeneration) return;
      this.pending = this.pending.filter(entry => entry.id !== id);
      this.collectPending(result.pending);
      this.collectSaved(result.saved);
      this.renderPending();
      this.showManualFeedback();
      if (result.saved.length && this.dialog.open) {
        await this.open(result.saved[0]);
        this.notice.textContent = "已记住。";
      } else if (!result.saved.length) {
        this.notice.textContent = scope ? "未保存词条。" : "已跳过词条。";
      }
    } catch (error) {
      if (generation === this.workGeneration) this.notice.textContent = `未能处理词条。${String(error)}`;
    } finally {
      this.mutationRunning = false;
    }
  }

  private collectPending(pending: MemoryDecision[]): void {
    for (const decision of pending) {
      if (!this.pending.some(entry => entry.id === decision.id)) this.pending.push(decision);
    }
  }

  private collectSaved(saved: SavedMemory[]): void {
    for (const entry of saved) {
      if (!this.manualSaved.some(memory => memory.candidateId === entry.candidateId)) this.manualSaved.push(entry);
    }
  }

  private showManualFeedback(message?: string): void {
    this.manualFeedback.replaceChildren();
    if (message) this.manualFeedback.append(element("p", "assistant-hint", message));
    this.appendSaved(this.manualFeedback, this.manualSaved);
    if (this.pending.length) {
      const pending = button(`选择作用域 · ${this.pending.length} 条待处理`);
      pending.addEventListener("click", () => void this.open());
      this.manualFeedback.append(pending);
    }
    this.manualFeedback.hidden = !this.manualFeedback.childElementCount;
  }

  private appendSaved(root: HTMLElement, saved: SavedMemory[]): void {
    if (!saved.length) return;
    const row = element("div", "assistant-memory-saved");
    row.append(element("span", "assistant-memory-saved-label", "已记住"));
    for (const memory of saved) {
      const detail = button(memory.text);
      detail.addEventListener("click", () => void this.open(memory));
      row.append(detail);
    }
    root.append(row);
  }
}

function organizationOrigins(preview: MemoryOrganizationPreview): Map<number, { topic: string; text: string }> {
  return new Map(preview.before.flatMap(topic => topic.candidates.map(candidate => [
    candidate.id, { topic: topicLabel(topic), text: candidate.text },
  ])));
}

function organizationColumn(label: string, topics: MemoryTopic[], preview?: MemoryOrganizationPreview): HTMLElement {
  const origins = preview && organizationOrigins(preview);
  const column = element("section", "assistant-memory-comparison-column");
  column.append(element("h4", "", label));
  for (const topic of topics) {
    const entry = element("article", "assistant-memory-comparison-topic");
    entry.append(element("h5", "", topicLabel(topic)));
    const list = element("ul", "");
    for (const candidate of topic.candidates) {
      const status = candidate.available ? `${candidate.confidence}%` : "已停用";
      const line = element("li", "");
      const result = element("div", "assistant-memory-comparison-candidate");
      result.append(element("span", "", candidate.text), element("span", "assistant-hint", status));
      line.append(result);
      const sourceIds = preview?.sources[candidate.id] ?? [];
      for (const id of sourceIds) {
        const source = origins?.get(id);
        if (source && (sourceIds.length > 1 || source.topic !== topicLabel(topic) || source.text !== candidate.text)) {
          line.append(element("p", "assistant-hint", `来自「${source.topic}」 · ${source.text}`));
        }
      }
      list.append(line);
    }
    entry.append(list);
    if (topic.revoked.length) {
      entry.append(element("p", "assistant-hint", `已撤销 ${topic.revoked.length} 条`));
    }
    column.append(entry);
  }
  return column;
}

function chatSelection(messages: HTMLElement, chat: MemoryChat, range: Range): ChatSelection | null {
  const startBody = messageBody(range.startContainer);
  const endBody = messageBody(range.endContainer);
  if (!startBody || startBody !== endBody || startBody.parentElement?.parentElement !== messages) return null;
  const messageIndex = Array.from(messages.children).indexOf(startBody.parentElement);
  const message = chat.messages[messageIndex];
  if (!message || (message.role === "assistant" && !message.completed)) return null;
  if (message.replyId !== undefined) {
    if (!displaysReply(startBody, message.text)) return null;
    const selection = markdownSelection(startBody, range);
    if (!selection) return null;
    const { start, end, text } = selection;
    return { scopeId: chat.scopeId, messageIndex, start, end, rendered: { replyId: message.replyId, text } };
  }
  if (startBody.textContent !== message.text) return null;
  const prefix = document.createRange();
  prefix.selectNodeContents(startBody);
  prefix.setEnd(range.startContainer, range.startOffset);
  const start = prefix.toString().length;
  const offsets = validMemorySelection(message.text, start, start + range.toString().length);
  return offsets ? { scopeId: chat.scopeId, messageIndex, ...offsets } : null;
}

function messageBody(node: Node): HTMLElement | null {
  return (node instanceof Element ? node : node.parentElement)?.closest<HTMLElement>(".assistant-message-text") ?? null;
}

function scopeEditor(scopes: MemoryScope[], initial: string, allowGlobal: boolean) {
  const root = element("div", "assistant-memory-scope-editor");
  const select = document.createElement("select");
  select.required = true;
  select.append(option("", "请选择作用域"));
  for (const scope of scopes) {
    if (scope.kind === "project" || allowGlobal) select.append(option(memoryScopeKey(scope), scopeName(scope)));
  }
  select.append(option("newProject", "新建项目作用域"));
  select.value = initial;
  const name = document.createElement("input");
  const path = document.createElement("input");
  path.placeholder = "/path/to/project";
  const project = element("div", "assistant-memory-project-fields");
  project.append(field("项目名称", name), field("项目路径（可选）", path));
  const update = () => {
    const creating = select.value === "newProject";
    project.hidden = !creating;
    name.required = creating;
  };
  select.addEventListener("change", update);
  name.addEventListener("input", () => name.setCustomValidity(""));
  update();
  root.append(field("作用域", select), project);
  return {
    root,
    select,
    read(): MemoryScopeTarget | null {
      if (select.value === "global") return { kind: "global" };
      if (select.value === "newProject") {
        const label = name.value.trim();
        if (!label) {
          name.setCustomValidity("请输入项目名称。");
          name.reportValidity();
          return null;
        }
        return { kind: "newProject", name: label, path: path.value.trim() || null };
      }
      const match = scopes.find(scope => memoryScopeKey(scope) === select.value);
      return match?.kind === "project" ? { kind: "project", id: match.id } : null;
    },
  };
}

function scopeName(scope: MemoryScope): string {
  if (scope.kind === "global") return "全局";
  return scope.path ? `项目 · ${scope.name} · ${scope.path}` : `项目 · ${scope.name}`;
}

function topicLabel(topic: MemoryTopic): string {
  return topic.condition ? `${topic.title} · ${topic.condition}` : topic.title;
}

function meta(candidate: MemoryCandidate): string {
  return `${SOURCES[candidate.source]} · 更新于 ${DATE_FORMAT.format(candidate.updatedAt)}`;
}

function field(label: string, control: HTMLElement): HTMLLabelElement {
  const container = element("label", "assistant-memory-field");
  container.append(element("span", "", label), control);
  return container;
}

function option(value: string, label: string): HTMLOptionElement {
  const node = element("option", "", label);
  node.value = value;
  return node;
}

function button(label: string): HTMLButtonElement {
  const control = element("button", "ghost-button", label);
  control.type = "button";
  return control;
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
