import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ActivityLevel, PetSize } from "../pet/types";
import { ActivityAreaPanel } from "./activityAreaPanel";
import { AssistantSettingsPanel } from "./assistantPanel";
import { CliSettingsPanel } from "./cliPanel";
import { ModelServicePanel } from "./modelServicePanel";
import { NotificationPositionPanel } from "./notificationPositionPanel";
import { ScreenshotSettingsPanel } from "./screenshotPanel";
import { element } from "./dom";
import type { PreferencesPatch, PreferencesSavePayload, SettingsBootstrapPayload } from "./types";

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

type SettingsTab = "general" | "agent";
type SettingsDestination = "general" | "model-service";

export function mountSettings(root: HTMLElement): void {
  const app = new SettingsController(root);
  app.start();
}

class SettingsController {
  private bootstrap: SettingsBootstrapPayload | null = null;
  private readonly tabs = {
    general: element("button", "", "通用"),
    agent: element("button", "", "Agent"),
  };
  private readonly tabPanels = {
    general: element("div", "settings-workspace settings-tab-panel"),
    agent: element("section", "settings-content settings-tab-panel"),
  };
  private readonly sidebar = element("aside", "settings-sidebar");
  private readonly generalFields = element("div", "settings-general-fields");
  private readonly activityAreaPanel = new ActivityAreaPanel(area => void this.save({ customActivityArea: area }));
  private readonly notificationPositionPanel = new NotificationPositionPanel(
    (notificationPosition, onError) => this.save({ notificationPosition }, onError),
  );
  private saveVersion = 0;
  private areaStatusVersion = 0;
  private saveQueue: Promise<PreferencesSavePayload | null> = Promise.resolve(null);
  private readonly assistantPanel = new AssistantSettingsPanel(
    async patch => (await this.save(patch))?.settings ?? null,
    async () => { await this.saveQueue; },
  );
  private readonly modelServicePanel = new ModelServicePanel();
  private readonly cliPanel = new CliSettingsPanel(() => this.renderGeneralSettings());
  private readonly screenshotPanel = new ScreenshotSettingsPanel(
    (patch, onError) => this.save({ screenshot: patch }, onError),
    async () => { await this.saveQueue; },
    () => this.refreshSavedPreferences(),
    message => this.activityAreaPanel.setStatus(message, "error"),
  );

  constructor(private readonly root: HTMLElement) {}

  async start(): Promise<void> {
    this.root.className = "settings-root";
    let destination: SettingsDestination = window.location.hash === "#settings?model-service" ? "model-service" : "general";
    await listen<SettingsDestination>("deskmon-settings-navigate", ({ payload }) => {
      if (!this.bootstrap) {
        destination = payload;
        return;
      }
      this.navigate(payload);
    }).catch(() => {
      // The initial window route can still open the credential panel.
    });
    void this.assistantPanel.start();
    this.bootstrap = await invoke<SettingsBootstrapPayload>("get_desktop_snapshot");
    this.buildShell();
    this.activityAreaPanel.acceptSavedArea(this.bootstrap.settings.customActivityArea);
    this.cliPanel.update(this.bootstrap.cliInstallationState);
    this.updatePanels(this.bootstrap);
    this.renderGeneralSettings();
    this.navigate(destination);
    if (destination === "general") void this.modelServicePanel.refresh();
    this.screenshotPanel.start();
  }

  private buildShell(): void {
    const shell = element("section", "settings-shell");
    const header = element("header", "settings-header");
    const titleBlock = element("div", "settings-title-block");
    titleBlock.append(element("span", "settings-app-mark"), element("h1", "", "偏好设置"));
    const tabList = element("div", "segmented");
    tabList.setAttribute("role", "tablist");
    tabList.setAttribute("aria-label", "偏好设置分类");
    for (const tab of ["general", "agent"] as const) {
      const button = this.tabs[tab];
      const panel = this.tabPanels[tab];
      button.type = "button";
      button.id = `settings-${tab}-tab`;
      button.setAttribute("role", "tab");
      panel.id = `settings-${tab}-panel`;
      panel.setAttribute("role", "tabpanel");
      panel.setAttribute("aria-labelledby", button.id);
      panel.tabIndex = 0;
      button.setAttribute("aria-controls", panel.id);
      button.addEventListener("click", () => this.selectTab(tab));
      button.addEventListener("keydown", event => {
        if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const next = event.key === "Home" ? "general" : event.key === "End" ? "agent"
          : tab === "general" ? "agent" : "general";
        this.selectTab(next);
        this.tabs[next].focus();
      });
      tabList.append(button);
    }
    header.append(titleBlock, tabList);

    const content = element("div", "settings-content");
    content.append(
      this.generalFields,
      this.notificationPositionPanel.element,
      this.screenshotPanel.element,
      this.modelServicePanel.element,
      this.cliPanel.element,
      this.activityAreaPanel.element,
    );
    this.tabPanels.general.append(this.sidebar, content);
    this.tabPanels.agent.append(this.assistantPanel.element);
    shell.append(header, this.tabPanels.general, this.tabPanels.agent);
    this.root.replaceChildren(shell);
  }

  private navigate(destination: SettingsDestination): void {
    this.selectTab("general");
    if (destination === "model-service") {
      this.modelServicePanel.focus();
      void this.modelServicePanel.refresh();
    }
  }

  private selectTab(active: SettingsTab): void {
    for (const tab of ["general", "agent"] as const) {
      const selected = tab === active;
      this.tabs[tab].setAttribute("aria-selected", String(selected));
      this.tabs[tab].classList.toggle("selected", selected);
      this.tabs[tab].tabIndex = selected ? 0 : -1;
      this.tabPanels[tab].hidden = !selected;
    }
    if (active === "general") this.activityAreaPanel.draw();
  }

  private renderGeneralSettings(): void {
    if (!this.bootstrap) return;
    const settings = this.bootstrap.settings;
    this.sidebar.replaceChildren(
      element("p", "settings-sidebar-title", "Deskmon"),
      this.summaryItem("尺寸", sizeLabels[settings.petSize]),
      this.summaryItem("活跃", activityLabels[settings.activityLevel]),
      this.summaryItem("置顶", settings.alwaysOnTop ? "开启" : "关闭"),
      this.summaryItem("截图", settings.screenshot.saveDirectory ? "自定义" : "桌面"),
      this.summaryItem("命令", this.cliPanel.summary()),
      this.summaryItem("区域", this.activityAreaPanel.summary()),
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

    this.generalFields.replaceChildren(controls);
    if (!this.tabPanels.general.hidden) this.activityAreaPanel.draw();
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

  private save(patch: PreferencesPatch, onError?: (message: string) => void): Promise<PreferencesSavePayload | null> {
    if (!this.bootstrap) {
      return Promise.resolve(null);
    }
    const areaTouched = Object.prototype.hasOwnProperty.call(patch, "customActivityArea");
    const notificationTouched = patch.notificationPosition !== undefined;
    const version = ++this.saveVersion;
    const areaStatusVersion = notificationTouched ? null : ++this.areaStatusVersion;
    if (!notificationTouched) this.activityAreaPanel.setStatus("保存中");
    this.saveQueue = this.saveQueue
      .then(() =>
        invoke<PreferencesSavePayload>("save_user_preferences", {
          preferences: patch,
        }),
      )
      .then((saved) => {
        this.applySavedPreferences(saved);
        if (areaStatusVersion === this.areaStatusVersion) {
          this.activityAreaPanel.acceptSavedArea(saved.settings.customActivityArea);
          if (areaTouched && patch.customActivityArea && !saved.settings.customActivityArea) {
            this.activityAreaPanel.setStatus("区域超出可用工作区，已恢复默认区域", "warning");
          } else {
            this.activityAreaPanel.setStatus(areaTouched ? this.activityAreaPanel.savedAreaMessage() : "已保存", "success");
          }
        }
        if (version === this.saveVersion) this.renderGeneralSettings();
        return saved;
      })
      .catch(async (error) => {
        // Read without writing or reprojecting windows; failed patches must never
        // become the base of another queued change.
        await this.refreshSavedPreferences();
        const message = String(error);
        if (areaStatusVersion === this.areaStatusVersion) this.activityAreaPanel.setStatus(message, "error");
        onError?.(message);
        return null;
      });
    return this.saveQueue;
  }

  private applySavedPreferences(saved: PreferencesSavePayload): void {
    if (!this.bootstrap) return;
    this.bootstrap.settings = saved.settings;
    this.bootstrap.petWindowDimensions = saved.petWindowDimensions;
    this.bootstrap.activityAreaMinimumDimensions = saved.activityAreaMinimumDimensions;
    this.bootstrap.screenshotDirectory = saved.screenshotDirectory;
    this.bootstrap.screenshotShortcutStatus = saved.screenshotShortcutStatus;
    this.updatePanels(this.bootstrap);
  }

  private updatePanels(bootstrap: SettingsBootstrapPayload): void {
    this.notificationPositionPanel.update(bootstrap.settings.notificationPosition);
    this.activityAreaPanel.update(bootstrap);
    this.assistantPanel.update(bootstrap.settings);
    this.screenshotPanel.update(
      bootstrap.settings.screenshot,
      bootstrap.screenshotDirectory,
      bootstrap.screenshotShortcutStatus,
    );
  }

  private async refreshSavedPreferences(): Promise<void> {
    try { this.applySavedPreferences(await invoke<PreferencesSavePayload>("get_saved_preferences")); }
    catch { /* Preserve the last confirmed snapshot if the app is shutting down. */ }
  }
}
