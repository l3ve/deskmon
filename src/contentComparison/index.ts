import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { ComparisonResult, type Comparison, type Side } from "./result";
import "./styles.css";

type Point = { x: number; y: number };
type FileDrop = Point & { id: number };
type CompareError = { side: Side | null; message: string };
const sides = ["left", "right"] as const;

export async function mountContentComparison(root: HTMLElement): Promise<void> {
  root.innerHTML = `
    <main class="content-comparison">
      <div class="comparison-editor">
        <div class="comparison-columns">
          <section class="comparison-input" data-side="left">
            <label for="comparison-left">原型对象</label>
            <p id="comparison-left-hint">粘贴文本或拖入文件</p>
            <textarea id="comparison-left" aria-describedby="comparison-left-hint" wrap="off" spellcheck="false"></textarea>
            <p class="comparison-error" role="status"></p>
            <div class="comparison-confirm" hidden>
              <span>用拖入的文件替换此侧文本？</span>
              <button type="button" data-cancel>取消</button>
              <button type="button" data-replace>替换</button>
            </div>
          </section>
          <section class="comparison-input" data-side="right">
            <label for="comparison-right">对比对象</label>
            <p id="comparison-right-hint">粘贴文本或拖入文件</p>
            <textarea id="comparison-right" aria-describedby="comparison-right-hint" wrap="off" spellcheck="false"></textarea>
            <p class="comparison-error" role="status"></p>
            <div class="comparison-confirm" hidden>
              <span>用拖入的文件替换此侧文本？</span>
              <button type="button" data-cancel>取消</button>
              <button type="button" data-replace>替换</button>
            </div>
          </section>
        </div>
        <footer class="comparison-footer">
          <p class="comparison-error" role="status" data-feedback></p>
          <button type="button" class="comparison-primary" data-compare>对比</button>
        </footer>
      </div>
      <div class="comparison-result" data-result hidden></div>
    </main>`;

  const editor = root.querySelector<HTMLElement>(".comparison-editor")!;
  const resultView = root.querySelector<HTMLElement>("[data-result]")!;
  const compareButton = root.querySelector<HTMLButtonElement>("[data-compare]")!;
  const feedback = root.querySelector<HTMLElement>("[data-feedback]")!;
  const panels = {
    left: createPanel(editor.querySelector<HTMLElement>('[data-side="left"]')!),
    right: createPanel(editor.querySelector<HTMLElement>('[data-side="right"]')!),
  };
  let active = true;

  const result = new ComparisonResult(resultView, () => {
    resultView.hidden = true;
    result.clear();
    editor.hidden = false;
    compareButton.focus();
  });

  compareButton.addEventListener("click", async () => {
    compareButton.disabled = true;
    compareButton.textContent = "对比中…";
    feedback.textContent = "";
    panels.left.error.textContent = "";
    panels.right.error.textContent = "";
    const left = panels.left.source;
    const right = panels.right.source;
    const current = () => active && left === panels.left.source && right === panels.right.source;
    try {
      const comparison = await invoke<Comparison>("content_comparison_compare", { left, right });
      if (!current() || !await result.render(comparison, current) || !current()) return;
      for (const side of sides) panels[side].discardImport();
      editor.hidden = true;
      resultView.hidden = false;
      result.show();
    } catch (error) {
      if (!current()) return;
      if (isCompareError(error)) {
        const target = error.side ? panels[error.side].error : feedback;
        target.textContent = error.message;
      } else {
        feedback.textContent = typeof error === "string" ? error : "无法对比文本，请重试";
      }
    } finally {
      compareButton.disabled = false;
      compareButton.textContent = "对比";
    }
  });

  function targetAt(point: Point): Side | undefined {
    if (editor.hidden) return;
    return sides.find(side => {
      const box = panels[side].area.getBoundingClientRect();
      // On macOS, the Wry drop position and DOM bounds are both in WebView points.
      return point.x >= box.left && point.x < box.right && point.y >= box.top && point.y < box.bottom;
    });
  }

  function highlight(target?: Side) {
    for (const side of sides) panels[side].area.classList.toggle("is-dropping", side === target);
  }

  const subscriptions = await Promise.allSettled([
    getCurrentWebview().onDragDropEvent(({ payload }) => {
      if (active) highlight(payload.type === "enter" || payload.type === "over" ? targetAt(payload.position) : undefined);
    }),
    listen<FileDrop>("deskmon-comparison-drop", ({ payload }) => {
      if (!active) return;
      const side = targetAt(payload);
      highlight();
      if (side) void panels[side].importFile(payload.id, () => active && !editor.hidden);
    }),
  ]);
  if (subscriptions.some(item => item.status === "rejected")) feedback.textContent = "文件拖放暂不可用，仍可粘贴文本";
  window.addEventListener("pagehide", () => {
    active = false;
    for (const item of subscriptions) if (item.status === "fulfilled") item.value();
  }, { once: true });
}

function createPanel(area: HTMLElement) {
  const input = area.querySelector("textarea")!;
  const error = area.querySelector<HTMLElement>(".comparison-error")!;
  const confirm = area.querySelector<HTMLElement>(".comparison-confirm")!;
  let source = "";
  let revision = 0;
  let replacement: string | null = null;

  function discardImport() {
    revision += 1;
    replacement = null;
    confirm.hidden = true;
  }

  function setSource(text: string) {
    discardImport();
    source = text;
    input.value = text;
  }

  input.addEventListener("input", () => {
    discardImport();
    error.textContent = "";
    source = input.value;
  });
  area.querySelector("[data-cancel]")!.addEventListener("click", discardImport);
  area.querySelector("[data-replace]")!.addEventListener("click", () => {
    if (replacement !== null) setSource(replacement);
  });

  return {
    area,
    error,
    get source() { return source; },
    discardImport,
    async importFile(id: number, open: () => boolean) {
      discardImport();
      const request = revision;
      error.textContent = "";
      try {
        const text = await invoke<string>("content_comparison_import", { id });
        if (!open() || request !== revision) return;
        if (!source) {
          setSource(text);
        } else {
          replacement = text;
          confirm.hidden = false;
        }
      } catch (failure) {
        if (open() && request === revision) {
          error.textContent = typeof failure === "string" ? failure : "无法读取文件";
        }
      }
    },
  };
}

function isCompareError(error: unknown): error is CompareError {
  if (typeof error !== "object" || error === null || !("side" in error) || !("message" in error)) return false;
  return (error.side === null || error.side === "left" || error.side === "right") && typeof error.message === "string";
}
