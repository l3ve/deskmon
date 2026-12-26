import { invoke } from "@tauri-apps/api/core";
import type { ArchiveCompression, ArchiveEntry } from "./archives";
import { action, element } from "./dom";
import "./compaction-viewer.css";

type ViewSource = { kind: "current" | "archive"; id: number };
type Position = { turn: number; message: number };
type Range = { fragmentId: number; byteOffset: number; text: string };
type Summary = { fragmentId: number; summary: string };
type Role = "user" | "assistant" | "system";
type Original = Position & (
  { kind: "text"; role: Role; ranges: Range[] } |
  { kind: "tool"; fragmentId: number; name: string }
);

interface View {
  title: string | null;
  expiresAt: number | null;
  notice: string | null;
  compression: ArchiveCompression | null;
  result: Result | null;
}

interface Result {
  id: number;
  summaries: Summary[];
  messages: Original[];
}

interface ToolDetails {
  arguments: string | null;
  result: string | null;
}

interface Entry {
  key: string;
  fragmentId: number;
  caption: string;
  excerpt: string;
  location: HTMLElement;
}

const roles: Record<Role, string> = { user: "你", assistant: "Agent", system: "系统" };
const tokenCount = new Intl.NumberFormat("zh-CN");

function fragmentLabel(id: number): string {
  return `#${String(id).padStart(2, "0")}`;
}

function tag(id: number): HTMLElement {
  return element("span", "compaction-viewer-tag", fragmentLabel(id));
}

function makePane(name: string, type: string) {
  const region = element("section", `compaction-viewer-pane compaction-viewer-${type}`);
  region.setAttribute("aria-label", name);
  const list = element("div", "compaction-viewer-scroll");
  region.append(element("h3", "compaction-viewer-pane-title", name), list);
  return { region, list };
}

function selectable(node: HTMLElement, select: () => void): void {
  node.tabIndex = 0;
  node.setAttribute("role", "button");
  node.setAttribute("aria-pressed", "false");
  node.addEventListener("click", () => {
    const selection = window.getSelection();
    if (selection && !selection.isCollapsed && node.contains(selection.anchorNode)) return;
    select();
  });
  node.addEventListener("keydown", event => {
    if (event.target === node && (event.key === "Enter" || event.key === " ")) {
      event.preventDefault();
      select();
    }
  });
}

export class CompactionViewer {
  readonly dialog = element("dialog", "compaction-viewer");
  private readonly subtitle = element("p", "compaction-viewer-subtitle");
  private readonly compression = element("p", "compaction-viewer-subtitle");
  private readonly notice = element("p", "compaction-viewer-notice");
  private readonly columns = element("div", "compaction-viewer-columns");
  private readonly summaries = makePane("片段摘要", "summaries");
  private readonly fragment = makePane("内容片段", "fragment");
  private readonly originals = makePane("对话原文", "originals");
  private readonly summaryNodes = new Map<number, HTMLElement>();
  private readonly excerptNodes = new Map<string, HTMLElement>();
  private readonly entries = new Map<number, Entry[]>();
  private source: ViewSource | null = null;
  private result: Result | null = null;
  private selectedFragment: number | null = null;
  private selectedEntry: Entry | null = null;
  private request = 0;
  private currentState = "";
  private expiresAt: number | null = null;
  private expiryTimer: number | undefined;

  constructor() {
    const title = element("h2", "", "压缩结果");
    title.id = "compaction-viewer-title";
    this.dialog.setAttribute("aria-labelledby", title.id);
    const label = element("div", "");
    this.compression.hidden = true;
    label.append(title, this.subtitle, this.compression);
    const close = action("关闭");
    close.addEventListener("click", () => this.dialog.close());
    const actions = element("div", "compaction-viewer-actions");
    actions.append(element("span", "", "只读"), close);
    const header = element("header", "compaction-viewer-header");
    header.append(label, actions);
    this.notice.setAttribute("role", "status");
    this.columns.append(this.summaries.region, this.fragment.region, this.originals.region);
    this.columns.hidden = true;
    this.dialog.append(header, this.notice, this.columns);
    this.dialog.addEventListener("close", () => this.reset());
  }

  open(source: ViewSource): void {
    this.reset();
    this.source = source;
    this.currentState = "";
    this.subtitle.textContent = source.kind === "current" ? "当前对话" : "对话归档";
    this.showNotice("正在读取压缩结果…");
    if (!this.dialog.open) this.dialog.showModal();
    void this.refresh();
  }

  currentChanged(id: number, resultId: number | null, compacting: boolean): void {
    if (this.source?.kind !== "current") return;
    if (this.source.id !== id) {
      this.invalidate("当前对话已切换");
      return;
    }
    const state = `${resultId}:${compacting}`;
    if (state === this.currentState) return;
    this.currentState = state;
    void this.refresh();
  }

  archivesChanged(entries: readonly ArchiveEntry[]): void {
    if (this.source?.kind !== "archive") return;
    if (entries.some(entry => entry.id === this.source?.id)) void this.refresh();
    else this.invalidate("归档已失效");
  }

  async refresh(): Promise<void> {
    const source = this.source;
    if (!source || !this.dialog.open || this.expireArchiveIfDue()) return;
    const request = ++this.request;
    try {
      const view = await invoke<View | null>("assistant_compaction_view", { source });
      if (request !== this.request || !this.dialog.open) return;
      if (!view || (view.expiresAt !== null && view.expiresAt <= Date.now())) {
        this.invalidate(source.kind === "archive" ? "归档已失效" : "当前对话已切换");
        return;
      }
      this.subtitle.textContent = view.title ? `${view.title} · 对话归档`
        : source.kind === "current" ? "当前对话" : "对话归档";
      const compression = view.compression;
      this.compression.textContent = compression
        ? `${tokenCount.format(compression.beforeTokens)} → ${tokenCount.format(compression.afterTokens)} 估算 token`
        : "";
      this.compression.hidden = !compression;
      this.watchExpiry(view.expiresAt);
      this.showNotice(view.notice);
      if (view.result?.id !== this.result?.id) this.renderResult(view.result);
    } catch (error) {
      if (request === this.request && this.dialog.open && !this.expireArchiveIfDue()) {
        this.showNotice(String(error));
      }
    }
  }

  private expireArchiveIfDue(): boolean {
    if (this.expiresAt === null || this.expiresAt > Date.now()) return false;
    this.invalidate("归档已失效");
    return true;
  }

  private watchExpiry(deadline: number | null): void {
    window.clearTimeout(this.expiryTimer);
    this.expiresAt = deadline;
    if (deadline === null) return;
    this.expiryTimer = window.setTimeout(() => {
      if (!this.expireArchiveIfDue()) this.watchExpiry(deadline);
    }, Math.min(deadline - Date.now(), 2_147_483_647));
  }

  private showNotice(message: string | null): void {
    this.notice.textContent = message ?? "";
    this.notice.hidden = !message;
  }

  private reset(): void {
    window.clearTimeout(this.expiryTimer);
    this.expiresAt = null;
    this.request += 1;
    this.source = null;
    this.compression.textContent = "";
    this.compression.hidden = true;
    this.renderResult(null);
  }

  private invalidate(message: string): void {
    this.reset();
    this.showNotice(message);
  }

  private renderResult(result: Result | null): void {
    const preferred = this.selectedFragment;
    this.result = result;
    this.selectedFragment = null;
    this.selectedEntry = null;
    this.summaryNodes.clear();
    this.excerptNodes.clear();
    this.entries.clear();
    this.summaries.list.replaceChildren();
    this.fragment.list.replaceChildren();
    this.originals.list.replaceChildren();
    this.columns.hidden = !result;
    if (!result) return;

    const summaries = result.summaries.map(({ fragmentId, summary }) => {
      const card = element("div", "compaction-viewer-card");
      card.append(tag(fragmentId), element("p", "", summary));
      selectable(card, () => this.select(this.entries.get(fragmentId)?.[0], "summary"));
      this.summaryNodes.set(fragmentId, card);
      return card;
    });
    this.summaries.list.append(...summaries);
    const timeline = document.createDocumentFragment();
    for (const message of result.messages) timeline.append(this.renderOriginal(message, result));
    this.originals.list.append(timeline);
    this.select(this.entries.get(preferred ?? -1)?.[0] ?? this.entries.get(result.summaries[0]?.fragmentId)?.[0], "summary");
  }

  private remember(position: Position, part: Range, caption: string, location: HTMLElement): Entry {
    const { fragmentId, byteOffset, text } = part;
    const entry = { key: `${position.turn}:${position.message}:${byteOffset}`, fragmentId, caption, excerpt: text, location };
    location.dataset.highlighted = "false";
    if (!this.entries.has(fragmentId)) this.entries.set(fragmentId, []);
    this.entries.get(fragmentId)!.push(entry);
    return entry;
  }

  private renderOriginal(message: Original, result: Result): HTMLElement {
    const row = element("article", "compaction-viewer-message");
    if (message.kind === "text") {
      const caption = `第 ${message.turn} 轮 · ${roles[message.role]}`;
      const meta = element("header", "compaction-viewer-meta");
      meta.append(element("span", "", caption));
      for (const id of new Set(message.ranges.map(range => range.fragmentId))) meta.append(tag(id));
      const text = element("p", "compaction-viewer-original-text");
      for (const range of message.ranges) {
        const span = element("span", "compaction-viewer-range", range.text);
        if (!range.text.length) span.setAttribute("aria-label", "空白原文范围");
        const entry = this.remember(message, range, caption, span);
        selectable(span, () => this.select(entry, "original"));
        text.append(span);
      }
      row.append(meta, text);
    } else {
      const caption = `第 ${message.turn} 轮 · 工具记录`;
      const header = element("div", "compaction-viewer-tool");
      const label = element("span", "compaction-viewer-tool-name", message.name);
      const select = element("div", "compaction-viewer-tool-label");
      const entry = this.remember(message, { fragmentId: message.fragmentId, byteOffset: 0, text: message.name }, caption, select);
      select.append(element("span", "", caption), label, tag(message.fragmentId));
      selectable(select, () => this.select(entry, "original"));

      const toggle = action("›", "compaction-viewer-disclosure");
      const details = element("div", "compaction-viewer-tool-details");
      details.hidden = true;
      toggle.setAttribute("aria-expanded", "false");
      toggle.setAttribute("aria-label", `展开工具记录 ${message.name}`);
      let reading = false;
      let loaded = false;
      toggle.addEventListener("click", async () => {
        if (this.expireArchiveIfDue()) return;
        const expanded = details.hidden;
        details.hidden = !expanded;
        toggle.setAttribute("aria-expanded", String(expanded));
        toggle.setAttribute("aria-label", `${expanded ? "收起" : "展开"}工具记录 ${message.name}`);
        if (!expanded) return;
        this.select(entry, "original");
        if (reading || loaded || !this.source) return;
        const source = this.source;
        const position = { resultId: result.id, turn: message.turn, message: message.message };
        reading = true;
        details.textContent = "正在读取工具记录…";
        try {
          const data = await invoke<ToolDetails>("assistant_compaction_view_tool", { source, position });
          if (this.result !== result || !this.dialog.open || this.expireArchiveIfDue()) return;
          loaded = true;
          const fields: [string, string | null][] = [["参数", data.arguments], ["结果", data.result]];
          details.replaceChildren(...fields.flatMap(([name, value]) => value === null ? [] : [
            element("h4", "", name), element("pre", "", value),
          ]));
          if (!details.childElementCount) details.textContent = "这条记录没有已保存的详情";
        } catch (error) {
          if (this.result === result && this.dialog.open && !this.expireArchiveIfDue()) {
            details.textContent = String(error);
          }
        } finally {
          reading = false;
        }
      });
      header.append(toggle, select);
      row.append(header, details);
    }
    return row;
  }

  private renderFragment(id: number): void {
    const entries = this.entries.get(id) ?? [];
    const header = element("div", "compaction-viewer-fragment-header");
    header.append(tag(id), element("span", "", `${entries.length} 处原文`));
    this.fragment.list.replaceChildren(header);
    this.fragment.list.scrollTop = 0;
    this.excerptNodes.clear();
    for (const entry of entries) {
      const card = element("div", "compaction-viewer-card");
      card.append(element("span", "compaction-viewer-caption", entry.caption), element("p", "", entry.excerpt));
      selectable(card, () => this.select(entry, "fragment"));
      this.fragment.list.append(card);
      this.excerptNodes.set(entry.key, card);
    }
  }

  private select(entry: Entry | undefined, from: "summary" | "fragment" | "original"): void {
    if (!entry || this.expireArchiveIfDue()) return;
    const previous = this.selectedFragment;
    const { fragmentId } = entry;
    this.selectedEntry?.location.setAttribute("aria-pressed", "false");
    if (this.selectedEntry) this.excerptNodes.get(this.selectedEntry.key)?.setAttribute("aria-pressed", "false");
    if (previous !== fragmentId) {
      if (previous !== null) {
        this.summaryNodes.get(previous)?.setAttribute("aria-pressed", "false");
        for (const old of this.entries.get(previous) ?? []) old.location.dataset.highlighted = "false";
      }
      this.renderFragment(fragmentId);
      for (const match of this.entries.get(fragmentId) ?? []) match.location.dataset.highlighted = "true";
    }
    this.selectedFragment = fragmentId;
    this.selectedEntry = entry;
    const summary = this.summaryNodes.get(fragmentId);
    const excerpt = this.excerptNodes.get(entry.key);
    summary?.setAttribute("aria-pressed", "true");
    excerpt?.setAttribute("aria-pressed", "true");
    entry.location.setAttribute("aria-pressed", "true");
    if (from !== "original") entry.location.scrollIntoView?.({ block: "nearest" });
    if (from === "original") summary?.scrollIntoView?.({ block: "nearest" });
    if (from !== "fragment") excerpt?.scrollIntoView?.({ block: "nearest" });
  }
}
