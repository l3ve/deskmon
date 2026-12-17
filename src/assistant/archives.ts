import { invoke } from "@tauri-apps/api/core";
import { action, element } from "./dom";

interface ArchiveEntry {
  id: number;
  startedAt: number;
  endedAt: number;
}

function localDateTime(timestamp: number): string {
  const date = new Date(timestamp);
  const twoDigits = (value: number) => String(value).padStart(2, "0");
  const day = [date.getFullYear(), twoDigits(date.getMonth() + 1), twoDigits(date.getDate())].join("-");
  const time = [date.getHours(), date.getMinutes(), date.getSeconds()].map(twoDigits).join(":");
  return `${day} ${time}`;
}

export class ConversationArchives {
  readonly button = action("对话归档");
  readonly dialog = element("dialog", "assistant-archives");
  private readonly list = element("ul", "assistant-archive-list");
  private readonly status = element("p", "assistant-archive-status");
  private rows: ArchiveEntry[] = [];
  private busy = false;

  constructor() {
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

  private async load(): Promise<void> {
    this.busy = true;
    this.rows = [];
    this.status.textContent = "正在读取归档…";
    this.render();
    try {
      this.rows = await invoke<ArchiveEntry[]>("assistant_archives");
      this.status.textContent = this.rows.length ? "" : "暂无已结束的对话";
    } catch (error) {
      this.status.textContent = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async remove(id: number): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.status.textContent = "";
    this.render();
    try {
      await invoke("assistant_delete_archive", { id });
      this.rows = this.rows.filter(row => row.id !== id);
      this.status.textContent = this.rows.length ? "已删除归档" : "暂无已结束的对话";
    } catch (error) {
      this.status.textContent = String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private render(): void {
    this.list.replaceChildren(...this.rows.map(row => {
      const name = `${localDateTime(row.startedAt)} - ${localDateTime(row.endedAt)}`;
      const item = element("li", "assistant-archive-row");
      const remove = action("删除");
      remove.setAttribute("aria-label", `删除归档 ${name}`);
      remove.disabled = this.busy;
      remove.addEventListener("click", () => void this.remove(row.id));
      item.append(element("span", "", name), remove);
      return item;
    }));
  }
}
