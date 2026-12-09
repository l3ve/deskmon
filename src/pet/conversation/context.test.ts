// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Attachment } from "../../assistant/attachments";
import type { ConversationSnapshot, SharedDraft } from "../../assistant/conversation";
import { createPetConversation } from ".";

const { nativeDrop } = vi.hoisted(() => ({ nativeDrop: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ onDragDropEvent: nativeDrop }) }));

const ipc = vi.mocked(invoke);
let cleanup: (() => Promise<void>) | undefined;

async function mount() {
  const listeners = new Map<string, (payload: unknown) => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    listeners.set(event, payload => handler({ payload, id: 0, event } as never));
    return () => {};
  });
  nativeDrop.mockResolvedValue(() => {});
  const root = document.createElement("div");
  const canvas = document.createElement("canvas");
  root.append(canvas);
  document.body.append(root);
  let snapshot: ConversationSnapshot = {
    revision: 0, scopeId: 1, presentation: "closed", presentationRevision: 0, target: null, targetRevision: 0,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
    submitting: false, keyConfigured: true, providerName: "DeepSeek", messages: [], replyRunning: false,
    error: null, attachments: [], documentCollectionEnabled: false, attachmentConflict: null, contextRevision: 0,
    canCompact: false, compacting: false, contextLimit: null, rejectedDraft: null,
  };
  let handoffTarget: ConversationSnapshot["presentation"] = "closed";
  const publish = (changes: Partial<ConversationSnapshot>) => {
    snapshot = { ...snapshot, ...changes, revision: snapshot.revision + 1 };
    listeners.get("deskmon-assistant-state")?.(snapshot);
  };
  const handle = (command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case "assistant_set_presentation": {
        const { presentation } = args as { presentation: ConversationSnapshot["presentation"] };
        if (presentation === "pet") publish({ presentation, presentationRevision: snapshot.presentationRevision + 1 });
        else {
          handoffTarget = presentation;
          listeners.get("deskmon-assistant-presentation-request")?.({
            id: 1, presentation, presentationRevision: snapshot.presentationRevision,
          });
        }
        return;
      }
      case "assistant_complete_presentation_handoff":
        if (args?.ready) publish({ presentation: handoffTarget, presentationRevision: snapshot.presentationRevision + 1 });
        return;
      case "assistant_snapshot":
        return snapshot;
      case "assistant_save_draft":
        snapshot = { ...snapshot, draft: { ...args as unknown as SharedDraft, revision: snapshot.draft.revision + 1 } };
        return snapshot.draft;
      case "get_pet_conversation_frame":
        return { position: { x: 200, y: 200 }, cursor: { x: 200, y: 200 }, windowFocused: true };
      case "assistant_list_skills":
        return [];
    }
  };
  ipc.mockImplementation(async (command, args) => handle(command, args as Record<string, unknown>) as never);
  const conversation = createPetConversation({ root, canvas, onVisibilityChanged() {} });
  const input = root.querySelector<HTMLElement>('[role="textbox"]')!;
  input.setAttribute("contenteditable", "true");
  await conversation.anchorChanged({
    petDimensions: { width: 104, height: 104 },
    alwaysOnTop: true,
    visible: true,
  });
  await conversation.start();
  await conversation.toggle();
  cleanup = async () => {
    if (conversation.isOpen) await conversation.toggle();
    await vi.waitFor(() => expect(conversation.isOpen).toBe(false));
  };
  return { canvas, conversation, handle, input, listeners, publish, root };
}

function key(target: HTMLElement, name: string) {
  target.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
}

describe("桌宠对话的输入上下文", () => {
  beforeEach(() => {
    document.body.replaceChildren();
    ipc.mockReset();
    nativeDrop.mockReset();
  });

  afterEach(async () => {
    await cleanup?.();
    cleanup = undefined;
    vi.unstubAllGlobals();
  });

  it("opens the plus menu on activation and returns focus to the input when dismissed", async () => {
    const { canvas, conversation, input, root } = await mount();
    const plus = root.querySelector<HTMLButtonElement>('[aria-label="更多输入选项"]')!;
    const menu = root.querySelector<HTMLElement>('[role="menu"]')!;
    expect(menu.hidden).toBe(true);

    plus.click();
    expect(plus.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement?.textContent).toBe("添加附件");
    key(document.activeElement as HTMLElement, "ArrowDown");
    expect(document.activeElement?.textContent).toBe("引用附件或 Skill");
    key(document.activeElement as HTMLElement, "Escape");
    expect(menu.hidden).toBe(true);
    expect(document.activeElement).toBe(input);
    expect(conversation.isOpen).toBe(true);

    plus.click();
    canvas.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    expect(menu.hidden).toBe(true);
    expect(document.activeElement).toBe(input);
  });

  it("keeps the input visible while the native picker is open and inserts its removable reference at the caret", async () => {
    const { conversation, handle, input, publish, root } = await mount();
    const manual: Attachment = {
      id: 7, name: "手册.txt", path: "/tmp/手册.txt", kind: "text", sent: false, unavailable: false,
    };
    let resolvePicker!: (paths: string[]) => void;
    const picker = new Promise<string[]>(resolve => { resolvePicker = resolve; });
    let otherApplicationActive = false;
    ipc.mockImplementation(async (command, args) => {
      if (command === "assistant_choose_attachments") return await picker as never;
      if (command === "get_pet_conversation_frame") return { windowFocused: !otherApplicationActive, otherApplicationActive } as never;
      if (command === "assistant_add_attachments") {
        publish({ attachments: [manual] });
        return { attachments: [manual], errors: [] } as never;
      }
      return handle(command, args as Record<string, unknown>) as never;
    });
    input.textContent = "前后";
    window.getSelection()?.collapse(input.firstChild, 1);
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    conversation.sampleCursor(100);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    root.querySelector<HTMLButtonElement>('[aria-label="更多输入选项"]')!.click();
    (document.activeElement as HTMLButtonElement).click();
    expect(ipc).toHaveBeenCalledWith("assistant_choose_attachments");
    otherApplicationActive = true;
    conversation.sampleCursor(200);
    key(input, "Escape");
    await Promise.resolve();
    await Promise.resolve();
    expect(conversation.isOpen).toBe(true);
    expect(ipc).not.toHaveBeenCalledWith("assistant_set_presentation", expect.objectContaining({ presentation: "closed" }));

    otherApplicationActive = false;
    resolvePicker([manual.path]);
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "text", text: "前" }, { type: "attachment", id: 7 }, { type: "text", text: "后" }],
    })));
    input.querySelector<HTMLButtonElement>('[aria-label="删除引用 手册.txt"]')!.click();
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_remove_attachment", { id: 7, onlyUnsent: true }));
    expect(input.textContent).toBe("前后");
  });

  it("hands off the draft and caret after an open file picker adds its attachment", async () => {
    const { conversation, handle, input, publish, root } = await mount();
    const item: Attachment = {
      id: 7, name: "手册.txt", path: "/tmp/手册.txt", kind: "text", sent: false, unavailable: false,
    };
    let finishPicking!: (paths: string[]) => void;
    const picker = new Promise<string[]>(resolve => { finishPicking = resolve; });
    ipc.mockImplementation(async (command, args) => {
      if (command === "assistant_choose_attachments") return await picker as never;
      if (command === "assistant_add_attachments") {
        publish({ attachments: [item] });
        return { attachments: [item], errors: [] } as never;
      }
      return handle(command, args as Record<string, unknown>) as never;
    });
    input.textContent = "前后";
    window.getSelection()!.collapse(input.firstChild, 1);
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    const plus = root.querySelector<HTMLButtonElement>('[aria-label="更多输入选项"]')!;
    plus.click();
    (document.activeElement as HTMLButtonElement).click();

    await conversation.toggle();
    try {
      expect(conversation.isOpen).toBe(true);
      expect(ipc).not.toHaveBeenCalledWith("assistant_complete_presentation_handoff", expect.anything());
      plus.click();
      expect(plus.getAttribute("aria-expanded")).toBe("false");
    } finally {
      finishPicking([item.path]);
    }

    await vi.waitFor(() => expect(conversation.isOpen).toBe(false));
    await conversation.toggle();
    expect(input.querySelector('[aria-label="删除引用 手册.txt"]')).toBeTruthy();
    expect(window.getSelection()?.anchorNode).toBe(input.lastChild);
    expect(window.getSelection()?.anchorOffset).toBe(0);
    expect(ipc).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "text", text: "前" }, { type: "attachment", id: 7 }, { type: "text", text: "后" }],
      selection: { start: 2, end: 2 },
    }));
  });

  it("hands off to the full conversation after an accepted drop and ignores new drops during the switch", async () => {
    const { conversation, handle, input, publish, root } = await mount();
    const item: Attachment = {
      id: 9, name: "笔记.txt", path: "/tmp/笔记.txt", kind: "text", sent: false, unavailable: false,
    };
    let finishAdding!: () => void;
    const adding = new Promise<void>(resolve => { finishAdding = resolve; });
    ipc.mockImplementation(async (command, args) => {
      if (command === "assistant_add_attachments") {
        await adding;
        publish({ attachments: [item] });
        return { attachments: [item], errors: [] } as never;
      }
      return handle(command, args as Record<string, unknown>) as never;
    });
    const bar = input.parentElement!.parentElement!;
    vi.spyOn(bar, "getBoundingClientRect").mockReturnValue(new DOMRect(10, 10, 80, 30));
    const drop = (path: string) => nativeDrop.mock.calls[0][0]({
      payload: { type: "drop", paths: [path], position: { x: 20, y: 20 } },
    });
    drop(item.path);
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_add_attachments", { paths: [item.path] }));
    publish({ messages: [{ role: "assistant", replyId: 1, text: "```sh\nls\n```" }] });
    const expand = [...root.querySelectorAll("button")].find(button => button.textContent === "展开全文")!;
    expect(expand.hidden).toBe(false);
    expand.click();
    drop("/tmp/too-late.txt");
    finishAdding();

    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_complete_presentation_handoff", {
      id: 1, presentationRevision: 1, ready: true,
    }));
    expect(conversation.isOpen).toBe(false);
    expect(handle("assistant_snapshot")).toMatchObject({
      presentation: "full",
      draft: { parts: [{ type: "attachment", id: item.id }], selection: { start: 1, end: 1 } },
    });
    expect(ipc).not.toHaveBeenCalledWith("assistant_add_attachments", { paths: ["/tmp/too-late.txt"] });
  });

  it("searches available references from the plus menu and from @ without sending the draft", async () => {
    const { handle, input, listeners, publish, root } = await mount();
    publish({ attachments: [
      { id: 7, name: "手册.txt", path: "/tmp/手册.txt", kind: "text", sent: true, unavailable: false },
      { id: 8, name: "不可用.txt", path: "/tmp/不可用.txt", kind: "text", sent: true, unavailable: true },
    ] });
    ipc.mockImplementation(async (command, args) => {
      if (command === "assistant_list_skills") return [
        { id: "notes", name: "整理笔记", description: "读书摘录", path: "/tmp/notes", enabled: true, unavailable: null },
        { id: "disabled", name: "已停用", description: "", path: "/tmp/disabled", enabled: false, unavailable: null },
      ] as never;
      return handle(command, args as Record<string, unknown>) as never;
    });
    listeners.get("deskmon-assistant-skills")?.(undefined);
    await Promise.resolve();

    root.querySelector<HTMLButtonElement>('[aria-label="更多输入选项"]')!.click();
    key(document.activeElement as HTMLElement, "ArrowDown");
    (document.activeElement as HTMLButtonElement).click();
    const search = root.querySelector<HTMLInputElement>('[aria-label="搜索 Skill 或附件"]')!;
    expect(document.activeElement).toBe(search);
    expect(root.querySelector('[role="listbox"]')?.textContent).not.toMatch(/不可用|已停用/);
    search.value = "摘录";
    search.dispatchEvent(new InputEvent("input", { bubbles: true }));
    key(search, "Enter");
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "skill", id: "notes" }],
    })));

    input.append(document.createTextNode("@手册"));
    window.getSelection()?.collapse(input.lastChild, 3);
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    expect(root.querySelector('[role="listbox"]')?.textContent).toContain("手册.txt");
    key(input, "Enter");
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "skill", id: "notes" }, { type: "attachment", id: 7 }],
    })));
    expect(ipc).not.toHaveBeenCalledWith("assistant_send", expect.anything());
  });

  it("adds a dropped file through the shared preflight and sends it with the session collection enabled", async () => {
    const { conversation, handle, input, listeners, publish, root } = await mount();
    vi.stubGlobal("devicePixelRatio", 2);
    const item: Attachment = {
      id: 9, name: "补充.txt", path: "/tmp/补充.txt", kind: "text", sent: false, unavailable: false,
    };
    let collectionEnabled = false;
    let draggingFromFinder = false;
    ipc.mockImplementation(async (command, args) => {
      if (command === "get_pet_conversation_frame") {
        return {
          windowFocused: !draggingFromFinder,
          otherApplicationActive: draggingFromFinder,
          leftButtonDown: draggingFromFinder,
        } as never;
      }
      if (command === "document_collection_chat_state") {
        return { revision: 1, configured: true, availability: "updating" } as never;
      }
      if (command === "assistant_set_document_collection_enabled") {
        collectionEnabled = Boolean((args as { enabled: boolean }).enabled);
        publish({ documentCollectionEnabled: collectionEnabled });
      }
      if (command === "assistant_add_attachments") {
        publish({ attachments: [item] });
        return { attachments: [item], errors: ["忽略.txt 无法添加"] } as never;
      }
      if (command === "assistant_send") {
        expect(collectionEnabled).toBe(true);
        return null as never;
      }
      return handle(command, args as Record<string, unknown>) as never;
    });
    listeners.get("deskmon-document-collection-state")?.(undefined);
    const shortcut = root.querySelector<HTMLButtonElement>('[aria-label="使用资料集"]')!;
    await vi.waitFor(() => expect(shortcut.hidden).toBe(false));
    expect(shortcut.dataset.tooltip).toContain("更新中");
    shortcut.click();
    await vi.waitFor(() => expect(shortcut.getAttribute("aria-pressed")).toBe("true"));
    root.querySelector<HTMLButtonElement>('[aria-label="更多输入选项"]')!.click();
    const menuToggle = root.querySelector<HTMLButtonElement>('[role="menuitemcheckbox"]')!;
    expect(menuToggle.getAttribute("aria-checked")).toBe("true");
    expect(menuToggle.textContent).toContain("更新中");
    await vi.waitFor(() => expect(menuToggle.disabled).toBe(false));
    menuToggle.click();
    await vi.waitFor(() => expect(shortcut.getAttribute("aria-pressed")).toBe("false"));
    await vi.waitFor(() => expect(shortcut.disabled).toBe(false));
    shortcut.click();
    await vi.waitFor(() => expect(shortcut.getAttribute("aria-pressed")).toBe("true"));

    const sampled = () => ipc.mock.calls.filter(([command, args]) =>
      command === "get_pet_conversation_frame" && Boolean((args as { hitRegions?: object })?.hitRegions)).length;
    await vi.waitFor(() => {
      conversation.sampleCursor(100);
      expect(sampled()).toBe(1);
    });
    draggingFromFinder = true;
    await vi.waitFor(() => {
      conversation.sampleCursor(200);
      expect(sampled()).toBe(2);
    });
    expect(conversation.isOpen).toBe(true);
    expect(ipc).not.toHaveBeenCalledWith("assistant_set_presentation", expect.objectContaining({ presentation: "closed" }));

    const bar = input.parentElement!.parentElement!;
    vi.spyOn(bar, "getBoundingClientRect").mockReturnValue(new DOMRect(10, 10, 80, 30));
    const drop = nativeDrop.mock.calls[0][0];
    drop({ payload: { type: "drop", paths: ["/tmp/ignored.txt"], position: { x: 100, y: 20 } } });
    await Promise.resolve();
    expect(ipc).not.toHaveBeenCalledWith("assistant_add_attachments", expect.anything());
    drop({ payload: { type: "drop", paths: [item.path, "/tmp/忽略.txt"], position: { x: 15, y: 20 } } });
    await vi.waitFor(() => expect(input.textContent).toContain(item.name));
    const focusRequests = ipc.mock.calls.filter(([command, args]) =>
      command === "set_pet_temporary_presentation" && (args as { focus?: boolean })?.focus);
    expect(focusRequests).toHaveLength(2);
    expect(root.textContent).toContain("忽略.txt 无法添加");
    key(input, "Enter");
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_send", expect.objectContaining({ scopeId: 1 })));
    expect(ipc).toHaveBeenCalledWith("assistant_save_draft", expect.objectContaining({
      parts: [{ type: "attachment", id: 9 }],
    }));
  });

  it("keeps an over-budget draft editable and allows sending once it fits", async () => {
    const { handle, input, root } = await mount();
    ipc.mockImplementation(async (command, args) => {
      if (command === "assistant_check_draft") {
        const first = (args as Pick<SharedDraft, "parts">).parts[0];
        const large = first?.type === "text" && first.text === "超长草稿";
        return { context: { blocked: large, draftTooLarge: large, limit: 100, estimatedTokens: large ? 100 : 20 }, error: null } as never;
      }
      return handle(command, args as Record<string, unknown>) as never;
    });
    const type = (text: string) => {
      input.textContent = text;
      window.getSelection()?.collapse(input.firstChild, text.length);
      input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    };
    const send = root.querySelector<HTMLButtonElement>('[aria-label="发送"]')!;
    type("超长草稿");
    await vi.waitFor(() => expect(send.disabled).toBe(true));
    expect(root.textContent).toContain("上下文容量");
    expect([...root.querySelectorAll("button")].some(button => button.textContent === "打开完整对话")).toBe(true);
    key(input, "Enter");
    expect(ipc).not.toHaveBeenCalledWith("assistant_send", expect.anything());
    expect(input.textContent).toBe("超长草稿");

    type("短稿");
    await vi.waitFor(() => expect(send.disabled).toBe(false));
    expect(root.textContent).not.toContain("上下文容量");
    key(input, "Enter");
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith("assistant_send", expect.anything()));
  });
});
