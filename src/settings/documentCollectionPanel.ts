import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  DOCUMENT_COLLECTION_CHANGED,
  getDocumentCollectionStatus,
  type DocumentCollectionStatus,
} from "../assistant/document-collection";
import { element } from "./dom";

export class DocumentCollectionPanel {
  private status: DocumentCollectionStatus | null = null;
  private busy = false;
  private error: string | null = null;

  private readonly directory = element("p", "settings-document-directory");
  private readonly choose = element("button", "ghost-button", "选择目录");
  private readonly remove = element("button", "ghost-button", "移除目录");
  private readonly defaultEnabled = element("input", "");
  private readonly progress = element("p", "cli-tool-feedback");
  private readonly issues = element("details", "settings-document-issues");
  private readonly issueSummary = element("summary", "");
  private readonly issueList = element("ul", "");
  readonly element = element("section", "settings-assistant-form");

  constructor() {
    const title = element("h3", "field-label", "资料集");
    this.choose.type = "button";
    this.remove.type = "button";
    const actions = element("div", "screenshot-directory-actions");
    actions.append(this.choose, this.remove);
    this.defaultEnabled.type = "checkbox";
    const defaultLabel = element("label", "settings-document-default");
    defaultLabel.append(this.defaultEnabled, "新对话默认启用");
    const description = element("p", "cli-tool-description",
      "Deskmon 在本机读取所选目录及其子目录。对话启用资料集时，回答所需的原文片段会交给当前配置的模型服务。");
    this.progress.setAttribute("role", "status");
    this.issues.append(this.issueSummary, this.issueList);
    this.element.append(title, description, this.directory, actions, defaultLabel, this.progress, this.issues);
    this.choose.addEventListener("click", () => void this.change("document_collection_choose_directory"));
    this.remove.addEventListener("click", () => void this.change("document_collection_remove_directory"));
    this.defaultEnabled.addEventListener("change", () => {
      void this.change("document_collection_set_default", { enabled: this.defaultEnabled.checked });
    });
    this.render();
  }

  async start(): Promise<void> {
    await listen(DOCUMENT_COLLECTION_CHANGED, () => void this.refresh()).catch(() => {});
    void this.refresh();
    window.addEventListener("focus", () => void this.refresh());
  }

  private async refresh(): Promise<void> {
    try {
      const status = await getDocumentCollectionStatus();
      if (this.status && status.revision < this.status.revision) return;
      this.status = status;
      const issues = status.files.issues;
      this.issues.hidden = !issues.length;
      const partialCount = issues.filter(issue => issue.kind === "partial").length;
      const failureCount = issues.length - partialCount;
      const result = [];
      if (partialCount) result.push(`${partialCount} 项部分可读`);
      if (failureCount) result.push(`${failureCount} 项读取失败`);
      this.issueSummary.textContent = result.join("，");
      const items = document.createDocumentFragment();
      for (const issue of issues) {
        const label = issue.kind === "partial" ? "部分可读" : "读取失败";
        items.append(element("li", "", `${issue.relativePath} · ${label} · ${issue.reason}`));
      }
      this.issueList.replaceChildren(items);
    } catch (error) {
      this.error = String(error);
    }
    this.render();
  }

  private async change(command: string, args?: Record<string, unknown>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.error = null;
    this.render();
    try {
      await invoke(command, args);
      await this.refresh();
    } catch (error) {
      this.error = String(error);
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
    this.defaultEnabled.checked = status?.enabledByDefault ?? true;
    this.defaultEnabled.disabled = this.busy || !status;
    const error = this.error ?? status?.error;
    const message = error ?? (status?.updating ? "资料集更新中"
      : status?.usable ? `已收录 ${status.files.readableCount} 份资料` : "");
    this.progress.hidden = !message;
    this.progress.textContent = message;
    this.progress.classList.toggle("error", Boolean(error));
    if (!status) this.issues.hidden = true;
  }
}
