// @vitest-environment jsdom

import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, test, vi } from "vitest";
import { DraftComposer } from "./composer";
import { CONVERSATION_STATE_EVENT, PRESENTATION_HANDOFF_EVENT, ConversationDraft, type ConversationSnapshot } from "./conversation";
import { mountAssistant } from "./index";

afterEach(clearMocks);

test("searches ready archives, restores the mention in the other composer and marks it expired", () => {
  const source = new DraftComposer(() => {}, () => {});
  const popup = document.createElement("div");
  const destination = new DraftComposer(() => {}, () => {}, undefined, popup);
  const archives = [
    { id: 7, title: "退款方案", startedAt: 1, endedAt: 1735732800000, status: "ready" as const, error: null },
    { id: 8, title: null, startedAt: 1, endedAt: 2, status: "pending" as const, error: null },
  ];
  document.body.replaceChildren(source.root, destination.root, popup);
  source.setArchives(archives);
  destination.setArchives(archives);
  source.root.querySelector<HTMLElement>('[role="textbox"]')!.tabIndex = 0;
  source.focus();
  source.restoreDraft([{ type: "text", text: "继续 @退款" }]);
  const options = source.root.querySelectorAll<HTMLButtonElement>('[role="option"]');
  expect(options).toHaveLength(1);
  expect(options[0].textContent).toContain("退款方案");
  expect(options[0].textContent).toContain("2025");
  options[0].click();

  destination.restoreDraft([...source.draft]);
  expect(destination.draft).toEqual([{ type: "text", text: "继续 " }, { type: "archive", id: 7 }]);
  expect(destination.root.querySelector("[data-archive-id]")?.textContent).toContain("退款方案");
  destination.setArchives([]);
  expect(destination.root.querySelector("[data-archive-id]")?.classList.contains("is-unavailable")).toBe(true);
  expect(destination.draft[destination.draft.length - 1]).toEqual({ type: "archive", id: 7 });
});

test("handoff waits for the committed composition and restores its range", async () => {
  const changed = vi.fn();
  const submit = vi.fn();
  const source = new DraftComposer(changed, submit);
  const destination = new DraftComposer(() => {}, () => {});
  document.body.replaceChildren(source.root, destination.root);
  source.focus();
  const input = source.root.querySelector<HTMLElement>('[role="textbox"]')!;

  expect(input.dataset.empty).toBe("true");
  input.dispatchEvent(new CompositionEvent("compositionstart"));
  expect(input.dataset.empty).toBe("false");
  input.textContent = "ni";
  input.dispatchEvent(new InputEvent("input", { isComposing: true }));
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true }));
  expect(submit).not.toHaveBeenCalled();
  expect(changed).not.toHaveBeenCalled();

  const handoff = source.finishComposition();
  input.textContent = "你好";
  input.dispatchEvent(new CompositionEvent("compositionend"));
  input.dispatchEvent(new InputEvent("input"));
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
  expect(submit).not.toHaveBeenCalled();
  await handoff;
  expect(input.dataset.empty).toBe("false");
  expect(source.draft).toEqual([{ type: "text", text: "你好" }]);

  destination.restoreDraft([...source.draft], { start: 1, end: 2 });
  destination.focus();
  expect(window.getSelection()?.toString()).toBe("好");
});

test("canceling composition in an empty editor restores the placeholder", async () => {
  const changed = vi.fn();
  const editor = new DraftComposer(changed, () => {});
  document.body.replaceChildren(editor.root);
  const input = editor.root.querySelector<HTMLElement>('[role="textbox"]')!;

  input.dispatchEvent(new CompositionEvent("compositionstart"));
  input.textContent = "ni";
  input.dispatchEvent(new InputEvent("input", { isComposing: true }));
  expect(input.dataset.empty).toBe("false");

  const canceled = editor.finishComposition();
  input.textContent = "";
  input.dispatchEvent(new CompositionEvent("compositionend"));
  await canceled;

  expect(input.dataset.empty).toBe("true");
  expect(editor.draft).toEqual([]);
  expect(changed).not.toHaveBeenCalled();
});

test("a cursor move queued before submit clears the draft does not restore sent text", async () => {
  const backend = vi.fn(() => { throw new Error("the sent text must stay cleared"); });
  mockIPC(backend);
  const editor = new DraftComposer(() => sync.changed(), () => {}, () => sync.selectionChanged());
  const sync = new ConversationDraft("full", editor, () => {});
  document.body.replaceChildren(editor.root);
  const snapshot: ConversationSnapshot = {
    revision: 3, scopeId: 1, presentation: "full", presentationRevision: 3,
    target: null, targetRevision: 3, submitting: true, keyConfigured: true,
    providerName: null, messages: [], replyRunning: false, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 0, canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
    draft: { parts: [{ type: "text", text: "已发送" }], selection: { start: 3, end: 3 }, revision: 1 },
  };
  sync.accept(snapshot);
  const input = editor.root.querySelector<HTMLElement>('[role="textbox"]')!;
  input.tabIndex = 0;
  editor.focus();

  const text = input.firstChild!;
  window.getSelection()!.collapse(text, 1);
  document.dispatchEvent(new Event("selectionchange"));
  expect(editor.currentSelection).toEqual({ start: 1, end: 1 });
  sync.accept({
    ...snapshot, revision: 4, submitting: false, replyRunning: true,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 2 },
  });

  await sync.release(3);
  expect(editor.draft).toEqual([]);
  expect(backend).not.toHaveBeenCalled();
});

test("screenshot handoff returns an already open editor to the end of its draft", async () => {
  const original = [{ type: "text", text: "请看🎨" }] as const;
  const snapshot: ConversationSnapshot = {
    revision: 1, scopeId: 2, presentation: "full", presentationRevision: 3,
    target: null, targetRevision: 0, submitting: false, keyConfigured: true,
    providerName: "DeepSeek", messages: [], replyRunning: true, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 0, canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
    draft: { parts: [...original], selection: { start: 0, end: 0 }, revision: 1 },
  };
  const backend = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return snapshot;
    if (command === "assistant_list_skills") return [];
    return undefined;
  });
  mockIPC(backend, { shouldMockEvents: true });
  mockWindows("assistant");
  const root = document.createElement("main");
  document.body.replaceChildren(root);
  mountAssistant(root);
  const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
  input.tabIndex = 0;
  await vi.waitFor(() => expect(input.textContent).toBe("请看🎨"));
  await emit(PRESENTATION_HANDOFF_EVENT, { id: 4, presentation: "full", presentationRevision: 3 });
  await vi.waitFor(() => expect(backend).toHaveBeenCalledWith("assistant_complete_presentation_handoff", {
    id: 4, presentationRevision: 3, ready: true,
  }));
  expect(input.getAttribute("aria-readonly")).toBe("true");

  await emit(CONVERSATION_STATE_EVENT, {
    ...snapshot, revision: 2, presentationRevision: 4, targetRevision: 1, target: { kind: "editor" },
    attachments: [{ id: 8, name: "截图 8.png", path: "/cache/screenshot.png", kind: "image", sent: false, unavailable: false }],
    draft: { parts: [...original, { type: "attachment", id: 8 }], selection: { start: 5, end: 5 }, revision: 2 },
  });

  expect(input.getAttribute("aria-readonly")).toBe("false");
  expect(input.querySelector('[data-attachment-id="8"]')?.textContent).toContain("截图 8.png");
  expect(document.activeElement).toBe(input);
  expect(window.getSelection()?.anchorNode).toBe(input.lastChild?.firstChild);
  expect(window.getSelection()?.anchorOffset).toBe(1);
  expect(backend.mock.calls.some(([command]) => command === "assistant_send")).toBe(false);
  root.remove();
});
