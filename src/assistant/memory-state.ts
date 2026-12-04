export type MemoryScope = { kind: "global" } | {
  kind: "project"; id: number; name: string; path?: string | null;
};

export type MemoryScopeTarget = { kind: "global" } | { kind: "project"; id: number } | {
  kind: "newProject"; name: string; path?: string | null;
};

export interface MemoryCandidate {
  id: number;
  text: string;
  confidence: number;
  available: boolean;
  updatedAt: number;
  source: "auto" | "manual" | "edited";
}

export interface MemoryTopic {
  id: number;
  scope: MemoryScope;
  title: string;
  condition?: string | null;
  candidates: MemoryCandidate[];
  revoked: MemoryCandidate[];
}

export interface MemorySnapshot {
  revision: number;
  scopes: MemoryScope[];
  topics: MemoryTopic[];
  canUndo: boolean;
  canUndoOrganization: boolean;
  candidateRedirects?: Record<number, number>;
}

export type MemoryAction = { type: "replace"; id: number; text: string }
  | { type: "confidence"; id: number; value: number }
  | { type: "move" | "moveReplace"; id: number; scope: MemoryScopeTarget }
  | { type: "delete"; id: number }
  | { type: "undo" | "undoOrganization" };

export interface MemoryOrganizationPreview {
  id: string;
  before: MemoryTopic[];
  after: MemoryTopic[];
  sources: Record<number, number[]>;
}

export interface SavedMemory {
  topicId: number;
  candidateId: number;
  text: string;
}

export interface MemoryFeedback {
  saved: SavedMemory[];
  error?: string | null;
}

export interface MemoryDecision {
  id: number;
  topic: string;
  text: string;
}

export interface MemorySaveResult {
  saved: SavedMemory[];
  pending: MemoryDecision[];
}

export interface MemoryFocus {
  scope: string;
  topicId: number | null;
}

export function memoryScopeKey(scope: MemoryScope): string {
  return scope.kind === "global" ? "global" : `project:${scope.id}`;
}

export function scopedMemoryTopics(snapshot: MemorySnapshot, scope: string): MemoryTopic[] {
  return snapshot.topics.filter(topic => memoryScopeKey(topic.scope) === scope);
}

export function resolveMemoryLink(
  snapshot: MemorySnapshot,
  saved: Pick<SavedMemory, "topicId" | "candidateId">,
): Pick<SavedMemory, "topicId" | "candidateId"> {
  const candidateId = snapshot.candidateRedirects?.[saved.candidateId] ?? saved.candidateId;
  const topic = snapshot.topics.find(item => item.candidates.some(candidate => candidate.id === candidateId));
  return { topicId: topic?.id ?? saved.topicId, candidateId };
}

export function reconcileMemoryFocus(
  snapshot: MemorySnapshot,
  current: MemoryFocus,
  previous?: MemorySnapshot | null,
  requestedTopic?: number,
): MemoryFocus {
  const requested = snapshot.topics.find(topic => topic.id === requestedTopic);
  if (requested) return { scope: memoryScopeKey(requested.scope), topicId: requested.id };

  const scope = snapshot.scopes.some(item => memoryScopeKey(item) === current.scope) ? current.scope : "global";
  const topics = scopedMemoryTopics(snapshot, scope);
  if (!topics.length) return { scope, topicId: null };
  if (topics.some(topic => topic.id === current.topicId)) return { scope, topicId: current.topicId };

  const previousIndex = previous
    ? scopedMemoryTopics(previous, scope).findIndex(topic => topic.id === current.topicId)
    : 0;
  const nextIndex = Math.min(Math.max(previousIndex, 0), topics.length - 1);
  return { scope, topicId: topics[nextIndex].id };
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
