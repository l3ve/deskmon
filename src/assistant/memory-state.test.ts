// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { afterEach, describe, expect, it, vi } from "vitest";
import { parseMarkdown } from "./markdown/parser";
import { renderReply } from "./markdown/render";
import { AssistantMemory } from "./memory";
import { MemorySelection } from "./memory-selection";
import { memoryTypes, validMemorySelection, type MemorySections } from "./memory-state";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

afterEach(() => {
  window.getSelection()?.removeAllRanges();
  document.body.replaceChildren();
  vi.resetAllMocks();
});

function snapshot(revision: number, background: string, preference: string): MemorySections {
  return {
    revision,
    sections: memoryTypes.map((memoryType, index) => ({
      memoryType, text: [background, preference][index] ?? "",
    })),
  };
}

function mountMemory(): AssistantMemory {
  const memory = new AssistantMemory();
  memory.dialog.showModal = () => { memory.dialog.open = true; };
  document.body.append(memory.openButton, memory.dialog);
  return memory;
}

function editSection(memory: AssistantMemory, name: string, text: string): HTMLFormElement {
  memory.dialog.querySelector<HTMLButtonElement>(`button[aria-label="编辑${name}"]`)!.click();
  const input = memory.dialog.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${name}正文"]`)!;
  input.value = text;
  input.dispatchEvent(new Event("input"));
  return input.form!;
}

describe("assistant memory documents", () => {
  it("saves only the selection from a completed markdown reply and links to its category", async () => {
    const memory = mountMemory();
    const messages = document.createElement("section");
    const article = document.createElement("article");
    const body = document.createElement("div");
    body.className = "assistant-message-text";
    const text = "先备份，**再更新。**";
    renderReply(body, text, parseMarkdown(text), { openLink: vi.fn(), copyCode: vi.fn() });
    article.append(body);
    messages.append(article);
    const message = { role: "assistant" as const, replyId: 10, completed: false, text };
    const selection = new MemorySelection(messages, () => ({ scopeId: 2, messages: [message] }),
      (node, feedback) => memory.renderFeedback(node, feedback));
    document.body.append(selection.button, selection.feedback, messages);
    const range = document.createRange();
    const marked = body.querySelector("strong")!.firstChild!;
    range.setStart(marked, 0);
    range.setEnd(marked, 4);
    window.getSelection()!.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
    expect(selection.button.hidden).toBe(true);

    message.completed = true;
    document.dispatchEvent(new Event("selectionchange"));
    expect(selection.button.hidden).toBe(false);
    const saved = { text: "再更新。", memoryType: "常用做法" };
    vi.mocked(invoke).mockResolvedValueOnce({ saved: [saved] });
    selection.button.click();
    expect(invoke).toHaveBeenCalledWith("assistant_memory_save_selection", {
      scopeId: 2, messageIndex: 0, start: 4, end: 8, rendered: { replyId: 10, text: "再更新。" },
    });
    await vi.waitFor(() => expect(selection.feedback.textContent).toContain("已记住"));
    vi.mocked(invoke).mockResolvedValueOnce(snapshot(1, "", ""));
    selection.feedback.querySelector("button")!.click();
    await vi.waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("编辑常用做法"));
    expect(selection.button.hidden).toBe(true);
  });

  it("shows the application result when an explicit memory request did not save", () => {
    const memory = mountMemory();
    const feedback = document.createElement("div");
    memory.renderFeedback(feedback, { saved: [], notice: "本轮没有新增或修改个性记忆。" });
    expect(feedback.hidden).toBe(false);
    expect(feedback.textContent).toBe("本轮没有新增或修改个性记忆。");
    expect(feedback.querySelector("button")).toBeNull();
  });

  it("edits each dimension independently and locates saved memories by type", async () => {
    vi.mocked(invoke)
      .mockResolvedValueOnce(snapshot(1, "住在杭州。", "先看结论。"))
      .mockResolvedValueOnce(snapshot(2, "住在上海。", "先看结论。"))
      .mockResolvedValueOnce(snapshot(3, "住在上海。", "先看取舍。"))
      .mockResolvedValueOnce(snapshot(3, "住在上海。", "先看取舍。"));

    const memory = mountMemory();
    memory.openButton.click();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("住在杭州。"));
    expect(Array.from(memory.dialog.querySelectorAll("h3"), heading => heading.textContent)).toEqual(memoryTypes);

    const background = editSection(memory, "个人背景", "住在上海。");
    const preference = editSection(memory, "偏好与习惯", "先看取舍。");
    background.dispatchEvent(new Event("submit"));
    await vi.waitFor(() => expect(background.hidden).toBe(true));
    expect(preference.hidden).toBe(false);
    expect(preference.querySelector("textarea")!.value).toBe("先看取舍。");
    preference.dispatchEvent(new Event("submit"));
    await vi.waitFor(() => expect(preference.hidden).toBe(true));

    expect(invoke).toHaveBeenNthCalledWith(2, "assistant_memory_replace_section", {
      memoryType: "个人背景", expectedText: "住在杭州。", text: "住在上海。",
    });
    expect(invoke).toHaveBeenNthCalledWith(3, "assistant_memory_replace_section", {
      memoryType: "偏好与习惯", expectedText: "先看结论。", text: "先看取舍。",
    });

    memory.dialog.open = false;
    const feedback = document.createElement("div");
    document.body.append(feedback);
    memory.renderFeedback(feedback, { saved: [{ memoryType: "偏好与习惯", text: "先看取舍。" }] });
    feedback.querySelector("button")!.click();
    await vi.waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("编辑偏好与习惯"));
  });

  it("keeps the draft after a same-dimension conflict", async () => {
    vi.mocked(invoke)
      .mockResolvedValueOnce(snapshot(1, "住在杭州。", ""))
      .mockRejectedValueOnce("这栏记忆已更新。请核对最新正文后再保存。")
      .mockResolvedValueOnce(snapshot(2, "住在宁波。", ""));
    const memory = mountMemory();
    memory.openButton.click();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("住在杭州。"));

    const form = editSection(memory, "个人背景", "住在上海。");
    form.dispatchEvent(new Event("submit"));
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("这栏记忆已更新。"));
    expect(form.hidden).toBe(false);
    expect(form.querySelector("textarea")!.value).toBe("住在上海。");
    form.querySelector("button[type='button']")!.dispatchEvent(new Event("click"));
    expect(form.hidden).toBe(true);
    expect(memory.dialog.textContent).toContain("住在宁波。");
  });

  it("only starts organization after every section leaves edit mode", async () => {
    vi.mocked(invoke)
      .mockResolvedValueOnce(snapshot(1, "住在杭州。", "住在杭州。"))
      .mockResolvedValueOnce("applied")
      .mockResolvedValueOnce(snapshot(2, "用户常住杭州。", ""));
    const memory = mountMemory();
    memory.openButton.click();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("住在杭州。"));
    const organize = [...memory.dialog.querySelectorAll("button")]
      .find(button => button.textContent === "整理记忆")!;
    expect(organize.disabled).toBe(false);

    const background = editSection(memory, "个人背景", "住在杭州。");
    const preference = editSection(memory, "偏好与习惯", "住在杭州。");
    expect(organize.disabled).toBe(true);
    organize.click();
    expect(invoke).toHaveBeenCalledTimes(1);
    background.querySelector<HTMLButtonElement>("button[type='button']")!.click();
    expect(organize.disabled).toBe(true);
    preference.querySelector<HTMLButtonElement>("button[type='button']")!.click();
    expect(organize.disabled).toBe(false);

    organize.click();
    expect(organize.disabled).toBe(true);
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("用户常住杭州。"));
    expect(memory.dialog.textContent).toContain("整理完成");
    expect(invoke).toHaveBeenNthCalledWith(2, "assistant_memory_organize_sections");
  });

  it("keeps an open draft when background organization refreshes the saved sections", async () => {
    vi.mocked(invoke)
      .mockResolvedValueOnce(snapshot(1, "住在杭州。", ""))
      .mockResolvedValueOnce(snapshot(2, "用户常住杭州。", "提交说明用中文。"));
    const memory = mountMemory();
    memory.openButton.click();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("住在杭州。"));
    const form = editSection(memory, "个人背景", "住在宁波。");
    memory.organizationChanged();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("提交说明用中文。"));
    expect(form.hidden).toBe(false);
    expect(form.querySelector("textarea")!.value).toBe("住在宁波。");
    expect([...memory.dialog.querySelectorAll("button")].find(button => button.textContent === "整理记忆")!.disabled).toBe(true);
  });

  it("clears organization progress without overwriting a more recent save", async () => {
    let finishRefresh!: (value: MemorySections) => void;
    vi.mocked(invoke)
      .mockResolvedValueOnce({ ...snapshot(1, "住在杭州。", ""), organizing: true })
      .mockReturnValueOnce(new Promise<MemorySections>(resolve => { finishRefresh = resolve; }))
      .mockResolvedValueOnce(snapshot(3, "住在宁波。", ""));
    const memory = mountMemory();
    memory.openButton.click();
    await vi.waitFor(() => expect(memory.dialog.textContent).toContain("整理中…"));
    const form = editSection(memory, "个人背景", "住在宁波。");
    memory.organizationChanged();
    form.dispatchEvent(new Event("submit"));
    await vi.waitFor(() => expect(form.hidden).toBe(true));
    finishRefresh({ ...snapshot(2, "用户常住杭州。", ""), organizing: false });
    await vi.waitFor(() => {
      expect(memory.dialog.textContent).not.toContain("整理中…");
      expect(memory.dialog.textContent).toContain("住在宁波。");
      expect(memory.dialog.textContent).not.toContain("用户常住杭州。");
    });
  });

  it("keeps the requested category focus when an organization refresh supersedes the first read", async () => {
    let finishFirstLoad!: (value: MemorySections) => void;
    vi.mocked(invoke)
      .mockReturnValueOnce(new Promise<MemorySections>(resolve => { finishFirstLoad = resolve; }))
      .mockResolvedValueOnce(snapshot(2, "", "先看结论。"));
    const memory = mountMemory();
    const feedback = document.createElement("div");
    memory.renderFeedback(feedback, { saved: [{ memoryType: "偏好与习惯", text: "先看结论。" }] });
    feedback.querySelector("button")!.click();
    memory.organizationChanged();
    finishFirstLoad(snapshot(1, "", "先看结论。"));
    await vi.waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("编辑偏好与习惯"));
  });
});

describe("assistant memory selection", () => {
  it("preserves UTF-16 offsets after an emoji and across lines", () => {
    expect(validMemorySelection("🐾\n给国内同事用中文", 3, 9)).toEqual({ start: 3, end: 9 });
  });

  it("rejects half of a surrogate pair, a whitespace range, and stale offsets", () => {
    expect(validMemorySelection("🐾 偏好", 1, 5)).toBeNull();
    expect(validMemorySelection("🐾 偏好", 2, 3)).toBeNull();
    expect(validMemorySelection("🐾 偏好", 2, 6)).toBeNull();
  });
});
