import "./assistantPanel.css";
import { invoke } from "@tauri-apps/api/core";
import {
  type GlobalPermissionLevel, type PermissionLevel, type ToolPermissions,
} from "../permissions";
import type { AssistantPreferences, AssistantPreferencesPatch } from "../preferences";
import { element } from "../dom";
import { ModelServicePanel } from "./modelServicePanel";
import { DocumentCollectionPanel } from "./documentCollectionPanel";

type AssistantLogOperation = "reading" | "saving" | "opening";

interface AssistantLogStatus {
  enabled: boolean;
  error: string | null;
}

export class AssistantSettingsPanel {
  private preferences: AssistantPreferences | null = null;
  private loading = false;
  private started = false;
  private readonly loadStatus = element("p", "assistant-hint");
  private saveQueue: Promise<AssistantPreferences | null> = Promise.resolve(null);
  private assistantLogStatus: AssistantLogStatus | null = null;
  private assistantLogOperation: AssistantLogOperation | null = null;
  private readonly assistantLogToggle = element("input", "");
  private readonly assistantLogState = element("span", "assistant-setting-note");
  private readonly assistantLogFeedback = element("p", "assistant-setting-feedback error");
  private readonly assistantLogOpen = element("button", "ghost-button", "打开日志目录");
  private assistantPromptLoaded = false;
  private assistantPromptBusy = false;
  private readonly assistantPromptInput = element("textarea", "settings-assistant-prompt-input");
  private readonly assistantPromptFeedback = element("p", "assistant-setting-feedback");
  private readonly assistantPromptSave = element("button", "ghost-button", "保存");
  private readonly assistantPromptReset = element("button", "ghost-button", "恢复默认");
  private readonly permissionDefault = element("select", "settings-tool-permission");
  private readonly permissionDirectories = element("div", "settings-permission-list");
  private readonly permissionDirectoryForm = element("form", "settings-permission-add");
  private readonly permissionDirectoryPath = element("input", "settings-permission-path-input");
  private readonly permissionDirectoryLevel = element("select", "settings-tool-permission");
  private readonly permissionFeedback = element("p", "assistant-setting-feedback");
  private permissionBusy = false;
  private readonly modelService = new ModelServicePanel();
  private readonly documentCollection = new DocumentCollectionPanel();
  readonly element = this.buildAssistantPanel();

  open(focusModel: boolean): void {
    if (!this.started) {
      this.started = true;
      void this.documentCollection.start();
    }
    if (!this.preferences && !this.loading) void this.load();
    void this.updateAssistantLogStatus();
    void this.modelService.refresh();
    if (focusModel) this.modelService.focus();
  }

  private async load(): Promise<void> {
    this.loading = true;
    this.loadStatus.hidden = false;
    this.loadStatus.textContent = "正在读取 Agent 设置…";
    try {
      this.update(await invoke<AssistantPreferences>("assistant_preferences"));
      this.loadStatus.hidden = true;
    } catch (error) {
      this.loadStatus.textContent = `无法读取 Agent 设置。${String(error)}`;
    } finally {
      this.loading = false;
    }
  }

  private save(patch: AssistantPreferencesPatch): Promise<AssistantPreferences | null> {
    this.saveQueue = this.saveQueue.then(async () => {
      try {
        const saved = await invoke<AssistantPreferences>("assistant_save_preferences", { preferences: patch });
        this.update(saved);
        return saved;
      } catch {
        return null;
      }
    });
    return this.saveQueue;
  }

  private update(preferences: AssistantPreferences): void {
    this.preferences = preferences;
    this.renderToolPermissions();
    if (!this.assistantPromptLoaded) {
      this.assistantPromptInput.value = preferences.assistantSystemPrompt;
      this.assistantPromptLoaded = true;
    }
    this.renderAssistantPromptState();
  }

  private buildAssistantPanel(): HTMLElement {
    const panel = element("section", "settings-assistant-panel");
    this.loadStatus.setAttribute("role", "status");
    this.loadStatus.hidden = true;
    panel.append(
      this.modelService.element, this.loadStatus,
      this.buildAssistantPromptSettings(), this.documentCollection.element,
      this.buildToolPermissionSettings(), this.buildAssistantLogSettings(),
    );
    return panel;
  }

  private buildAssistantPromptSettings(): HTMLElement {
    const form = element("form", "settings-assistant-form settings-assistant-prompt");
    const label = element("label", "assistant-setting-title", "System Prompt");
    label.htmlFor = "settings-assistant-prompt";
    this.assistantPromptInput.id = label.htmlFor;
    this.assistantPromptInput.rows = 6;
    this.assistantPromptInput.spellcheck = false;
    this.assistantPromptInput.disabled = true;
    this.assistantPromptSave.disabled = true;
    this.assistantPromptReset.disabled = true;
    const description = element("p", "assistant-setting-note", "保存后从下一轮对话生效。");
    description.id = "settings-assistant-prompt-description";
    this.assistantPromptInput.setAttribute("aria-describedby", description.id);
    const actions = element("div", "assistant-setting-actions");
    this.assistantPromptSave.type = "submit";
    this.assistantPromptSave.classList.add("assistant-primary");
    this.assistantPromptReset.type = "button";
    actions.append(this.assistantPromptReset, this.assistantPromptSave);
    this.assistantPromptFeedback.setAttribute("role", "status");
    this.assistantPromptFeedback.hidden = true;
    const footer = element("div", "assistant-setting-line");
    footer.append(description, actions);
    form.append(label, this.assistantPromptInput, footer, this.assistantPromptFeedback);
    this.assistantPromptInput.addEventListener("input", () => {
      this.assistantPromptFeedback.hidden = true;
      this.renderAssistantPromptState();
    });
    form.addEventListener("submit", event => {
      event.preventDefault();
      void this.saveAssistantPrompt(false);
    });
    this.assistantPromptReset.addEventListener("click", () => void this.saveAssistantPrompt(true));
    return form;
  }

  private fillPermissionLevels(select: HTMLSelectElement): void {
    for (const [value, label] of [[0, "0 级 · 询问"], [1, "1 级 · 读取与搜索"], [2, "2 级 · 读写与删除"]] as const) {
      const option = element("option", "", label);
      option.value = String(value);
      select.append(option);
    }
  }

  private buildToolPermissionSettings(): HTMLElement {
    const section = element("section", "settings-assistant-form assistant-setting-columns");
    const content = element("div", "assistant-setting-content");
    section.append(element("h3", "assistant-setting-title", "工具权限"), content);
    const row = element("div", "settings-tool-permission-row");
    const label = element("label", "", "全局默认等级");
    this.permissionDefault.id = "permission-default-level";
    label.htmlFor = this.permissionDefault.id;
    this.fillPermissionLevels(this.permissionDefault);
    const fullAccess = element("option", "", "3 级 · 完全访问");
    fullAccess.value = "3";
    this.permissionDefault.append(fullAccess);
    this.permissionDefault.addEventListener("change", () => {
      const defaultLevel = Number(this.permissionDefault.value) as GlobalPermissionLevel;
      void this.savePermissions({ defaultLevel });
    });
    row.append(label, this.permissionDefault);
    content.append(row, element("p", "assistant-setting-note",
      "0–2 级按目录规则授权文件工具，Bash 可按次授权。3 级允许文件工具和 Bash 直接执行，Bash 可联网并使用当前系统账户的权限。"),
      element("h4", "assistant-setting-subheading", "目录规则"),
      element("p", "assistant-setting-note", "包含子目录，子目录规则优先于父目录。使用规范化后的真实路径匹配。"), this.permissionDirectories);
    const form = this.permissionDirectoryForm;
    this.permissionDirectoryPath.placeholder = "绝对目录路径或 ~/ 路径";
    this.permissionDirectoryPath.setAttribute("aria-label", "授权目录路径");
    this.fillPermissionLevels(this.permissionDirectoryLevel);
    this.permissionDirectoryLevel.value = "1";
    this.permissionDirectoryLevel.setAttribute("aria-label", "新增目录权限等级");
    const choose = element("button", "ghost-button", "选择目录");
    choose.type = "button";
    choose.addEventListener("click", async () => {
      choose.disabled = true;
      try {
        const path = await invoke<string | null>("assistant_choose_permission_directory");
        if (path) this.permissionDirectoryPath.value = path;
      } catch (error) { this.permissionFeedback.textContent = String(error); }
      finally { choose.disabled = false; }
    });
    const add = element("button", "ghost-button", "添加规则");
    add.type = "submit";
    form.append(this.permissionDirectoryPath, choose, this.permissionDirectoryLevel, add);
    form.addEventListener("submit", event => {
      event.preventDefault();
      const path = this.permissionDirectoryPath.value.trim();
      if (!path) { this.permissionFeedback.textContent = "请先选择或输入授权目录。"; return; }
      const level = Number(this.permissionDirectoryLevel.value) as PermissionLevel;
      void this.changePermissionDirectories(rules => [...rules, { path, level }], path);
    });
    this.permissionFeedback.setAttribute("role", "status");
    content.append(form, this.permissionFeedback);
    this.permissionDefault.disabled = true;
    form.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>("input, select, button")
      .forEach(control => { control.disabled = true; });
    return section;
  }

  private async changePermissionDirectories(change: (rules: ToolPermissions["directories"]) => ToolPermissions["directories"], addedDraft?: string): Promise<void> {
    if (this.permissionBusy) return;
    this.permissionBusy = true;
    this.renderToolPermissions();
    try {
      await this.saveQueue;
      if (!this.preferences) return;
      const directories = change(this.preferences.assistantToolPermissions.directories);
      const saved = await this.save({ assistantToolPermissions: { directories } });
      this.permissionFeedback.textContent = saved ? "目录规则已保存，会话授权保持有效。" : "目录规则保存失败，请检查路径。";
      if (saved && addedDraft !== undefined && this.permissionDirectoryPath.value.trim() === addedDraft) {
        this.permissionDirectoryPath.value = "";
      }
    } finally {
      this.permissionBusy = false;
      this.renderToolPermissions();
    }
  }

  private renderToolPermissions(): void {
    const rules = this.preferences?.assistantToolPermissions;
    this.permissionDefault.value = String(rules?.defaultLevel ?? 0);
    this.permissionDefault.disabled = this.permissionBusy || !rules;
    this.permissionDirectoryForm.querySelectorAll("input, select, button").forEach(control => {
      (control as HTMLInputElement | HTMLSelectElement | HTMLButtonElement).disabled = this.permissionBusy || !rules;
    });
    this.permissionDirectories.replaceChildren();
    if (!rules) return;
    if (!rules.directories.length) this.permissionDirectories.append(element("p", "assistant-setting-note", "未配置目录规则，使用全局默认等级。"));
    for (const rule of rules.directories) {
      const row = element("div", "settings-permission-rule");
      const path = element("span", "settings-permission-path", rule.path);
      const level = element("select", "settings-tool-permission");
      this.fillPermissionLevels(level);
      level.value = String(rule.level);
      level.setAttribute("aria-label", `${rule.path} 权限等级`);
      level.disabled = this.permissionBusy;
      level.addEventListener("change", () => {
        const selected = Number(level.value) as PermissionLevel;
        void this.changePermissionDirectories(rules => rules.map(item => item.path === rule.path ? { ...item, level: selected } : item));
      });
      const remove = element("button", "ghost-button", "移除");
      remove.type = "button";
      remove.disabled = this.permissionBusy;
      remove.addEventListener("click", () => void this.changePermissionDirectories(rules => rules.filter(item => item.path !== rule.path)));
      row.append(path, level, remove);
      this.permissionDirectories.append(row);
    }
  }

  private async savePermissions(patch: Partial<ToolPermissions>): Promise<void> {
    if (this.permissionBusy) return;
    this.permissionBusy = true;
    this.renderToolPermissions();
    try {
      const saved = await this.save({ assistantToolPermissions: patch });
      this.permissionFeedback.textContent = saved ? "工具权限已保存。" : "工具权限保存失败，请重试。";
    } finally {
      this.permissionBusy = false;
      this.renderToolPermissions();
    }
  }

  private renderAssistantPromptState(): void {
    this.assistantPromptInput.disabled = !this.preferences || this.assistantPromptBusy;
    this.assistantPromptSave.disabled = !this.preferences || this.assistantPromptBusy ||
      this.assistantPromptInput.value === this.preferences.assistantSystemPrompt;
    this.assistantPromptReset.disabled = !this.preferences || this.assistantPromptBusy;
    this.assistantPromptSave.textContent = this.assistantPromptBusy ? "保存中…" : "保存";
  }

  private async saveAssistantPrompt(reset: boolean): Promise<void> {
    if (!this.preferences || this.assistantPromptBusy) return;
    this.assistantPromptBusy = true;
    this.renderAssistantPromptState();
    const saved = await this.save({ assistantSystemPrompt: reset ? null : this.assistantPromptInput.value });
    this.assistantPromptBusy = false;
    if (saved) {
      this.assistantPromptInput.value = saved.assistantSystemPrompt;
    }
    this.assistantPromptFeedback.textContent = saved
      ? (reset ? "已恢复默认，下一轮对话生效。" : "已保存，下一轮对话生效。")
      : "保存失败，请重试。";
    this.assistantPromptFeedback.classList.toggle("error", !saved);
    this.assistantPromptFeedback.hidden = false;
    this.renderAssistantPromptState();
  }

  private buildAssistantLogSettings(): HTMLElement {
    const section = element("section", "settings-assistant-form");
    const row = element("div", "settings-assistant-log-row");
    const copy = element("div", "assistant-setting-content");
    const label = element("label", "assistant-setting-title", "AI 对话日志");
    const description = element("p", "assistant-setting-note", "开启后会在本机保存对话内容、模型请求和流式回复。");
    label.htmlFor = "settings-assistant-log-toggle";
    description.id = "settings-assistant-log-description";
    copy.append(label, description);

    const controls = element("div", "settings-assistant-log-controls");
    this.assistantLogToggle.id = label.htmlFor;
    this.assistantLogToggle.type = "checkbox";
    this.assistantLogToggle.className = "assistant-toggle";
    this.assistantLogToggle.setAttribute("role", "switch");
    this.assistantLogToggle.setAttribute("aria-describedby", description.id);
    this.assistantLogState.setAttribute("role", "status");
    controls.append(this.assistantLogState, this.assistantLogToggle);
    row.append(copy, controls);

    const actions = element("div", "assistant-setting-actions assistant-setting-actions-end");
    this.assistantLogOpen.type = "button";
    actions.append(this.assistantLogOpen);
    this.assistantLogFeedback.setAttribute("role", "status");
    this.assistantLogFeedback.hidden = true;
    section.append(row, actions, this.assistantLogFeedback);

    this.assistantLogToggle.addEventListener("change", () => {
      void this.updateAssistantLogStatus(this.assistantLogToggle.checked);
    });
    this.assistantLogOpen.addEventListener("click", () => void this.openAssistantLogDirectory());
    this.renderAssistantLogState();
    return section;
  }

  private async updateAssistantLogStatus(enabled?: boolean): Promise<void> {
    if (this.assistantLogOperation) {
      this.renderAssistantLogState();
      return;
    }
    this.assistantLogOperation = enabled === undefined ? "reading" : "saving";
    this.renderAssistantLogState();
    let errorMessage: string | null = null;
    try {
      this.assistantLogStatus = enabled === undefined
        ? await invoke<AssistantLogStatus>("assistant_log_status")
        : await invoke<AssistantLogStatus>("assistant_set_log_enabled", { enabled });
    } catch (error) {
      const action = enabled === undefined ? "读取" : "保存";
      errorMessage = `无法${action} AI 对话日志设置。${String(error)}`;
      this.assistantLogStatus = enabled === undefined
        ? null
        : await invoke<AssistantLogStatus>("assistant_log_status").catch(() => null);
    } finally {
      this.assistantLogOperation = null;
      this.renderAssistantLogState();
      this.setAssistantLogFeedback(errorMessage ?? this.assistantLogStatus?.error ?? null);
    }
  }

  private async openAssistantLogDirectory(): Promise<void> {
    if (this.assistantLogOperation) return;
    this.assistantLogOperation = "opening";
    this.renderAssistantLogState();
    try {
      await invoke<void>("assistant_open_log_directory");
      this.setAssistantLogFeedback(this.assistantLogStatus?.error ?? null);
    } catch (error) {
      this.setAssistantLogFeedback(`无法打开日志目录。${String(error)}`);
    } finally {
      this.assistantLogOperation = null;
      this.renderAssistantLogState();
    }
  }

  private renderAssistantLogState(): void {
    const status = this.assistantLogStatus;
    const operation = this.assistantLogOperation;
    this.assistantLogState.textContent = operation === "reading" ? "正在读取…"
      : operation === "saving" ? "正在保存…"
      : status === null ? "状态未知"
      : status.enabled ? "已开启" : "已关闭";
    this.assistantLogState.classList.toggle("success", status?.enabled === true && operation !== "saving");
    this.assistantLogToggle.checked = status?.enabled ?? false;
    this.assistantLogToggle.disabled = status === null;
    this.assistantLogToggle.setAttribute("aria-disabled", String(operation !== null || status === null));
    this.assistantLogOpen.setAttribute("aria-disabled", String(operation !== null));
    this.assistantLogOpen.textContent = operation === "opening" ? "正在打开…" : "打开日志目录";
  }

  private setAssistantLogFeedback(error: string | null): void {
    this.assistantLogFeedback.textContent = error ?? "";
    this.assistantLogFeedback.hidden = !error;
  }
}
