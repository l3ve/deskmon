export type PetSize = "small" | "medium" | "large";
export type ActivityLevel = "quiet" | "standard" | "lively";
export type CliInstallationState = "notInstalled" | "installed" | "updatable" | "conflict";
export interface Point {
  x: number;
  y: number;
}

export interface Dimensions {
  width: number;
  height: number;
}

export interface Rect extends Point, Dimensions {}

export interface Settings {
  assistantToolPermissions: ToolPermissions;
  assistantSystemPrompt: string;
  petSize: PetSize;
  activityLevel: ActivityLevel;
  alwaysOnTop: boolean;
  countdown: CountdownPreferences;
  screenshot: ScreenshotPreferences;
  petVisible: boolean;
  movementPaused: boolean;
  customActivityArea: Rect | null;
  lastPosition: Point | null;
}

export interface ScreenshotPreferences {
  saveDirectory: string | null;
  shortcut: string | null;
}

export interface ScreenshotShortcutStatus {
  active: boolean;
  recording: boolean;
  error: string | null;
}

export interface PreferencesSavePayload {
  settings: Settings;
  screenshotDirectory: string;
  screenshotShortcutStatus: ScreenshotShortcutStatus;
}

export interface CountdownPreferences {
  minutes: number;
}

export interface CountdownMinutesRange {
  min: number;
  max: number;
}

export interface UserPreferences {
  assistantToolPermissions: ToolPermissions;
  assistantSystemPrompt: string | null;
  petSize: PetSize;
  activityLevel: ActivityLevel;
  alwaysOnTop: boolean;
  countdown: CountdownPreferences;
  screenshot: ScreenshotPreferences;
  customActivityArea: Rect | null;
}

export type PermissionLevel = 0 | 1 | 2;
export interface DirectoryPermissionRule {
  path: string;
  level: PermissionLevel;
}
export interface ToolPermissions {
  defaultLevel: PermissionLevel;
  directories: DirectoryPermissionRule[];
}
export interface SessionPermissionGrant {
  id: number;
  path: string;
  kind: "file" | "directory";
  level: PermissionLevel;
}
export interface PermissionSnapshot {
  revision: number;
  grants: SessionPermissionGrant[];
}

export interface MonitorPayload {
  name: string | null;
  position: Point;
  size: Dimensions;
  workArea: Rect;
  scaleFactor: number;
}

export interface CountdownSnapshot {
  isRunning: boolean;
  minutes: number | null;
  durationSeconds: number;
  remainingSeconds: number;
  endsAtMs: number | null;
}

export interface BootstrapPayload {
  settings: Settings;
  monitors: MonitorPayload[];
  activityArea: Rect;
  defaultActivityArea: Rect;
  petDimensions: Dimensions;
  petWindowDimensions: Dimensions;
  petPosition: Point;
  countdown: CountdownSnapshot;
  countdownMinutesRange: CountdownMinutesRange;
  screenshotDirectory: string;
  screenshotShortcutStatus: ScreenshotShortcutStatus;
  cliInstallationState: CliInstallationState;
}

export interface WindowFramePayload {
  position: Point;
  size: Dimensions;
  cursor: Point;
}

export interface RememberItem {
  id: string;
  text: string;
  preview: string;
  truncated: boolean;
}

export interface MemoryChainSummary {
  id: string;
  name: string;
  note: string | null;
  valueCount: number;
  pinned: boolean;
}

export interface RememberSnapshot {
  recent: RememberItem[];
  chains: MemoryChainSummary[];
  error: string | null;
  recentLimit: number;
  chainLimit: number;
}
