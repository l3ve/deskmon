import { invoke } from "@tauri-apps/api/core";

export interface SkillEntry {
  id: string;
  name: string;
  description: string;
  path: string;
  enabled: boolean;
  unavailable: string | null;
  evolution?: SkillEvolution;
}

export interface SkillVersion {
  id: string;
  at: number;
  reason: string;
}

export interface SkillReviewStatus {
  status: "pending" | "missingData" | "missingCapability" | "failed" | "passed";
  reason?: string;
}

export interface SkillEvolution {
  automatic: boolean;
  current: SkillVersion | null;
  history: SkillVersion[];
  candidate: { id: string; reason: string; review: SkillReviewStatus } | null;
}

export interface SkillReview {
  reason: string;
  review: SkillReviewStatus;
  changes: { path: string; before: string | null; after: string | null }[];
}

export const SKILLS_CHANGED_EVENT = "deskmon-assistant-skills";

export function listSkills(includeEvolution = false): Promise<SkillEntry[]> {
  return invoke<SkillEntry[]>("assistant_list_skills", { includeEvolution });
}
