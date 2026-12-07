// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { mountAssistant } from "./index";

Element.prototype.scrollIntoView = vi.fn();

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

it("通过聊天里的资料集开关切换，并使用回答中的引用打开本机原文", async () => {
  const excerpt = "<b>订单 ZK42</b>\n酒店 15:00 入住。";
  let snapshot = {
    revision: 1,
    scopeId: 1,
    keyConfigured: true,
    providerName: "DeepSeek",
    documentCollectionEnabled: true,
    messages: [{
      role: "assistant",
      replyId: 7,
      text: "酒店 15:00 入住。[资料1]",
      completed: true,
      documentCitations: [{
        id: 1, relativePath: "travel/hotel.md",
        location: { kind: "lines", heading: "入住说明", startLine: 4, endLine: 5 },
        excerpt,
      }],
    }],
    replyRunning: false,
    attachments: [],
    contextRevision: 1,
  };
  const receive = vi.fn((command: string) => {
    switch (command) {
      case "assistant_snapshot": return snapshot;
      case "assistant_list_skills": return [];
      case "document_collection_status": return {
        revision: 1,
        directory: "/Users/example/materials",
        enabledByDefault: true,
        updating: true,
        usable: true,
        error: null,
        files: { readableCount: 1, issues: [] },
      };
      case "assistant_set_document_collection_enabled":
        snapshot = { ...snapshot, revision: snapshot.revision + 1, documentCollectionEnabled: false };
        return undefined;
      case "document_collection_open_citation":
        throw "原文件当前无法打开，仍可查看回答使用的原文";
      default: return undefined;
    }
  });
  mockIPC(receive, { shouldMockEvents: true });
  mockWindows("assistant");
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);

  await vi.waitFor(() => expect(root.textContent).toContain("资料集更新中"));
  const toggle = [...root.querySelectorAll("button")].find(button => button.textContent === "资料集")!;
  expect(toggle.getAttribute("aria-pressed")).toBe("true");
  toggle.click();
  await vi.waitFor(() => expect(toggle.getAttribute("aria-pressed")).toBe("false"));
  expect(receive).toHaveBeenCalledWith("assistant_set_document_collection_enabled", { scopeId: 1, enabled: false });

  const source = root.querySelector<HTMLDetailsElement>("article details")!;
  source.querySelector("summary")!.click();
  expect(source.open).toBe(true);
  expect(source.textContent).toContain("travel/hotel.md");
  expect(source.textContent).toContain("入住说明");
  expect(source.textContent).toContain("第 4–5 行");
  expect(source.querySelector("pre")?.textContent).toBe(excerpt);
  expect(source.querySelector("b")).toBeNull();
  source.querySelector("button")!.click();
  await vi.waitFor(() => expect(source.textContent).toContain("原文件当前无法打开"));
  expect(receive).toHaveBeenCalledWith("document_collection_open_citation", { replyId: 7, citationId: 1 });

  await emit("deskmon-assistant-state", { ...snapshot, revision: snapshot.revision + 1 });
  expect(source.open).toBe(true);
  expect(source.querySelector("pre")?.textContent).toBe(excerpt);
});
