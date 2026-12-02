import { invoke } from "@tauri-apps/api/core";

export interface SkillEntry {
  id: string;
  name: string;
  description: string;
  path: string;
  enabled: boolean;
  unavailable: string | null;
}

export const SKILLS_CHANGED_EVENT = "deskmon-assistant-skills";

export function listSkills(): Promise<SkillEntry[]> {
  return invoke<SkillEntry[]>("assistant_list_skills");
}
