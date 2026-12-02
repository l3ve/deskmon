export interface ScreenshotPreferences {
  saveDirectory: string | null;
  shortcut: string | null;
}

export interface ScreenshotShortcutStatus {
  active: boolean;
  recording: boolean;
  error: string | null;
}
