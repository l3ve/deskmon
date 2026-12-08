// @vitest-environment jsdom

import { expect, test, vi } from "vitest";
import { DraftComposer } from "./composer";

test("handoff waits for the committed composition and restores its range", async () => {
  const changed = vi.fn();
  const submit = vi.fn();
  const source = new DraftComposer(changed, submit);
  const destination = new DraftComposer(() => {}, () => {});
  document.body.replaceChildren(source.root, destination.root);
  source.focus();
  const input = source.root.querySelector<HTMLElement>('[role="textbox"]')!;

  input.dispatchEvent(new CompositionEvent("compositionstart"));
  input.textContent = "ni";
  input.dispatchEvent(new InputEvent("input", { isComposing: true }));
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true }));
  expect(submit).not.toHaveBeenCalled();
  expect(changed).not.toHaveBeenCalled();

  const handoff = source.finishComposition();
  input.textContent = "你好";
  input.dispatchEvent(new CompositionEvent("compositionend"));
  input.dispatchEvent(new InputEvent("input"));
  await handoff;
  expect(source.draft).toEqual([{ type: "text", text: "你好" }]);

  destination.restoreDraft([...source.draft], { start: 1, end: 2 });
  destination.focus();
  expect(window.getSelection()?.toString()).toBe("好");
});
