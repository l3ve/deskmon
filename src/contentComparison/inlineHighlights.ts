export type TextRange = [start: number, end: number];
export type HighlightPart = { id: number; range: TextRange };

type TextChunk = {
  element: HTMLElement;
  text: string;
  offset: number;
  parts: HighlightPart[];
  visible: boolean;
  mounted: boolean;
};

const CHUNK_SIZE = 192;

export class InlineHighlights {
  private readonly fragments = new Map<number, HTMLElement>();
  private readonly chunks: TextChunk[] = [];
  private chunkElements = new WeakMap<Element, TextChunk>();
  private readonly observer: IntersectionObserver | undefined;
  private active: number | undefined;

  constructor(pane: HTMLElement) {
    const Observer = pane.ownerDocument.defaultView?.IntersectionObserver;
    this.observer = Observer && new Observer(entries => {
      for (const entry of entries) {
        const chunk = this.chunkElements.get(entry.target);
        if (!chunk) continue;
        chunk.visible = entry.isIntersecting;
        if (chunk.visible) this.mount(chunk);
        else this.unmount(chunk);
      }
    }, { root: pane, rootMargin: "0px 120px" });
  }

  append(line: HTMLElement, text: string, parts: HighlightPart[], defer: boolean) {
    const observer = this.observer;
    if (!observer || !parts.length || (!defer && parts.length <= CHUNK_SIZE)) {
      this.appendFragments(line, text, 0, parts);
      return;
    }

    // Keep all text selectable, even when only a few chunks need actual highlights.
    let offset = 0;
    for (let index = 0; index < parts.length; index += CHUNK_SIZE) {
      const end = parts[index + CHUNK_SIZE]?.range[0] ?? text.length;
      const element = document.createElement("span");
      const chunk: TextChunk = {
        element,
        text: text.slice(offset, end),
        offset,
        parts: parts.slice(index, index + CHUNK_SIZE),
        visible: false,
        mounted: false,
      };
      element.textContent = chunk.text;
      line.append(element);
      this.chunks.push(chunk);
      this.chunkElements.set(element, chunk);
      observer.observe(element);
      offset = end;
    }
  }

  select(id: number | undefined) {
    if (id === this.active) return;
    const previous = this.active;
    const oldChunk = previous === undefined ? undefined : this.chunkFor(previous);
    const newChunk = id === undefined ? undefined : this.chunkFor(id);
    this.active = id;
    if (previous !== undefined) this.fragments.get(previous)?.classList.remove("is-current-difference");
    if (newChunk) this.mount(newChunk);
    if (id !== undefined) this.fragments.get(id)?.classList.add("is-current-difference");
    if (oldChunk && oldChunk !== newChunk) this.unmount(oldChunk);
  }

  target(id: number): HTMLElement | undefined {
    return this.fragments.get(id);
  }

  clear() {
    this.observer?.disconnect();
    this.fragments.clear();
    this.chunks.length = 0;
    this.chunkElements = new WeakMap();
    this.active = undefined;
  }

  private chunkFor(id: number): TextChunk | undefined {
    let start = 0;
    let end = this.chunks.length;
    while (start < end) {
      const middle = start + Math.floor((end - start) / 2);
      const parts = this.chunks[middle].parts;
      if (parts[parts.length - 1].id < id) start = middle + 1;
      else end = middle;
    }
    const chunk = this.chunks[start];
    return chunk && chunk.parts[0].id <= id ? chunk : undefined;
  }

  private mount(chunk: TextChunk) {
    if (chunk.mounted) return;
    chunk.mounted = true;
    chunk.element.replaceChildren();
    this.appendFragments(chunk.element, chunk.text, chunk.offset, chunk.parts);
  }

  private unmount(chunk: TextChunk) {
    const parts = chunk.parts;
    const hasActiveDifference = this.active !== undefined && this.active >= parts[0].id && this.active <= parts[parts.length - 1].id;
    if (!chunk.mounted || chunk.visible || hasActiveDifference) return;
    if (chunk.element.ownerDocument.getSelection()?.containsNode(chunk.element, true)) return;
    for (const { id } of parts) this.fragments.delete(id);
    chunk.element.textContent = chunk.text;
    chunk.mounted = false;
  }

  private appendFragments(parent: HTMLElement, text: string, base: number, parts: HighlightPart[]) {
    let offset = 0;
    for (const { id, range: [absoluteStart, absoluteEnd] } of parts) {
      const start = absoluteStart - base;
      const end = absoluteEnd - base;
      if (start > offset) parent.append(text.slice(offset, start));
      const fragment = document.createElement("span");
      fragment.className = "comparison-fragment";
      if (start === end) fragment.classList.add("is-anchor");
      fragment.textContent = text.slice(start, end);
      parent.append(fragment);
      this.fragments.set(id, fragment);
      offset = end;
    }
    if (offset < text.length || !parts.length) parent.append(text.slice(offset));
  }
}
