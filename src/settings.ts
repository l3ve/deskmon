import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { formatShortcut, shortcutFromEvent, ShortcutRecorder } from "./screenshot/shortcut";
import type {
  ActivityLevel,
  BootstrapPayload,
  CliInstallationState,
  CountdownMinutesRange,
  CountdownPreferences,
  Dimensions,
  PetSize,
  Point,
  Rect,
  ScreenshotPreferences,
  PreferencesSavePayload,
  ScreenshotShortcutStatus,
  UserPreferences,
  ToolPermissions,
  PermissionLevel,
  PermissionSnapshot,
  SessionPermissionGrant,
} from "./types";

type PreferencesPatch = Omit<Partial<UserPreferences>, "screenshot" | "assistantToolPermissions"> & {
  screenshot?: Partial<ScreenshotPreferences>;
  assistantToolPermissions?: Partial<ToolPermissions>;
};
type AssistantLogOperation = "reading" | "saving" | "opening";

interface AssistantLogStatus {
  enabled: boolean;
  error: string | null;
}

const sizeLabels: Record<PetSize, string> = {
  small: "小",
  medium: "中",
  large: "大",
};

const activityLabels: Record<ActivityLevel, string> = {
  quiet: "安静",
  standard: "标准",
  lively: "活泼",
};

export function mountSettings(root: HTMLElement): void {
  const app = new SettingsController(root);
  app.start();
}

class SettingsController {
  private bootstrap: BootstrapPayload | null = null;
  private customArea: Rect | null = null;
  private dragStart: Point | null = null;
  private draftArea: Rect | null = null;
  private readonly canvas = document.createElement("canvas");
  private readonly status = document.createElement("p");
  private saveVersion = 0;
  private cliOperationInFlight = false;
  private cliFeedback: string | null = null;
  private cliFeedbackTone: "neutral" | "success" | "warning" | "error" = "neutral";
  private saveQueue: Promise<PreferencesSavePayload | null> = Promise.resolve(null);
  private statusMessage: string | null = null;
  private statusTone: "neutral" | "success" | "warning" | "error" = "neutral";
  private shortcutBusy = false;
  private shortcutFeedback: string | null = null;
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
  private readonly assistantPanel = this.buildAssistantPanel();
  private readonly shortcutRecorder = new ShortcutRecorder(async (recording) => {
    // Wait for earlier preference saves before temporarily changing registration.
    await this.saveQueue;
    const status = await invoke<ScreenshotShortcutStatus>("set_screenshot_shortcut_recording", { recording });
    if (this.bootstrap) this.bootstrap.screenshotShortcutStatus = status;
  });

  constructor(private readonly root: HTMLElement) {}

  async start(): Promise<void> {
    this.root.className = "settings-root";
    let openAssistantOnRender = window.location.hash.split("?")[1] === "assistant";
    void listen("deskmon-settings-open-assistant", () => {
      if (!this.bootstrap) {
        openAssistantOnRender = true;
        return;
      }
      this.focusAssistantSettings();
      void this.refreshAssistantKey();
      void this.updateAssistantLogStatus();
    }).catch(() => {
      // The initial window route can still open the credential panel.
    });
    await listen<PermissionSnapshot>("deskmon-assistant-permissions", ({ payload }) => this.acceptPermissionSnapshot(payload))
      .catch(() => { /* Refresh on focus still recovers the current grants. */ });
    void this.refreshPermissionSnapshot();
    window.addEventListener("focus", () => void this.refreshPermissionSnapshot());
    this.bootstrap = await invoke<BootstrapPayload>("get_desktop_snapshot");
    this.customArea = this.bootstrap.settings.customActivityArea;
    this.render();
    void this.refreshAssistantKey();
    void this.updateAssistantLogStatus();
    if (openAssistantOnRender) this.focusAssistantSettings();
    this.installCanvasHandlers();
    window.addEventListener("resize", () => this.drawAreaCanvas());
    window.addEventListener("keydown", (event) => this.handleShortcutKey(event), true);
    window.addEventListener("blur", () => {
      if (this.shortcutRecorder.recording) void this.cancelShortcutRecording();
    });
    document.addEventListener("pointerdown", (event) => {
      if (this.shortcutRecorder.recording && event.target instanceof Element && !event.target.closest(".shortcut-record-button")) {
        void this.cancelShortcutRecording();
      }
    }, true);
  }

  private render(): void {
    if (!this.bootstrap) {
      return;
    }
    const previousFocus = document.activeElement;
    const restoreAssistantFocus = previousFocus instanceof HTMLElement && this.assistantPanel.contains(previousFocus);
    const previousScrollTop =
      this.root.querySelector<HTMLElement>(".settings-content")?.scrollTop ?? 0;
    const settings = this.bootstrap.settings;
    this.renderToolPermissions();
    if (!this.assistantPromptLoaded) {
      this.assistantPromptInput.value = settings.assistantSystemPrompt;
      this.assistantPromptLoaded = true;
    }
    this.renderAssistantPromptState();
    this.root.replaceChildren();

    const shell = element("section", "settings-shell");
    const header = element("header", "settings-header");
    const titleBlock = element("div", "settings-title-block");
    titleBlock.append(element("span", "settings-app-mark"), element("h1", "", "偏好设置"));
    header.append(titleBlock);

    const sidebar = element("aside", "settings-sidebar");
    sidebar.append(
      element("p", "settings-sidebar-title", "Deskmon"),
      this.summaryItem("尺寸", sizeLabels[settings.petSize]),
      this.summaryItem("活跃", activityLabels[settings.activityLevel]),
      this.summaryItem("置顶", settings.alwaysOnTop ? "开启" : "关闭"),
      this.summaryItem("倒计时", `${settings.countdown.minutes} 分钟`),
      this.summaryItem("截图", settings.screenshot.saveDirectory ? "自定义" : "桌面"),
      this.summaryItem("命令", cliInstallationLabel(this.bootstrap.cliInstallationState)),
      this.summaryItem("区域", this.customArea ? formatDimensions(this.customArea) : "默认"),
    );

    const controls = element("section", "settings-panel settings-controls");
    controls.append(element("h2", "", "桌宠行为"));
    const fields = element("div", "settings-fields");
    fields.append(
      this.segmentedControl<PetSize>(
        "尺寸",
        settings.petSize,
        ["small", "medium", "large"],
        sizeLabels,
        (petSize) => this.save({ petSize }),
      ),
      this.segmentedControl<ActivityLevel>(
        "活跃程度",
        settings.activityLevel,
        ["quiet", "standard", "lively"],
        activityLabels,
        (activityLevel) => this.save({ activityLevel }),
      ),
      this.toggleControl("默认置顶", settings.alwaysOnTop, (alwaysOnTop) =>
        this.save({ alwaysOnTop }),
      ),
    );
    controls.append(fields);

    const countdownPanel = this.countdownPanel(settings.countdown, this.bootstrap.countdownMinutesRange);
    const screenshotPanel = this.screenshotPanel();
    const cliToolPanel = this.cliToolPanel(this.bootstrap.cliInstallationState);

    const areaPanel = element("section", "settings-panel area-panel");
    const areaHeader = element("div", "panel-header");
    areaHeader.append(element("h2", "", "活动区域"));
    const resetButton = element("button", "ghost-button", "重置默认");
    resetButton.addEventListener("click", () => {
      this.customArea = null;
      this.draftArea = null;
      this.drawAreaCanvas();
      void this.save({ customActivityArea: null });
    });
    areaHeader.append(resetButton);

    const canvasWrap = element("div", "canvas-wrap");
    this.canvas.className = "area-canvas";
    canvasWrap.append(this.canvas);
    this.status.className = `settings-status ${this.statusTone}`;
    this.status.textContent = this.statusMessage ?? this.savedAreaMessage();
    areaPanel.append(areaHeader, canvasWrap, this.status);

    const content = element("main", "settings-content");
    content.append(controls, countdownPanel, screenshotPanel, this.assistantPanel, cliToolPanel, areaPanel);

    const workspace = element("div", "settings-workspace");
    workspace.append(sidebar, content);

    shell.append(header, workspace);
    this.root.append(shell);
    if (restoreAssistantFocus) previousFocus.focus({ preventScroll: true });
    requestAnimationFrame(() => {
      content.scrollTop = previousScrollTop;
      this.drawAreaCanvas();
    });
  }

  private summaryItem(label: string, value: string): HTMLElement {
    const item = element("div", "settings-summary-item");
    item.append(element("span", "", label), element("strong", "", value));
    return item;
  }

  private segmentedControl<T extends string>(
    label: string,
    current: T,
    values: T[],
    labels: Record<T, string>,
    onChange: (value: T) => void,
  ): HTMLElement {
    const field = element("div", "field-row");
    field.append(element("span", "field-label", label));
    const group = element("div", "segmented");
    for (const value of values) {
      const button = element("button", value === current ? "selected" : "", labels[value]);
      button.addEventListener("click", () => onChange(value));
      group.append(button);
    }
    field.append(group);
    return field;
  }

  private toggleControl(
    label: string,
    checked: boolean,
    onChange: (checked: boolean) => void,
  ): HTMLElement {
    const field = element("label", "field-row toggle-row");
    const labelEl = element("span", "field-label", label);
    const input = document.createElement("input");
    input.type = "checkbox";
    input.checked = checked;
    input.addEventListener("change", () => onChange(input.checked));
    const switchEl = element("span", "switch");
    switchEl.append(input, element("span", "switch-track"));
    field.append(labelEl, switchEl);
    return field;
  }

  private countdownPanel(countdown: CountdownPreferences, range: CountdownMinutesRange): HTMLElement {
    const panel = element("section", "settings-panel countdown-panel");
    const header = element("div", "panel-header");
    header.append(element("h2", "", "倒计时"));

    const label = "倒计时时长";
    const fields = element("div", "settings-fields");
    fields.append(
      this.numberField(label, countdown.minutes, range, (minutes) => {
        const error = validateTimerMinutes(minutes, range, label);
        if (error) {
          this.setStatus(error, "error");
          return;
        }
        this.save({ countdown: { minutes } });
      }),
    );

    panel.append(header, fields);
    return panel;
  }

  private screenshotPanel(): HTMLElement {
    const panel = element("section", "settings-panel screenshot-panel");
    const header = element("div", "panel-header");
    header.append(element("h2", "", "区域截图"));

    const fields = element("div", "settings-fields");
    const field = element("div", "field-row screenshot-directory-row");
    field.append(element("span", "field-label", "保存到"));

    const directoryControl = element("div", "screenshot-directory-control");
    const path = element("span", "screenshot-directory-path", this.bootstrap?.screenshotDirectory ?? "");
    path.title = path.textContent ?? "";

    const actions = element("div", "screenshot-directory-actions");
    const chooseButton = element("button", "ghost-button", "选择文件夹");
    chooseButton.addEventListener("click", () => void this.chooseScreenshotDirectory());
    const resetButton = element("button", "ghost-button", "恢复默认") as HTMLButtonElement;
    resetButton.disabled = !this.bootstrap?.settings.screenshot.saveDirectory;
    resetButton.addEventListener("click", () => {
      this.save({ screenshot: { saveDirectory: null } });
    });
    actions.append(chooseButton, resetButton);
    directoryControl.append(path, actions);
    field.append(directoryControl);
    fields.append(field);
    const shortcutField = element("div", "field-row screenshot-shortcut-row");
    shortcutField.append(element("span", "field-label", "全局快捷键"));
    const shortcutControl = element("div", "screenshot-shortcut-control");
    const shortcutActions = element("div", "screenshot-directory-actions");
    const recording = this.shortcutRecorder.recording;
    const shortcut = this.bootstrap?.settings.screenshot.shortcut ?? null;
    const recordButton = element("button", `ghost-button shortcut-record-button${recording ? " recording" : ""}`, recording ? (this.shortcutRecorder.ready ? "请按快捷键…" : "准备录入…") : formatShortcut(shortcut)) as HTMLButtonElement;
    recordButton.disabled = this.shortcutBusy;
    recordButton.setAttribute("aria-label", recording ? (this.shortcutRecorder.ready ? "请按快捷键，Escape 取消" : "正在准备快捷键录入") : "录入截图全局快捷键");
    recordButton.setAttribute("aria-pressed", String(recording));
    recordButton.addEventListener("click", () => void (recording ? this.cancelShortcutRecording() : this.startShortcutRecording()));
    const clearButton = element("button", "ghost-button", "清除") as HTMLButtonElement;
    clearButton.disabled = !shortcut || this.shortcutBusy || recording;
    clearButton.addEventListener("click", () => this.save({ screenshot: { shortcut: null } }));
    shortcutActions.append(recordButton, clearButton);
    const hint = element("p", "shortcut-hint", this.shortcutFeedback ?? (recording ? "包含 ⌘、⌃ 或 ⌥，按 Escape 取消；⌘V 留给记忆链。" : "点击录入；Deskmon 运行时可在其他应用中使用。"));
    hint.setAttribute("aria-live", "polite");
    const shortcutStatus = this.bootstrap?.screenshotShortcutStatus;
    shortcutControl.append(shortcutActions, hint);
    if (shortcutStatus?.error) shortcutControl.append(element("p", "shortcut-error", `快捷键状态：${shortcutStatus.error}`));
    if (shortcut && !shortcutStatus?.active && !recording) {
      const retryButton = element("button", "ghost-button", "重新启用") as HTMLButtonElement;
      retryButton.disabled = this.shortcutBusy;
      retryButton.addEventListener("click", () => this.save({ screenshot: { shortcut } }));
      shortcutControl.append(retryButton);
    }
    shortcutField.append(shortcutControl);
    fields.append(shortcutField);
    panel.append(header, fields);
    return panel;
  }

  private cliToolPanel(state: CliInstallationState): HTMLElement {
    const panel = element("section", "settings-panel cli-tool-panel");
    const header = element("div", "panel-header cli-tool-header");
    header.append(
      element("h2", "", "命令行工具"),
      element(
        "span",
        `cli-tool-state ${cliInstallationTone(state)}`,
        cliInstallationLabel(state),
      ),
    );

    const body = element("div", "cli-tool-body");
    const copy = element("div", "cli-tool-copy");
    copy.append(
      element("p", "cli-tool-description", cliInstallationDescription(state)),
      element("code", "cli-tool-path", "/usr/local/bin/deskmon"),
    );

    const action = element(
      "button",
      state === "installed" ? "ghost-button cli-tool-action danger" : "ghost-button cli-tool-action",
      this.cliOperationInFlight ? "处理中…" : cliInstallationAction(state),
    ) as HTMLButtonElement;
    action.type = "button";
    action.disabled = this.cliOperationInFlight;
    action.addEventListener("click", () => {
      if (state === "conflict") {
        void this.refreshCliInstallationState();
        return;
      }
      void this.setCliInstalled(state !== "installed");
    });
    body.append(copy, action);

    const feedback = element(
      "p",
      `cli-tool-feedback ${this.cliFeedbackTone}`,
      this.cliFeedback ?? "安装和卸载都会请求一次 macOS 管理员授权。",
    );
    feedback.setAttribute("aria-live", "polite");
    panel.append(header, body, feedback);
    return panel;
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
      this.buildAssistantPromptSettings(), this.buildToolPermissionSettings(), this.buildAssistantLogSettings(),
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
    section.append(element("h3", "field-label", "文件工具权限"),
      element("p", "cli-tool-description", "等级以内自动执行，超出等级询问。2 级包含覆盖、清空内容及删除文件；目前提供读取、搜索和修改工具。"));
    const row = element("div", "settings-tool-permission-row");
    const label = element("label", "field-label", "全局默认等级");
    this.permissionDefault.id = "permission-default-level";
    label.htmlFor = this.permissionDefault.id;
    this.fillPermissionLevels(this.permissionDefault);
    this.permissionDefault.addEventListener("change", () => {
      this.save({ assistantToolPermissions: { defaultLevel: Number(this.permissionDefault.value) as PermissionLevel } });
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
      await this.saveQueue;
      if (!this.bootstrap) return;
      this.save({ assistantToolPermissions: { directories: change(this.bootstrap.settings.assistantToolPermissions.directories) } });
      const saved = await this.saveQueue;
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
    if (!this.bootstrap) return;
    const rules = this.bootstrap.settings.assistantToolPermissions;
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
      row.append(element("span", "settings-permission-path", `${grant.kind === "file" ? "文件" : "目录"} · ${grant.path}`),
        element("span", "cli-tool-description", `${grant.level} 级 · 覆盖持久设置`));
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
      await this.saveQueue;
      await invoke("assistant_revoke_permissions", { grantId: grant?.id ?? null });
      await this.refreshPermissionSnapshot();
      this.permissionFeedback.textContent = grant ? "该会话授权已撤销，重新按其余规则判断。" : "全部会话授权已撤销。";
    } catch (error) { this.permissionFeedback.textContent = String(error); }
    finally { this.permissionBusy = false; this.renderToolPermissions(); }
  }

  private renderAssistantPromptState(): void {
    this.assistantPromptInput.disabled = this.assistantPromptBusy;
    this.assistantPromptSave.disabled = !this.bootstrap || this.assistantPromptBusy ||
      this.assistantPromptInput.value === this.bootstrap.settings.assistantSystemPrompt;
    this.assistantPromptReset.disabled = !this.bootstrap || this.assistantPromptBusy;
    this.assistantPromptSave.textContent = this.assistantPromptBusy ? "保存中…" : "保存";
  }

  private async saveAssistantPrompt(reset: boolean): Promise<void> {
    if (!this.bootstrap || this.assistantPromptBusy) return;
    this.assistantPromptBusy = true;
    this.renderAssistantPromptState();
    this.save({ assistantSystemPrompt: reset ? null : this.assistantPromptInput.value });
    const saved = await this.saveQueue;
    this.assistantPromptBusy = false;
    if (saved) {
      this.assistantPromptInput.value = saved.settings.assistantSystemPrompt;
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

  private focusAssistantSettings(): void {
    requestAnimationFrame(() => {
      this.assistantPanel.scrollIntoView({ block: "start" });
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

  private async setCliInstalled(installed: boolean): Promise<void> {
    if (!this.bootstrap || this.cliOperationInFlight) {
      return;
    }
    this.cliOperationInFlight = true;
    this.cliFeedback = installed ? "正在等待安装授权…" : "正在等待卸载授权…";
    this.cliFeedbackTone = "neutral";
    this.render();
    try {
      this.bootstrap.cliInstallationState = await invoke<CliInstallationState>(
        "set_cli_installed",
        { installed },
      );
      this.cliFeedback = installed ? "命令行工具已安装。" : "命令行工具已卸载。";
      this.cliFeedbackTone = "success";
    } catch (error) {
      this.cliFeedback = String(error);
      this.cliFeedbackTone = "error";
    } finally {
      this.cliOperationInFlight = false;
      this.render();
    }
  }

  private async refreshCliInstallationState(): Promise<void> {
    if (!this.bootstrap || this.cliOperationInFlight) {
      return;
    }
    this.cliOperationInFlight = true;
    this.cliFeedback = "正在重新检查安装路径…";
    this.cliFeedbackTone = "neutral";
    this.render();
    try {
      this.bootstrap.cliInstallationState = await invoke<CliInstallationState>(
        "get_cli_installation_state",
      );
      this.cliFeedback =
        this.bootstrap.cliInstallationState === "conflict"
          ? "路径仍被其他程序占用。"
          : "安装状态已更新。";
      this.cliFeedbackTone =
        this.bootstrap.cliInstallationState === "conflict" ? "warning" : "success";
    } catch (error) {
      this.cliFeedback = String(error);
      this.cliFeedbackTone = "error";
    } finally {
      this.cliOperationInFlight = false;
      this.render();
    }
  }

  private async chooseScreenshotDirectory(): Promise<void> {
    try {
      const directory = await invoke<string | null>("choose_screenshot_directory");
      if (directory) {
        this.save({ screenshot: { saveDirectory: directory } });
      }
    } catch (error) {
      this.setStatus(String(error), "error");
    }
  }

  private numberField(
    label: string,
    value: number,
    range: CountdownMinutesRange,
    onChange: (value: number) => void,
  ): HTMLElement {
    const field = element("div", "field-row timer-field-row");
    field.append(element("span", "field-label", label), this.numberInput(value, label, range, onChange));
    return field;
  }

  private numberInput(
    value: number,
    label: string,
    range: CountdownMinutesRange,
    onChange: (value: number) => void,
  ): HTMLElement {
    const wrap = element("div", "timer-number-wrap");
    const control = element("div", "timer-number-control");
    const input = document.createElement("input");
    const stepper = element("div", "timer-stepper");
    const increment = element(
      "button",
      "timer-stepper-button timer-stepper-button-up",
    ) as HTMLButtonElement;
    const decrement = element(
      "button",
      "timer-stepper-button timer-stepper-button-down",
    ) as HTMLButtonElement;

    decrement.type = "button";
    decrement.title = `${label}减少 1 分钟`;
    decrement.setAttribute("aria-label", `${label}减少 1 分钟`);
    increment.type = "button";
    increment.title = `${label}增加 1 分钟`;
    increment.setAttribute("aria-label", `${label}增加 1 分钟`);

    input.className = "settings-number-input";
    input.type = "text";
    input.inputMode = "numeric";
    input.pattern = "[0-9]*";
    input.value = String(value);
    input.setAttribute("aria-label", label);

    const parseInput = (): number => {
      const raw = input.value.trim();
      return /^\d+$/.test(raw) ? Number(raw) : Number.NaN;
    };
    const clampMinutes = (minutes: number): number =>
      Math.min(range.max, Math.max(range.min, minutes));
    let stepping = false;
    const commitInput = (): void => {
      if (stepping) {
        return;
      }
      onChange(parseInput());
    };
    const step = (delta: number): void => {
      const current = parseInput();
      const next = clampMinutes((Number.isInteger(current) ? current : value) + delta);
      stepping = true;
      input.value = String(next);
      input.blur();
      stepping = false;
      onChange(next);
    };
    const keepFocusStable = (event: Event): void => {
      event.preventDefault();
    };

    decrement.addEventListener("pointerdown", keepFocusStable);
    increment.addEventListener("pointerdown", keepFocusStable);
    decrement.addEventListener("click", () => step(-1));
    increment.addEventListener("click", () => step(1));
    input.addEventListener("blur", commitInput);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        commitInput();
        input.blur();
      }
      if (event.key === "Escape") {
        event.preventDefault();
        input.value = String(value);
        input.blur();
      }
    });

    stepper.append(increment, decrement);
    control.append(input, stepper);
    wrap.append(control, element("span", "timer-unit", "分钟"));
    return wrap;
  }

  private save(patch: PreferencesPatch): void {
    if (!this.bootstrap) {
      return;
    }
    const areaTouched = Object.prototype.hasOwnProperty.call(patch, "customActivityArea");
    const version = ++this.saveVersion;
    const shortcutTouched = !!patch.screenshot && Object.prototype.hasOwnProperty.call(patch.screenshot, "shortcut");
    if (shortcutTouched) {
      this.shortcutBusy = true;
      this.shortcutFeedback = null;
      this.render();
    }
    this.setStatus("保存中");
    this.saveQueue = this.saveQueue
      .then(() =>
        invoke<PreferencesSavePayload>("save_user_preferences", {
          preferences: patch,
        }),
      )
      .then((saved) => {
        this.applySavedPreferences(saved);
        if (version === this.saveVersion) {
          this.customArea = saved.settings.customActivityArea;
          if (areaTouched && patch.customActivityArea && !this.customArea) {
            this.setStatus("区域超出可用工作区，已恢复默认区域", "warning");
          } else {
            this.setStatus(areaTouched ? this.savedAreaMessage() : "已保存", "success");
          }
          this.render();
        }
        return saved;
      })
      .catch(async (error) => {
        // Read without writing or reprojecting windows; failed patches must never
        // become the base of another queued change.
        await this.refreshSavedPreferences();
        this.setStatus(String(error), "error");
        if (shortcutTouched) this.shortcutFeedback = String(error);
        return null;
      })
      .finally(() => {
        if (shortcutTouched) {
          this.shortcutBusy = false;
          this.render();
        }
      });
    void this.saveQueue;
  }

  private applySavedPreferences(saved: PreferencesSavePayload): void {
    if (!this.bootstrap) return;
    this.bootstrap.settings = saved.settings;
    this.bootstrap.screenshotDirectory = saved.screenshotDirectory;
    this.bootstrap.screenshotShortcutStatus = saved.screenshotShortcutStatus;
  }

  private async refreshSavedPreferences(): Promise<void> {
    try { this.applySavedPreferences(await invoke<PreferencesSavePayload>("get_saved_preferences")); }
    catch { /* Preserve the last confirmed snapshot if the app is shutting down. */ }
  }

  private async startShortcutRecording(): Promise<void> {
    this.shortcutFeedback = null;
    const starting = this.shortcutRecorder.start();
    this.render();
    try { await starting; }
    catch (error) {
      this.shortcutFeedback = String(error);
      await this.refreshSavedPreferences();
    }
    this.render();
    if (this.shortcutRecorder.ready) this.root.querySelector<HTMLButtonElement>(".shortcut-record-button")?.focus();
  }

  private async cancelShortcutRecording(): Promise<void> {
    try { await this.shortcutRecorder.cancel(); }
    catch (error) {
      this.shortcutFeedback = String(error);
      await this.refreshSavedPreferences();
    }
    this.render();
  }

  private handleShortcutKey(event: KeyboardEvent): void {
    if (!this.shortcutRecorder.recording) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (event.code === "Escape" || event.code === "Tab") {
      void this.cancelShortcutRecording();
      return;
    }
    if (!this.shortcutRecorder.ready || event.repeat) return;
    const shortcut = shortcutFromEvent(event);
    if (!shortcut) {
      if (!/^(Meta|Control|Alt|Shift)/.test(event.code)) {
        this.shortcutFeedback = event.metaKey && event.code === "KeyV" ? "⌘V 已保留给记忆链，请选择其他组合。" : "请使用 ⌘、⌃ 或 ⌥ 配合字母、数字、方向键、空格或 F1–F12。";
        this.render();
      }
      return;
    }
    this.shortcutBusy = true;
    void this.shortcutRecorder.cancel().catch((error) => {
      // A failed restoration still permits replacing the conflicting old binding.
      this.shortcutFeedback = String(error);
    }).then(() => this.save({ screenshot: { shortcut } }));
    this.render();
  }

  private installCanvasHandlers(): void {
    this.canvas.addEventListener("pointerdown", (event) => {
      if (!this.bootstrap || event.button !== 0) {
        return;
      }
      this.canvas.setPointerCapture(event.pointerId);
      this.dragStart = clampPointToRect(
        this.canvasToWorld(event),
        this.bootstrap.defaultActivityArea,
      );
      this.draftArea = normalizeRect(this.dragStart, this.dragStart);
      this.setStatus(this.draftAreaMessage(this.draftArea), "warning");
      this.drawAreaCanvas();
    });
    this.canvas.addEventListener("pointermove", (event) => {
      if (!this.dragStart || !this.bootstrap) {
        return;
      }
      const current = clampPointToRect(
        this.canvasToWorld(event),
        this.bootstrap.defaultActivityArea,
      );
      this.draftArea = normalizeRect(this.dragStart, current);
      this.setStatus(
        this.draftAreaMessage(this.draftArea),
        this.areaLargeEnough(this.draftArea) ? "neutral" : "warning",
      );
      this.drawAreaCanvas();
    });
    this.canvas.addEventListener("pointerup", (event) => {
      if (!this.dragStart || !this.bootstrap) {
        return;
      }
      try {
        this.canvas.releasePointerCapture(event.pointerId);
      } catch {
        // Pointer capture may already be released by the OS.
      }
      const current = clampPointToRect(
        this.canvasToWorld(event),
        this.bootstrap.defaultActivityArea,
      );
      const area = normalizeRect(this.dragStart, current);
      this.dragStart = null;
      this.draftArea = null;
      if (!this.areaLargeEnough(area)) {
        this.setStatus(`区域太小，${this.draftAreaMessage(area)}`, "warning");
        this.drawAreaCanvas();
        return;
      }
      this.customArea = area;
      this.setStatus("保存中");
      this.drawAreaCanvas();
      this.save({ customActivityArea: this.customArea });
    });
    this.canvas.addEventListener("pointercancel", (event) => {
      if (!this.dragStart) {
        return;
      }
      try {
        this.canvas.releasePointerCapture(event.pointerId);
      } catch {
        // Pointer capture may already be released by the OS.
      }
      this.dragStart = null;
      this.draftArea = null;
      this.setStatus(this.savedAreaMessage());
      this.drawAreaCanvas();
    });
  }

  private canvasToWorld(event: PointerEvent): Point {
    const transform = this.getTransform();
    const bounds = this.canvas.getBoundingClientRect();
    return {
      x: (event.clientX - bounds.left - transform.offset.x) / transform.scale + transform.world.x,
      y: (event.clientY - bounds.top - transform.offset.y) / transform.scale + transform.world.y,
    };
  }

  private drawAreaCanvas(): void {
    if (!this.bootstrap) {
      return;
    }
    const bounds = this.canvas.getBoundingClientRect();
    const cssWidth = Math.max(1, Math.floor(bounds.width || 620));
    const cssHeight = Math.max(1, Math.floor(bounds.height || 190));
    const dpr = window.devicePixelRatio || 1;
    this.canvas.width = Math.round(cssWidth * dpr);
    this.canvas.height = Math.round(cssHeight * dpr);

    const ctx = this.canvas.getContext("2d");
    if (!ctx) {
      return;
    }
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, cssWidth, cssHeight);
    ctx.fillStyle = "#f8faf7";
    ctx.fillRect(0, 0, cssWidth, cssHeight);

    const transform = this.getTransform();
    const drawRect = (rect: Rect, fill: string, stroke: string): void => {
      const x = transform.offset.x + (rect.x - transform.world.x) * transform.scale;
      const y = transform.offset.y + (rect.y - transform.world.y) * transform.scale;
      const width = rect.width * transform.scale;
      const height = rect.height * transform.scale;
      ctx.fillStyle = fill;
      ctx.strokeStyle = stroke;
      ctx.lineWidth = 2;
      ctx.fillRect(x, y, width, height);
      ctx.strokeRect(x, y, width, height);
    };

    for (const monitor of this.bootstrap.monitors) {
      drawRect(monitor.workArea, "#e8f0ea", "#7a9182");
    }

    drawRect(this.bootstrap.defaultActivityArea, "rgba(74, 144, 226, 0.12)", "#4a90e2");
    if (this.customArea) {
      drawRect(this.customArea, "rgba(64, 171, 103, 0.2)", "#2f9d61");
    }
    if (this.draftArea) {
      const draftValid = this.areaLargeEnough(this.draftArea);
      drawRect(
        this.draftArea,
        draftValid ? "rgba(242, 180, 73, 0.24)" : "rgba(226, 88, 88, 0.18)",
        draftValid ? "#d28b1d" : "#c94646",
      );
    }

    const active = this.customArea ?? this.bootstrap.defaultActivityArea;
    const pet = this.bootstrap.petWindowDimensions;
    drawRect(
      {
        x: active.x + active.width - pet.width,
        y: active.y + active.height - pet.height,
        width: pet.width,
        height: pet.height,
      },
      "rgba(88, 197, 127, 0.28)",
      "#248052",
    );
  }

  private minimumAreaDimensions(): Dimensions {
    const pet = this.bootstrap?.petWindowDimensions ?? { width: 104, height: 104 };
    return {
      width: pet.width * 3,
      height: pet.height * 2,
    };
  }

  private areaLargeEnough(area: Rect): boolean {
    const min = this.minimumAreaDimensions();
    return area.width >= min.width && area.height >= min.height;
  }

  private savedAreaMessage(): string {
    const min = this.minimumAreaDimensions();
    const area = this.customArea;
    if (!area) {
      return `使用默认区域，最小 ${formatDimensions(min)}`;
    }
    return `已保存自定义区域 ${formatDimensions(area)}`;
  }

  private draftAreaMessage(area: Rect): string {
    return `当前 ${formatDimensions(area)}，至少 ${formatDimensions(this.minimumAreaDimensions())}`;
  }

  private setStatus(
    message: string,
    tone: "neutral" | "success" | "warning" | "error" = "neutral",
  ): void {
    this.statusMessage = message;
    this.statusTone = tone;
    this.status.className = `settings-status ${tone}`;
    this.status.textContent = message;
  }

  private getTransform(): {
    world: Rect;
    scale: number;
    offset: Point;
  } {
    const bootstrap = this.bootstrap;
    const fallback: Rect = { x: 0, y: 0, width: 1200, height: 800 };
    const areas = bootstrap?.monitors.map((monitor) => monitor.workArea) ?? [fallback];
    const world = unionRects(areas);
    const bounds = this.canvas.getBoundingClientRect();
    const width = Math.max(1, bounds.width || 620);
    const height = Math.max(1, bounds.height || 190);
    const scale = Math.min((width - 36) / world.width, (height - 36) / world.height);
    return {
      world,
      scale,
      offset: {
        x: (width - world.width * scale) / 2,
        y: (height - world.height * scale) / 2,
      },
    };
  }
}

function element<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className = "",
  text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) {
    node.className = className;
  }
  if (text) {
    node.textContent = text;
  }
  return node;
}

function normalizeRect(a: Point, b: Point): Rect {
  const x = Math.min(a.x, b.x);
  const y = Math.min(a.y, b.y);
  return {
    x,
    y,
    width: Math.abs(a.x - b.x),
    height: Math.abs(a.y - b.y),
  };
}

function formatDimensions(size: Dimensions): string {
  return `${Math.round(size.width)} x ${Math.round(size.height)}`;
}

function cliInstallationLabel(state: CliInstallationState): string {
  return {
    notInstalled: "未安装",
    installed: "已安装",
    updatable: "需要更新",
    conflict: "路径冲突",
  }[state];
}

function cliInstallationTone(
  state: CliInstallationState,
): "neutral" | "success" | "warning" | "error" {
  return {
    notInstalled: "neutral",
    installed: "success",
    updatable: "warning",
    conflict: "error",
  }[state] as "neutral" | "success" | "warning" | "error";
}

function cliInstallationDescription(state: CliInstallationState): string {
  return {
    notInstalled: "安装后，本机工具可以通过 deskmon notify 调用宠物提醒。",
    installed: "命令已连接到当前 Deskmon，可直接从终端或自动化脚本调用。",
    updatable: "当前命令指向旧版 Deskmon，更新后会连接到这个应用。",
    conflict: "该路径已被其他程序占用。移走冲突文件后再重新检查。",
  }[state];
}

function cliInstallationAction(state: CliInstallationState): string {
  return {
    notInstalled: "安装…",
    installed: "卸载…",
    updatable: "更新…",
    conflict: "重新检查",
  }[state];
}

function validateTimerMinutes(value: number, { min, max }: CountdownMinutesRange, label: string): string | null {
  if (!Number.isInteger(value) || value < min || value > max) {
    return `${label}需要在 ${min}-${max} 分钟之间`;
  }
  return null;
}

function unionRects(rects: Rect[]): Rect {
  const left = Math.min(...rects.map((rect) => rect.x));
  const top = Math.min(...rects.map((rect) => rect.y));
  const right = Math.max(...rects.map((rect) => rect.x + rect.width));
  const bottom = Math.max(...rects.map((rect) => rect.y + rect.height));
  return {
    x: left,
    y: top,
    width: right - left,
    height: bottom - top,
  };
}

function clampPointToRect(point: Point, rect: Rect): Point {
  return {
    x: clamp(point.x, rect.x, rect.x + rect.width),
    y: clamp(point.y, rect.y, rect.y + rect.height),
  };
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}
