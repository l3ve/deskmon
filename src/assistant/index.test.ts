// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { mountAssistant } from "./index";
import { CONVERSATION_STATE_EVENT, type ConversationSnapshot } from "./conversation";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
  vi.restoreAllMocks();
});

it("从模型服务直达后保留设置草稿，待审批时回到原卡片", async () => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { this.open = false; };
  Element.prototype.scrollIntoView = vi.fn();
  mockWindows("assistant");
  const state: ConversationSnapshot = {
    revision: 1, scopeId: 3, presentation: "full", presentationRevision: 1,
    target: { kind: "modelService" }, targetRevision: 1, submitting: false,
    keyConfigured: false, providerName: "DeepSeek", messages: [], replyRunning: false, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 1, canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
  };
  const backend = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return state;
    if (command === "assistant_preferences") return {
      assistantSystemPrompt: "初始提示词", assistantToolPermissions: { defaultLevel: 0, directories: [] },
    };
    if (command === "assistant_key_status") return { configured: false, providerName: "DeepSeek" };
    if (command === "assistant_log_status") return { enabled: false, error: null };
    if (["assistant_list_skills", "assistant_archives"].includes(command)) return [];
    return undefined;
  });
  mockIPC(backend, { shouldMockEvents: true });
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);
  const dialog = () => root.querySelector<HTMLDialogElement>("dialog.assistant-drawer[open]");
  const button = (scope: ParentNode, name: string) => [...scope.querySelectorAll("button")]
    .find(node => (node.getAttribute("aria-label") ?? node.textContent) === name)!;
  await vi.waitFor(() => expect(document.activeElement).toBe(dialog()?.querySelector('[type="password"]')));
  const prompt = dialog()!.querySelector("textarea")!;
  await vi.waitFor(() => expect(prompt.value).toBe("初始提示词"));
  prompt.value = "未提交的修改";
  prompt.dispatchEvent(new Event("input"));

  await emit(CONVERSATION_STATE_EVENT, {
    ...state, revision: 2, keyConfigured: true, replyRunning: true,
    approval: { kind: "fileRead", id: 15, path: "/tmp/qa.txt", toolName: "read_file", requiredLevel: 1, directories: [] },
  });
  await vi.waitFor(() => expect(button(dialog()!, "有操作待确认").hidden).toBe(false));
  button(dialog()!, "有操作待确认").click();
  expect(dialog()).toBeNull();
  expect(document.activeElement?.getAttribute("aria-label")).toBe("工具操作授权");
  expect(backend).not.toHaveBeenCalledWith("assistant_resolve_approval", expect.anything());
  button(root, "Agent 设置").click();
  expect(dialog()?.querySelector("textarea")?.value).toBe("未提交的修改");
});

it("修改已被模型拒绝的草稿后收起超限操作并恢复发送", async () => {
  mockWindows("assistant");
  const rejected = [{ type: "text" as const, text: "旧草稿" }];
  const state: ConversationSnapshot = {
    revision: 1, scopeId: 3, presentation: "full", presentationRevision: 1,
    target: null, targetRevision: 1, submitting: false, keyConfigured: true,
    providerName: "DeepSeek", messages: [], replyRunning: false, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 1, canCompact: false, compacting: false, contextLimit: "model",
    rejectedDraft: { id: 8, parts: rejected },
    draft: { parts: rejected, selection: { start: 3, end: 3 }, revision: 1 },
  };
  mockIPC(command => {
    if (command === "assistant_snapshot") return state;
    if (["assistant_list_skills", "assistant_archives"].includes(command)) return [];
    return undefined;
  }, { shouldMockEvents: true });
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);
  const resetButtons = () => [...root.querySelectorAll("button")].filter(button =>
    !button.closest("[hidden]") && (button.getAttribute("aria-label") ?? button.textContent) === "新建对话",
  );
  await vi.waitFor(() => expect(resetButtons()).toHaveLength(2));
  const editor = root.querySelector<HTMLElement>('[role="textbox"][aria-label="消息"]')!;
  editor.textContent = "已缩短";
  editor.dispatchEvent(new Event("input", { bubbles: true }));
  expect(root.querySelector<HTMLButtonElement>('button[aria-label="发送"]')?.disabled).toBe(false);
  expect(resetButtons()).toHaveLength(1);
});

it("追加和渲染流式回复时保留阅读位置，显式定位仍滚动到回复", async () => {
  const scrollIntoView = vi.fn();
  Element.prototype.scrollIntoView = scrollIntoView;
  mockWindows("assistant");
  const question = { role: "user" as const, text: "请整理要点" };
  const state: ConversationSnapshot = {
    revision: 1, scopeId: 3, presentation: "full", presentationRevision: 1,
    target: null, targetRevision: 1, submitting: false, keyConfigured: true,
    providerName: "DeepSeek", messages: [question], replyRunning: false, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 1, canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
  };
  mockIPC(command => {
    if (command === "assistant_snapshot") return state;
    if (["assistant_list_skills", "assistant_archives"].includes(command)) return [];
    return undefined;
  }, { shouldMockEvents: true });
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);
  await vi.waitFor(() => expect(root.querySelector(".assistant-message-text")?.textContent).toBe(question.text));
  const stream = root.querySelector<HTMLElement>(".assistant-stream")!;
  Object.defineProperties(stream, { clientHeight: { value: 400 }, scrollHeight: { value: 600 } });
  stream.scrollTop = 200;

  const reply = { role: "assistant" as const, replyId: 6, text: "正在整理", completed: false };
  await emit(CONVERSATION_STATE_EVENT, { ...state, revision: 2, replyRunning: true, messages: [question, reply] });
  const body = () => root.querySelector('[data-reply-id="6"] .assistant-message-text');
  await vi.waitFor(() => expect(body()?.textContent).toBe(reply.text));

  const completed = { ...reply, text: "整理后的完整回复", completed: true };
  const updated = { ...state, revision: 3, messages: [question, completed] };
  await emit(CONVERSATION_STATE_EVENT, updated);
  await vi.waitFor(() => expect(body()?.textContent).toBe(completed.text));
  expect(stream.scrollTop).toBe(200);
  expect(scrollIntoView).not.toHaveBeenCalled();

  await emit(CONVERSATION_STATE_EVENT, { ...updated, revision: 4, target: { kind: "reply", id: 6 }, targetRevision: 2 });
  await vi.waitFor(() => expect(document.activeElement).toBe(body()?.closest("article")));
  expect(scrollIntoView).toHaveBeenCalledExactlyOnceWith({ block: "start" });
});

it.each([false, true])("发送后展示消息和回复开头，尊重手动滚动（%s）", async manuallyScrolled => {
  const scrollIntoView = vi.fn();
  Element.prototype.scrollIntoView = scrollIntoView;
  mockWindows("assistant");
  const sentMessage = { role: "user" as const, text: "请回复两行" };
  const draft = { parts: [{ type: "text" as const, text: sentMessage.text }], selection: { start: 0, end: 0 }, revision: 1 };
  let state: ConversationSnapshot = {
    revision: 1, scopeId: 3, presentation: "full", presentationRevision: 1,
    target: null, targetRevision: 1, submitting: false, keyConfigured: true,
    providerName: "DeepSeek", messages: [], replyRunning: false, error: null,
    attachments: [], documentCollectionEnabled: false, attachmentConflict: null,
    contextRevision: 1, canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null, draft,
  };
  const update = async (changes: Partial<ConversationSnapshot>) => {
    state = { ...state, ...changes, revision: state.revision + 1 };
    await emit(CONVERSATION_STATE_EVENT, state);
  };
  mockIPC(async (command, args) => {
    if (command === "assistant_snapshot") return state;
    if (command === "assistant_save_draft") return { ...args, revision: draft.revision + 1 };
    if (command === "assistant_send") {
      await update({ messages: [sentMessage], replyRunning: true, draft: { ...draft, parts: [], revision: 3 } });
      return null;
    }
    if (["assistant_list_skills", "assistant_archives"].includes(command)) return [];
    return undefined;
  }, { shouldMockEvents: true });
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);
  const send = root.querySelector<HTMLButtonElement>('button[aria-label="发送"]')!;
  const stream = root.querySelector<HTMLElement>(".assistant-stream")!;
  stream.scrollTop = 70;
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this === stream) return new DOMRect(0, 0, 500, 400);
    if (this.matches(".assistant-message-user")) return new DOMRect(0, 650 - stream.scrollTop, 500, 40);
    if (this.matches(".assistant-reply-status")) return new DOMRect(0, 700 - stream.scrollTop, 500, 20);
    if (this.matches(".assistant-message-text")) return new DOMRect(0, 744 - stream.scrollTop, 500, 44);
    return new DOMRect();
  });
  await vi.waitFor(() => expect(send.disabled).toBe(false));
  send.click();
  await vi.waitFor(() => expect(stream.scrollTop).toBe(324));
  expect(root.querySelector(".assistant-reply-status")?.textContent).toBe("正在回复…");

  if (manuallyScrolled) stream.scrollTop = 220;
  const reply = { role: "assistant" as const, replyId: 6, text: "这是回复开头", completed: false };
  await update({ messages: [sentMessage, reply] });
  const body = () => root.querySelector('[data-reply-id="6"] .assistant-message-text');
  await vi.waitFor(() => expect(body()?.textContent).toBe(reply.text));
  const afterPreview = stream.scrollTop;
  if (manuallyScrolled) {
    expect(afterPreview).toBe(220);
  } else {
    expect(afterPreview).toBeCloseTo(392, 0);
    expect(body()?.getBoundingClientRect().bottom).toBeLessThanOrEqual(400);
  }

  const completed = { ...reply, text: "后续流式内容", completed: true };
  await update({ messages: [sentMessage, completed], replyRunning: false });
  await vi.waitFor(() => expect(body()?.textContent).toBe(completed.text));
  expect(stream.scrollTop).toBe(afterPreview);
  expect(scrollIntoView).not.toHaveBeenCalled();
});
