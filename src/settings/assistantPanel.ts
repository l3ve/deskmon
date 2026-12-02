import "./assistantPanel.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  sessionPermissionDescription, type GlobalPermissionLevel, type PermissionLevel,
  type PermissionSnapshot, type SessionPermissionGrant, type ToolPermissions,
} from "../assistant/permissions";
import type { AssistantPreferences, AssistantPreferencesPatch } from "../assistant/preferences";
import { element } from "./dom";
import { AssistantSkillsPanel } from "./assistantSkillsPanel";

type AssistantLogOperation = "reading" | "saving" | "opening";

interface AssistantLogStatus {
  enabled: boolean;
  error: string | null;
}

export class AssistantSettingsPanel {
  private preferences: AssistantPreferences | null = null;
  private assistantKeyConfigured: boolean | null = null;
  private assistantKeyBusy = false;
  private assistantProviderName = "模型服务";
  private readonly assistantKeyLabel = element("label", "field-label");
  private readonly assistantKeyInput = element("input", "settings-assistant-key-input");
  private readonly assistantKeyStatus = element("span", "cli-tool-state");
  private readonly assistantKeyFeedback = element("p", "cli-tool-feedback");
  private readonly assistantKeySave = element("button", "ghost-button", "保存 Key");
  private readonly assistantKeyClear = element("button", "ghost-button", "清除 Key");
  private assistantLogStatus: AssistantLogStatus | null = null;
  private assistantLogOperation: AssistantLogOperation | null = null;
  private readonly assistantLogToggle = element("input", "");
  private readonly assistantLogState = element("span", "cli-tool-state");
  private readonly assistantLogFeedback = element("p", "cli-tool-feedback error");
  private readonly assistantLogOpen = element("button", "ghost-button", "打开日志目录");
  private assistantPromptLoaded = false;
  private assistantPromptBusy = false;
  private readonly assistantPromptInput = element("textarea", "settings-assistant-prompt-input");
  private readonly assistantPromptFeedback = element("p", "cli-tool-feedback");
  private readonly assistantPromptSave = element("button", "ghost-button", "保存");
  private readonly assistantPromptReset = element("button", "ghost-button", "恢复默认");
  private readonly permissionDefault = element("select", "settings-tool-permission");
  private readonly permissionDirectories = element("div", "settings-permission-list");
  private readonly permissionDirectoryForm = element("form", "settings-permission-add");
  private readonly permissionDirectoryPath = element("input", "settings-permission-path-input");
  private readonly permissionDirectoryLevel = element("select", "settings-tool-permission");
  private readonly permissionRevoke = element("button", "ghost-button", "撤销全部会话授权");
  private readonly permissionFeedback = element("p", "cli-tool-feedback");
  private readonly permissionSessionList = element("div", "settings-permission-list");
  private permissionSnapshot: PermissionSnapshot | null = null;
  private permissionBusy = false;
  private readonly skills = new AssistantSkillsPanel();
  readonly element = this.buildAssistantPanel();

  constructor(
    private readonly save: (patch: AssistantPreferencesPatch) => Promise<AssistantPreferences | null>,
    private readonly waitForSaves: () => Promise<void>,
  ) {}

  async start(): Promise<void> {
    void this.skills.start();
    await listen<PermissionSnapshot>("deskmon-assistant-permissions", ({ payload }) => this.acceptPermissionSnapshot(payload))
      .catch(() => { /* Refresh on focus still recovers the current grants. */ });
    void this.refreshPermissionSnapshot();
    window.addEventListener("focus", () => void this.refreshPermissionSnapshot());
  }

  update(preferences: AssistantPreferences): void {
    this.preferences = preferences;
    this.renderToolPermissions();
    if (!this.assistantPromptLoaded) {
      this.assistantPromptInput.value = preferences.assistantSystemPrompt;
      this.assistantPromptLoaded = true;
    }
    this.renderAssistantPromptState();
  }

  refreshConnection(): void {
    void this.refreshAssistantKey();
    void this.updateAssistantLogStatus();
  }

  private buildAssistantPanel(): HTMLElement {
    const panel = element("section", "settings-panel settings-assistant-panel");
    panel.setAttribute("aria-labelledby", "settings-assistant-heading");
    const header = element("div", "panel-header");
    const heading = element("h2", "", "AI 对话");
    heading.id = "settings-assistant-heading";
    header.append(heading, this.assistantKeyStatus);

    const form = element("form", "settings-assistant-form");
    const label = this.assistantKeyLabel;
    label.htmlFor = "settings-assistant-key";
    this.assistantKeyInput.id = label.htmlFor;
    this.assistantKeyInput.type = "password";
    this.assistantKeyInput.autocomplete = "off";
    this.assistantKeyInput.spellcheck = false;
    this.assistantKeyInput.autocapitalize = "none";
    this.assistantKeyInput.setAttribute("aria-describedby", "settings-assistant-storage");
    const storage = element("p", "cli-tool-description", "Key 保存在 macOS 钥匙串中。");
    storage.id = "settings-assistant-storage";
    const actions = element("div", "screenshot-directory-actions settings-assistant-actions");
    this.assistantKeySave.type = "submit";
    this.assistantKeyClear.type = "button";
    actions.append(this.assistantKeySave, this.assistantKeyClear);
    form.append(label, this.assistantKeyInput, storage, actions);
    this.assistantKeyFeedback.setAttribute("role", "status");
    this.assistantKeyFeedback.hidden = true;
    panel.append(
      header, form, this.assistantKeyFeedback,
      this.buildAssistantPromptSettings(), this.skills.element, this.buildToolPermissionSettings(), this.buildAssistantLogSettings(),
    );

    this.assistantKeyInput.addEventListener("input", () => this.renderAssistantKeyState());
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.updateAssistantKey(true);
    });
    this.assistantKeyClear.addEventListener("click", () => void this.updateAssistantKey(false));
    this.renderAssistantKeyState();
    return panel;
  }

  private buildAssistantPromptSettings(): HTMLElement {
    const form = element("form", "settings-assistant-form");
    const label = element("label", "field-label", "System Prompt");
    label.htmlFor = "settings-assistant-prompt";
    this.assistantPromptInput.id = label.htmlFor;
    this.assistantPromptInput.rows = 6;
    this.assistantPromptInput.spellcheck = false;
    const description = element("p", "cli-tool-description", "保存后从下一轮对话生效。");
    description.id = "settings-assistant-prompt-description";
    this.assistantPromptInput.setAttribute("aria-describedby", description.id);
    const actions = element("div", "screenshot-directory-actions settings-assistant-actions");
    this.assistantPromptSave.type = "submit";
    this.assistantPromptReset.type = "button";
    actions.append(this.assistantPromptReset, this.assistantPromptSave);
    this.assistantPromptFeedback.setAttribute("role", "status");
    this.assistantPromptFeedback.hidden = true;
    form.append(label, this.assistantPromptInput, description, actions, this.assistantPromptFeedback);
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
    const section = element("section", "settings-assistant-form");
    section.append(element("h3", "field-label", "工具权限"),
      element("p", "cli-tool-description", "0–2 级按目录规则授权文件工具，Bash 可按次授权。3 级允许文件工具和 Bash 直接执行，Bash 可联网并使用当前系统账户的权限。"));
    const row = element("div", "settings-tool-permission-row");
    const label = element("label", "field-label", "全局默认等级");
    this.permissionDefault.id = "permission-default-level";
    label.htmlFor = this.permissionDefault.id;
    this.fillPermissionLevels(this.permissionDefault);
    const fullAccess = element("option", "", "3 级 · 完全访问");
    fullAccess.value = "3";
    this.permissionDefault.append(fullAccess);
    this.permissionDefault.addEventListener("change", () => {
      this.save({ assistantToolPermissions: { defaultLevel: Number(this.permissionDefault.value) as GlobalPermissionLevel } });
    });
    row.append(label, this.permissionDefault);
    section.append(row, element("h4", "field-label", "目录规则"),
      element("p", "cli-tool-description", "包含子目录，子目录规则优先于父目录。使用规范化后的真实路径匹配。"), this.permissionDirectories);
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
    this.permissionRevoke.type = "button";
    this.permissionRevoke.addEventListener("click", () => void this.revokePermission());
    this.permissionFeedback.setAttribute("role", "status");
    section.append(form, element("h4", "field-label", "本会话授权"),
      element("p", "cli-tool-description", "匹配的会话规则会覆盖持久设置，包括以较低等级覆盖。修改设置保留会话授权；新建对话或退出后清除。保存权限或撤销授权会停止当前回复。"),
      this.permissionSessionList, this.permissionRevoke, this.permissionFeedback);
    return section;
  }

  private async changePermissionDirectories(change: (rules: ToolPermissions["directories"]) => ToolPermissions["directories"], addedDraft?: string): Promise<void> {
    if (this.permissionBusy) return;
    this.permissionBusy = true;
    this.renderToolPermissions();
    try {
      await this.waitForSaves();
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
    if (!this.preferences) return;
    const rules = this.preferences.assistantToolPermissions;
    this.permissionDefault.value = String(rules.defaultLevel);
    this.permissionDefault.disabled = this.permissionBusy;
    this.permissionDirectoryForm.querySelectorAll("input, select, button").forEach(control => {
      (control as HTMLInputElement | HTMLSelectElement | HTMLButtonElement).disabled = this.permissionBusy;
    });
    this.permissionDirectories.replaceChildren();
    if (!rules.directories.length) this.permissionDirectories.append(element("p", "cli-tool-description", "未配置目录规则，使用全局默认等级。"));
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
    this.renderSessionPermissions();
  }

  private acceptPermissionSnapshot(snapshot: PermissionSnapshot): void {
    if (this.permissionSnapshot && snapshot.revision <= this.permissionSnapshot.revision) return;
    this.permissionSnapshot = snapshot;
    this.renderSessionPermissions();
  }

  private async refreshPermissionSnapshot(): Promise<void> {
    try { this.acceptPermissionSnapshot(await invoke<PermissionSnapshot>("assistant_session_permissions")); }
    catch (error) { this.permissionFeedback.textContent = String(error); }
  }

  private renderSessionPermissions(): void {
    const grants = this.permissionSnapshot?.grants ?? [];
    this.permissionSessionList.replaceChildren();
    if (!grants.length) this.permissionSessionList.append(element("p", "cli-tool-description", "暂无会话授权。"));
    for (const grant of grants) {
      const row = element("div", "settings-permission-rule");
      row.append(element("span", "settings-permission-path", grant.path),
        element("span", "cli-tool-description", sessionPermissionDescription(grant)));
      const remove = element("button", "ghost-button", "撤销");
      remove.type = "button";
      remove.disabled = this.permissionBusy;
      remove.addEventListener("click", () => void this.revokePermission(grant));
      row.append(remove);
      this.permissionSessionList.append(row);
    }
    this.permissionRevoke.disabled = !grants.length || this.permissionBusy;
  }

  private async revokePermission(grant?: SessionPermissionGrant): Promise<void> {
    if (this.permissionBusy) return;
    this.permissionBusy = true;
    this.renderToolPermissions();
    try {
      await this.waitForSaves();
      await invoke("assistant_revoke_permissions", { grantId: grant?.id ?? null });
      await this.refreshPermissionSnapshot();
      this.permissionFeedback.textContent = grant ? "该会话授权已撤销，重新按其余规则判断。" : "全部会话授权已撤销。";
    } catch (error) { this.permissionFeedback.textContent = String(error); }
    finally { this.permissionBusy = false; this.renderToolPermissions(); }
  }

  private renderAssistantPromptState(): void {
    this.assistantPromptInput.disabled = this.assistantPromptBusy;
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
    const section = element("div", "settings-assistant-log");
    const row = element("div", "settings-assistant-log-row");
    const copy = element("div", "cli-tool-copy");
    const label = element("label", "field-label", "AI 对话日志");
    const description = element("p", "cli-tool-description", "开启后会在本机保存对话内容、模型请求和流式回复。");
    label.htmlFor = "settings-assistant-log-toggle";
    description.id = "settings-assistant-log-description";
    copy.append(label, description);

    const controls = element("div", "settings-assistant-log-controls");
    const switchEl = element("span", "switch");
    const track = element("span", "switch-track");
    track.setAttribute("aria-hidden", "true");
    this.assistantLogToggle.id = label.htmlFor;
    this.assistantLogToggle.type = "checkbox";
    this.assistantLogToggle.setAttribute("role", "switch");
    this.assistantLogToggle.setAttribute("aria-describedby", description.id);
    switchEl.append(this.assistantLogToggle, track);
    this.assistantLogState.setAttribute("role", "status");
    controls.append(this.assistantLogState, switchEl);
    row.append(copy, controls);

    const actions = element("div", "screenshot-directory-actions settings-assistant-actions");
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

  focus(): void {
    requestAnimationFrame(() => {
      this.element.scrollIntoView({ block: "start" });
      this.assistantKeyInput.focus({ preventScroll: true });
    });
  }

  private async refreshAssistantKey(): Promise<void> {
    if (this.assistantKeyBusy) return;
    this.assistantKeyBusy = true;
    this.renderAssistantKeyState();
    try {
      const status = await invoke<{ configured: boolean; providerName: string }>("assistant_key_status");
      this.assistantKeyConfigured = status.configured;
      this.assistantProviderName = status.providerName;
    } catch (error) {
      this.assistantKeyConfigured = null;
      this.setAssistantKeyFeedback(String(error), "error");
    } finally {
      this.assistantKeyBusy = false;
      this.renderAssistantKeyState();
    }
  }

  private async updateAssistantKey(save: boolean): Promise<void> {
    const control = save ? this.assistantKeySave : this.assistantKeyClear;
    if (control.disabled) return;
    this.assistantKeyBusy = true;
    this.assistantKeyFeedback.hidden = true;
    this.renderAssistantKeyState();
    try {
      if (save) {
        await invoke<void>("assistant_save_key", { key: this.assistantKeyInput.value.trim() });
      } else {
        await invoke<void>("assistant_clear_key");
      }
      this.assistantKeyConfigured = save;
      this.assistantKeyInput.value = "";
      this.setAssistantKeyFeedback(`${this.assistantProviderName} API Key 已${save ? "保存" : "清除"}。`, "success");
    } catch (error) {
      this.setAssistantKeyFeedback(String(error), "error");
    } finally {
      this.assistantKeyBusy = false;
      this.renderAssistantKeyState();
    }
  }

  private renderAssistantKeyState(): void {
    const configured = this.assistantKeyConfigured;
    this.assistantKeyLabel.textContent = `${this.assistantProviderName} API Key`;
    this.assistantKeyStatus.textContent = configured === null
      ? (this.assistantKeyBusy ? "正在读取…" : "状态未知")
      : configured ? "已配置" : "未配置";
    this.assistantKeyStatus.classList.toggle("success", configured === true);
    this.assistantKeyInput.readOnly = this.assistantKeyBusy;
    this.assistantKeySave.disabled = this.assistantKeyBusy || !this.assistantKeyInput.value.trim();
    this.assistantKeyClear.disabled = this.assistantKeyBusy || configured === false;
  }

  private setAssistantKeyFeedback(message: string, tone: "error" | "success"): void {
    this.assistantKeyFeedback.className = `cli-tool-feedback ${tone}`;
    this.assistantKeyFeedback.textContent = message;
    this.assistantKeyFeedback.hidden = false;
  }
}
