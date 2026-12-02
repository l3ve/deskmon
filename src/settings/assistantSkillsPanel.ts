import "./assistantSkillsPanel.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { listSkills, SKILLS_CHANGED_EVENT, type SkillEntry } from "../assistant/skills";
import { element } from "./dom";

export class AssistantSkillsPanel {
  readonly element = element("section", "settings-assistant-form");
  private readonly importButton = element("button", "ghost-button", "导入文件夹");
  private readonly list = element("ul", "settings-skill-list");
  private readonly empty = element("p", "cli-tool-description", "正在读取 Skill…");
  private readonly feedback = element("p", "cli-tool-feedback error");
  private entries: SkillEntry[] | null = null;
  private busy = false;
  private request = 0;
  private refreshError = "";
  private actionError = "";

  constructor() {
    const heading = element("h3", "field-label", "Skill");
    heading.id = "assistant-skills-heading";
    this.element.setAttribute("aria-labelledby", heading.id);
    const header = element("div", "settings-skill-header");
    this.importButton.type = "button";
    this.importButton.addEventListener("click", () => {
      void this.perform(() => invoke<SkillEntry[]>("assistant_import_skill"));
    });
    header.append(heading, this.importButton);
    this.feedback.hidden = true;
    this.feedback.setAttribute("role", "status");
    this.element.append(header, this.list, this.empty, this.feedback);
  }

  async start(): Promise<void> {
    await listen(SKILLS_CHANGED_EVENT, () => void this.refresh()).catch(() => undefined);
    window.addEventListener("focus", () => void this.refresh());
    void this.refresh();
  }

  private async refresh(): Promise<void> {
    if (this.busy) return;
    const request = ++this.request;
    try {
      const next = await listSkills();
      if (request !== this.request) return;
      this.entries = next;
      this.refreshError = "";
    } catch (error) {
      if (request !== this.request) return;
      this.refreshError = String(error);
    }
    this.render();
  }

  private async perform(action: () => Promise<SkillEntry[] | void>): Promise<void> {
    if (this.busy) return;
    this.request += 1;
    this.busy = true;
    this.actionError = "";
    this.render();
    try {
      const entries = await action();
      if (entries) {
        this.entries = entries;
        this.refreshError = "";
      }
    } catch (error) {
      this.actionError = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private render(): void {
    const entries = this.entries ?? [];
    this.importButton.disabled = this.busy;
    this.empty.textContent = this.entries ? "尚未导入 Skill。"
      : this.refreshError ? "Skill 列表不可用。" : "正在读取 Skill…";
    this.empty.hidden = entries.length > 0;
    this.list.replaceChildren(...entries.map(item => this.renderSkill(item)));
    const error = this.actionError || this.refreshError;
    this.feedback.textContent = error;
    this.feedback.hidden = !error;
  }

  private renderSkill(item: SkillEntry): HTMLElement {
    const row = element("li", "settings-skill-row");
    const header = element("div", "settings-skill-header");
    const status = element("span", "cli-tool-state", item.unavailable ? "不可用" : item.enabled ? "已启用" : "已停用");
    status.classList.toggle("success", item.enabled && !item.unavailable);
    header.append(element("strong", "", item.name), status);
    row.append(header);
    if (item.description) row.append(element("p", "cli-tool-description", item.description));
    row.append(element("p", "settings-skill-path", item.path));
    if (item.unavailable) row.append(element("p", "cli-tool-feedback error", item.unavailable));

    const actions = element("div", "screenshot-directory-actions");
    const toggle = item.enabled ? "停用" : "启用";
    actions.append(
      this.action(toggle, item.name, () => invoke<SkillEntry[]>("assistant_set_skill_enabled", {
        id: item.id, enabled: !item.enabled,
      })),
      this.action("在 Finder 中打开", item.name, () => invoke<void>("assistant_open_skill_folder", { id: item.id })),
      this.action("移除", item.name, () => invoke<SkillEntry[]>("assistant_remove_skill", { id: item.id })),
    );
    row.append(actions);
    return row;
  }

  private action(label: string, name: string, action: () => Promise<SkillEntry[] | void>): HTMLButtonElement {
    const button = element("button", "ghost-button", label);
    button.type = "button";
    button.disabled = this.busy;
    button.setAttribute("aria-label", `${label} ${name}`);
    button.addEventListener("click", () => void this.perform(action));
    return button;
  }
}
