import type { AssistantPreferences, AssistantPreferencesPatch } from "../assistant/preferences";
import type { Dimensions } from "../geometry";
import type { CliInstallationState } from "../notifications/cliTypes";
import type { NotificationPosition } from "../notifications";
import type { PetLayout, PetPreferences } from "../pet/types";
import type { ScreenshotPreferences, ScreenshotShortcutStatus } from "../screenshot/types";

export interface Settings extends AssistantPreferences, PetPreferences {
  notificationPosition: NotificationPosition;
  screenshot: ScreenshotPreferences;
}

export interface PreferencesPatch extends AssistantPreferencesPatch,
  Partial<Pick<PetPreferences, "petSize" | "activityLevel" | "alwaysOnTop" | "customActivityArea">> {
  screenshot?: Partial<ScreenshotPreferences>;
  notificationPosition?: NotificationPosition;
}

export interface PreferencesSavePayload {
  settings: Settings;
  screenshotDirectory: string;
  screenshotShortcutStatus: ScreenshotShortcutStatus;
  petWindowDimensions: Dimensions;
  activityAreaMinimumDimensions: Dimensions;
}

export interface SettingsBootstrapPayload extends PetLayout {
  settings: Settings;
  screenshotDirectory: string;
  screenshotShortcutStatus: ScreenshotShortcutStatus;
  cliInstallationState: CliInstallationState;
}
