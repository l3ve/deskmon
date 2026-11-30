import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./assistant.css";

interface Message {
  role: "user" | "assistant";
  text: string;
}

interface PreviewItem {
  id: string;
  selectionKey: string;
  source: string;
  target: string;
  existingDirectory: boolean;
  skipReason: string | null;
}

interface Preview {
  id: string;
  items: PreviewItem[];
}

type BatchKind = "move" | "undo";

interface Batch {
  folder: string;
  kind: BatchKind;
  current: number;
  total: number;
}

type ReportStatus = "moved" | "restored" | "skipped" | "failed" | "unattempted";

interface Report {
  folder: string;
  kind: BatchKind;
  items: { source: string; target: string; status: ReportStatus; reason: string | null }[];
}

interface Snapshot {
  revision: number;
  scopeId: number;
  keyConfigured: boolean;
  folder: { name: string } | null;
  messages: Message[];
  pendingFolderPrompt: string | null;
  replyRunning: boolean;
  error: string | null;
  preview: Preview | null;
  batch: Batch | null;
  folderBusy: boolean;
  report: Report | null;
  undoFolder: string | null;
}

const reportStatus: Record<ReportStatus, string> = {
  moved: "已移动",
  restored: "已恢复",
  skipped: "跳过",
  failed: "失败",
  unattempted: "未执行",
};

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
  private readonly exclusions = new Set<string>();

  private readonly stream = element("div", "assistant-stream");
  private readonly error = element("p", "assistant-error");
  private readonly keyPrompt = element("section", "assistant-key-prompt");
  private readonly folderName = element("strong", "assistant-folder-name");
  private readonly folderHint = element("p", "assistant-hint");
  private readonly messages = element("section", "assistant-messages");
  private readonly emptyState = element("p", "assistant-empty", "输入消息开始对话，也可以选择一个文件夹进行整理。");
  private readonly pendingHint = element("p", "assistant-pending");
  private readonly replyStatus = element("p", "assistant-reply-status");
  private readonly input = element("textarea", "assistant-input");
  private readonly inputHint = element("small", "assistant-hint");
  private readonly send = action("发送", "assistant-primary");
  private readonly plan = action("思考方案", "assistant-plan");
  private readonly stopReply = action("停止回复");
  private readonly chooseFolder = action("选择文件夹");
  private readonly clearFolder = action("清除选择");
  private readonly reset = action("新建对话");
  private readonly openSettings = action("打开偏好设置");

  private readonly preview = element("section", "assistant-panel");
  private readonly previewItems = element("ul", "assistant-file-list");
  private readonly previewSummary = element("p", "assistant-hint");
  private readonly previewHint = element("p", "assistant-hint");
  private readonly confirm = action("确认移动", "assistant-primary");
  private renderedPreviewId: string | null = null;

  private readonly batch = element("section", "assistant-panel assistant-progress-panel");
  private readonly batchStatus = element("p", "assistant-hint");
  private readonly progress = element("progress", "assistant-progress");
  private readonly stopBatch = action("停止移动");

  private readonly report = element("details", "assistant-panel assistant-report");
  private readonly reportSummary = element("summary", "assistant-report-title");
  private readonly reportItems = element("ul", "assistant-file-list");
  private renderedReport = "";

  private readonly undo = element("section", "assistant-panel assistant-undo");
  private readonly undoLabel = element("p", "assistant-hint");
  private readonly undoButton = action("撤销这次整理");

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

    const folder = element("section", "assistant-folder");
    folder.setAttribute("aria-label", "整理目录");
    const folderInfo = element("div", "assistant-folder-info");
    folderInfo.append(element("span", "assistant-folder-label", "文件夹"), this.folderName);
    const folderActions = element("div", "assistant-actions");
    folderActions.append(this.chooseFolder, this.clearFolder);
    folder.append(folderInfo, folderActions);

    this.messages.setAttribute("aria-label", "对话记录");
    this.replyStatus.setAttribute("role", "status");
    this.pendingHint.setAttribute("role", "status");
    this.stream.setAttribute("role", "region");
    this.stream.setAttribute("aria-label", "对话与文件整理");
    this.stream.tabIndex = 0;
    this.stream.append(
      this.emptyState,
      this.messages,
      this.replyStatus,
      this.pendingHint,
      this.preview,
      this.report,
      this.undo,
    );
    this.buildWorkflow();
    const workspace = element("section", "assistant-workspace");
    workspace.append(this.keyPrompt, this.batch, this.stream);

    const composer = element("form", "assistant-composer");
    this.input.rows = 3;
    this.input.spellcheck = false;
    this.input.placeholder = "输入消息";
    this.input.setAttribute("aria-label", "消息");
    this.input.setAttribute("aria-describedby", "assistant-input-hint");
    this.send.type = "submit";

    const composerBar = element("div", "assistant-composer-bar");
    this.inputHint.id = "assistant-input-hint";
    const composerActions = element("div", "assistant-actions");
    composerActions.append(this.stopReply, this.plan, this.send);
    composerBar.append(this.inputHint, composerActions);
    composer.append(this.error, this.folderHint, this.input, composerBar);
    shell.append(header, folder, workspace, composer);
    root.append(shell);

    this.input.addEventListener("input", () => {
      this.draftVersion += 1;
      this.renderControls();
    });
    this.input.addEventListener("compositionstart", () => { this.composing = true; });
    this.input.addEventListener("compositionend", () => { this.composing = false; });
    this.input.addEventListener("keydown", (event) => {
      if (this.snapshot?.folder || event.key !== "Enter" || event.shiftKey || event.metaKey
        || event.ctrlKey || event.altKey || event.isComposing || event.keyCode === 229 || this.composing) return;
      event.preventDefault();
      void this.submit(false);
    });
    composer.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.submit(false);
    });
    this.plan.addEventListener("click", () => void this.submit(true));
    this.stopReply.addEventListener("click", () => void this.run("assistant_stop_reply"));
    this.chooseFolder.addEventListener("click", () => void this.run("assistant_pick_folder"));
    this.clearFolder.addEventListener("click", () => void this.run("assistant_clear_folder"));
    this.reset.addEventListener("click", () => void this.run("assistant_reset"));
    this.openSettings.addEventListener("click", () => void this.run("assistant_open_settings"));
    this.confirm.addEventListener("click", () => void this.confirmPreview());
    this.stopBatch.addEventListener("click", () => void this.run("assistant_stop_batch"));
    this.undoButton.addEventListener("click", () => void this.run("assistant_undo"));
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
    const folderAttached = !previous?.folder && snapshot.folder;
    const previousReport = this.renderedReport;
    this.snapshot = snapshot;
    if (scopeChanged) {
      this.exclusions.clear();
      this.input.value = snapshot.pendingFolderPrompt ?? "";
      this.draftVersion += 1;
    } else if (!this.input.value) {
      if (snapshot.pendingFolderPrompt && (folderAttached || snapshot.pendingFolderPrompt !== previous?.pendingFolderPrompt)) {
        this.input.value = snapshot.pendingFolderPrompt;
      } else if (folderAttached && previous?.pendingFolderPrompt) {
        this.input.value = previous.pendingFolderPrompt;
      }
    }

    const messagesChanged = snapshot.messages.length !== previous?.messages.length ||
      snapshot.messages.some((message, index) => message.text !== previous?.messages[index]?.text);
    this.render();
    if (scopeChanged) {
      this.stream.scrollTop = 0;
    } else if (atEnd || followingReply) {
      if (snapshot.preview && snapshot.preview.id !== previous?.preview?.id) {
        this.preview.scrollIntoView({ block: "nearest" });
      } else if (snapshot.report && this.renderedReport !== previousReport) {
        this.reportSummary.scrollIntoView({ block: "nearest" });
      } else if (messagesChanged) {
        this.replyStatus.scrollIntoView({ block: "nearest" });
      }
    }
  }

  private async submit(organize: boolean): Promise<void> {
    if ((organize ? this.plan : this.send).disabled || this.composing) return;
    const draft = this.input.value;
    const version = this.draftVersion;
    this.input.focus();
    if (await this.run("assistant_send", { text: draft.trim(), organize }) && this.draftVersion === version) {
      this.input.value = this.snapshot?.pendingFolderPrompt ?? "";
      this.renderControls();
    }
  }

  private async confirmPreview(): Promise<void> {
    const preview = this.snapshot?.preview;
    if (!preview || this.confirm.disabled) return;
    const selectedIds = preview.items
      .filter((item) => item.skipReason === null && !this.exclusions.has(item.selectionKey))
      .map((item) => item.id);
    await this.run("assistant_confirm", { previewId: preview.id, selectedIds });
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
    setText(this.folderName, snapshot?.folder?.name ?? "未选择");
    setText(this.folderHint, snapshot?.folderBusy
      ? "当前文件夹正在执行整理或撤销，结束后可生成方案。"
      : "生成方案时，文件名和扩展名会发送给 DeepSeek。");
    this.folderHint.hidden = !snapshot?.folder;
    this.keyPrompt.hidden = !snapshot || snapshot.keyConfigured;
    this.emptyState.hidden = Boolean(snapshot && (!snapshot.keyConfigured || snapshot.messages.length || snapshot.pendingFolderPrompt));
    setText(this.emptyState, snapshot
      ? "输入消息开始对话，也可以选择一个文件夹进行整理。"
      : "正在读取对话…");
    this.pendingHint.hidden = !(snapshot?.pendingFolderPrompt && snapshot.folder);
    setText(this.pendingHint, "已选择文件夹，点击「思考方案」继续。");
    setText(this.replyStatus, snapshot?.replyRunning ? "正在回复…" : "");
    this.replyStatus.classList.toggle("is-responding", Boolean(snapshot?.replyRunning));
    this.renderMessages(snapshot?.messages ?? []);
    this.renderPreview(snapshot?.preview ?? null);
    this.renderBatch(snapshot?.batch ?? null);
    this.renderReport(snapshot?.report ?? null);
    this.undo.hidden = !snapshot?.undoFolder;
    setText(this.undoLabel, snapshot?.undoFolder ? `最近移动文件的目录：${snapshot.undoFolder}` : "");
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
    const canSend = Boolean(snapshot?.keyConfigured) && !snapshot?.replyRunning && !busy && Boolean(this.input.value.trim());
    this.send.hidden = Boolean(snapshot?.folder);
    this.send.disabled = !canSend || this.send.hidden;
    this.plan.hidden = !snapshot?.folder;
    this.plan.disabled = !canSend || Boolean(snapshot?.folderBusy);
    setText(this.inputHint, snapshot?.folder ? "Enter 换行 · Tab 切换控件" : "Enter 发送 · Shift + Enter 换行");
    this.stopReply.hidden = !snapshot?.replyRunning;
    this.stopReply.disabled = busy;
    setText(this.chooseFolder, snapshot?.folder ? "更换文件夹" : "选择文件夹");
    this.chooseFolder.disabled = !snapshot || busy;
    this.clearFolder.hidden = !snapshot?.folder;
    this.clearFolder.disabled = busy;
    this.reset.disabled = !snapshot || busy;
    this.openSettings.disabled = busy;

    const preview = snapshot?.preview;
    const selected = preview?.items.filter((item) => item.skipReason === null && !this.exclusions.has(item.selectionKey)).length ?? 0;
    this.confirm.disabled = !selected || busy || Boolean(snapshot?.batch || snapshot?.folderBusy || snapshot?.replyRunning);
    if (preview) {
      setText(this.previewSummary, `已勾选 ${selected} 项，共 ${preview.items.length} 项`);
      const hint = snapshot?.batch
        ? "当前批次结束后，可确认此预览。"
        : snapshot?.replyRunning
          ? "回复结束后，可确认此预览。"
          : "取消勾选可跳过文件，也可以继续对话修改方案。";
      setText(this.previewHint, hint);
    }
    this.stopBatch.disabled = busy;
    this.undoButton.disabled = busy || Boolean(snapshot?.batch);
  }

  private buildWorkflow(): void {
    this.preview.setAttribute("aria-label", "整理预览");
    const previewHeader = element("header", "assistant-panel-header");
    const previewTitle = element("div", "");
    previewTitle.append(element("h2", "", "整理预览"), this.previewSummary);
    this.previewSummary.setAttribute("role", "status");
    previewHeader.append(previewTitle, this.confirm);
    this.preview.append(previewHeader, this.previewHint, this.previewItems);
    this.previewItems.setAttribute("role", "list");
    this.previewItems.setAttribute("aria-label", "待确认文件");
    this.previewItems.tabIndex = 0;

    this.batch.setAttribute("aria-label", "批次进度");
    this.batchStatus.setAttribute("role", "status");
    this.progress.setAttribute("aria-label", "批次进度");
    this.batch.append(this.batchStatus, this.progress, this.stopBatch);

    this.report.append(this.reportSummary, this.reportItems);
    this.reportItems.setAttribute("role", "list");
    this.reportItems.setAttribute("aria-label", "文件处理结果");
    this.reportItems.tabIndex = 0;
    this.undo.append(this.undoLabel, this.undoButton);
  }

  private renderPreview(preview: Preview | null): void {
    this.preview.hidden = !preview;
    const id = preview?.id ?? null;
    if (id === this.renderedPreviewId) return;
    this.renderedPreviewId = id;
    this.previewItems.replaceChildren(...(preview?.items.map((item) => {
      const row = element("li", "assistant-file");
      const checkbox = element("input", "assistant-file-checkbox");
      checkbox.type = "checkbox";
      checkbox.checked = item.skipReason === null && !this.exclusions.has(item.selectionKey);
      checkbox.disabled = item.skipReason !== null;
      checkbox.setAttribute("aria-label", `移动 ${item.source} 到 ${item.target}`);
      checkbox.addEventListener("change", () => {
        if (checkbox.checked) this.exclusions.delete(item.selectionKey);
        else this.exclusions.add(item.selectionKey);
        this.renderControls();
      });
      const content = element("div", "assistant-file-copy");
      content.append(fileLocations(item.source, item.target));
      if (item.skipReason) content.append(element("span", "assistant-file-note is-skipped", item.skipReason));
      else if (item.existingDirectory) content.append(element("span", "assistant-file-note", "复用已有目录"));
      row.append(checkbox, content);
      return row;
    }) ?? []));
    this.previewItems.scrollTop = 0;
  }

  private renderBatch(batch: Batch | null): void {
    this.batch.hidden = !batch;
    if (!batch) return;
    const action = batch.kind === "move" ? "正在移动文件" : "正在撤销整理";
    setText(this.batchStatus, `${action} · ${batch.folder} · ${batch.current} / ${batch.total}`);
    this.progress.max = Math.max(batch.total, 1);
    this.progress.value = batch.current;
    this.stopBatch.hidden = batch.kind !== "move";
  }

  private renderReport(report: Report | null): void {
    this.report.hidden = !report;
    if (!report) {
      this.renderedReport = "";
      return;
    }
    const signature = JSON.stringify(report);
    if (signature === this.renderedReport) return;
    this.renderedReport = signature;
    const label = report.kind === "move" ? "整理结果" : "撤销结果";
    const counts = new Map<ReportStatus, number>();
    for (const item of report.items) counts.set(item.status, (counts.get(item.status) ?? 0) + 1);
    const totals = Object.entries(reportStatus).flatMap(([status, name]) => {
      const count = counts.get(status as ReportStatus);
      return count ? [`${name} ${count} 项`] : [];
    });
    this.reportSummary.replaceChildren(
      element("strong", "", `${label} · ${report.folder}`),
      element("span", "assistant-hint", totals.join(" · ")),
    );
    this.reportItems.replaceChildren(...report.items.map((item) => {
      const row = element("li", "assistant-file assistant-report-file");
      const content = element("div", "assistant-file-copy");
      const note = item.reason ? `${reportStatus[item.status]} · ${item.reason}` : reportStatus[item.status];
      content.append(
        fileLocations(item.source, item.target),
        element("span", `assistant-file-note is-${item.status}`, note),
      );
      row.append(content);
      return row;
    }));
    this.report.open = true;
    this.reportItems.scrollTop = 0;
  }
}

function fileLocations(source: string, target: string): HTMLElement {
  const paths = element("div", "assistant-file-locations");
  const arrow = element("span", "assistant-file-arrow", "→");
  arrow.setAttribute("aria-hidden", "true");
  const origin = element("span", "assistant-file-path", source);
  origin.setAttribute("aria-label", `原位置：${source}`);
  const destination = element("span", "assistant-file-path", target || "原地");
  destination.setAttribute("aria-label", `目标位置：${target || "原地"}`);
  paths.append(origin, arrow, destination);
  return paths;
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
