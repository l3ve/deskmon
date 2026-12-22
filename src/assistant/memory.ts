import { invoke } from "@tauri-apps/api/core";
import { action, element } from "./dom";
import { memoryTypes, type MemoryFeedback, type MemoryOrganizationOutcome, type MemorySections, type MemoryType } from "./memory-state";
import "./memory.css";

export const MEMORY_ORGANIZATION_EVENT = "deskmon-assistant-memory-organization";

class MemoryEditor {
  readonly root = element("section", "assistant-memory-section");
  private readonly edit = action("编辑");
  private readonly preview = element("p", "assistant-memory-text");
  private readonly form = element("form", "assistant-memory-editor");
  private readonly input = element("textarea", "assistant-memory-input");
  private readonly status = element("p", "assistant-memory-notice");
  private readonly save = action("保存");
  private readonly cancel = action("取消");
  private text = "";
  private expectedText = "";
  private saving = false;

  constructor(
    readonly memoryType: MemoryType,
    private readonly accept: (snapshot: MemorySections) => void,
    private readonly refresh: () => void,
    private readonly onEditChanged: () => void,
  ) {
    const heading = element("h3", "", memoryType);
    const header = element("div", "assistant-memory-section-header");
    this.edit.setAttribute("aria-label", `编辑${memoryType}`);
    this.edit.disabled = true;
    header.append(heading, this.edit);

    this.preview.textContent = "正在读取记忆…";
    this.input.setAttribute("aria-label", `${memoryType}正文`);
    this.input.rows = 7;
    this.save.type = "submit";
    const actions = element("div", "assistant-memory-actions");
    actions.append(this.cancel, this.save);
    this.form.hidden = true;
    this.form.append(this.input, actions);
    this.status.setAttribute("role", "status");
    this.root.append(header, this.preview, this.form, this.status);

    this.edit.addEventListener("click", () => this.start());
    this.cancel.addEventListener("click", () => this.finish());
    this.input.addEventListener("input", () => this.updateControls());
    this.form.addEventListener("submit", event => {
      event.preventDefault();
      void this.submit();
    });
  }

  show(text: string): void {
    this.text = text;
    this.preview.textContent = text || "暂无记忆";
    this.edit.disabled = false;
  }

  focus(): void {
    if (this.form.hidden) this.edit.focus();
    else this.input.focus();
  }

  get editing(): boolean {
    return !this.form.hidden;
  }

  private start(): void {
    this.expectedText = this.text;
    this.input.value = this.text;
    this.form.hidden = false;
    this.preview.hidden = true;
    this.edit.hidden = true;
    this.status.textContent = "";
    this.updateControls();
    this.onEditChanged();
    this.input.focus();
  }

  private finish(): void {
    this.form.hidden = true;
    this.preview.hidden = false;
    this.edit.hidden = false;
    this.status.textContent = "";
    this.onEditChanged();
    this.edit.focus();
  }

  private updateControls(): void {
    this.input.readOnly = this.saving;
    this.cancel.disabled = this.saving;
    this.save.disabled = this.saving || this.input.value === this.expectedText;
  }

  private async submit(): Promise<void> {
    if (this.saving || this.input.value === this.expectedText) return;
    this.saving = true;
    this.status.textContent = "正在保存…";
    this.updateControls();
    try {
      const snapshot = await invoke<MemorySections>("assistant_memory_replace_section", {
        memoryType: this.memoryType,
        expectedText: this.expectedText,
        text: this.input.value,
      });
      this.accept(snapshot);
      this.finish();
      this.status.textContent = "已保存。";
    } catch (error) {
      this.status.textContent = String(error);
      this.refresh();
    } finally {
      this.saving = false;
      this.updateControls();
    }
  }
}

export class AssistantMemory {
  readonly dialog = element("dialog", "assistant-memory-dialog");
  readonly openButton = action("个性记忆");
  private readonly status = element("p", "assistant-memory-notice");
  private readonly refresh = action("重新读取");
  private readonly organize = action("整理记忆");
  private readonly editors = new Map<MemoryType, MemoryEditor>();
  private revision = -1;
  private request = 0;
  private focusOnLoad?: MemoryType;
  private organizing = false;
  private manualOrganization = false;

  constructor() {
    const heading = element("h2", "", "个性记忆");
    heading.id = "assistant-memory-title";
    this.dialog.setAttribute("aria-labelledby", heading.id);
    const close = action("关闭");
    const header = element("div", "assistant-memory-header");
    const actions = element("div", "assistant-memory-actions");
    actions.append(this.organize, close);
    header.append(heading, actions);
    const body = element("div", "assistant-memory-sections");
    for (const memoryType of memoryTypes) {
      const editor = new MemoryEditor(memoryType, snapshot => this.accept(snapshot), () => {
        if (this.dialog.open) void this.load();
      }, () => this.updateOrganizationControl());
      this.editors.set(memoryType, editor);
      body.append(editor.root);
    }
    this.status.setAttribute("role", "status");
    this.refresh.hidden = true;
    this.updateOrganizationControl();
    this.dialog.append(header, this.status, this.refresh, body);
    close.addEventListener("click", () => this.dialog.close());
    this.openButton.addEventListener("click", () => void this.open());
    this.refresh.addEventListener("click", () => void this.open());
    this.organize.addEventListener("click", () => void this.organizeMemory());
  }

  organizationChanged(): void {
    if (this.dialog.open) void this.load(false);
  }

  renderFeedback(node: HTMLElement, feedback?: MemoryFeedback | null): void {
    const key = feedback ? JSON.stringify(feedback) : "";
    if (node.dataset.feedback === key) return;
    node.dataset.feedback = key;
    node.hidden = !feedback?.saved.length && !feedback?.error && !feedback?.notice;
    node.replaceChildren();
    if (!feedback) return;
    if (feedback.saved.length) {
      const row = element("div", "assistant-memory-saved");
      row.append(element("span", "assistant-memory-saved-label", "已记住"));
      for (const memory of feedback.saved) {
        const detail = action(memory.text);
        detail.addEventListener("click", () => void this.open(memory.memoryType));
        row.append(detail);
      }
      node.append(row);
      if (this.dialog.open) void this.open();
    }
    if (feedback.error) node.append(element("p", "assistant-memory-error", feedback.error));
    if (feedback.notice) node.append(element("p", "assistant-memory-notice", feedback.notice));
  }

  private async open(memoryType?: MemoryType): Promise<void> {
    if (!this.dialog.open) {
      this.focusOnLoad = undefined;
      this.dialog.showModal();
    }
    if (memoryType) this.focusOnLoad = memoryType;
    await this.load();
  }

  private async load(showStatus = true): Promise<void> {
    const request = ++this.request;
    if (showStatus) this.status.textContent = "";
    this.refresh.hidden = true;
    try {
      const snapshot = await invoke<MemorySections>("assistant_memory_sections");
      if (request !== this.request) return;
      this.accept(snapshot);
      if (this.focusOnLoad && this.dialog.open) this.editors.get(this.focusOnLoad)?.focus();
      this.focusOnLoad = undefined;
    } catch (error) {
      if (request !== this.request) return;
      if (showStatus) this.status.textContent = `读取记忆失败。${String(error)}`;
      this.refresh.hidden = false;
    }
  }

  private accept(snapshot: MemorySections): void {
    this.organizing = snapshot.organizing ?? this.organizing;
    if (snapshot.revision >= this.revision) {
      this.revision = snapshot.revision;
      for (const section of snapshot.sections) this.editors.get(section.memoryType)?.show(section.text);
    }
    this.updateOrganizationControl();
  }

  private updateOrganizationControl(): void {
    const running = this.organizing || this.manualOrganization;
    this.organize.disabled = this.revision < 0 || running
      || [...this.editors.values()].some(editor => editor.editing);
    this.organize.textContent = running ? "整理中…" : "整理记忆";
  }

  private async organizeMemory(): Promise<void> {
    if (this.organize.disabled) return;
    this.manualOrganization = true;
    this.status.textContent = "正在整理记忆…";
    this.updateOrganizationControl();
    try {
      const outcome = await invoke<MemoryOrganizationOutcome>("assistant_memory_organize_sections");
      if (outcome !== "unchanged") await this.load(false);
      this.status.textContent = {
        applied: "整理完成。",
        unchanged: "记忆无需调整。",
        busy: "已有整理任务正在进行。",
      }[outcome];
    } catch (error) {
      this.status.textContent = `整理记忆失败。${String(error)}`;
    } finally {
      this.manualOrganization = false;
      this.updateOrganizationControl();
    }
  }
}
