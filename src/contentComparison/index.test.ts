// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mountContentComparison } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(listen).mockResolvedValue(() => {});
});

afterEach(() => {
  window.dispatchEvent(new Event("pagehide"));
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

function input(editor: HTMLTextAreaElement, value: string) {
  editor.value = value;
  editor.dispatchEvent(new Event("input", { bubbles: true }));
}

function click(root: HTMLElement, label: string) {
  const button = Array.from(root.querySelectorAll("button")).find(item => item.textContent === label);
  expect(button).toBeDefined();
  button!.click();
}

it("compares the edited texts, shows the whitespace legend, and restores both drafts", async () => {
  vi.mocked(invoke).mockResolvedValueOnce({
    rows: [{
      left: { number: 1, text: "a", ending: "\n", missingFinalNewline: false },
      right: { number: 1, text: "\ta ", ending: "", missingFinalNewline: true },
      changed: true,
    }],
    differences: [
      { kind: "text", row: 0, left: [0, 0], right: [0, 1] },
      { kind: "text", row: 0, left: [1, 1], right: [2, 3] },
      { kind: "finalNewline", row: 0, side: "right" },
    ],
  });
  const root = document.createElement("main");
  document.body.append(root);
  await mountContentComparison(root);
  const [left, right] = root.querySelectorAll("textarea");
  expect(left.labels?.[0].textContent).toBe("原型对象");
  expect(right.labels?.[0].textContent).toBe("对比对象");
  input(left, "a\n");
  input(right, "\ta ");
  click(root, "对比");
  await vi.waitFor(() => expect(root.querySelector<HTMLElement>("[data-result]")?.hidden).toBe(false));
  expect(root.querySelector("[data-result]")?.textContent).toContain("⇥a·");
  expect(invoke).toHaveBeenCalledWith("content_comparison_compare", { left: "a\n", right: "\ta " });
  expect(root.querySelector("[data-result]")?.textContent).toContain("文件末尾无换行");
  expect(root.querySelector("[data-result]")?.textContent).toContain("· 空格");
  const line = root.querySelector("[data-right] [data-source-line]")!;
  const range = document.createRange();
  range.selectNodeContents(line);
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(range);
  const setData = vi.fn();
  const copy = new Event("copy", { bubbles: true, cancelable: true });
  Object.defineProperty(copy, "clipboardData", { value: { setData } });
  line.dispatchEvent(copy);
  expect(setData).toHaveBeenCalledWith("text/plain", "\ta ");
  click(root, "下一处");
  click(root, "下一处");
  expect(root.querySelector(".is-current-difference")?.textContent).toBe("文件末尾无换行");
  click(root, "返回编辑");
  expect(left.value).toBe("a\n");
  expect(right.value).toBe("\ta ");
});

function dropInto(root: HTMLElement, id: number, x: number) {
  const [left, right] = root.querySelectorAll<HTMLElement>("[data-side]");
  left.getBoundingClientRect = () => new DOMRect(0, 0, 200, 100);
  right.getBoundingClientRect = () => new DOMRect(210, 0, 200, 100);
  const handler = vi.mocked(listen).mock.calls.find(([name]) => name === "deskmon-comparison-drop")![1];
  handler({ event: "deskmon-comparison-drop", id, payload: { id, x, y: 40 } });
}

it("imports into the targeted side and replaces existing text only after confirmation", async () => {
  const root = document.createElement("main");
  await mountContentComparison(root);
  const [left, right] = root.querySelectorAll("textarea");
  input(left, "左侧草稿");
  vi.mocked(invoke).mockResolvedValueOnce("右侧文件");
  dropInto(root, 1, 230);
  await vi.waitFor(() => expect(right.value).toBe("右侧文件"));

  vi.mocked(invoke).mockResolvedValueOnce("另一个文件");
  dropInto(root, 2, 40);
  const confirm = root.querySelector<HTMLElement>('[data-side="left"] .comparison-confirm')!;
  await vi.waitFor(() => expect(confirm.hidden).toBe(false));
  expect(left.value).toBe("左侧草稿");
  click(confirm, "取消");
  expect(left.value).toBe("左侧草稿");

  vi.mocked(invoke).mockResolvedValueOnce("另一个文件");
  dropInto(root, 3, 40);
  await vi.waitFor(() => expect(confirm.hidden).toBe(false));
  click(confirm, "替换");
  expect(left.value).toBe("另一个文件");
  expect(right.value).toBe("右侧文件");

  vi.mocked(invoke).mockRejectedValueOnce("仅支持 UTF-8 文本文件");
  dropInto(root, 4, 40);
  await vi.waitFor(() => expect(root.querySelector('[data-side="left"] .comparison-error')?.textContent).toBe("仅支持 UTF-8 文本文件"));
  expect(left.value).toBe("另一个文件");
});

it("keeps newer edits, reports the affected side, and ignores drops in results", async () => {
  const root = document.createElement("main");
  await mountContentComparison(root);
  const [left, right] = root.querySelectorAll("textarea");
  let finishRead!: (text: string) => void;
  vi.mocked(invoke).mockImplementationOnce(() => new Promise(resolve => { finishRead = resolve; }));
  dropInto(root, 1, 40);
  input(left, "新草稿");
  finishRead("读取的旧内容");

  vi.mocked(invoke).mockRejectedValueOnce({ side: "left", message: "最多支持 1 MiB 的 UTF-8 文本" });
  click(root, "对比");
  await vi.waitFor(() => expect(root.querySelector('[data-side="left"] .comparison-error')?.textContent).toContain("1 MiB"));
  expect(left.value).toBe("新草稿");
  expect(root.querySelector<HTMLElement>('[data-side="left"] .comparison-confirm')?.hidden).toBe(true);

  input(left, "新草稿\n共同文本\n末尾");
  input(right, "共同文本\n");
  const common = { text: "共同文本", ending: "\n", missingFinalNewline: false };
  vi.mocked(invoke).mockResolvedValueOnce({
    rows: [
      { left: { number: 1, text: "新草稿", ending: "\n", missingFinalNewline: false }, right: null, changed: true },
      { left: { number: 2, ...common }, right: { number: 1, ...common }, changed: false },
      { left: { number: 3, text: "末尾", ending: "", missingFinalNewline: true }, right: null, changed: true },
    ],
    differences: [
      { kind: "lines", start: 0, end: 1 },
      { kind: "lines", start: 2, end: 3 },
      { kind: "finalNewline", row: 2, side: "left" },
    ],
  });
  click(root, "对比");
  await vi.waitFor(() => expect(root.querySelector(".comparison-summary")?.textContent).toBe("第 1 处，共 3 处差异"));
  click(root, "下一处");
  expect(root.querySelector(".comparison-summary")?.textContent).toBe("第 2 处，共 3 处差异");
  dropInto(root, 2, 40);
  expect(invoke).not.toHaveBeenCalledWith("content_comparison_import", { id: 2 });
});

it("selects successive character changes on the same line and copies across the highlights", async () => {
  const root = document.createElement("main");
  document.body.append(root);
  await mountContentComparison(root);
  const [left, right] = root.querySelectorAll("textarea");
  const leftText = "timeout=500, retries=2";
  const rightText = "timeout=800, retries=4";
  input(left, leftText);
  input(right, rightText);
  vi.mocked(invoke).mockResolvedValueOnce({
    rows: [{
      left: { number: 1, text: leftText, ending: "", missingFinalNewline: false },
      right: { number: 1, text: rightText, ending: "", missingFinalNewline: false },
      changed: true,
    }],
    differences: [
      { kind: "text", row: 0, left: [8, 9], right: [8, 9] },
      { kind: "text", row: 0, left: [21, 22], right: [21, 22] },
    ],
  });
  click(root, "对比");
  const selected = () => Array.from(root.querySelectorAll(".is-current-difference"), part => part.textContent);
  const summary = () => root.querySelector(".comparison-summary")?.textContent;
  await vi.waitFor(() => expect(selected()).toEqual(["5", "8"]));
  expect(summary()).toBe("第 1 处，共 2 处差异");
  expect(Array.from(root.querySelectorAll(".comparison-fragment"), part => part.textContent)).toEqual(["5", "2", "8", "4"]);

  const rightPane = root.querySelector<HTMLElement>("[data-right]")!;
  const target = rightPane.querySelectorAll<HTMLElement>(".comparison-fragment")[1];
  Object.defineProperty(rightPane, "clientWidth", { value: 200 });
  rightPane.getBoundingClientRect = () => new DOMRect(0, 0, 200, 100);
  target.getBoundingClientRect = () => new DOMRect(260, 0, 12, 20);
  click(root, "下一处");
  expect(selected()).toEqual(["2", "4"]);
  expect(summary()).toBe("第 2 处，共 2 处差异");
  expect(rightPane.scrollLeft).toBeGreaterThan(0);
  click(root, "上一处");
  expect(selected()).toEqual(["5", "8"]);

  const line = rightPane.querySelector("[data-source-line]")!;
  const range = document.createRange();
  range.setStart(line.firstChild!, 4);
  range.setEnd(target.firstChild!, 1);
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(range);
  const setData = vi.fn();
  const copy = new Event("copy", { bubbles: true, cancelable: true });
  Object.defineProperty(copy, "clipboardData", { value: { setData } });
  line.dispatchEvent(copy);
  expect(setData).toHaveBeenCalledWith("text/plain", rightText.slice(4));
});

it("navigates into an offscreen group of densely packed changes without rendering every highlight", async () => {
  vi.stubGlobal("IntersectionObserver", class {
    observe() {}
    disconnect() {}
  });
  const root = document.createElement("main");
  await mountContentComparison(root);
  const [left, right] = root.querySelectorAll("textarea");
  const leftText = "aX".repeat(260);
  const rightText = "aY".repeat(260);
  input(left, leftText);
  input(right, rightText);
  vi.mocked(invoke).mockResolvedValueOnce({
    rows: [{
      left: { number: 1, text: leftText, ending: "", missingFinalNewline: false },
      right: { number: 1, text: rightText, ending: "", missingFinalNewline: false },
      changed: true,
    }],
    differences: Array.from({ length: 260 }, (_, index) => ({
      kind: "text", row: 0, left: [index * 2 + 1, index * 2 + 2], right: [index * 2 + 1, index * 2 + 2],
    })),
  });
  click(root, "对比");
  await vi.waitFor(() => expect(root.querySelector(".comparison-summary")?.textContent).toBe("第 1 处，共 260 处差异"));
  expect(root.querySelectorAll(".comparison-fragment").length).toBeLessThan(520);
  const next = root.querySelector<HTMLButtonElement>("[data-next]")!;
  for (let index = 1; index < 220; index += 1) next.click();
  expect(root.querySelector(".comparison-summary")?.textContent).toBe("第 220 处，共 260 处差异");
  expect(Array.from(root.querySelectorAll(".is-current-difference"), part => part.textContent)).toEqual(["X", "Y"]);
  expect(root.querySelectorAll(".comparison-fragment").length).toBeLessThan(520);
  expect(root.querySelector("[data-right] [data-source-line]")?.textContent).toBe(rightText);
});
