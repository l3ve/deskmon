import type { CountdownSnapshot } from "../countdown/types";
import type { Dimensions, Point, Rect } from "../geometry";

export type PetSize = "small" | "medium" | "large";
export type ActivityLevel = "quiet" | "standard" | "lively";

export interface PetPreferences {
  petSize: PetSize;
  activityLevel: ActivityLevel;
  alwaysOnTop: boolean;
  petVisible: boolean;
  movementPaused: boolean;
  customActivityArea: Rect | null;
  lastPosition: Point | null;
}

export type PetWindowPreferences = Pick<PetPreferences, "activityLevel" | "alwaysOnTop" | "petVisible" | "movementPaused">;

export interface MonitorPayload {
  name: string | null;
  position: Point;
  size: Dimensions;
  workArea: Rect;
  scaleFactor: number;
}

export interface PetLayout {
  monitors: MonitorPayload[];
  activityArea: Rect;
  defaultActivityArea: Rect;
  petDimensions: Dimensions;
  petWindowDimensions: Dimensions;
  activityAreaMinimumDimensions: Dimensions;
  petPosition: Point;
}

export interface PetBootstrapPayload extends PetLayout {
  settings: PetWindowPreferences;
  countdown: CountdownSnapshot;
}

export interface WindowFramePayload {
  position: Point;
  size: Dimensions;
  cursor: Point;
  windowFocused?: boolean;
  otherApplicationActive?: boolean;
}
