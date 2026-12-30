import "./assistantSkillsPanel.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createElement, Folder, FolderPlus, Puzzle } from "lucide";
import { listSkills, SKILLS_CHANGED_EVENT, type SkillEntry, type SkillReview } from "../skills";
import { element } from "../dom";

export class AssistantSkillsPanel {
  readonly element = element("section", "settings-assistant-form");
  readonly importButton = element("button", "ghost-button assistant-primary", "导入文件夹");
  private readonly list = element("ul", "settings-skill-list");
  private readonly detail = element("section", "settings-skill-detail");
  private selectedId: string | null = null;
  private readonly empty = element("p", "cli-tool-description", "正在读取 Skill…");
  private readonly feedback = element("p", "cli-tool-feedback error");
  private entries: SkillEntry[] | null = null;
  private busy = false;
  private request = 0;
  private refreshError = "";
  private actionError = "";
  private review: { id: string; version: string; value: SkillReview } | null = null;

  constructor() {
    this.element.className = "settings-skills";
    this.list.setAttribute("aria-label", "已登记的 Skill");
    this.importButton.type = "button";
    this.importButton.prepend(createElement(FolderPlus, { width: 16, height: 16, "aria-hidden": "true" }));
    this.importButton.addEventListener("click", () => {
      void this.perform(() => invoke<SkillEntry[]>("assistant_import_skill"));
    });
    this.feedback.hidden = true;
    this.feedback.setAttribute("role", "status");
    const workspace = element("div", "settings-skill-workspace");
    workspace.append(this.list, this.detail);
    this.element.append(this.empty, workspace, this.feedback);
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
      const next = await listSkills(true);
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
    const selected = entries.find(item => item.id === this.selectedId) ?? entries[0];
    this.selectedId = selected?.id ?? null;
    this.list.hidden = !selected;
    this.detail.hidden = !selected;
    this.list.replaceChildren(...entries.map(item => this.renderChoice(item)));
    this.detail.replaceChildren(...(selected ? [this.renderSkill(selected)] : []));
    const error = this.actionError || this.refreshError;
    this.feedback.textContent = error;
    this.feedback.hidden = !error;
  }

  private renderChoice(item: SkillEntry): HTMLElement {
    const row = element("li", "");
    const select = element("button", "ghost-button settings-skill-choice");
    const copy = element("span", "");
    const state = item.unavailable ? "不可用" : item.evolution?.candidate ? "待判断" : item.enabled ? "已启用" : "已停用";
    copy.append(element("strong", "", item.name), element("small", "", state));
    select.type = "button";
    select.disabled = this.busy;
    select.setAttribute("aria-label", item.name);
    select.setAttribute("aria-pressed", String(item.id === this.selectedId));
    select.append(createElement(Puzzle, { width: 19, height: 19, "aria-hidden": "true" }), copy);
    select.addEventListener("click", () => {
      if (this.selectedId === item.id) return;
      const index = Array.from(this.list.children).indexOf(row);
      this.selectedId = item.id;
      this.review = null;
      this.render();
      this.list.children[index]?.querySelector("button")?.focus();
    });
    row.append(select);
    return row;
  }

  private renderSkill(item: SkillEntry): HTMLElement {
    const row = element("div", "settings-skill-row");
    const header = element("div", "settings-skill-header");
    const status = element("span", "cli-tool-state", item.unavailable ? "不可用" : item.enabled ? "已启用" : "已停用");
    status.classList.toggle("success", item.enabled && !item.unavailable);
    header.append(element("h3", "", item.name), status);
    row.append(header);
    if (item.description) row.append(element("p", "cli-tool-description", item.description));
    row.append(element("p", "settings-skill-path", item.path));
    if (item.unavailable) row.append(element("p", "cli-tool-feedback error", item.unavailable));

    const actions = element("div", "screenshot-directory-actions");
    const enabled = element("input", "");
    enabled.type = "checkbox";
    enabled.setAttribute("role", "switch");
    enabled.className = "assistant-toggle";
    enabled.checked = item.enabled;
    enabled.disabled = this.busy;
    const enableLabel = element("label", "settings-skill-header", "启用 Skill");
    enableLabel.append(enabled);
    enabled.addEventListener("change", () => void this.perform(() => invoke<SkillEntry[]>("assistant_set_skill_enabled", {
      id: item.id, enabled: enabled.checked,
    })));
    const folder = this.action("在 Finder 中打开", item.name, () => invoke<void>("assistant_open_skill_folder", { id: item.id }));
    folder.prepend(createElement(Folder, { width: 16, height: 16, "aria-hidden": "true" }));
    actions.append(folder, this.action("移除", item.name, () => invoke<SkillEntry[]>("assistant_remove_skill", { id: item.id })));
    row.append(actions);
    row.append(enableLabel);
    this.renderEvolution(row, item);
    return row;
  }

  private renderEvolution(row: HTMLElement, item: SkillEntry): void {
    const evolution = item.evolution;
    if (!evolution) return;
    const controls = element("div", "settings-skill-header");
    const label = element("label", "settings-skill-optimization", "自动优化");
    const toggle = element("input", "assistant-toggle");
    toggle.type = "checkbox";
    toggle.checked = evolution.automatic;
    toggle.disabled = this.busy;
    toggle.setAttribute("aria-label", `自动优化 ${item.name}`);
    toggle.addEventListener("change", () => {
      void this.perform(() => this.updateVersion(item.id, { action: "setAutomatic", enabled: toggle.checked }));
    });
    toggle.setAttribute("role", "switch");
    label.append(toggle);
    controls.append(label);
    if (evolution.current) {
      controls.append(element("span", "cli-tool-description", `当前版本 · ${this.versionDate(evolution.current.at)}`));
    }
    row.append(controls);

    const candidate = evolution.candidate;
    if (candidate) {
      const pending = element("div", "settings-skill-header");
      pending.append(
        element("span", "cli-tool-state", "待判断"),
        element("span", "cli-tool-description", candidate.review.reason ?? candidate.reason),
        this.action("查看改动", item.name, () => this.loadReview(item.id, candidate.id)),
      );
      row.append(pending);
    }
    if (evolution.history.length > 0) {
      const history = element("details", "settings-skill-versions");
      history.open = evolution.history.some(version => this.review?.id === item.id && this.review.version === version.id);
      history.append(element("summary", "", "版本记录"));
      for (const version of evolution.history) {
        const entry = element("div", "settings-skill-header");
        entry.append(
          element("span", "cli-tool-description", `${this.versionDate(version.at)} · ${version.reason}`),
          this.action("查看差异", item.name, () => this.loadReview(item.id, version.id)),
          this.action("恢复", item.name, () => this.updateVersion(item.id, { action: "rollback", version: version.id })),
        );
        history.append(entry);
      }
      row.append(history);
    }
    const selected = this.review;
    if (selected?.id === item.id && (candidate?.id === selected.version
        || evolution.history.some(version => version.id === selected.version))) {
      row.append(this.renderReview(item, selected.version, selected.value, candidate?.id === selected.version));
    }
  }

  private renderReview(item: SkillEntry, version: string, review: SkillReview, isCandidate: boolean): HTMLElement {
    const panel = element("section", "settings-skill-review");
    panel.append(element("strong", "", review.reason));
    if (review.review.reason) {
      const reason = review.review.status === "missingData" ? "缺少验证数据" : "验证手段不足";
      panel.append(element("p", "cli-tool-description", `${reason} · ${review.review.reason}`));
    }
    for (const file of review.changes) {
      const pair = element("div", "settings-skill-diff");
      for (const [title, value] of [["当前版", file.before], [isCandidate ? "候选版" : "历史版", file.after]]) {
        const side = element("div", "");
        side.append(element("span", "cli-tool-description", title ?? ""), element("pre", "", value ?? "无此文件"));
        pair.append(side);
      }
      panel.append(element("p", "settings-skill-path", file.path), pair);
    }
    const actions = element("div", "screenshot-directory-actions");
    if (isCandidate) {
      actions.append(
        this.action("升级", item.name, () => this.updateVersion(item.id, { action: "upgrade", version })),
        this.action("跳过", item.name, () => this.updateVersion(item.id, { action: "skip", version })),
      );
    }
    actions.append(this.action("关闭", item.name, async () => { this.review = null; }));
    panel.append(actions);
    return panel;
  }

  private async loadReview(id: string, version: string): Promise<void> {
    const value = await invoke<SkillReview>("assistant_skill_review", { id, version });
    this.review = { id, version, value };
  }

  private async updateVersion(id: string, action: Record<string, string | boolean>): Promise<SkillEntry[]> {
    const entries = await invoke<SkillEntry[]>("assistant_update_skill_version", { id, action });
    this.review = null;
    return entries;
  }

  private versionDate(seconds: number): string {
    return new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "short" }).format(seconds * 1000);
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
