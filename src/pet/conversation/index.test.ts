// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationSnapshot, SharedDraft } from "../../assistant/conversation";
import { createPetConversation } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));

const invokeMock = vi.mocked(invoke);
const listenMock = vi.mocked(listen);

async function mountConversation(position = { x: 200, y: 200 }) {
  const listeners = new Map<string, (payload: unknown) => void>();
  listenMock.mockImplementation(async (event, handler) => {
    listeners.set(event, payload => handler({ payload, id: 0, event } as never));
    return () => {};
  });
  const root = document.createElement("div");
  const canvas = document.createElement("canvas");
  document.body.append(root);
  root.append(canvas);
  let snapshot: ConversationSnapshot = {
    revision: 0, scopeId: 1, presentation: "closed", presentationRevision: 0, target: null, targetRevision: 0,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
    submitting: false, keyConfigured: true, providerName: "DeepSeek", messages: [], replyRunning: false,
    error: null, attachments: [], documentCollectionEnabled: false, attachmentConflict: null, contextRevision: 0,
    canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
  };
  const publish = (changes: Partial<ConversationSnapshot>) => {
    snapshot = { ...snapshot, ...changes, revision: snapshot.revision + 1 };
    listeners.get("deskmon-assistant-state")?.(snapshot);
  };
  invokeMock.mockImplementation(async (command, args) => {
    switch (command) {
      case "assistant_set_presentation": {
        const { presentation } = args as { presentation: "pet" | "closed" };
        if (presentation === "pet") publish({ presentation, presentationRevision: snapshot.presentationRevision + 1 });
        else listeners.get("deskmon-assistant-presentation-request")?.({
          id: 1, presentation, presentationRevision: snapshot.presentationRevision,
        });
        break;
      }
      case "assistant_complete_presentation_handoff":
        publish({ presentation: "closed", presentationRevision: snapshot.presentationRevision + 1 });
        break;
      case "assistant_snapshot":
        return snapshot as never;
      case "assistant_save_draft":
        snapshot = { ...snapshot, draft: { ...args as unknown as SharedDraft, revision: snapshot.draft.revision + 1 } };
        return snapshot.draft as never;
      case "assistant_send":
        publish({ replyRunning: true, draft: { parts: [], selection: { start: 0, end: 0 }, revision: snapshot.draft.revision + 1 } });
        return null as never;
      case "assistant_stop_reply":
        publish({ replyRunning: false });
        break;
      case "get_pet_window_frame":
        return { windowFocused: true } as never;
    }
  });
  const conversation = createPetConversation({ root, canvas, onVisibilityChanged() {} });
  const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
  // jsdom makes contenteditable focusable from the attribute but does not reflect the property.
  input.setAttribute("contenteditable", "true");
  await conversation.anchorChanged({
    petPosition: position,
    petDimensions: { width: 104, height: 104 },
    petWindowDimensions: { width: 104, height: 104 },
    monitors: [],
    fallbackArea: { x: 0, y: 0, width: 1200, height: 800 },
    alwaysOnTop: true,
    visible: true,
  });
  await conversation.start();
  await conversation.toggle();
  return { root, canvas, input, publish, conversation, position };
}

describe("桌宠对话", () => {
  beforeEach(() => {
    document.body.replaceChildren();
    invokeMock.mockReset();
    listenMock.mockReset();
  });

  it("opens the input at the pet anchor and leaves it ready for typing", async () => {
    const { root, canvas, input, position } = await mountConversation();

    expect(document.activeElement).toBe(input);
    expect(invokeMock).toHaveBeenCalledWith("set_pet_temporary_presentation", expect.objectContaining({
      anchor: position, focus: true,
    }));
    expect(canvas.style.left).toBe("8px");
    expect(root.querySelector('[aria-label="发送"]')).toBeTruthy();
  });

  it("leaves the IME Enter to composition, then sends and preserves the partial reply when stopped", async () => {
    const { root, input, publish } = await mountConversation();
    const enter = (options: KeyboardEventInit = {}) => input.dispatchEvent(new KeyboardEvent("keydown", {
      key: "Enter", bubbles: true, cancelable: true, ...options,
    }));
    input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    input.textContent = "你好";
    input.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
    expect(enter({ isComposing: true })).toBe(true);
    expect(invokeMock).not.toHaveBeenCalledWith("assistant_send", expect.anything());
    input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    await vi.waitFor(() => expect(root.querySelector<HTMLButtonElement>('button[aria-label="发送"]')?.disabled).toBe(false));

    expect(enter()).toBe(false);
    await vi.waitFor(() => expect(root.textContent).toContain("正在等待回复…"));
    publish({ messages: [{ role: "user", text: "你好" }, { role: "assistant", text: "你好，我可以" }] });
    const stop = root.querySelector<HTMLButtonElement>('button[aria-label="停止回复"]')!;
    stop.click();

    expect(invokeMock).toHaveBeenCalledWith("assistant_stop_reply");
    expect(root.textContent).toContain("你好，我可以");
    expect(root.querySelector('button[aria-label="发送"]')).toBeTruthy();
  });

  it("keeps the conversation visible during screenshot capture, then folds on Escape", async () => {
    const { conversation, input, root } = await mountConversation({ x: 1050, y: 620 });
    const escape = () => input.dispatchEvent(new KeyboardEvent("keydown", {
      key: "Escape", bubbles: true, cancelable: true,
    }));

    expect(root.querySelector('[aria-label="桌宠对话"]')).toHaveProperty("dataset.placement", "left");
    conversation.setScreenshotActive(true);
    expect(escape()).toBe(true);
    expect(conversation.isOpen).toBe(true);

    conversation.setScreenshotActive(false);
    expect(escape()).toBe(false);
    await vi.waitFor(() => expect(conversation.isOpen).toBe(false));
    await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_complete_presentation_handoff", {
      id: 1, presentationRevision: 1, ready: true,
    }));
  });
});
