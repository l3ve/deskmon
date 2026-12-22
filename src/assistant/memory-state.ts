export const memoryTypes = ["个人背景", "偏好与习惯", "持续事项", "常用做法"] as const;
export type MemoryType = typeof memoryTypes[number];

export interface MemorySection {
  memoryType: MemoryType;
  text: string;
}

export interface MemorySections {
  revision: number;
  sections: MemorySection[];
  organizing?: boolean;
}

export type MemoryOrganizationOutcome = "applied" | "unchanged" | "busy";

export interface MemoryFeedback {
  saved: { text: string; memoryType?: MemoryType }[];
  error?: string | null;
  notice?: string | null;
}

export function validMemorySelection(text: string, start: number, end: number): { start: number; end: number } | null {
  if (start < 0 || end <= start || end > text.length || !text.slice(start, end).trim()) return null;
  return splitSurrogate(text, start) || splitSurrogate(text, end) ? null : { start, end };
}

function splitSurrogate(text: string, offset: number): boolean {
  const before = text.charCodeAt(offset - 1);
  const after = text.charCodeAt(offset);
  return before >= 0xd800 && before <= 0xdbff && after >= 0xdc00 && after <= 0xdfff;
}
