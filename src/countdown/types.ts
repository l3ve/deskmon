export interface CountdownPreferences {
  minutes: number;
}

export interface CountdownMinutesRange {
  min: number;
  max: number;
}

export interface CountdownSnapshot {
  isRunning: boolean;
  minutes: number | null;
  durationSeconds: number;
  remainingSeconds: number;
  endsAtMs: number | null;
}
