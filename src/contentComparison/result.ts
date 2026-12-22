import { InlineHighlights, type HighlightPart, type TextRange } from "./inlineHighlights";

export type Side = "left" | "right";
type Line = { number: number; text: string; ending: string; missingFinalNewline: boolean };
type Row = { left: Line | null; right: Line | null; changed: boolean };
type TextDifference = { kind: "text"; row: number; left: TextRange; right: TextRange };
type Difference = TextDifference
  | { kind: "lines"; start: number; end: number }
  | { kind: "finalNewline"; row: number; side: Side };
export type Comparison = { rows: Row[]; differences: Difference[] };
const sides = ["left", "right"] as const;
const DEFER_HIGHLIGHTS_AFTER = 10_000;

export class ComparisonResult {
  private readonly left: HTMLElement;
  private readonly right: HTMLElement;
  private readonly previous: HTMLButtonElement;
  private readonly next: HTMLButtonElement;
  private readonly status: HTMLElement;
  private readonly back: HTMLButtonElement;
  private sources = new WeakMap<HTMLElement, Line>();
  private differences: Difference[] = [];
  private rows: Record<Side, HTMLElement[]> = { left: [], right: [] };
  private readonly highlights: Record<Side, InlineHighlights>;
  private current = -1;

  constructor(private readonly view: HTMLElement, labels: Readonly<Record<Side, string>>, back: () => void) {
    view.innerHTML = `
      <div class="comparison-columns">
        <section class="comparison-output">
          <h2 id="comparison-result-left">${labels.left}</h2>
          <div class="comparison-scroll" data-left tabindex="0" aria-labelledby="comparison-result-left"></div>
        </section>
        <section class="comparison-output">
          <h2 id="comparison-result-right">${labels.right}</h2>
          <div class="comparison-scroll" data-right tabindex="0" aria-labelledby="comparison-result-right"></div>
        </section>
      </div>
      <div class="comparison-legend" aria-label="符号说明">
        <div><span>− 仅左侧</span><span>+ 仅右侧</span><span>· 空格</span><span>⇥ Tab</span></div>
        <div>文件末尾无换行 · 最后一行缺少结束换行</div>
      </div>
      <footer class="comparison-footer">
        <button type="button" data-back>返回编辑</button>
        <p class="comparison-summary" role="status"></p>
        <button type="button" data-prev>上一处</button>
        <button type="button" data-next>下一处</button>
      </footer>`;
    this.left = view.querySelector<HTMLElement>("[data-left]")!;
    this.right = view.querySelector<HTMLElement>("[data-right]")!;
    this.highlights = { left: new InlineHighlights(this.left), right: new InlineHighlights(this.right) };
    this.back = view.querySelector<HTMLButtonElement>("[data-back]")!;
    this.previous = view.querySelector<HTMLButtonElement>("[data-prev]")!;
    this.next = view.querySelector<HTMLButtonElement>("[data-next]")!;
    this.status = view.querySelector<HTMLElement>(".comparison-summary")!;
    this.back.addEventListener("click", back);
    this.previous.addEventListener("click", () => this.jump(this.current - 1));
    this.next.addEventListener("click", () => this.jump(this.current + 1));
    this.left.addEventListener("scroll", () => synchronize(this.left, this.right));
    this.right.addEventListener("scroll", () => synchronize(this.right, this.left));
    this.view.addEventListener("copy", event => copySelection(event, this.view, this.sources));
  }

  async render({ rows, differences }: Comparison, current: () => boolean): Promise<boolean> {
    this.clear();
    this.differences = differences;
    const columns = { left: document.createDocumentFragment(), right: document.createDocumentFragment() };
    const deferHighlights = differences.length > DEFER_HIGHLIGHTS_AFTER;
    let next = 0;
    for (let index = 0; index < rows.length; index += 1) {
      const row = rows[index];
      const eofNote = Boolean(row.left?.missingFinalNewline || row.right?.missingFinalNewline);
      const parts: Record<Side, HighlightPart[]> = { left: [], right: [] };
      while (next < differences.length) {
        const difference = differences[next];
        const firstRow = difference.kind === "lines" ? difference.start : difference.row;
        if (firstRow > index) break;
        if (difference.kind === "text") {
          for (const side of sides) parts[side].push({ id: next, range: difference[side] });
        }
        next += 1;
      }
      for (const side of sides) {
        const element = renderLine(row[side], side, row.changed, eofNote, parts[side], this.sources, this.highlights[side], deferHighlights);
        this.rows[side].push(element);
        columns[side].append(element);
      }
      if (index % 600 === 599) {
        await new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
        if (!current()) {
          this.clear();
          return false;
        }
      }
    }
    this.left.append(columns.left);
    this.right.append(columns.right);
    return true;
  }

  show() {
    this.back.focus();
    this.left.scrollTop = 0;
    this.right.scrollTop = 0;
    this.left.scrollLeft = 0;
    this.right.scrollLeft = 0;
    if (this.differences.length) this.jump(0);
    else this.updateNavigation();
  }

  clear() {
    this.left.replaceChildren();
    this.right.replaceChildren();
    this.sources = new WeakMap();
    this.rows = { left: [], right: [] };
    for (const side of sides) this.highlights[side].clear();
    this.current = -1;
    this.differences = [];
  }

  private updateNavigation() {
    this.previous.disabled = this.current <= 0;
    this.next.disabled = this.current >= this.differences.length - 1;
    this.status.textContent = this.differences.length
      ? `第 ${this.current + 1} 处，共 ${this.differences.length} 处差异`
      : "未发现差异";
  }

  private jump(index: number) {
    const difference = this.differences[index];
    if (!difference) return;
    const previous = this.differences[this.current];
    if (previous && previous.kind !== "text") this.selectBlock(previous, false);
    if (difference.kind !== "text") this.selectBlock(difference, true);
    this.current = index;
    for (const side of sides) this.highlights[side].select(difference.kind === "text" ? index : undefined);
    const rowIndex = difference.kind === "lines" ? difference.start : difference.row;
    const row = this.rows.left[rowIndex];
    if (row.offsetTop < this.left.scrollTop || row.offsetTop + row.offsetHeight > this.left.scrollTop + this.left.clientHeight) {
      this.left.scrollTop = row.offsetTop;
      this.right.scrollTop = this.left.scrollTop;
    }
    for (const side of sides) {
      const pane = side === "left" ? this.left : this.right;
      if (difference.kind === "lines") pane.scrollLeft = 0;
      else revealHorizontally(pane, this.target(difference, index, side));
    }
    this.updateNavigation();
  }

  private selectBlock(difference: Exclude<Difference, TextDifference>, active: boolean) {
    for (const side of sides) {
      if (difference.kind === "lines") {
        for (let row = difference.start; row < difference.end; row += 1) {
          const element = this.rows[side][row];
          if (!element.classList.contains("is-placeholder")) element.classList.toggle("is-current-difference", active);
        }
      } else {
        this.newlineNote(difference, side)?.classList.toggle("is-current-difference", active);
      }
    }
  }

  private target(difference: Exclude<Difference, { kind: "lines" }>, index: number, side: Side) {
    if (difference.kind === "text") return this.highlights[side].target(index);
    return this.newlineNote(difference, side);
  }

  private newlineNote(difference: Extract<Difference, { kind: "finalNewline" }>, side: Side) {
    return difference.side === side ? this.rows[side][difference.row].querySelector<HTMLElement>(".comparison-eof") : null;
  }
}

function synchronize(source: HTMLElement, target: HTMLElement) {
  if (target.scrollTop !== source.scrollTop) target.scrollTop = source.scrollTop;
}

function revealHorizontally(pane: HTMLElement, target: HTMLElement | null | undefined) {
  if (!target) return;
  const position = target.getBoundingClientRect();
  const paneLeft = pane.getBoundingClientRect().left + pane.clientLeft;
  if (position.left < paneLeft || position.right > paneLeft + pane.clientWidth) {
    pane.scrollLeft += position.left - paneLeft - 16;
  }
}

function renderLine(
  line: Line | null,
  side: Side,
  changed: boolean,
  eofNote: boolean,
  parts: HighlightPart[],
  sources: WeakMap<HTMLElement, Line>,
  highlights: InlineHighlights,
  deferHighlights: boolean,
): HTMLElement {
  const row = document.createElement("div");
  row.className = "comparison-row";
  if (eofNote) row.classList.add("has-eof-note");
  if (changed) row.classList.add(line ? `is-${side}` : "is-placeholder");
  if (!line) return row;

  const marker = document.createElement("span");
  marker.className = "comparison-marker";
  marker.setAttribute("aria-hidden", "true");
  marker.textContent = changed ? (side === "left" ? "−" : "+") : "";
  const number = document.createElement("span");
  number.className = "comparison-number";
  number.textContent = String(line.number);
  const text = document.createElement("span");
  text.dataset.sourceLine = "";
  text.className = "comparison-line";
  const displayed = changed ? line.text.replace(/ /g, "·").replace(/\t/g, "⇥") : line.text;
  highlights.append(text, displayed, parts, deferHighlights);
  sources.set(text, line);
  row.append(number, marker, text);
  if (line.missingFinalNewline) {
    const note = document.createElement("span");
    note.className = "comparison-eof";
    note.textContent = "文件末尾无换行";
    row.append(note);
  }
  return row;
}

function copySelection(event: ClipboardEvent, view: HTMLElement, sources: WeakMap<HTMLElement, Line>) {
  const selection = view.ownerDocument.getSelection();
  if (!selection?.rangeCount || selection.isCollapsed || !event.clipboardData) return;
  const range = selection.getRangeAt(0);
  const parts: string[] = [];
  for (const span of view.querySelectorAll<HTMLElement>("[data-source-line]")) {
    if (!range.intersectsNode(span)) continue;
    const line = sources.get(span)!;
    const start = span.contains(range.startContainer) ? textOffset(span, range.startContainer, range.startOffset) : 0;
    const end = span.contains(range.endContainer) ? textOffset(span, range.endContainer, range.endOffset) : line.text.length;
    const crossesEnd = range.comparePoint(span, span.childNodes.length) === 0;
    parts.push(line.text.slice(start, end), crossesEnd ? line.ending : "");
  }
  if (!parts.length) return;
  event.preventDefault();
  event.clipboardData.setData("text/plain", parts.join(""));
}

function textOffset(line: HTMLElement, node: Node, offset: number): number {
  // Display substitutions preserve UTF-16 length, even across multiple highlight spans.
  const prefix = line.ownerDocument.createRange();
  prefix.selectNodeContents(line);
  prefix.setEnd(node, offset);
  return prefix.toString().length;
}
