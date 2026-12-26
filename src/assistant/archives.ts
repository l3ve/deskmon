import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { action, element } from "./dom";

export interface ArchiveCompression {
  beforeTokens: number;
  afterTokens: number;
}

export interface ArchiveEntry {
  id: number;
  startedAt: number;
  endedAt: number;
  title: string | null;
  error: string | null;
  status: "unavailable" | "pending" | "failed" | "ready";
  compression?: ArchiveCompression | null;
}

export interface ArchiveReference {
  id: number;
  title: string;
}

const compressionPercent = new Intl.NumberFormat("zh-CN", { style: "percent", maximumFractionDigits: 1 });

export function localDateTime(timestamp: number): string {
  const date = new Date(timestamp);
  const twoDigits = (value: number) => String(value).padStart(2, "0");
  const day = [date.getFullYear(), twoDigits(date.getMonth() + 1), twoDigits(date.getDate())].join("-");
  const time = [date.getHours(), date.getMinutes(), date.getSeconds()].map(twoDigits).join(":");
  return `${day} ${time}`;
}

export class ArchiveReferences {
  readonly root = element("div", "assistant-archive-references");
  private entries: ArchiveEntry[] | null = null;
  private references: readonly ArchiveReference[] = [];
  private scopeId: number | null = null;
  private request = 0;
  private renderKey = "";
  private readonly removing = new Set<number>();

  constructor(
    private readonly onCatalog: (entries: readonly ArchiveEntry[]) => void,
    private readonly onError: (message: string) => void,
  ) {
    this.root.setAttribute("aria-label", "正在使用的对话归档");
    this.root.hidden = true;
  }

  async start(): Promise<void> {
    await listen("deskmon-assistant-archives", () => void this.refresh());
    await this.refresh();
  }

  async refresh(): Promise<void> {
    const request = ++this.request;
    const entries = await invoke<ArchiveEntry[]>("assistant_archives").catch(() => null);
    if (request !== this.request || !Array.isArray(entries)) return;
    this.entries = entries;
    this.onCatalog(entries);
    this.render();
  }

  update(scopeId: number, references: readonly ArchiveReference[]): void {
    if (scopeId !== this.scopeId) this.removing.clear();
    this.scopeId = scopeId;
    this.references = references;
    this.render();
  }

  private async remove(id: number): Promise<void> {
    const scopeId = this.scopeId;
    if (scopeId === null || this.removing.has(id)) return;
    this.removing.add(id);
    this.render();
    try {
      await invoke("assistant_remove_archive_reference", { scopeId, id });
    } catch (error) {
      if (this.scopeId === scopeId) this.onError(String(error));
    } finally {
      if (this.scopeId === scopeId) {
        this.removing.delete(id);
        this.render();
      }
    }
  }

  private render(): void {
    const ready = this.entries && new Set(this.entries.filter(entry => entry.status === "ready").map(entry => entry.id));
    const rows = this.references.map(reference => ({ ...reference, expired: ready !== null && !ready.has(reference.id) }));
    const key = JSON.stringify([this.scopeId, rows, [...this.removing]]);
    if (key === this.renderKey) return;
    this.renderKey = key;
    this.root.hidden = rows.length === 0;
    this.root.replaceChildren(...rows.map(({ id, title, expired }) => {
      const chip = element("span", "assistant-inline-attachment assistant-inline-archive");
      chip.classList.toggle("is-unavailable", expired);
      chip.title = expired ? `${title} · 已失效` : title;
      const name = element("span", "assistant-inline-name", chip.title);
      const remove = action("×", "assistant-inline-remove");
      remove.setAttribute("aria-label", `移除归档上下文 ${title}`);
      remove.disabled = this.removing.has(id);
      remove.addEventListener("click", () => void this.remove(id));
      chip.append(name, remove);
      return chip;
    }));
  }
}

export class ConversationArchives {
  readonly button = action("对话归档");
  readonly dialog = element("dialog", "assistant-archives");
  private readonly list = element("ul", "assistant-archive-list");
  private readonly status = element("p", "assistant-archive-status");
  private rows: ArchiveEntry[] = [];
  private busy = false;
  private catalogRevision = 0;

  constructor(private readonly showCompaction: (id: number) => void) {
    const heading = element("h2", "", "对话归档");
    heading.id = "assistant-archive-heading";
    this.dialog.setAttribute("aria-labelledby", heading.id);
    const close = action("关闭");
    close.addEventListener("click", () => this.dialog.close());
    const header = element("header", "assistant-archive-header");
    header.append(heading, close);
    this.status.setAttribute("aria-live", "polite");
    this.dialog.append(header, this.status, this.list);
    this.button.addEventListener("click", () => {
      if (!this.dialog.open) this.dialog.showModal();
      if (!this.busy) void this.load();
    });
  }

  update(rows: readonly ArchiveEntry[]): void {
    if (!this.dialog.open) return;
    this.catalogRevision += 1;
    this.rows = [...rows];
    this.status.textContent = rows.length ? "" : "暂无已结束的对话";
    this.render();
  }

  private async load(): Promise<void> {
    this.busy = true;
    this.rows = [];
    this.status.textContent = "正在读取归档…";
    this.render();
    try {
      await this.readRows();
      this.status.textContent = this.rows.length ? "" : "暂无已结束的对话";
    } catch (error) {
      this.status.textContent = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async change(command: "assistant_delete_archive" | "assistant_retry_archive", id: number): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.status.textContent = "";
    this.render();
    try {
      await invoke(command, { id });
      await this.readRows();
      this.status.textContent = this.rows.length ? "" : "暂无已结束的对话";
    } catch (error) {
      this.status.textContent = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async readRows(): Promise<void> {
    const revision = this.catalogRevision;
    const rows = await invoke<ArchiveEntry[]>("assistant_archives");
    if (revision === this.catalogRevision) this.rows = rows;
  }

  private render(): void {
    this.list.replaceChildren(...this.rows.map(row => {
      const time = `${localDateTime(row.startedAt)} – ${localDateTime(row.endedAt)}`;
      const name = row.title ?? time;
      const item = element("li", "assistant-archive-row");
      const info = element("div", "assistant-archive-info");
      info.append(element("span", "", name));
      if (row.title) info.append(element("small", "", time));
      if (row.status === "ready" && row.compression && row.compression.beforeTokens > 0) {
        const { beforeTokens, afterTokens } = row.compression;
        const savings = (beforeTokens - afterTokens) / beforeTokens;
        const label = savings >= 0 ? "压缩率" : "上下文增加";
        info.append(element("small", "", `${label} ${compressionPercent.format(Math.abs(savings))}`));
      }
      if (row.status === "pending") info.append(element("small", "", "正在压缩…"));
      if (row.status === "failed") info.append(element("small", "", row.error ?? "归档压缩失败"));
      const actions = element("div", "assistant-actions");
      const view = action("查看");
      view.setAttribute("aria-label", `查看压缩结果 ${name}`);
      view.disabled = this.busy;
      view.addEventListener("click", () => this.showCompaction(row.id));
      actions.append(view);
      if (row.status === "failed") {
        const retry = action("重试");
        retry.disabled = this.busy;
        retry.setAttribute("aria-label", `重新压缩归档 ${name}`);
        retry.addEventListener("click", () => void this.change("assistant_retry_archive", row.id));
        actions.append(retry);
      }
      const remove = action("删除");
      remove.setAttribute("aria-label", `删除归档 ${name}`);
      remove.disabled = this.busy;
      remove.addEventListener("click", () => void this.change("assistant_delete_archive", row.id));
      actions.append(remove);
      item.append(info, actions);
      return item;
    }));
  }
}
