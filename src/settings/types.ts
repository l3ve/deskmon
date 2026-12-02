import type { AssistantPreferences, AssistantPreferencesPatch } from "../assistant/preferences";
import type { CountdownMinutesRange, CountdownPreferences, CountdownSnapshot } from "../countdown/types";
import type { Dimensions } from "../geometry";
import type { CliInstallationState } from "../notifications/cliTypes";
import type { PetLayout, PetPreferences } from "../pet/types";
import type { ScreenshotPreferences, ScreenshotShortcutStatus } from "../screenshot/types";

export interface Settings extends AssistantPreferences, PetPreferences {
  countdown: CountdownPreferences;
  screenshot: ScreenshotPreferences;
}

export interface PreferencesPatch extends AssistantPreferencesPatch,
  Partial<Pick<PetPreferences, "petSize" | "activityLevel" | "alwaysOnTop" | "customActivityArea">> {
  countdown?: CountdownPreferences;
  screenshot?: Partial<ScreenshotPreferences>;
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
  countdown: CountdownSnapshot;
  countdownMinutesRange: CountdownMinutesRange;
  screenshotDirectory: string;
  screenshotShortcutStatus: ScreenshotShortcutStatus;
  cliInstallationState: CliInstallationState;
}
