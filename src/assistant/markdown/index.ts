/// <reference types="vite/client" />

import type { ParsedMarkdown } from "./parser";
import { displaysReply, renderReply, type Actions } from "./render";

export { displaysReply } from "./render";
export { markdownSelection } from "./selection";

export class MarkdownReplies {
  private readonly pending = new Map<HTMLElement, string>();
  private parsing: { body: HTMLElement; source: string } | undefined;
  private frame: number | undefined;
  private worker: Worker | undefined;
  private finish: ((parsed: ParsedMarkdown | null) => void) | undefined;
  private generation = 0;

  constructor(
    private readonly messages: HTMLElement,
    private readonly actions: Actions,
    private readonly commit: (render: () => void) => void,
  ) {}

  update(body: HTMLElement, source: string): void {
    if (displaysReply(body, source) || (this.parsing?.body === body && this.parsing.source === source)) return;
    this.pending.set(body, source);
    this.schedule();
  }

  clear(): void {
    this.generation++;
    this.pending.clear();
    this.stopWorker();
    if (this.frame !== undefined) cancelAnimationFrame(this.frame);
    this.frame = undefined;
  }

  private schedule(): void {
    if (!this.pending.size || this.parsing || this.frame !== undefined) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = undefined;
      void this.renderPending();
    });
  }

  private async renderPending(): Promise<void> {
    const next = this.pending.entries().next();
    if (next.done) return;
    const [body, source] = next.value;
    this.pending.delete(body);
    this.parsing = { body, source };
    try {
      if (!this.messages.contains(body) || displaysReply(body, source)) return;
      const parsed = await this.parse(source);
      if (!this.messages.contains(body)) return;
      this.commit(() => {
        try {
          renderReply(body, source, parsed, this.actions);
        } catch {
          renderReply(body, source, null, this.actions);
        }
      });
    } finally {
      this.parsing = undefined;
      this.schedule();
    }
  }

  private async parse(source: string): Promise<ParsedMarkdown | null> {
    try {
      if (!this.worker) {
        const generation = this.generation;
        // A Blob worker avoids WKWebView loading its entry script over Tauri's custom scheme.
        const { default: MarkdownWorker } = await import("./worker?worker&inline");
        if (generation !== this.generation) return null;
        this.worker = new MarkdownWorker();
      }
      const worker = this.worker;
      return await new Promise(resolve => {
        this.finish = tree => {
          worker.onmessage = null;
          worker.onerror = null;
          worker.onmessageerror = null;
          this.finish = undefined;
          resolve(tree);
        };
        const failed = (event: Event) => {
          event.preventDefault();
          this.stopWorker();
        };
        worker.onmessage = (event: MessageEvent<ParsedMarkdown | null>) => this.finish?.(event.data);
        worker.onerror = failed;
        worker.onmessageerror = failed;
        worker.postMessage(source);
      });
    } catch {
      this.stopWorker();
      return null;
    }
  }

  private stopWorker(): void {
    this.worker?.terminate();
    this.worker = undefined;
    this.finish?.(null);
  }
}
