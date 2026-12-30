import { listen } from "@tauri-apps/api/event";
import {
  DOCUMENT_COLLECTION_CHANGED,
  chooseDocumentCollectionDirectory,
  downloadDocumentCollectionModel,
  getDocumentCollectionStatus,
  removeDocumentCollectionDirectory,
  retryDocumentCollectionSemanticIndex,
  setDocumentCollectionDefault,
  setDocumentCollectionRetrievalMode,
  updateDocumentCollectionModel,
  type DocumentCollectionRetrievalMode,
  type DocumentCollectionStatus,
} from "../../documentCollectionClient";
import { element } from "../dom";

function downloadPercent(progress: { downloadedBytes: number; totalBytes: number }): number {
  return Math.floor((100 * progress.downloadedBytes) / progress.totalBytes);
}

export class DocumentCollectionPanel {
  private status: DocumentCollectionStatus | null = null;
  private busy = false;
  private changeError: string | null = null;
  private statusError: string | null = null;
  private refreshRequest = 0;

  private readonly directory = element("p", "settings-document-directory");
  private readonly choose = element("button", "ghost-button", "选择目录");
  private readonly remove = element("button", "ghost-button", "移除目录");
  private readonly defaultEnabled = element("input", "");
  private readonly progress = element("p", "assistant-setting-feedback settings-document-progress");
  private readonly issues = element("details", "settings-document-issues");
  private readonly issueSummary = element("summary", "");
  private readonly issueList = element("ul", "");
  private readonly model = element("div", "settings-document-model");
  private readonly retrievalMode = element("select", "settings-tool-permission");
  private readonly vectorOption = new Option("仅向量", "vector");
  private readonly retrievalStatus = element("p", "assistant-setting-feedback");
  private readonly modelStatus = element("p", "assistant-setting-feedback");
  private readonly updateStatus = element("p", "assistant-setting-feedback");
  private readonly updateModel = element("button", "ghost-button", "更新模型");
  private readonly retryIndex = element("button", "ghost-button", "重试建立索引");
  private readonly downloadModel = element("button", "ghost-button", "下载模型");
  readonly element = element("section", "settings-assistant-form assistant-setting-columns");

  constructor() {
    const title = element("h3", "assistant-setting-title", "资料集");
    this.choose.type = "button";
    this.remove.type = "button";
    const actions = element("div", "assistant-setting-actions");
    actions.append(this.choose, this.remove);
    this.defaultEnabled.type = "checkbox";
    this.defaultEnabled.className = "assistant-toggle";
    this.defaultEnabled.setAttribute("role", "switch");
    const defaultLabel = element("label", "settings-document-default");
    defaultLabel.append("新对话默认启用", this.defaultEnabled);
    const description = element("p", "assistant-setting-note",
      "Deskmon 在本机读取所选目录及其子目录。对话启用资料集后，每轮会先在本机检索。命中的原文片段可能随消息交给当前配置的模型服务。");
    const usage = element("details", "assistant-setting-note settings-document-usage");
    usage.append(element("summary", "", "资料集如何使用"), description);
    this.progress.setAttribute("role", "status");
    this.issues.append(this.issueSummary, this.issueList);
    this.downloadModel.type = "button";
    this.updateModel.type = "button";
    this.retryIndex.type = "button";
    this.retrievalMode.append(new Option("混合检索", "hybrid"), new Option("仅 BM25", "bm25"), this.vectorOption);
    const retrievalLabel = element("label", "settings-document-default");
    retrievalLabel.append("检索方式", this.retrievalMode);
    this.retrievalStatus.setAttribute("role", "status");
    this.modelStatus.setAttribute("role", "status");
    this.updateStatus.setAttribute("role", "status");
    const modelActions = element("div", "assistant-setting-actions settings-document-model-actions");
    modelActions.append(this.downloadModel, this.updateModel, this.retryIndex);
    const retrievalRow = element("div", "settings-document-retrieval");
    retrievalRow.append(retrievalLabel, this.modelStatus);
    this.model.append(retrievalRow, this.retrievalStatus, this.updateStatus, modelActions);
    const directoryRow = element("div", "assistant-setting-line settings-document-row");
    const directoryInfo = element("div", "settings-document-info");
    directoryInfo.append(this.directory, this.progress);
    directoryRow.append(directoryInfo, actions);
    const content = element("div", "assistant-setting-content");
    content.append(directoryRow, defaultLabel, this.model, this.issues, usage);
    this.element.append(title, content);
    this.choose.addEventListener("click", () => void this.change(chooseDocumentCollectionDirectory));
    this.remove.addEventListener("click", () => void this.change(removeDocumentCollectionDirectory));
    this.downloadModel.addEventListener("click", () => void this.change(downloadDocumentCollectionModel));
    this.updateModel.addEventListener("click", () => void this.change(updateDocumentCollectionModel));
    this.retryIndex.addEventListener("click", () => void this.change(retryDocumentCollectionSemanticIndex));
    this.retrievalMode.addEventListener("change", () => {
      const mode = this.retrievalMode.value as DocumentCollectionRetrievalMode;
      void this.change(() => setDocumentCollectionRetrievalMode(mode));
    });
    this.defaultEnabled.addEventListener("change", () => {
      const enabled = this.defaultEnabled.checked;
      void this.change(() => setDocumentCollectionDefault(enabled));
    });
    this.render();
  }

  async start(): Promise<void> {
    await listen(DOCUMENT_COLLECTION_CHANGED, () => void this.refresh()).catch(() => {});
    void this.refresh();
    window.addEventListener("focus", () => void this.refresh());
  }

  private async refresh(): Promise<void> {
    const request = ++this.refreshRequest;
    try {
      const status = await getDocumentCollectionStatus();
      if (request !== this.refreshRequest) return;
      if (this.status && status.revision < this.status.revision) return;
      this.status = status;
      this.statusError = null;
      const { issues, unreadableDirectories } = status.files;
      this.issues.hidden = !issues.length && !unreadableDirectories.length;
      const partialCount = issues.filter(issue => issue.kind === "partial").length;
      const failureCount = issues.length - partialCount;
      const result = [];
      if (partialCount) result.push(`${partialCount} 项部分可读`);
      if (failureCount) result.push(`${failureCount} 项读取失败`);
      if (unreadableDirectories.length) result.push(`${unreadableDirectories.length} 处目录无法读取`);
      this.issueSummary.textContent = result.join("，");
      const items = document.createDocumentFragment();
      for (const issue of issues) {
        const label = issue.kind === "partial" ? "部分可读" : "读取失败";
        items.append(element("li", "", `${issue.relativePath} · ${label} · ${issue.reason}`));
      }
      for (const directory of unreadableDirectories) {
        items.append(element("li", "", `${directory.relativePath} · 无法读取目录 · ${directory.reason}`));
      }
      this.issueList.replaceChildren(items);
    } catch (error) {
      if (request !== this.refreshRequest) return;
      this.statusError = String(error);
    }
    this.render();
  }

  private async change(command: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.changeError = null;
    this.render();
    try {
      await command();
      await this.refresh();
    } catch (error) {
      this.changeError = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private render(): void {
    const status = this.status;
    this.directory.textContent = status?.directory ?? "尚未选择目录";
    this.choose.textContent = status?.directory ? "更换目录" : "选择目录";
    this.choose.disabled = this.busy;
    this.remove.hidden = !status?.directory;
    this.remove.disabled = this.busy;
    if (status) this.defaultEnabled.checked = status.enabledByDefault;
    this.defaultEnabled.disabled = this.busy || !status;
    const error = this.changeError ?? this.statusError ?? status?.error;
    const message = error ?? (status?.updating ? "资料集更新中"
      : status?.usable ? `已收录 ${status.files.readableCount} 份资料` : "");
    this.progress.hidden = !message;
    this.progress.textContent = message;
    this.progress.classList.toggle("error", Boolean(error));
    if (!status) this.issues.hidden = true;
    this.renderModel();
  }

  private renderModel(): void {
    const status = this.status;
    const model = status?.semanticModel;
    const index = status?.semanticIndex;
    const vectorReady = status?.usable === true && model?.kind === "ready" && index?.kind === "ready";
    this.retrievalMode.value = status?.retrievalMode ?? "hybrid";
    this.retrievalMode.disabled = this.busy || !status;
    this.vectorOption.disabled = !vectorReady;
    this.retrievalStatus.hidden = status?.retrievalMode !== "vector" || vectorReady;
    this.retrievalStatus.textContent = this.retrievalStatus.hidden ? "" : "仅向量检索暂不可用，等待语义索引就绪。";
    this.retryIndex.hidden = model?.kind !== "ready" || index?.kind !== "failed";
    this.retryIndex.disabled = this.busy;
    this.model.hidden = !model;
    if (!model) {
      this.updateStatus.hidden = true;
      this.updateModel.hidden = true;
      return;
    }
    let message: string;
    let action = "";
    switch (model.kind) {
      case "checking":
        message = "正在检查本地模型";
        break;
      case "missing":
        message = `未安装本地模型（约 ${(model.totalBytes / 1_000_000).toFixed(1)} MB）`;
        action = "下载模型";
        break;
      case "downloading":
        message = `正在下载本地模型 ${downloadPercent(model)}%`;
        break;
      case "ready":
        if (index?.kind === "building") {
          message = `正在建立语义索引 ${index.completed}/${index.total}`;
        } else if (index?.kind === "ready") {
          message = "语义索引已就绪";
        } else if (index?.kind === "failed") {
          message = index.error;
        } else {
          message = status?.directory ? "正在准备语义索引" : "本地模型已就绪";
        }
        break;
      case "incompatible":
        message = model.error;
        action = "重新下载";
        break;
      case "failed":
        message = model.error;
        action = "重试下载";
        break;
    }
    this.modelStatus.textContent = model.kind === "ready"
      ? `${model.label} · ${message}`
      : message;
    this.modelStatus.classList.toggle("error", model.kind === "failed" || model.kind === "incompatible" || index?.kind === "failed");
    this.downloadModel.textContent = action;
    this.downloadModel.hidden = !action;
    this.downloadModel.disabled = this.busy;

    const update = model.kind === "ready" ? model.update : null;
    this.updateStatus.hidden = !update;
    this.updateStatus.classList.toggle("error", update?.kind === "failed");
    this.updateModel.hidden = update?.kind !== "available" && update?.kind !== "failed";
    this.updateModel.disabled = this.busy;
    this.updateModel.textContent = update?.kind === "failed" ? "重试更新" : "更新模型";
    switch (update?.kind) {
      case "available":
        this.updateStatus.textContent = `可更新至 ${update.label}`;
        break;
      case "downloading":
        this.updateStatus.textContent = `正在下载新版模型 ${downloadPercent(update)}% · ${update.label}`;
        break;
      case "waiting":
        this.updateStatus.textContent = status?.directory
          ? `等待当前资料索引就绪 · ${update.label}`
          : `选择资料集目录后将建立新版语义索引 · ${update.label}`;
        break;
      case "building":
        this.updateStatus.textContent = `正在建立新版语义索引 ${update.completed}/${update.total} · ${update.label}`;
        break;
      case "failed":
        this.updateStatus.textContent = `${update.label} 更新失败。${update.error}`;
        break;
    }
  }
}
