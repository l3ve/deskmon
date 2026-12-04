import { describe, expect, it } from "vitest";
import { reconcileMemoryFocus, resolveMemoryLink, validMemorySelection, type MemorySnapshot } from "./memory-state";

const deskmon = { kind: "project", id: 2, name: "Deskmon" } as const;
const globalScope = { kind: "global" } as const;

function snapshot(...topics: number[]): MemorySnapshot {
  return {
    revision: 1,
    scopes: [globalScope, deskmon],
    topics: topics.map(id => ({ id, scope: id === 1 ? globalScope : deskmon,
      title: String(id), candidates: [], revoked: [] })),
    canUndo: false,
    canUndoOrganization: false,
  };
}

describe("assistant memory selection", () => {
  it("preserves UTF-16 offsets after an emoji and across lines", () => {
    expect(validMemorySelection("🐾\n给国内同事用中文", 3, 9)).toEqual({ start: 3, end: 9 });
  });

  it("rejects half of a surrogate pair, a whitespace range, and stale offsets", () => {
    expect(validMemorySelection("🐾 偏好", 1, 5)).toBeNull();
    expect(validMemorySelection("🐾 偏好", 2, 3)).toBeNull();
    expect(validMemorySelection("🐾 偏好", 2, 6)).toBeNull();
  });
});

describe("assistant memory focus", () => {
  it("opens the project and topic referenced by a save notification", () => {
    expect(reconcileMemoryFocus(snapshot(1, 2, 3), { scope: "global", topicId: 1 }, snapshot(1), 3))
      .toEqual({ scope: "project:2", topicId: 3 });
  });

  it("opens a saved candidate at its new topic after organization merges it", () => {
    const reorganized = snapshot(1, 4);
    reorganized.topics[1].candidates.push({
      id: 10, text: "提交说明用中文", confidence: 100, available: true, updatedAt: 1, source: "auto",
    });
    reorganized.candidateRedirects = { 11: 10 };
    expect(resolveMemoryLink(reorganized, { topicId: 2, candidateId: 11 }))
      .toEqual({ topicId: 4, candidateId: 10 });
  });

  it("selects the adjacent topic when deleting the selected one", () => {
    expect(reconcileMemoryFocus(snapshot(1, 2, 4), { scope: "project:2", topicId: 3 }, snapshot(1, 2, 3, 4)))
      .toEqual({ scope: "project:2", topicId: 4 });
    expect(reconcileMemoryFocus(snapshot(1), { scope: "project:2", topicId: 2 }, snapshot(1, 2)))
      .toEqual({ scope: "project:2", topicId: null });
  });
});
