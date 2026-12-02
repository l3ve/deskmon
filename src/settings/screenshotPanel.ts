import { invoke } from "@tauri-apps/api/core";
import { formatShortcut, shortcutFromEvent, ShortcutRecorder } from "../screenshot/shortcut";
import type { ScreenshotPreferences, ScreenshotShortcutStatus } from "../screenshot/types";
import { element } from "./dom";

export class ScreenshotSettingsPanel {
  readonly element = element("section", "settings-panel screenshot-panel");
  private preferences: ScreenshotPreferences | null = null;
  private effectiveDirectory = "";
  private shortcutStatus: ScreenshotShortcutStatus | null = null;
  private shortcutBusy = false;
  private shortcutFeedback: string | null = null;
  private readonly shortcutRecorder = new ShortcutRecorder(async (recording) => {
    await this.waitForSaves();
    this.shortcutStatus = await invoke<ScreenshotShortcutStatus>("set_screenshot_shortcut_recording", { recording });
  });

  constructor(
    private readonly save: (patch: Partial<ScreenshotPreferences>, onError?: (message: string) => void) => Promise<unknown>,
    private readonly waitForSaves: () => Promise<void>,
    private readonly refreshSavedPreferences: () => Promise<void>,
    private readonly reportError: (message: string) => void,
  ) {}

  start(): void {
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

  update(preferences: ScreenshotPreferences, effectiveDirectory: string, shortcutStatus: ScreenshotShortcutStatus): void {
    this.preferences = preferences;
    this.effectiveDirectory = effectiveDirectory;
    this.shortcutStatus = shortcutStatus;
    this.render();
  }

  private render(): void {
    const header = element("div", "panel-header");
    header.append(element("h2", "", "区域截图"));

    const fields = element("div", "settings-fields");
    const field = element("div", "field-row screenshot-directory-row");
    field.append(element("span", "field-label", "保存到"));

    const directoryControl = element("div", "screenshot-directory-control");
    const path = element("span", "screenshot-directory-path", this.effectiveDirectory);
    path.title = path.textContent ?? "";

    const actions = element("div", "screenshot-directory-actions");
    const chooseButton = element("button", "ghost-button", "选择文件夹");
    chooseButton.addEventListener("click", () => void this.chooseScreenshotDirectory());
    const resetButton = element("button", "ghost-button", "恢复默认") as HTMLButtonElement;
    resetButton.disabled = !this.preferences?.saveDirectory;
    resetButton.addEventListener("click", () => {
      void this.save({ saveDirectory: null });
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
    const shortcut = this.preferences?.shortcut ?? null;
    const recordLabel = this.shortcutRecorder.ready ? "请按快捷键…" : "准备录入…";
    const recordButton = element(
      "button",
      `ghost-button shortcut-record-button${recording ? " recording" : ""}`,
      recording ? recordLabel : formatShortcut(shortcut),
    );
    recordButton.disabled = this.shortcutBusy;
    const recordingLabel = this.shortcutRecorder.ready ? "请按快捷键，Escape 取消" : "正在准备快捷键录入";
    recordButton.setAttribute("aria-label", recording ? recordingLabel : "录入截图全局快捷键");
    recordButton.setAttribute("aria-pressed", String(recording));
    recordButton.addEventListener("click", () => void (recording ? this.cancelShortcutRecording() : this.startShortcutRecording()));
    const clearButton = element("button", "ghost-button", "清除") as HTMLButtonElement;
    clearButton.disabled = !shortcut || this.shortcutBusy || recording;
    clearButton.addEventListener("click", () => void this.saveShortcut(null));
    shortcutActions.append(recordButton, clearButton);
    const hint = element("p", "shortcut-hint", this.shortcutFeedback ?? (recording ? "包含 ⌘、⌃ 或 ⌥，按 Escape 取消；⌘V 留给记忆链。" : "点击录入；Deskmon 运行时可在其他应用中使用。"));
    hint.setAttribute("aria-live", "polite");
    const shortcutStatus = this.shortcutStatus;
    shortcutControl.append(shortcutActions, hint);
    if (shortcutStatus?.error) shortcutControl.append(element("p", "shortcut-error", `快捷键状态：${shortcutStatus.error}`));
    if (shortcut && !shortcutStatus?.active && !recording) {
      const retryButton = element("button", "ghost-button", "重新启用") as HTMLButtonElement;
      retryButton.disabled = this.shortcutBusy;
      retryButton.addEventListener("click", () => void this.saveShortcut(shortcut));
      shortcutControl.append(retryButton);
    }
    shortcutField.append(shortcutControl);
    fields.append(shortcutField);
    this.element.replaceChildren(header, fields);
  }

  private async chooseScreenshotDirectory(): Promise<void> {
    try {
      const directory = await invoke<string | null>("choose_screenshot_directory");
      if (directory) {
        void this.save({ saveDirectory: directory });
      }
    } catch (error) {
      this.reportError(String(error));
    }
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
    if (this.shortcutRecorder.ready) this.element.querySelector<HTMLButtonElement>(".shortcut-record-button")?.focus();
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
    void this.saveShortcut(shortcut, true);
  }

  private async saveShortcut(shortcut: string | null, finishRecording = false): Promise<void> {
    this.shortcutBusy = true;
    this.shortcutFeedback = null;
    const restoring = finishRecording ? this.shortcutRecorder.cancel() : null;
    this.render();
    try {
      if (restoring) {
        await restoring.catch((error) => {
          // A failed restoration still permits replacing the conflicting old binding.
          this.shortcutFeedback = String(error);
        });
      }
      await this.save({ shortcut }, message => { this.shortcutFeedback = message; });
    } finally {
      this.shortcutBusy = false;
      this.render();
    }
  }
}
