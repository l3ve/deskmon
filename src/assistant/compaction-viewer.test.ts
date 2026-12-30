// @vitest-environment jsdom

import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { mountAssistant } from "./index";
import { CONVERSATION_STATE_EVENT, type ConversationSnapshot } from "./conversation";

const snapshot: ConversationSnapshot = {
  revision: 1, scopeId: 12, presentation: "full", presentationRevision: 1,
  target: null, targetRevision: 0, submitting: false, keyConfigured: true,
  providerName: "DeepSeek", messages: [], replyRunning: false, error: null,
  attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
  contextRevision: 1, canCompact: true, compacting: false, compactionResultId: 4,
  contextLimit: null, rejectedDraft: null, draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
};

const result = {
  id: 4,
  summaries: [
    { fragmentId: 1, summary: "退款期限" },
    { fragmentId: 2, summary: "申请材料" },
  ],
  messages: [
    { kind: "text", turn: 2, message: 1, role: "user", ranges: [
      { byteOffset: 0, fragmentId: 1, text: "重复🙂。" },
      { byteOffset: 13, fragmentId: 2, text: "重复🙂。" },
    ] },
    { kind: "tool", turn: 5, message: 1, fragmentId: 1, name: "read_file" },
    { kind: "text", turn: 8, message: 1, role: "assistant", ranges: [
      { byteOffset: 0, fragmentId: 1, text: "仍按原期限计算。" },
    ] },
  ],
};

const scrollIntoView = vi.fn();

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", undefined);
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; this.dispatchEvent(new Event("close")); };
  Element.prototype.scrollIntoView = scrollIntoView;
  scrollIntoView.mockClear();
  mockWindows("assistant");
});

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
  vi.unstubAllGlobals();
});

function mount(backend: (command: string, args?: unknown) => unknown): HTMLElement {
  mockIPC(backend, { shouldMockEvents: true });
  const root = document.createElement("main");
  document.body.replaceChildren(root);
  mountAssistant(root);
  return root;
}

function button(root: ParentNode, label: string): HTMLButtonElement {
  const control = [...root.querySelectorAll("button")].find(item => (item.getAttribute("aria-label") ?? item.textContent) === label);
  expect(control).toBeDefined();
  return control!;
}

test("the full conversation follows a summary through its fragment to exact positions and reads tool details on demand", async () => {
  const backend = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return snapshot;
    if (command === "assistant_compaction_view") return { title: null, expiresAt: null, notice: null, result };
    if (command === "assistant_compaction_view_tool") return { arguments: '{"path":"note.txt"}', result: "保存的工具结果" };
    if (["assistant_archives", "assistant_list_skills"].includes(command)) return [];
    return undefined;
  });
  const root = mount(backend);
  await vi.waitFor(() => expect(button(root, "查看压缩结果").hidden).toBe(false));
  expect(button(root, "查看压缩结果").closest("details")?.open).toBe(false);
  root.querySelector<HTMLElement>('summary[aria-label="上下文用量"]')!.click();
  button(root, "查看压缩结果").click();
  await vi.waitFor(() => expect(root.querySelector("dialog[open]")?.textContent).toContain("退款期限"));
  const dialog = root.querySelector<HTMLDialogElement>("dialog[open]")!;
  const summaries = dialog.querySelector('[aria-label="片段摘要"]')!;
  const fragment = dialog.querySelector('[aria-label="内容片段"]')!;
  const original = dialog.querySelector('[aria-label="对话原文"]')!;
  const choices = [...summaries.querySelectorAll<HTMLElement>('[role="button"]')];
  expect(choices.map(choice => choice.textContent)).toEqual(["#01退款期限", "#02申请材料"]);
  const repeated = [...original.querySelectorAll<HTMLElement>('[role="button"]')].filter(node => node.textContent === "重复🙂。");
  expect(repeated.map(node => node.dataset.highlighted)).toEqual(["true", "false"]);
  expect(fragment.textContent).toContain("仍按原期限计算。");

  [...fragment.querySelectorAll<HTMLElement>('[role="button"]')].find(node => node.textContent?.includes("仍按原期限计算。"))!.click();
  expect(original.querySelector('[role="button"][aria-pressed="true"]')?.textContent).toBe("仍按原期限计算。");
  expect(repeated[0].dataset.highlighted).toBe("true");
  expect(scrollIntoView).toHaveBeenCalled();

  repeated[1].click();
  expect(choices[1].getAttribute("aria-pressed")).toBe("true");
  expect(fragment.textContent).not.toContain("仍按原期限计算。");
  expect(repeated.map(node => node.dataset.highlighted)).toEqual(["false", "true"]);
  expect(backend).not.toHaveBeenCalledWith("assistant_compaction_view_tool", expect.anything());
  button(original, "展开工具记录 read_file").click();
  await vi.waitFor(() => expect(original.textContent).toContain("保存的工具结果"));
  expect(backend).toHaveBeenCalledWith("assistant_compaction_view_tool", {
    source: { kind: "current", id: 12 }, position: { resultId: 4, turn: 5, message: 1 },
  });
  expect(backend).not.toHaveBeenCalledWith("assistant_send", expect.anything());
  expect(backend).not.toHaveBeenCalledWith("assistant_compact", expect.anything());
  expect(dialog.querySelector('[contenteditable="true"], textarea, input')).toBeNull();
  button(dialog, "关闭").click();
});

test("the archive viewer replaces pending content and clears the timeline on loss of the archive", async () => {
  const entry = { id: 42, startedAt: 1, endedAt: 2, title: "退款归档", error: null, status: "pending" };
  const expiresAt = Date.now() + 60000;
  let archives = [entry];
  let openTool: ((value: unknown) => void) | undefined;
  const backend = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return snapshot;
    if (command === "assistant_archives") return archives;
    if (command === "assistant_list_skills") return [];
    if (command === "assistant_compaction_view") return {
      title: entry.title, expiresAt, notice: entry.status === "pending" ? "归档正在压缩…" : null,
      result: entry.status === "pending" ? null : result,
    };
    if (command === "assistant_compaction_view_tool") return new Promise(resolve => { openTool = resolve; });
    return undefined;
  });
  const root = mount(backend);
  await vi.waitFor(() => expect(backend).toHaveBeenCalledWith("assistant_archives", expect.anything()));
  button(root, "对话归档").click();
  await vi.waitFor(() => button(root, "查看压缩结果 退款归档"));
  button(root, "查看压缩结果 退款归档").click();
  const dialog = root.querySelector<HTMLDialogElement>('.compaction-viewer[open]')!;
  await vi.waitFor(() => expect(dialog.textContent).toContain("归档正在压缩…"));
  expect(backend).toHaveBeenCalledWith("assistant_compaction_view", { source: { kind: "archive", id: 42 } });
  entry.status = "ready";
  await emit("deskmon-assistant-archives", {});
  await vi.waitFor(() => expect(dialog.textContent).toContain("仍按原期限计算。"));
  button(dialog, "展开工具记录 read_file").click();
  await vi.waitFor(() => expect(openTool).toBeDefined());

  archives = [];
  await emit("deskmon-assistant-archives", {});
  await vi.waitFor(() => expect(dialog.textContent).toContain("归档已失效"));
  openTool?.({ arguments: null, result: "迟到的工具结果" });
  await Promise.resolve();
  expect(dialog.textContent).not.toMatch(/迟到的工具结果|仍按原期限计算/);
  button(dialog, "关闭").click();
});

test("a late read of the previous result cannot replace the three columns of a newly committed result", async () => {
  let read = 0;
  let finishOld: ((value: unknown) => void) | undefined;
  const view = { title: null, expiresAt: null, notice: null, result };
  const backend = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return snapshot;
    if (["assistant_archives", "assistant_list_skills"].includes(command)) return [];
    if (command === "assistant_compaction_view") {
      read += 1;
      if (read === 1) return view;
      if (read === 2) return new Promise(resolve => { finishOld = resolve; });
      return {
        ...view,
        result: {
          id: 5, summaries: [{ fragmentId: 3, summary: "新摘要" }],
          messages: [{ kind: "text", turn: 1, message: 1, role: "user", ranges: [
            { byteOffset: 0, fragmentId: 3, text: "新原文" },
          ] }],
        },
      };
    }
    return undefined;
  });
  const root = mount(backend);
  await vi.waitFor(() => expect(button(root, "查看压缩结果").hidden).toBe(false));
  button(root, "查看压缩结果").click();
  const dialog = root.querySelector<HTMLDialogElement>("dialog[open]")!;
  await vi.waitFor(() => expect(dialog.textContent).toContain("退款期限"));
  await emit(CONVERSATION_STATE_EVENT, { ...snapshot, revision: 2, compacting: true });
  await vi.waitFor(() => expect(finishOld).toBeDefined());
  expect(dialog.textContent).toContain("退款期限");
  await emit(CONVERSATION_STATE_EVENT, { ...snapshot, revision: 3, compactionResultId: 5 });
  await vi.waitFor(() => expect(dialog.textContent).toContain("新摘要"));
  finishOld?.(view);
  await Promise.resolve();
  expect(dialog.querySelector('[aria-label="内容片段"]')?.textContent).toContain("新原文");
  expect(dialog.querySelector('[aria-label="对话原文"]')?.textContent).toContain("新原文");
  expect(dialog.textContent).not.toContain("退款期限");
  button(dialog, "关闭").click();
});
