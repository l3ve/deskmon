// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ApprovalCard, ConversationSnapshot, SharedDraft } from "../../assistant/conversation";
import { mountPet } from "..";
import type { PetBootstrapPayload } from "../types";
import { createPetConversation } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));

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
          countdown: { durationActive: false },
        };
        return bootstrap as never;
      }
      case "assistant_set_presentation": {
        const { presentation, target } = args as {
          presentation: "pet" | "closed"; target?: ConversationSnapshot["target"];
        };
        if (presentation === "pet") publish({
          presentation, presentationRevision: snapshot.presentationRevision + 1,
          target: target ?? null, targetRevision: snapshot.targetRevision + 1,
        });
        else listeners.get("deskmon-assistant-presentation-request")?.({
          id: 1, presentation, presentationRevision: snapshot.presentationRevision,
        });
        break;
      }
      case "assistant_complete_presentation_handoff":
        publish({ presentation: "closed", presentationRevision: snapshot.presentationRevision + 1 });
        break;
      case "countdown_presentation_ready":
        return { durationActive: false } as never;
      case "assistant_snapshot":
        return snapshot as never;
      case "assistant_save_draft":
        snapshot = { ...snapshot, draft: { ...args as unknown as SharedDraft, revision: snapshot.draft.revision + 1 } };
        return snapshot.draft as never;
      case "assistant_send":
        publish({ replyRunning: true, draft: { parts: [], selection: { start: 0, end: 0 }, revision: snapshot.draft.revision + 1 } });
        return null as never;
      case "assistant_list_skills":
        return [] as never;
      case "assistant_resolve_approval":
        publish({ approval: null });
        break;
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
  const { listeners, publish } = mockConversation(position);
  const root = document.createElement("div");
  const canvas = document.createElement("canvas");
  document.body.append(root);
  root.append(canvas);
  const conversation = createPetConversation({ root, canvas, onVisibilityChanged() {} });
  const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
  // jsdom makes contenteditable focusable from the attribute but does not reflect the property.
  input.setAttribute("contenteditable", "true");
  const environment = {
    petDimensions: { width: 104, height: 104 },
    alwaysOnTop: true,
    visible: true,
  };
  await conversation.anchorChanged(environment);
  await conversation.start();
  await conversation.toggle();
  return { root, canvas, input, listeners, publish, conversation, position, environment };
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

  it("rebuilds the open conversation at the relocated pet and folds there", async () => {
    const { conversation, input, listeners, root } = await mountConversation();
    const anchor = { x: 1020, y: 620 };
    const panel = root.querySelector<HTMLElement>('[aria-label="桌宠对话"]')!;
    expect(panel.dataset.placement).toBe("right");
    listeners.get("deskmon-pet-window-reset")?.({ position: anchor, monitors: [], visible: true });

    await vi.waitFor(() => expect(panel.dataset.placement).toBe("left"));
    expect(conversation.isOpen).toBe(true);
    expect(document.activeElement).toBe(input);
    expect(invokeMock).toHaveBeenCalledWith("set_pet_temporary_presentation", expect.objectContaining({
      x: anchor.x - 376, width: 488, focus: false,
    }));

    await conversation.toggle();
    await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("set_pet_temporary_presentation",
      expect.objectContaining({ ...anchor, anchor, focusable: false })));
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

  it("does not restore a sent draft when its last cursor move is still pending", async () => {
    const { input, publish } = await mountConversation();
    publish({
      submitting: true,
      draft: { parts: [{ type: "text", text: "已发送" }], selection: { start: 3, end: 3 }, revision: 1 },
    });
    window.getSelection()!.collapse(input.firstChild, 1);
    document.dispatchEvent(new Event("selectionchange"));
    publish({
      submitting: false,
      replyRunning: true,
      draft: { parts: [], selection: { start: 0, end: 0 }, revision: 2 },
    });

    await vi.waitFor(() => expect(input.textContent).toBe(""));
    expect(invokeMock).not.toHaveBeenCalledWith("assistant_save_draft", expect.anything());
  });

  it.each([
    ["code", "```ts\nconst text = 'rich payload';\n```", []],
    ["chart", '```deskmon-chart\n{"title":"rich payload"}\n```', []],
    ["search details", "", [{ query: "江南", results: [{ title: "rich payload", url: "https://example.test" }] }]],
  ] as const)("can open a reply containing only %s", async (_name, text, searches) => {
    const { root, publish } = await mountConversation();
    publish({ messages: [{ role: "assistant", replyId: 12, text, webSearches: searches.map(search => ({
      ...search, results: [...search.results],
    })) }] });

    expect(root.textContent).not.toContain("rich payload");
    const expand = [...root.querySelectorAll("button")].find(button => button.textContent === "展开全文");
    expect(expand?.hidden).toBe(false);
    expand?.click();

    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 1, target: { kind: "reply", id: 12 },
    });
  });

  it("opens the same streaming reply when its preview outgrows the available width", async () => {
    const { root, publish, conversation, environment } = await mountConversation();
    publish({ replyRunning: true, messages: [{
      role: "assistant", replyId: 32, text: "**第一段**\n\n- 第二段\n- 第三段",
    }] });
    const body = [...root.querySelectorAll("p")].find(element => element.textContent?.startsWith("第一段"));
    expect(body?.textContent).toBe("第一段\n• 第二段\n• 第三段");
    const expand = [...root.querySelectorAll("button")].find(button => button.textContent === "展开全文");
    expect(expand?.hidden).toBe(true);

    // jsdom has no layout. Provide the wrapped text dimensions for the next projection.
    Object.defineProperties(body!, { clientHeight: { value: 95 }, scrollHeight: { value: 114 } });
    await conversation.anchorChanged(environment);

    expect(expand?.hidden).toBe(false);
    expand?.click();
    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 1, target: { kind: "reply", id: 32 },
    });
    expect(invokeMock).not.toHaveBeenCalledWith("assistant_stop_reply");
  });

  it("opens the cited reply's source section after the document collection is turned off", async () => {
    const { root, publish } = await mountConversation();
    publish({ documentCollectionEnabled: false, messages: [{
      role: "assistant", replyId: 27, text: "资料结论",
      documentCitations: [1, 2].map(id => ({
        id, marker: `资料${id}`, relativePath: `笔记${id}.md`, excerpt: "源文件原文",
        location: { kind: "lines", heading: null, startLine: 1, endLine: 2 },
      })),
    }] });

    const citations = [...root.querySelectorAll("button")].find(button => button.textContent === "资料引用 · 2");
    expect(citations?.hidden).toBe(false);
    expect(root.textContent).not.toContain("源文件原文");
    citations?.click();

    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 1, target: { kind: "citations", id: 27 },
    });
  });

  it("opens a draft that exceeds the compact input while keeping the draft and stop action available", async () => {
    const { root, input, publish } = await mountConversation();
    publish({ replyRunning: true });
    const expand = () => root.querySelector<HTMLButtonElement>('button[aria-label="展开编辑"]');
    expect(expand()?.hidden).toBe(true);

    Object.defineProperties(input, { clientHeight: { value: 90 }, scrollHeight: { value: 110 } });
    const text = "一\n二\n三\n四\n五";
    input.textContent = text;
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));

    await vi.waitFor(() => expect(expand()?.hidden).toBe(false));
    expect(root.querySelector('button[aria-label="停止回复"]')?.closest("[hidden]")).toBeNull();
    expand()?.click();

    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "full", presentationRevision: 1, target: { kind: "editor" },
    });
    await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "text", text }],
    })));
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

  it("shows each inline countdown hint while typing and resumes the ordinary reminder", async () => {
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
      const hint = root.querySelector<HTMLElement>(".pet-conversation-countdown-hint")!;
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("countdown_presentation_ready"));
      const message = { title: "Deskmon", text: "1 分钟倒计时结束啦", tone: "normal" };
      notify(message);
      expect(hint.hidden).toBe(true);
      expect(reminder.hidden).toBe(true);

      vi.useFakeTimers();
      notify({ title: "倒计时提醒", text: "开会", tone: "normal", source: "countdownFinished", countdownId: 1 });
      notify({ title: "任务已过期", text: "原定时间：12 月 15 日 09:30\n事项：开会", tone: "normal", source: "countdownFinished", countdownId: 2 });
      expect(hint.hidden).toBe(false);
      expect(hint.textContent).toBe("倒计时提醒开会");
      expect(invokeMock).toHaveBeenCalledWith("countdown_presented", { id: 1 });
      expect(invokeMock).not.toHaveBeenCalledWith("countdown_presented", { id: 2 });
      expect(document.activeElement).toBe(input);
      vi.advanceTimersByTime(3200);
      expect(hint.textContent).toBe("任务已过期原定时间：12 月 15 日 09:30\n事项：开会");
      expect(invokeMock).toHaveBeenCalledWith("countdown_presented", { id: 2 });
      expect(document.activeElement).toBe(input);
      expect(reminder.hidden).toBe(true);
      vi.useRealTimers();

      publish({ presentation: "closed", presentationRevision: 2 });
      await vi.waitFor(() => expect(reminder.hidden).toBe(false));
      expect(reminder.querySelector("article")?.getAttribute("aria-label")).toBe("Deskmon，1 分钟倒计时结束啦");
      expect(hint.hidden).toBe(true);
    } finally {
      vi.useRealTimers();
      frame.mockRestore();
    }
  });

  it("carries a queued countdown into the desktop conversation while ordinary reminders wait", async () => {
    const { listeners, publish } = mockConversation();
    const root = document.body.appendChild(document.createElement("div"));
    const frame = vi.spyOn(window, "requestAnimationFrame").mockReturnValue(0);
    try {
      mountPet(root);
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("countdown_presentation_ready"));
      const notify = listeners.get("deskmon-pet-notification")!;
      notify({ title: "Deskmon", text: "普通提醒", tone: "normal" });
      notify({ title: "倒计时提醒", text: "喝水", tone: "normal", source: "countdownFinished", countdownId: 8 });
      expect(invokeMock).not.toHaveBeenCalledWith("countdown_presented", { id: 8 });

      publish({ presentation: "pet", presentationRevision: 1 });
      const hint = root.querySelector<HTMLElement>(".pet-conversation-countdown-hint")!;
      await vi.waitFor(() => expect(hint.textContent).toBe("倒计时提醒喝水"));
      expect(invokeMock).toHaveBeenCalledWith("countdown_presented", { id: 8 });
      const reminder = root.querySelector<HTMLElement>('[aria-label="Deskmon 提醒"]')!;
      expect(reminder.hidden).toBe(true);
    } finally {
      frame.mockRestore();
    }
  });

  const webApproval: ApprovalCard = {
    id: 7, kind: "webSearch", toolName: "web_search", path: "",
    oldText: null, newText: null, requiredLevel: null, directories: [],
    webSearch: { query: "杭州 天气预报 10日", provider: "DeepSeek" },
  };

  it.each([["拒绝", "deny"], ["允许本次", "once"]])(
    "shows the actual web search request beside the pet and handles %s in place",
    async (label, decision) => {
      const { root, publish } = await mountConversation();
      publish({ replyRunning: true, approval: webApproval });
      const card = root.querySelector<HTMLElement>('[aria-label="工具操作授权"]')!;
      expect(card.hidden).toBe(false);
      expect(card.textContent).toContain("网页搜索授权");
      expect(card.textContent).toContain("DeepSeek");
      expect(card.textContent).toContain(webApproval.webSearch!.query);
      expect(invokeMock.mock.calls.some(([command]) => command === "assistant_resolve_approval")).toBe(false);

      [...card.querySelectorAll("button")].find(button => button.textContent === label)!.click();
      await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_resolve_approval", {
        approvalId: 7, decision, presentationRevision: 1,
      }));
      expect(invokeMock).not.toHaveBeenCalledWith("assistant_set_presentation", expect.objectContaining({
        presentation: "full",
      }));
      await vi.waitFor(() => expect(card.hidden).toBe(true));
    },
  );

  it("shows directory scope choices beside the pet and submits the selected path", async () => {
    const { root, publish } = await mountConversation();
    publish({
      replyRunning: true,
      approval: {
        ...webApproval, kind: "directoryRead", toolName: "read_dir", path: "/samples/notes",
        requiredLevel: 1, directories: ["/samples/notes", "/samples"],
      },
    });
    const card = root.querySelector<HTMLElement>('[aria-label="工具操作授权"]')!;
    const directory = card.querySelector("select")!;
    expect([...directory.options].map(option => option.value)).toEqual(["/samples/notes", "/samples"]);
    directory.value = "/samples";
    publish({ replyRunning: true });
    expect(card.querySelector("select")?.value).toBe("/samples");
    [...card.querySelectorAll("button")].find(button => button.textContent === "本会话允许读取所选目录")!.click();
    await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("assistant_resolve_approval", {
      approvalId: 7, decision: "sessionDirectory", directory: "/samples", presentationRevision: 1,
    }));
  });

  it("opens the pet approval from the status dot without granting it", async () => {
    const { root, publish } = await mountConversation();
    const indicator = root.querySelector<HTMLButtonElement>(".pet-conversation-request-dot")!;
    publish({ replyRunning: true, approval: webApproval, presentation: "closed", presentationRevision: 2 });
    expect(indicator.hidden).toBe(false);
    indicator.click();
    expect(invokeMock).toHaveBeenCalledWith("assistant_set_presentation", {
      presentation: "pet", presentationRevision: 2, target: { kind: "approval", id: 7 },
    });
    const card = root.querySelector<HTMLElement>('[aria-label="工具操作授权"]')!;
    await vi.waitFor(() => expect(document.activeElement).toBe(card));
    expect(indicator.hidden).toBe(true);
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
