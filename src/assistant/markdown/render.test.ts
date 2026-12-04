// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { parseMarkdown } from "./parser";
import { displaysReply, renderReply } from "./render";
import { markdownSelection } from "./selection";

function reply() {
  const body = document.createElement("div");
  const actions = { openLink: vi.fn(), copyCode: vi.fn(async (_source: string) => {}) };
  return { body, actions, update: (source: string) => renderReply(body, source, parseMarkdown(source), actions) };
}

describe("assistant Markdown", () => {
  it("resolves an unfinished inline format and a late table header without replacing stable blocks", () => {
    const { body, update } = reply();
    update("先读这段。\n\n**重点");
    const first = body.firstElementChild;
    expect(body.children[1].textContent).toBe("**重点");
    update("先读这段。\n\n**重点**\n\n| 一 | 二 |");
    expect(body.firstElementChild).toBe(first);
    expect(body.querySelector("strong")?.textContent).toBe("重点");
    expect(body.querySelector("table")).toBeNull();
    update("先读这段。\n\n**重点**\n\n| 一 | 二 |\n| -- | -- |\n| 甲 | 乙 |");
    expect(body.firstElementChild).toBe(first);
    expect(body.querySelector("th")?.textContent).toBe("一");
    expect(body.querySelector("td")?.textContent).toBe("甲");
    body.querySelector(".assistant-markdown-scroll")!.scrollLeft = 20;
    update("先读这段。\n\n**重点**\n\n| 一 | 二 |\n| -- | -- |\n| 甲 | 乙 |\n| 丙 | 丁 |");
    expect(body.querySelector(".assistant-markdown-scroll")?.scrollLeft).toBe(20);
  });

  it("highlights and copies the exact code of an unclosed fenced block", async () => {
    const { body, actions, update } = reply();
    const source = '```rust\nlet emoji = "🙂";\n  let next = 2;';
    update(source);
    expect(displaysReply(body, source)).toBe(true);
    expect(body.querySelector(".hljs-keyword")?.textContent).toBe("let");
    body.querySelector("button")!.click();
    expect(actions.copyCode).toHaveBeenCalledWith('let emoji = "🙂";\n  let next = 2;');
    await Promise.resolve();
    expect(body.querySelector("button")?.textContent).toBe("已复制");
  });

  it("opens only web URLs and treats model HTML as text", () => {
    const { body, actions, update } = reply();
    update("https://example.com/post [local](file:///local) [mail](mailto:help@example.com)\n\n<img src='https://example.com/pixel'>");
    expect(body.querySelectorAll("a")).toHaveLength(1);
    expect(body.querySelector("img")).toBeNull();
    expect(body.textContent).toContain("<img");
    body.querySelector("a")!.click();
    expect(actions.openLink).toHaveBeenCalledExactlyOnceWith("https://example.com/post");
  });

  it("preserves visible selection across emphasis, task items and highlighted code", () => {
    const { body, update } = reply();
    update("开头 **甲🙂乙**\n\n- [x] 一项\n\n```js\nconst value = 1;\n  next()\n```");
    const range = document.createRange();
    const code = body.querySelector("pre code")!;
    const checkbox = body.querySelector("input")!;
    expect(checkbox.checked && checkbox.disabled).toBe(true);
    range.setStart(body.querySelector("strong")!.firstChild!, 1);
    range.setEnd(code, code.childNodes.length);
    const selected = "🙂乙\n一项\nconst value = 1;\n  next()";
    expect(markdownSelection(body, range)).toEqual({ start: 4, end: 4 + selected.length, text: selected });
  });
});
