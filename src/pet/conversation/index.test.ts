// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationSnapshot, SharedDraft } from "../../assistant/conversation";
import { mountPet } from "..";
import type { PetBootstrapPayload } from "../types";
import { createPetConversation } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

const invokeMock = vi.mocked(invoke);
const listenMock = vi.mocked(listen);

function mockConversation(
  position = { x: 200, y: 200 },
  desktop?: (args: Record<string, unknown> | undefined) => unknown,
) {
  const listeners = new Map<string, (payload: unknown) => void>();
  listenMock.mockImplementation(async (event, handler) => {
    listeners.set(event, payload => handler({ payload, id: 0, event } as never));
    return () => {};
  });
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
      case "get_bootstrap": {
        const activityArea = { x: 0, y: 0, width: 1200, height: 800 };
        const petDimensions = { width: 104, height: 104 };
        const bootstrap: PetBootstrapPayload = {
          activityArea, defaultActivityArea: activityArea, activityAreaMinimumDimensions: petDimensions,
          petDimensions, petWindowDimensions: petDimensions, petPosition: position, monitors: [],
          settings: { activityLevel: "standard", alwaysOnTop: true, petVisible: true, movementPaused: true },
          countdown: { isRunning: false, minutes: null, durationSeconds: 0, remainingSeconds: 0, endsAtMs: null },
        };
        return bootstrap as never;
      }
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
      case "get_pet_conversation_frame":
        return (desktop?.(args as Record<string, unknown> | undefined) ?? {
          position, cursor: position, windowFocused: true,
        }) as never;
    }
  });
  return { listeners, publish };
}

async function mountConversation(position = { x: 200, y: 200 }) {
  const { publish } = mockConversation(position);
  const root = document.createElement("div");
  const canvas = document.createElement("canvas");
  document.body.append(root);
  root.append(canvas);
  const conversation = createPetConversation({ root, canvas, onVisibilityChanged() {} });
  const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
  // jsdom makes contenteditable focusable from the attribute but does not reflect the property.
  input.setAttribute("contenteditable", "true");
  await conversation.anchorChanged({
    petDimensions: { width: 104, height: 104 },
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
      x: position.x - 8, y: position.y - 8, focus: true, logicalPosition: true,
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

  it("moves the pet and input together from a Retina display to a 1× display, then reflows inside its Dock", async () => {
    const monitors = [
      { frame: { x: 0, y: 0, width: 800, height: 600 }, workArea: { x: 0, y: 24, width: 800, height: 576 } },
      { frame: { x: 800, y: 0, width: 600, height: 600 }, workArea: { x: 800, y: 24, width: 585, height: 576 } },
    ];
    let cursor = { x: 280, y: 34 };
    const { publish } = mockConversation({ x: 500, y: 20 }, () => ({
      position: { x: 250, y: 10 }, cursor, monitors, windowFocused: true,
    }));
    const root = document.body.appendChild(document.createElement("div"));
    root.setPointerCapture = vi.fn();
    root.releasePointerCapture = vi.fn();
    const frame = vi.spyOn(window, "requestAnimationFrame").mockReturnValue(0);
    try {
      mountPet(root);
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_snapshot", { loadKey: false }));
      publish({ presentation: "pet", presentationRevision: 1 });
      const panel = root.querySelector<HTMLElement>('[aria-label="桌宠对话"]')!;
      const canvas = root.querySelector("canvas")!;
      const fire = (target: Element, event: string) => target.dispatchEvent(new PointerEvent(event, {
        bubbles: true, pointerId: 1, screenX: cursor.x, screenY: cursor.y, clientX: 38, clientY: 32,
      }));
      await vi.waitFor(() => expect(panel.dataset.placement).toBe("right"));
      vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(8, 8, 104, 104));
      const panelTop = panel.style.top;
      fire(canvas, "pointerdown");
      cursor = { x: 950, y: 170 };
      fire(root, "pointermove");
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("set_pet_temporary_presentation",
        expect.objectContaining({ x: 912, y: 138, width: 488, logicalPosition: true })));
      expect(panel.dataset.placement).toBe("right");
      expect(panel.style.top).toBe(panelTop);

      cursor = { x: 1374, y: 60 };
      fire(root, "pointerup");
      await vi.waitFor(() => expect(panel.dataset.placement).toBe("left"));
      expect(invokeMock).toHaveBeenCalledWith("set_pet_temporary_presentation", expect.objectContaining({
        anchor: { x: 1281, y: 36 }, x: 905, y: 28, width: 488, logicalPosition: true,
      }));
      expect(invokeMock).toHaveBeenCalledWith("persist_pet_position");
    } finally {
      frame.mockRestore();
    }
  });

  it("shows one inline countdown hint while typing and resumes the ordinary reminder", async () => {
    const { listeners, publish } = mockConversation();
    const root = document.body.appendChild(document.createElement("div"));
    const frame = vi.spyOn(window, "requestAnimationFrame").mockReturnValue(0);
    try {
      mountPet(root);
      const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
      input.setAttribute("contenteditable", "true");
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_snapshot", { loadKey: false }));
      publish({ presentation: "pet", presentationRevision: 1 });
      await vi.waitFor(() => expect(document.activeElement).toBe(input));

      const notify = listeners.get("deskmon-pet-notification")!;
      const reminder = root.querySelector<HTMLElement>('[aria-label="Deskmon 提醒"]')!;
      const visibleStatuses = () => [...root.querySelectorAll('[role="status"]:not([hidden])')]
        .map(status => status.textContent);
      const message = { title: "Deskmon", text: "1 分钟倒计时结束啦", tone: "normal" };
      notify(message);
      expect(visibleStatuses()).not.toContain("倒计时结束");
      expect(reminder.hidden).toBe(true);

      notify({ ...message, source: "countdownFinished" });
      expect(visibleStatuses()).toEqual(["倒计时结束"]);
      expect(document.activeElement).toBe(input);
      expect(reminder.hidden).toBe(true);

      publish({ presentation: "closed", presentationRevision: 2 });
      await vi.waitFor(() => expect(reminder.hidden).toBe(false));
      expect(reminder.querySelector("article")?.getAttribute("aria-label")).toBe("Deskmon，1 分钟倒计时结束啦");
      expect(visibleStatuses()).not.toContain("倒计时结束");
    } finally {
      frame.mockRestore();
    }
  });

  it("shows the approval type and opens its card without deciding", async () => {
    const { root, publish } = await mountConversation();
    publish({
      replyRunning: true,
      approval: {
        id: 7, kind: "webSearch", toolName: "web_search", path: "private query",
        oldText: null, newText: null, requiredLevel: null, directories: [],
      },
    });
    const row = root.querySelector<HTMLElement>(".pet-conversation-request")!;
    expect(row.hidden).toBe(false);
    expect(row.textContent).toContain("网页搜索授权");
    expect(row.textContent).not.toContain("private query");
    expect(root.querySelector<HTMLButtonElement>(".pet-conversation-request-dot")!.hidden).toBe(true);

    row.querySelector("button")!.click();
    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 1, target: { kind: "approval", id: 7 },
    });
    expect(invokeMock.mock.calls.some(([command]) => command === "assistant_resolve_approval")).toBe(false);
  });

  it("keeps the status dot only while both views are closed and a request is pending", async () => {
    const { root, publish } = await mountConversation();
    const indicator = root.querySelector<HTMLButtonElement>(".pet-conversation-request-dot")!;
    publish({ attachmentConflict: { id: 3, path: "private path", canForce: true }, replyRunning: true });
    expect(indicator.hidden).toBe(true);

    publish({ presentation: "full", presentationRevision: 2 });
    expect(indicator.hidden).toBe(true);
    publish({ presentation: "closed", presentationRevision: 3 });
    expect(indicator.hidden).toBe(false);
    indicator.click();
    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 3, target: { kind: "conflict", id: 3 },
    });
    expect(invokeMock.mock.calls.some(([command]) => command === "assistant_resolve_attachment_conflict")).toBe(false);

    publish({ attachmentConflict: null, replyRunning: false });
    expect(indicator.hidden).toBe(true);
  });
});
