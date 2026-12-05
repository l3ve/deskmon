/// <reference types="vite/client" />
// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import replyChartGuide from "../../../src-tauri/src/assistant/reply-charts.md?raw";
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

  it("presents a completed chart in stream order and keeps it if the next chart is interrupted", () => {
    const { body, update } = reply();
    const opening = "**本月支出**\n\n```deskmon-chart\n";
    const data = '{"type":"pie","title":"支出构成","slices":[{"label":"房租","value":3},{"label":"其他","value":1}]}';
    update(opening + data.slice(0, 28));
    expect(body.querySelector("strong")?.textContent).toBe("本月支出");
    expect(body.querySelector("figure")).toBeNull();
    expect(body.textContent).toBe("本月支出");
    update(opening + data + "\n``");
    expect(body.querySelector("figure")).toBeNull();
    update(opening + data + "\n```");
    const chart = body.querySelector("figure[aria-label='支出构成']");
    expect(chart?.textContent).toContain("房租");
    const continuing = opening + data + "\n```\n\n本月房租最高。";
    update(continuing + "\n\n```deskmon-chart\n" + data);
    expect(body.querySelectorAll("figure")).toHaveLength(1);
    expect(body.children[1]).toBe(chart);
    expect(chart?.nextElementSibling?.textContent).toBe("本月房租最高。");
    expect(body.textContent).not.toContain("deskmon-chart");
    expect(body.textContent).not.toContain("图表无法显示");
  });

  it("renders both fenced examples from the model's reply chart guide", () => {
    const { body, update } = reply();
    update(replyChartGuide);

    const figures = [...body.querySelectorAll("figure")];
    expect(figures.map(figure => figure.querySelector("figcaption")?.textContent)).toEqual(["支出构成", "月度支出对比"]);
    const [pie, line] = figures;
    expect(pie.querySelector("[aria-label='房租：3000 元（75%）']")).not.toBeNull();
    expect(line.querySelector("[aria-label='去年 · 2 月：0 元']")).not.toBeNull();
    expect(line.querySelector("[aria-label^='今年 · 2 月']")).toBeNull();
    expect(body.querySelector("pre")).toBeNull();
    expect(body.textContent).not.toContain("图表无法显示");
  });

  it("shows a pie slice's original value, unit and computed share on hover and keyboard focus", () => {
    const { body, update } = reply();
    const source = '```deskmon-chart\n{"type":"pie","unit":"元","slices":[{"label":"房租","value":300},{"label":"日用品","value":100},{"label":"交通","value":0}]}\n```';
    document.body.append(body);
    try {
      update(source);
      const chart = body.querySelector("figure[aria-label='饼图']")!;
      const tooltip = chart.querySelector<HTMLElement>("[role='tooltip']")!;
      const rent = chart.querySelector<HTMLElement>("[tabindex='0'][aria-label='房租：300 元（75%）']")!;
      const transit = chart.querySelector<HTMLElement>("[tabindex='0'][aria-label='交通：0 元（0%）']")!;
      const slice = chart.querySelector("svg path")!;
      expect(tooltip.hidden).toBe(true);
      slice.dispatchEvent(new MouseEvent("mouseenter"));
      expect(tooltip.hidden).toBe(false);
      expect(tooltip.textContent).toBe("房租：300 元（75%）");
      slice.dispatchEvent(new MouseEvent("mouseleave"));
      expect(tooltip.hidden).toBe(true);
      transit.focus();
      expect(document.activeElement).toBe(transit);
      expect(tooltip.hidden).toBe(false);
      expect(tooltip.textContent).toBe("交通：0 元（0%）");
      rent.focus();
      expect(tooltip.textContent).toBe("房租：300 元（75%）");
    } finally {
      body.remove();
    }
  });

  it("compares named series on one axis, with a gap at null and a readable zero point", () => {
    const { body, update } = reply();
    update('```deskmon-chart\n{"type":"line","title":"月度支出","unit":"元","labels":["1 月","2 月","3 月"],"series":[{"name":"今年","values":[3200,null,3600]},{"name":"去年","values":[2900,0,3300]}]}\n```');
    const chart = body.querySelector("figure[aria-label='月度支出']")!;
    expect(chart.textContent).toContain("今年");
    expect(chart.textContent).toContain("去年");
    expect(chart.textContent).toContain("2 月");
    expect(chart.querySelector("[aria-label^='今年 · 2 月']")).toBeNull();
    const zero = chart.querySelector("[tabindex='0'][aria-label='去年 · 2 月：0 元']")!;
    zero.dispatchEvent(new MouseEvent("mouseenter"));
    const tooltip = chart.querySelector<HTMLElement>("[role='tooltip']")!;
    expect(tooltip.hidden).toBe(false);
    expect(tooltip.textContent).toBe("去年 · 2 月：0 元");
    const strokes = [...chart.querySelectorAll("svg path")].map(path => path.getAttribute("d"));
    expect(strokes.some(stroke => stroke?.match(/M[^LM]+M[^LM]+$/))).toBe(true);
    expect(strokes.some(stroke => stroke?.match(/M[^LM]+L[^LM]+L[^LM]+$/))).toBe(true);
  });

  it("shows nearby same-label values on mouse hover and individual values on keyboard focus", () => {
    const { body, update } = reply();
    const series = [
      { name: "今年", values: [100, 0] },
      { name: "去年", values: [101, 1000] },
      { name: "预算", values: [600, null] },
    ];
    const chart = { type: "line", unit: "元", labels: ["1 月", "2 月"], series };
    update(`\`\`\`deskmon-chart\n${JSON.stringify(chart)}\n\`\`\``);
    document.body.append(body);
    try {
      const tooltip = body.querySelector<HTMLElement>("[role='tooltip']")!;
      const labels = ["今年 · 1 月：100 元", "去年 · 1 月：101 元"];
      for (const label of labels) {
        const point = body.querySelector<HTMLElement>(`[tabindex='0'][aria-label='${label}']`)!;
        point.dispatchEvent(new MouseEvent("mouseenter"));
        expect(tooltip.hidden).toBe(false);
        expect(tooltip.textContent?.split("\n")).toEqual(labels);
        point.focus();
        expect(document.activeElement).toBe(point);
        expect(tooltip.textContent).toBe(label);
      }
    } finally {
      body.remove();
    }
  });

  it("uses matching, distinct strokes in the plot and legend when series share a color", () => {
    const { body, update } = reply();
    const series = Array.from({ length: 17 }, (_, index) => ({ name: `序列 ${index + 1}`, values: [index, index + 1] }));
    const chart = { type: "line", labels: ["1 月", "2 月"], series };
    update(`\`\`\`deskmon-chart\n${JSON.stringify(chart)}\n\`\`\``);

    const strokes = [...body.querySelectorAll("figure svg path[stroke-width]")]
      .filter(path => !path.closest("li"))
      .map(path => [path.getAttribute("stroke"), path.getAttribute("stroke-dasharray")]);
    const legend = [...body.querySelectorAll("figure li")].map(item => {
      const path = item.querySelector("svg path");
      return [item.textContent, path?.getAttribute("stroke"), path?.getAttribute("stroke-dasharray")];
    });
    expect(strokes).toHaveLength(series.length);
    expect(new Set(strokes.map(stroke => stroke[0])).size).toBeLessThan(strokes.length);
    expect(new Set(strokes.map(stroke => stroke.join("/"))).size).toBe(strokes.length);
    expect(legend).toEqual(strokes.map((stroke, index) => [series[index].name, ...stroke]));
  });

  it.each([
    ["malformed JSON", '{"type":'],
    ["a zero-total pie", '{"type":"pie","slices":[{"label":"空","value":0}]}'],
    ["a negative pie value", '{"type":"pie","slices":[{"label":"有","value":1},{"label":"负","value":-1}]}'],
    ["a mismatched series", '{"type":"line","labels":["一月","二月"],"series":[{"name":"今年","values":[1]}]}'],
    ["a non-finite point", '{"type":"line","labels":["一月"],"series":[{"name":"今年","values":[1e999]}]}'],
  ])("shows a local fallback for %s", (_reason, data) => {
    const { body, update } = reply();
    update(`开头\n\n\`\`\`deskmon-chart\n${data}\n\`\`\`\n\n**接续正文**`);
    expect([...body.children].map(element => element.textContent)).toEqual(["开头", "图表无法显示", "接续正文"]);
    expect(body.querySelector("strong")?.textContent).toBe("接续正文");
  });

  it("leaves nested chart content hidden until Markdown recognizes its matching closing fence", () => {
    const { body, update } = reply();
    const opening = '> ````deskmon-chart\n> {"type":"pie","slices":[{"label":"房租","value":1}]}\n> ';
    update(opening + "```");
    expect(body.textContent).toBe("");
    update(opening + "````");
    expect(body.querySelector("blockquote figure")?.textContent).toContain("房租");
  });

  it("projects prose, table cells and ordinary code into a selection that crosses a chart", () => {
    const { body, update } = reply();
    const data = '{"type":"line","title":"趋势","labels":["一月"],"series":[{"name":"今年","values":[12]}]}';
    update(`**开头**\n\n\`\`\`deskmon-chart\n${data}\n\`\`\`\n\n| 月份 | 数值 |\n| --- | --- |\n| 一月 | 12 |\n\n\`\`\`text\n末尾\n\`\`\``);
    const range = document.createRange();
    const start = body.querySelector("strong")!.firstChild!;
    const end = body.querySelector("pre code")!.firstChild!;
    range.setStart(start, 0);
    range.setEnd(end, 2);
    expect(body.querySelector("figure[aria-label='趋势'] [tabindex='0'][aria-label='今年 · 一月：12']")).not.toBeNull();
    expect(markdownSelection(body, range)?.text).toBe("开头\n月份\t数值\n一月\t12\n末尾");
  });

  it("retains usable shares and positions for finite values at the limits of the number range", () => {
    const { body, update } = reply();
    update([
      '```deskmon-chart\n{"type":"pie","slices":[{"label":"甲","value":1e308},{"label":"乙","value":1e308}]}\n```',
      '```deskmon-chart\n{"type":"line","title":"大值","labels":["甲","乙"],"series":[{"name":"差值","values":[-1e308,1e308]}]}\n```',
      '```deskmon-chart\n{"type":"line","title":"小值","labels":["甲"],"series":[{"name":"测量","values":[5e-324]}]}\n```',
    ].join("\n\n"));
    expect(body.querySelector("[aria-label='甲：1e+308（50%）']")).not.toBeNull();
    const low = body.querySelector<HTMLElement>("[aria-label='差值 · 甲：-1e+308']")!;
    const high = body.querySelector<HTMLElement>("[aria-label='差值 · 乙：1e+308']")!;
    expect(Number.parseFloat(low.style.top)).toBeGreaterThan(Number.parseFloat(high.style.top));
    expect(body.querySelector("figure[aria-label='小值'] svg text")?.textContent).toBe("4.9e-324");
  });
});
