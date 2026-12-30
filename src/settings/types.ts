import type { Dimensions } from "../geometry";
import type { CliInstallationState } from "../notifications/cliTypes";
import type { NotificationPosition } from "../notifications";
import type { PetLayout, PetPreferences } from "../pet/types";
import type { ScreenshotPreferences, ScreenshotShortcutStatus } from "../screenshot/types";

interface Settings extends PetPreferences {
  notificationPosition: NotificationPosition;
  screenshot: ScreenshotPreferences;
}

export interface PreferencesPatch extends Partial<Pick<PetPreferences, "petSize" | "activityLevel" | "alwaysOnTop" | "customActivityArea">> {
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
