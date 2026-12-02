import type { ToolPermissions } from "./permissions";

export interface AssistantPreferences {
  assistantSystemPrompt: string;
  assistantToolPermissions: ToolPermissions;
}

export interface AssistantPreferencesPatch {
  assistantSystemPrompt?: string | null;
  assistantToolPermissions?: Partial<ToolPermissions>;
}
