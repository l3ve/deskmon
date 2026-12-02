import type { Attachment } from "./attachments";
import {
  attachmentMention,
  draftLength,
  droppedReferences,
  normalizeDraft,
  partLength,
  replaceDraft,
  type DraftMention,
  type DraftPart,
  type DraftSelection,
} from "./draft";

interface DropTarget {
  version: number;
  selection: DraftSelection;
}

// A text position makes the caret reachable between non-editable chips.
const CARET_MARK = "\u200B";

export class DraftComposer {
  readonly root = document.createElement("div");
  private readonly input = document.createElement("div");
  private readonly menu = document.createElement("div");
  private parts: DraftPart[] = [];
  private selection: DraftSelection = { start: 0, end: 0 };
  private attachments = new Map<number, Attachment>();
  private candidates: Attachment[] = [];
  private excluded = new Set<number>();
  private mention: DraftMention | null = null;
  private dismissedMentionStart: number | null = null;
  private activeIndex = 0;
  private pendingDrops: { ids: number[]; target: DropTarget }[] = [];
  private revision = 0;
  private composing = false;
  private reconcileAfterComposition = false;

  constructor(
    private readonly onChange: (previous: readonly DraftPart[]) => void,
    private readonly onSubmit: () => void,
  ) {
    this.root.className = "assistant-editor";
    this.input.className = "assistant-input";
    this.input.contentEditable = "true";
    this.input.spellcheck = false;
    this.input.setAttribute("role", "textbox");
    this.input.setAttribute("aria-label", "消息");
    this.input.setAttribute("aria-describedby", "assistant-input-hint");
    this.input.setAttribute("aria-multiline", "true");
    this.input.setAttribute("aria-autocomplete", "list");
    this.input.setAttribute("aria-controls", "assistant-attachment-menu");
    const placeholder = "输入消息，或拖入文件";
    this.input.dataset.placeholder = placeholder;
    this.input.setAttribute("aria-placeholder", placeholder);
    this.input.dataset.empty = "true";
    this.menu.className = "assistant-mention-menu";
    this.menu.id = "assistant-attachment-menu";
    this.menu.setAttribute("role", "listbox");
    this.menu.setAttribute("aria-label", "选择附件");
    this.menu.hidden = true;
    this.root.append(this.input, this.menu);

    this.input.addEventListener("input", () => this.acceptInput());
    this.input.addEventListener("keydown", event => this.onKeyDown(event));
    this.input.addEventListener("beforeinput", event => this.onBeforeInput(event));
    this.input.addEventListener("paste", event => {
      event.preventDefault();
      if (!this.composing) this.insertText(event.clipboardData?.getData("text/plain") ?? "");
    });
    this.input.addEventListener("compositionstart", () => {
      this.composing = true;
      this.closeMenu();
    });
    this.input.addEventListener("compositionend", () => {
      this.composing = false;
      window.setTimeout(() => {
        if (this.composing) return;
        this.updateSelection();
        if (this.reconcileAfterComposition) this.reconcileAttachments();
        for (const { ids, target } of this.pendingDrops.splice(0)) this.insertDropped(ids, target);
      }, 0);
    });
    this.input.addEventListener("blur", () => this.closeMenu());
    document.addEventListener("selectionchange", () => this.updateSelection());
  }

  get draft(): readonly DraftPart[] { return this.parts; }
  get version(): number { return this.revision; }
  get isComposing(): boolean { return this.composing; }

  focus(): void {
    if (document.activeElement === this.input) return;
    this.input.focus();
    this.restoreSelection(this.selection);
  }

  clear(): void {
    this.pendingDrops = [];
    this.reconcileAfterComposition = false;
    this.composing = false;
    this.dismissedMentionStart = null;
    this.closeMenu();
    this.write([], { start: 0, end: 0 });
  }

  setAttachments(attachments: readonly Attachment[], excluded: Set<number>): void {
    this.attachments = new Map(attachments.map(item => [item.id, item]));
    this.excluded = new Set(excluded);
    this.reconcileAttachments();
  }

  dropTarget(): DropTarget {
    this.updateSelection();
    return { version: this.revision, selection: { ...this.selection } };
  }

  insertDropped(ids: number[], target: DropTarget): void {
    if (this.composing) {
      this.pendingDrops.push({ ids, target });
      return;
    }
    const references = droppedReferences(this.parts, ids.filter(id => this.attachments.has(id) && !this.excluded.has(id)));
    if (!references.length) return;
    this.updateSelection();
    const caret = (this.revision === target.version ? target.selection : this.selection).end;
    this.replace({ start: caret, end: caret }, references);
  }

  insertAttachment(id: number): void {
    if (this.composing || this.excluded.has(id) || this.attachments.get(id)?.unavailable !== false) return;
    this.updateSelection();
    this.replace({ start: this.selection.end, end: this.selection.end }, [{ type: "attachment", id }]);
  }

  private reconcileAttachments(): void {
    if (this.composing) {
      this.reconcileAfterComposition = true;
      return;
    }
    this.reconcileAfterComposition = false;
    const remaining = this.parts.filter(part => part.type === "text" || this.attachments.has(part.id));
    if (remaining.length !== this.parts.length) {
      let offset = 0;
      let start = this.selection.start;
      let end = this.selection.end;
      for (const part of this.parts) {
        if (part.type === "attachment" && !this.attachments.has(part.id)) {
          if (offset < this.selection.start) start -= 1;
          if (offset < this.selection.end) end -= 1;
        }
        offset += partLength(part);
      }
      this.write(normalizeDraft(remaining), { start, end });
    }
    this.input.querySelectorAll<HTMLElement>("[data-attachment-id]").forEach(chip => {
      const item = this.attachments.get(Number(chip.dataset.attachmentId));
      chip.classList.toggle("is-unavailable", Boolean(item?.unavailable));
    });
    this.updateSelection();
  }

  private onKeyDown(event: KeyboardEvent): void {
    if (event.target !== this.input || this.composing || event.isComposing || event.keyCode === 229) return;
    if (!this.menu.hidden && ["ArrowDown", "ArrowUp", "Escape"].includes(event.key)) {
      event.preventDefault();
      if (event.key === "Escape") {
        this.dismissedMentionStart = this.mention?.start ?? null;
        this.closeMenu();
      } else if (this.candidates.length) {
        const step = event.key === "ArrowDown" ? 1 : -1;
        this.activeIndex = (this.activeIndex + step + this.candidates.length) % this.candidates.length;
        this.updateActiveOption(true);
      }
      return;
    }
    if (event.key !== "Enter" || event.metaKey || event.ctrlKey || event.altKey) return;
    event.preventDefault();
    if (event.shiftKey) this.insertText("\n");
    else if (!this.menu.hidden && this.candidates.length) this.choose(this.candidates[this.activeIndex].id);
    else this.onSubmit();
  }

  private onBeforeInput(event: InputEvent): void {
    if (this.composing || event.isComposing) return;
    if (event.inputType === "insertParagraph" || event.inputType === "insertLineBreak") {
      event.preventDefault();
      this.insertText("\n");
      return;
    }
    if (event.inputType !== "deleteContentBackward" && event.inputType !== "deleteContentForward") return;
    this.updateSelection();
    let { start, end } = this.selection;
    if (start === end) {
      if (event.inputType === "deleteContentBackward") start -= 1;
      else end += 1;
    }
    let offset = 0;
    for (const part of this.parts) {
      if (part.type === "attachment" && offset >= start && offset < end) {
        event.preventDefault();
        this.replace({ start, end }, []);
        return;
      }
      offset += partLength(part);
    }
  }

  private insertText(text: string): void {
    if (!text) return;
    this.updateSelection();
    const normalized = text.replace(/\r\n?/g, "\n");
    this.replace(this.selection, [{ type: "text", text: normalized }]);
  }

  private replace(selection: DraftSelection, insertion: readonly DraftPart[]): void {
    const draft = replaceDraft(this.parts, selection.start, selection.end, insertion);
    const caret = selection.start + draftLength(insertion);
    this.input.focus();
    this.write(draft, { start: caret, end: caret });
  }

  private write(parts: DraftPart[], selection: DraftSelection): void {
    const nodes = document.createDocumentFragment();
    parts.forEach((part, index) => {
      if (part.type === "text") {
        nodes.append(document.createTextNode(part.text));
        if (part.text.endsWith("\n") && index === parts.length - 1) nodes.append(caretMark());
        return;
      }
      const item = this.attachments.get(part.id);
      if (!item) return;
      if (index === 0) nodes.append(caretMark());
      nodes.append(this.makeChip(item));
      if (parts[index + 1]?.type !== "text") nodes.append(caretMark());
    });
    this.input.replaceChildren(nodes);
    this.selection = selection;
    if (document.activeElement === this.input) this.restoreSelection(selection);
    this.setDraft(parts);
    this.updateSelection();
  }

  private makeChip(attachment: Attachment): HTMLElement {
    const chip = document.createElement("span");
    chip.className = `assistant-inline-attachment assistant-attachment-${attachment.kind}`;
    chip.classList.toggle("is-unavailable", attachment.unavailable);
    chip.contentEditable = "false";
    chip.dataset.attachmentId = String(attachment.id);
    chip.title = attachment.path;
    const name = document.createElement("span");
    name.className = "assistant-inline-name";
    name.textContent = attachment.name;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "assistant-inline-remove";
    remove.setAttribute("aria-label", `删除引用 ${attachment.name}`);
    remove.textContent = "×";
    remove.addEventListener("mousedown", event => event.preventDefault());
    remove.addEventListener("click", () => {
      const parent = chip.parentNode;
      if (!parent) return;
      const index = Array.from(parent.childNodes).indexOf(chip);
      const position = draftLength(this.readBefore(parent, index));
      this.replace({ start: position, end: position + 1 }, []);
    });
    chip.append(name, remove);
    return chip;
  }

  private acceptInput(): void {
    this.setDraft(readDraft(this.input));
    this.updateSelection();
  }

  private setDraft(parts: DraftPart[]): void {
    const previous = this.parts;
    this.parts = parts;
    this.revision += 1;
    this.input.dataset.empty = String(parts.length === 0);
    this.onChange(previous);
  }

  private readBefore(node: Node, offset: number): DraftPart[] {
    const prefix = document.createRange();
    prefix.selectNodeContents(this.input);
    prefix.setEnd(node, offset);
    return readDraft(prefix.cloneContents());
  }

  private updateSelection(): void {
    if (document.activeElement !== this.input || this.composing) return;
    const selection = window.getSelection();
    if (!selection?.rangeCount) return;
    const range = selection.getRangeAt(0);
    if (!this.input.contains(range.startContainer) || !this.input.contains(range.endContainer)) return;
    const start = draftLength(this.readBefore(range.startContainer, range.startOffset));
    this.selection = {
      start,
      end: range.collapsed ? start : draftLength(this.readBefore(range.endContainer, range.endOffset)),
    };
    this.renderMenu();
  }

  private restoreSelection(selection: DraftSelection): void {
    const range = document.createRange();
    const position = (offset: number): [Node, number] => {
      let remaining = offset;
      for (const node of Array.from(this.input.childNodes)) {
        if (node instanceof Text && remaining <= node.length) {
          const next = node.nextSibling;
          const caret = next instanceof HTMLElement && "caretMark" in next.dataset ? next.firstChild : null;
          if (remaining === node.length && caret instanceof Text) return [caret, 1];
          return [node, remaining];
        }
        if (node instanceof Text) remaining -= node.length;
        else if (node instanceof HTMLElement && "caretMark" in node.dataset) {
          const mark = node.firstChild;
          if (mark instanceof Text && remaining <= mark.length - 1) return [mark, remaining + 1];
          if (mark instanceof Text) remaining -= mark.length - 1;
        } else if (node instanceof HTMLElement && "attachmentId" in node.dataset) {
          remaining -= 1;
        }
      }
      return [this.input, this.input.childNodes.length];
    };
    range.setStart(...position(selection.start));
    range.setEnd(...position(selection.end));
    const nativeSelection = window.getSelection();
    nativeSelection?.removeAllRanges();
    nativeSelection?.addRange(range);
  }

  private renderMenu(): void {
    const mention = this.selection.start === this.selection.end
      ? attachmentMention(this.parts, this.selection.start)
      : null;
    if (mention?.start !== this.dismissedMentionStart) this.dismissedMentionStart = null;
    if (!mention || mention.start === this.dismissedMentionStart || !this.attachments.size) {
      this.closeMenu();
      return;
    }
    const query = mention.query.toLocaleLowerCase();
    const candidates = [...this.attachments.values()].filter(item => !item.unavailable && !this.excluded.has(item.id)
      && (item.name.toLocaleLowerCase().includes(query) || item.path.toLocaleLowerCase().includes(query)));
    if (this.mention?.start === mention.start && this.mention?.query === mention.query
      && this.candidates.length === candidates.length
      && this.candidates.every((item, index) => item.id === candidates[index].id)) return;
    this.mention = mention;
    this.candidates = candidates;
    this.activeIndex = 0;
    this.menu.replaceChildren();
    if (!candidates.length) {
      const empty = document.createElement("div");
      empty.className = "assistant-mention-empty";
      empty.textContent = "没有匹配的附件";
      this.menu.append(empty);
    }
    for (const item of candidates) {
      const option = document.createElement("div");
      option.setAttribute("role", "option");
      option.id = `assistant-mention-${item.id}`;
      option.className = "assistant-mention-option";
      const name = document.createElement("span");
      const path = document.createElement("small");
      name.textContent = item.name;
      path.textContent = item.path;
      option.append(name, path);
      option.addEventListener("mousedown", event => event.preventDefault());
      option.addEventListener("click", () => this.choose(item.id));
      this.menu.append(option);
    }
    this.menu.hidden = false;
    this.updateActiveOption(false);
  }

  private updateActiveOption(scroll: boolean): void {
    if (!this.candidates.length) {
      this.input.removeAttribute("aria-activedescendant");
      return;
    }
    for (const [index, option] of Array.from(this.menu.children).entries()) {
      option.setAttribute("aria-selected", String(index === this.activeIndex));
    }
    const active = this.menu.children[this.activeIndex];
    this.input.setAttribute("aria-activedescendant", active.id);
    if (scroll) active.scrollIntoView({ block: "nearest" });
  }

  private choose(id: number): void {
    if (this.mention) this.replace(this.mention, [{ type: "attachment", id }]);
  }

  private closeMenu(): void {
    this.mention = null;
    this.menu.hidden = true;
    this.input.removeAttribute("aria-activedescendant");
  }
}

function caretMark(): HTMLElement {
  const mark = document.createElement("span");
  mark.dataset.caretMark = "";
  mark.textContent = CARET_MARK;
  return mark;
}

function readDraft(root: ParentNode): DraftPart[] {
  const result: DraftPart[] = [];
  const read = (parent: ParentNode): void => {
    let afterBlock = false;
    for (const [index, child] of Array.from(parent.childNodes).entries()) {
      const block = child instanceof HTMLElement && (child.tagName === "DIV" || child.tagName === "P");
      if (index && (block || afterBlock)) result.push({ type: "text", text: "\n" });
      afterBlock = block;
      if (child instanceof Text) result.push({ type: "text", text: child.data });
      if (!(child instanceof HTMLElement)) continue;

      if ("attachmentId" in child.dataset) {
        result.push({ type: "attachment", id: Number(child.dataset.attachmentId) });
      } else if ("caretMark" in child.dataset) {
        result.push({ type: "text", text: (child.textContent ?? "").replace(CARET_MARK, "") });
      } else if (child.tagName === "BR") {
        if (parent.childNodes.length > 1) result.push({ type: "text", text: "\n" });
      } else {
        read(child);
      }
    }
  };
  read(root);
  return normalizeDraft(result);
}
