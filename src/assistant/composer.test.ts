// @vitest-environment jsdom

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, test, vi } from "vitest";
import { DraftComposer } from "./composer";
import { ConversationDraft, type ConversationSnapshot } from "./conversation";

afterEach(clearMocks);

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
