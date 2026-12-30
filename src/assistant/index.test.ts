// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { mountAssistant } from "./index";
import { CONVERSATION_STATE_EVENT, type ConversationSnapshot } from "./conversation";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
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
