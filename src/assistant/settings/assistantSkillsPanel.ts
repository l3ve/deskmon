import "./assistantSkillsPanel.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ChevronDown, CircleAlert, createElement, Ellipsis, Folder, FolderPlus, Puzzle } from "lucide";
import { listSkills, SKILLS_CHANGED_EVENT, type SkillEntry, type SkillReview } from "../skills";
import { element, setActionIcon } from "../dom";

export class AssistantSkillsPanel {
  readonly element = element("section", "settings-skills");
  readonly importButton = element("button", "ghost-button assistant-primary", "导入文件夹");
  private readonly list = element("ul", "settings-skill-list");
  private readonly detail = element("section", "settings-skill-detail");
  private selectedId: string | null = null;
  private readonly empty = element("p", "assistant-setting-note settings-skill-notice", "正在读取 Skill…");
  private readonly feedback = element("p", "assistant-setting-feedback settings-skill-notice error");
  private entries: SkillEntry[] | null = null;
  private busy = false;
  private request = 0;
  private refreshError = "";
  private actionError = "";
  private review: { id: string; version: string; value: SkillReview } | null = null;

  constructor() {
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
    const select = element("button", "settings-skill-choice");
    const copy = element("span", "");
    const state = item.unavailable ? "不可用" : item.evolution?.candidate ? "待判断" : item.enabled ? "已启用" : "已停用";
    const status = element("small", "", state);
    status.classList.toggle("is-pending", !item.unavailable && Boolean(item.evolution?.candidate));
    copy.append(element("strong", "", item.name), status);
    select.type = "button";
    select.disabled = this.busy;
    select.setAttribute("aria-label", item.name);
    select.setAttribute("aria-description", state);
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
    const header = element("div", "settings-skill-detail-header");
    const heading = element("div", "settings-skill-heading");
    heading.append(element("h3", "", item.name),
      element("span", "settings-skill-status", item.unavailable ? "不可用" : item.enabled ? "已启用" : "已停用"));
    header.append(heading, this.renderDetailActions(item));
    row.append(header);
    const metadata = element("div", "settings-skill-metadata");
    if (item.description) metadata.append(element("p", "", item.description));
    metadata.append(element("p", "settings-skill-path", item.path));
    if (item.unavailable) metadata.append(element("p", "assistant-setting-feedback error", item.unavailable));
    row.append(metadata);

    const enabled = element("input", "");
    enabled.type = "checkbox";
    enabled.setAttribute("role", "switch");
    enabled.className = "assistant-toggle";
    enabled.checked = item.enabled;
    enabled.disabled = this.busy;
    const enableLabel = element("label", "settings-skill-setting", "启用 Skill");
    enableLabel.append(enabled);
    enabled.addEventListener("change", () => void this.perform(() => invoke<SkillEntry[]>("assistant_set_skill_enabled", {
      id: item.id, enabled: enabled.checked,
    })));
    row.append(enableLabel);
    this.renderEvolution(row, item);
    return row;
  }

  private renderDetailActions(item: SkillEntry): HTMLElement {
    const actions = element("div", "settings-skill-detail-actions");
    const folder = this.action("在 Finder 中打开", item.name, () => invoke<void>("assistant_open_skill_folder", { id: item.id }));
    folder.classList.add("assistant-icon-button", "settings-skill-icon");
    setActionIcon(folder, `在 Finder 中打开 ${item.name}`, Folder);
    const menu = element("details", "settings-skill-menu");
    const summary = element("summary", "settings-skill-icon");
    summary.setAttribute("aria-label", `更多操作 ${item.name}`);
    summary.title = "更多操作";
    summary.append(createElement(Ellipsis, { width: 19, height: 19, "aria-hidden": "true" }));
    summary.addEventListener("click", () => summary.focus({ preventScroll: true }));
    const remove = this.action("移除", item.name, () => invoke<SkillEntry[]>("assistant_remove_skill", { id: item.id }));
    const menuItems = element("div", "settings-skill-menu-items");
    menuItems.append(remove);
    menu.append(summary, menuItems);
    menu.addEventListener("focusout", event => {
      if (!(event.relatedTarget instanceof Node) || !menu.contains(event.relatedTarget)) menu.open = false;
    });
    menu.addEventListener("keydown", event => {
      if (event.key !== "Escape" || !menu.open) return;
      event.preventDefault();
      event.stopPropagation();
      menu.open = false;
      summary.focus();
    });
    actions.append(folder, menu);
    return actions;
  }

  private renderEvolution(row: HTMLElement, item: SkillEntry): void {
    const evolution = item.evolution;
    if (!evolution) return;
    const label = element("label", "settings-skill-setting", "自动优化");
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
    row.append(label);
    const version = element("div", "settings-skill-setting");
    version.append(element("span", "", "当前版本"), element("span", "settings-skill-status",
      evolution.current ? this.versionDate(evolution.current.at) : "暂无版本记录"));
    row.append(version);

    const candidate = evolution.candidate;
    if (candidate) {
      const pending = element("div", "settings-skill-candidate");
      const title = element("strong", "", "待判断");
      title.prepend(createElement(CircleAlert, { width: 16, height: 16, "aria-hidden": "true" }));
      pending.append(
        title, element("span", "", candidate.review.reason ?? candidate.reason),
        this.action("查看改动", item.name, () => this.loadReview(item.id, candidate.id)),
      );
      row.append(pending);
    }
    if (evolution.history.length > 0) {
      const history = element("details", "settings-skill-versions");
      history.open = evolution.history.some(version => this.review?.id === item.id && this.review.version === version.id);
      const summary = element("summary", "", "版本记录");
      summary.append(createElement(ChevronDown, { width: 16, height: 16, "aria-hidden": "true" }));
      history.append(summary);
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
      panel.append(element("p", "assistant-setting-note", `${reason} · ${review.review.reason}`));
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
