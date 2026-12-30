// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mountScreenshot } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ label: "screenshot-test" }),
}));

const invokeMock = vi.mocked(invoke);

function pointer(target: Element, type: string, x: number, y: number, pointerId = 1) {
  target.dispatchEvent(new PointerEvent(type, {
    bubbles: true, cancelable: true, button: 0, pointerId,
    clientX: x, clientY: y,
  }));
}

function mockPointerCapture(element: Element) {
  const pointers = new Set<number>();
  element.setPointerCapture = (pointerId) => { pointers.add(pointerId); };
  element.hasPointerCapture = (pointerId) => pointers.has(pointerId);
  element.releasePointerCapture = (pointerId) => { pointers.delete(pointerId); };
}

function canvasContextDouble() {
  return {
    setTransform: vi.fn(), clearRect: vi.fn(), scale: vi.fn(),
    save: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), stroke: vi.fn(),
    rect: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(),
    measureText: vi.fn((text: string) => ({ width: text.length * 12 })),
    strokeText: vi.fn(), fillText: vi.fn(), drawImage: vi.fn(),
  };
}

async function openEditor() {
  const contexts = new Map<HTMLCanvasElement, ReturnType<typeof canvasContextDouble>>();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(
    function (this: HTMLCanvasElement) {
      let context = contexts.get(this);
      if (!context) {
        context = canvasContextDouble();
        contexts.set(this, context);
      }
      return context as unknown as CanvasRenderingContext2D;
    },
  );
  const root = document.createElement("main");
  document.body.append(root);
  mountScreenshot(root);
  const overlay = root.querySelector(".screenshot-overlay")!;
  const canvas = root.querySelector<HTMLCanvasElement>(".screenshot-annotation-canvas")!;
  const image = root.querySelector<HTMLImageElement>(".screenshot-frozen-image")!;
  image.decode = vi.fn(async () => {});
  mockPointerCapture(overlay);
  mockPointerCapture(canvas);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(100, 100, 320, 220));
  pointer(overlay, "pointerdown", 100, 100);
  pointer(overlay, "pointerup", 420, 320);
  await vi.waitFor(() => expect(overlay.getAttribute("data-mode")).toBe("editing"));

  return {
    root, canvas, contexts,
    button: (label: string) => {
      const button = root.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
      expect(button, label).not.toBeNull();
      return button!;
    },
    point: (type: string, x: number, y: number, pointerId = 1) =>
      pointer(canvas, type, 100 + x, 100 + y, pointerId),
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command) => {
    if (command === "screenshot_claim_selection") return true as never;
    if (command === "capture_screenshot_selection") return {
      captureId: "fixture", dataUrl: "data:image/png;base64,AA==",
      pixelWidth: 640, pixelHeight: 440, providerName: "测试模型",
    } as never;
    return null as never;
  });
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    queueMicrotask(() => callback(0));
    return 1;
  });
});

afterEach(() => {
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("选择重叠处最上层标注，点空白后收起删除入口", async () => {
  const { root, button, point } = await openEditor();
  button("矩形").click();
  point("pointerdown", 20, 20);
  point("pointerup", 180, 100);
  button("箭头").click();
  point("pointerdown", 40, 20);
  point("pointerup", 105, 20);

  button("选择").click();
  point("pointerdown", 60, 20);
  point("pointerup", 60, 20);
  const frame = root.querySelector<HTMLElement>(".screenshot-annotation-selection")!;
  expect(frame.hidden).toBe(false);
  expect(parseFloat(frame.style.width)).toBeLessThan(100);
  expect(button("删除标注").hidden).toBe(false);

  point("pointerdown", 140, 70);
  point("pointerup", 140, 70);
  expect(frame.hidden).toBe(true);
  expect(button("删除标注").hidden).toBe(true);
});

it("拖动到选区边缘停止，取消的拖动不影响一次撤销", async () => {
  const { root, button, point } = await openEditor();
  button("矩形").click();
  point("pointerdown", 30, 40);
  point("pointerup", 100, 100);
  button("选择").click();
  point("pointerdown", 30, 60);
  const frame = root.querySelector<HTMLElement>(".screenshot-annotation-selection")!;
  const initial = { left: frame.style.left, top: frame.style.top };

  point("pointermove", 170, 80);
  point("pointermove", 355, 100);
  expect(parseFloat(frame.style.left) + parseFloat(frame.style.width)).toBe(320);
  expect(frame.style.top).not.toBe(initial.top);
  point("pointerup", 355, 100);
  const moved = { left: frame.style.left, top: frame.style.top };

  point("pointerdown", 248, 105, 7);
  point("pointermove", 180, 75, 7);
  expect(frame.style.left).not.toBe(moved.left);
  point("pointercancel", 180, 75, 7);
  expect(frame.style.left).toBe(moved.left);
  expect(frame.style.top).toBe(moved.top);

  button("撤销").click();
  expect(frame.hidden).toBe(false);
  expect(frame.style.left).toBe(initial.left);
  expect(frame.style.top).toBe(initial.top);
  button("撤销").click();
  expect(frame.hidden).toBe(true);
  expect(button("撤销").disabled).toBe(true);
});

it("用选中框删除较早的标注，撤销恢复层级，保存只合成编辑后的画面", async () => {
  const { root, canvas, contexts, button, point } = await openEditor();
  const context = contexts.get(canvas)!;
  button("矩形").click();
  point("pointerdown", 20, 20);
  point("pointerup", 150, 100);
  button("箭头").click();
  point("pointerdown", 45, 20);
  point("pointerup", 110, 20);
  button("文字").click();
  point("pointerdown", 20, 120);
  point("pointerup", 20, 120);
  const textArea = root.querySelector("textarea")!;
  textArea.value = "检查\n  \n细节";
  button("选择").click();
  point("pointerdown", 28, 151);
  point("pointerup", 28, 151);
  expect(button("删除标注").hidden).toBe(true);
  point("pointerdown", 28, 129);
  point("pointerup", 63, 155);
  expect(context.fillText).toHaveBeenCalledWith("检查", 55, 146);
  expect(context.fillText).toHaveBeenCalledWith("细节", 55, 194);

  point("pointerdown", 20, 65);
  point("pointerup", 20, 65);
  const deleteButton = button("删除标注");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace", bubbles: true }));
  expect(deleteButton.hidden).toBe(false);
  context.rect.mockClear();
  context.moveTo.mockClear();
  context.fillText.mockClear();
  deleteButton.click();
  expect(deleteButton.hidden).toBe(true);
  expect(context.rect).not.toHaveBeenCalled();
  expect(context.moveTo).toHaveBeenCalledWith(45, 20);
  expect(context.fillText).toHaveBeenCalledWith("检查", 55, 146);

  context.rect.mockClear();
  button("撤销").click();
  expect(context.rect).toHaveBeenCalledWith(20, 20, 130, 80);
  point("pointerdown", 60, 20);
  point("pointerup", 60, 20);
  const frame = root.querySelector<HTMLElement>(".screenshot-annotation-selection")!;
  expect(parseFloat(frame.style.width)).toBeLessThan(100);

  deleteButton.click();
  let exportedCanvas: HTMLCanvasElement | undefined;
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(function (this: HTMLCanvasElement, callback) {
    exportedCanvas = this;
    callback(new Blob(["fixture"], { type: "image/png" }));
  });
  context.rect.mockClear();
  context.moveTo.mockClear();
  context.fillText.mockClear();
  button("保存截图").click();
  await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("save_screenshot_png", {
    captureId: "fixture",
    pngBase64: "Zml4dHVyZQ==",
  }));
  expect(context.rect).toHaveBeenCalledWith(20, 20, 130, 80);
  expect(context.moveTo).not.toHaveBeenCalled();
  expect(context.fillText).toHaveBeenCalledWith("检查", 55, 146);
  expect(exportedCanvas?.width).toBe(640);
  expect(exportedCanvas?.height).toBe(440);
  expect(contexts.get(exportedCanvas!)?.drawImage.mock.calls).toEqual([
    [root.querySelector(".screenshot-frozen-image"), 0, 0, 640, 440],
    [canvas, 0, 0],
  ]);
});

it("选中框靠近上方工具栏时，删除按钮仍在工具栏外", async () => {
  vi.stubGlobal("innerHeight", 340);
  const { root, button, point } = await openEditor();
  const toolbar = root.querySelector<HTMLElement>(".screenshot-toolbar-stack")!;
  const remove = button("删除标注");
  const rectAtPosition = (element: HTMLElement, width: number, height: number) =>
    new DOMRect(parseFloat(element.style.left) || 0, parseFloat(element.style.top) || 0, width, height);
  vi.spyOn(toolbar, "getBoundingClientRect").mockImplementation(() => rectAtPosition(toolbar, 300, 44));
  vi.spyOn(remove, "getBoundingClientRect").mockImplementation(() => rectAtPosition(remove, 24, 24));

  button("矩形").click();
  point("pointerdown", 20, 0);
  point("pointerup", 80, 45);
  button("选择").click();
  point("pointerdown", 60, 0);
  point("pointerup", 60, 0);

  await vi.waitFor(() => {
    expect(remove.hidden).toBe(false);
    expect(toolbar.getBoundingClientRect().bottom).toBeLessThan(100);
    expect(remove.getBoundingClientRect().top).toBeGreaterThanOrEqual(toolbar.getBoundingClientRect().bottom);
  });
});

it("把当前标注合成到会话附件，交接失败后保留画面并允许重试", async () => {
  const { root, canvas, contexts, button, point } = await openEditor();
  let fail: ((error: string) => void) | undefined;
  invokeMock.mockImplementation((command) => {
    if (command === "screenshot_attachment_scope") return Promise.resolve(7 as never);
    if (command === "add_screenshot_to_conversation" && !fail) {
      return new Promise((_, reject) => { fail = reject; });
    }
    return Promise.resolve(undefined as never);
  });
  button("文字").click();
  point("pointerdown", 20, 120);
  root.querySelector("textarea")!.value = "看这里";
  let exported: HTMLCanvasElement | undefined;
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(function (this: HTMLCanvasElement, callback) {
    exported = this;
    callback(new Blob(["fixture"], { type: "image/png" }));
  });

  const add = button("添加到对话");
  add.click();
  await vi.waitFor(() => expect(fail).toBeTypeOf("function"));
  expect(add.disabled).toBe(true);
  expect(button("保存截图").disabled).toBe(true);
  expect(button("AI 文字提取").disabled).toBe(true);
  add.click();
  expect(invokeMock.mock.calls.filter(([command]) => command === "add_screenshot_to_conversation")).toHaveLength(1);
  expect(contexts.get(canvas)?.fillText).toHaveBeenCalledWith("看这里", 20, 120);
  expect(contexts.get(exported!)?.drawImage.mock.calls).toEqual([
    [root.querySelector(".screenshot-frozen-image"), 0, 0, 640, 440],
    [canvas, 0, 0],
  ]);

  fail!("当前对话模型不支持图片");
  await vi.waitFor(() => expect(add.disabled).toBe(false));
  expect(root.textContent).toContain("当前对话模型不支持图片");
  expect(root.querySelector(".screenshot-editor")?.hasAttribute("hidden")).toBe(false);
  add.click();
  await vi.waitFor(() => expect(invokeMock).toHaveBeenLastCalledWith("add_screenshot_to_conversation", {
    captureId: "fixture", scopeId: 7, pngBase64: "Zml4dHVyZQ==",
  }));
  expect(invokeMock.mock.calls.filter(([command]) => command === "add_screenshot_to_conversation")).toHaveLength(2);
});

it("截图识别缺少 API Key 时打开模型服务并保留当前截图", async () => {
  const { root, button } = await openEditor();
  invokeMock.mockImplementation(command => command === "extract_screenshot_text"
    ? Promise.reject({ message: "未配置模型服务 API Key", missingKey: true })
    : Promise.resolve(undefined as never));
  button("AI 文字提取").click();
  await vi.waitFor(() => expect(button("配置 API Key").hidden).toBe(false));
  button("配置 API Key").click();
  await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("open_screenshot_model_service", { captureId: "fixture" }));
  expect(root.querySelector(".screenshot-editor")?.hasAttribute("hidden")).toBe(false);
});
