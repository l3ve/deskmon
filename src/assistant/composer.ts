import type { Attachment } from "./attachments";
import { localDateTime, type ArchiveEntry } from "./archives";
import {
  draftMention,
  draftLength,
  droppedReferences,
  normalizeDraft,
  partLength,
  replaceDraft,
  sameDraft,
  type DraftMention,
  type DraftPart,
  type DraftReference,
  type DraftSelection,
} from "./draft";
import type { SkillEntry } from "./skills";

interface DropTarget {
  version: number;
  selection: DraftSelection;
}

interface MentionCandidate {
  reference: DraftReference;
  name: string;
  path: string;
  description?: string;
}

// A text position makes the caret reachable between non-editable chips.
const CARET_MARK = "\u200B";

export class DraftComposer {
  readonly root = document.createElement("div");
  private readonly input = document.createElement("div");
  private readonly menu = document.createElement("div");
  private readonly referenceSearch = document.createElement("input");
  private explicitSelection: DraftSelection | null = null;
  private parts: DraftPart[] = [];
  private selection: DraftSelection = { start: 0, end: 0 };
  private attachments = new Map<number, Attachment>();
  private skills = new Map<string, SkillEntry>();
  private archives = new Map<number, ArchiveEntry>();
  private candidates: MentionCandidate[] = [];
  private options: HTMLElement[] = [];
  private menuKey = "";
  private excluded = new Set<number>();
  private mention: DraftMention | null = null;
  private dismissedMentionStart: number | null = null;
  private activeIndex = 0;
  private pendingDrops: { ids: number[]; target: DropTarget }[] = [];
  private revision = 0;
  private composing = false;
  private compositionSequence = 0;
  private compositionWaiters: (() => void)[] = [];
  private editable = true;
  private reconcileAfterComposition = false;

  constructor(
    private readonly onChange: (previous: readonly DraftPart[]) => void,
    private readonly onSubmit: () => void,
    private readonly onSelectionChange?: () => void,
    private readonly referencePopup?: HTMLElement,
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
    this.input.setAttribute("aria-controls", "assistant-mention-menu");
    const placeholder = "输入消息，或拖入文件";
    this.input.dataset.placeholder = placeholder;
    this.input.setAttribute("aria-placeholder", placeholder);
    this.input.dataset.empty = "true";
    this.menu.className = "assistant-mention-menu";
    this.menu.id = "assistant-mention-menu";
    this.menu.setAttribute("role", "listbox");
    this.menu.setAttribute("aria-label", "选择引用");
    this.menu.hidden = true;
    this.root.append(this.input);
    if (this.referencePopup) {
      this.referenceSearch.type = "search";
      this.referenceSearch.setAttribute("aria-label", "搜索引用");
      this.referenceSearch.setAttribute("aria-controls", this.menu.id);
      this.referenceSearch.placeholder = "搜索引用";
      this.referenceSearch.addEventListener("input", () => this.renderMenu());
      this.referenceSearch.addEventListener("keydown", event => this.onMentionKey(event));
      this.referenceSearch.addEventListener("blur", () => { if (this.explicitSelection) this.closeMenu(); });
      this.referencePopup.hidden = true;
      this.referencePopup.append(this.referenceSearch, this.menu);
    } else {
      this.root.append(this.menu);
    }

    this.input.addEventListener("input", () => { if (!this.composing && this.editable) this.acceptInput(); });
    this.input.addEventListener("keydown", event => this.onKeyDown(event));
    this.input.addEventListener("beforeinput", event => this.onBeforeInput(event));
    this.input.addEventListener("paste", event => {
      event.preventDefault();
      if (!this.composing) this.insertText(event.clipboardData?.getData("text/plain") ?? "");
    });
    this.input.addEventListener("compositionstart", () => {
      this.compositionSequence += 1;
      this.composing = true;
      this.input.dataset.empty = "false";
      this.closeMenu();
    });
    this.input.addEventListener("compositionend", () => {
      const sequence = this.compositionSequence;
      // WebKit can dispatch the final input after compositionend.
      window.setTimeout(() => {
        if (sequence !== this.compositionSequence) return;
        this.composing = false;
        this.acceptInput(true);
        if (this.reconcileAfterComposition) this.reconcileReferences();
        for (const { ids, target } of this.pendingDrops.splice(0)) this.insertDropped(ids, target);
        for (const settled of this.compositionWaiters.splice(0)) settled();
      }, 0);
    });
    this.input.addEventListener("blur", () => { if (!this.explicitSelection) this.closeMenu(); });
    document.addEventListener("selectionchange", () => this.updateSelection());
  }

  get draft(): readonly DraftPart[] { return this.parts; }
  get version(): number { return this.revision; }
  get isComposing(): boolean { return this.composing; }
  get currentSelection(): DraftSelection { return { ...this.selection }; }

  finishComposition(): Promise<void> {
    if (!this.composing) return Promise.resolve();
    const settled = new Promise<void>(resolve => this.compositionWaiters.push(resolve));
    this.input.blur();
    return settled;
  }

  setEditable(editable: boolean): void {
    this.editable = editable;
    this.input.contentEditable = String(editable);
    this.input.setAttribute("aria-readonly", String(!editable));
    if (!editable) this.closeMenu();
  }

  focus(): void {
    if (!this.editable || document.activeElement === this.input) return;
    this.input.focus();
    this.restoreSelection(this.selection);
  }

  openReferencePicker(): void {
    if (!this.referencePopup || !this.editable || this.composing) return;
    this.updateSelection();
    this.closeMenu();
    this.explicitSelection = { ...this.selection };
    this.referenceSearch.value = "";
    this.renderMenu();
    this.referenceSearch.focus();
  }

  clear(): void {
    this.pendingDrops = [];
    this.reconcileAfterComposition = false;
    this.composing = false;
    this.compositionSequence += 1;
    for (const settled of this.compositionWaiters.splice(0)) settled();
    this.dismissedMentionStart = null;
    this.closeMenu();
    this.write([], { start: 0, end: 0 });
  }

  restoreDraft(parts: DraftPart[], selection?: DraftSelection): void {
    const end = draftLength(parts);
    this.write(parts, selection ?? { start: end, end });
  }

  setAttachments(attachments: readonly Attachment[], excluded: Set<number>): void {
    this.attachments = new Map(attachments.map(item => [item.id, item]));
    this.excluded = new Set(excluded);
    this.reconcileReferences();
  }

  setSkills(skills: readonly SkillEntry[]): void {
    const next = new Map(skills.map(item => [item.id, item]));
    for (const part of this.parts) {
      if (part.type !== "skill" || next.has(part.id)) continue;
      const previous = this.skills.get(part.id);
      if (previous) next.set(part.id, { ...previous, unavailable: "Skill 已移除" });
    }
    this.skills = next;
    this.reconcileReferences();
  }

  setArchives(entries: readonly ArchiveEntry[]): void {
    this.archives = new Map(entries.filter(entry => entry.status === "ready").map(entry => [entry.id, entry]));
    this.reconcileReferences();
  }

  dropTarget(): DropTarget {
    this.updateSelection();
    return { version: this.revision, selection: { ...this.selection } };
  }

  insertDropped(ids: number[], target: DropTarget): void {
    if (!this.editable) return;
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
    if (!this.editable || this.composing || this.excluded.has(id) || this.attachments.get(id)?.unavailable !== false) return;
    this.updateSelection();
    this.replace({ start: this.selection.end, end: this.selection.end }, [{ type: "attachment", id }]);
  }

  private reconcileReferences(): void {
    if (this.composing) {
      this.reconcileAfterComposition = true;
      return;
    }
    this.reconcileAfterComposition = false;
    const remaining = this.parts.filter(part => part.type !== "attachment" || this.attachments.has(part.id));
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
    this.input.querySelectorAll<HTMLElement>("[data-skill-id]").forEach(chip => {
      this.updateSkillChip(chip, chip.dataset.skillId ?? "");
    });
    this.input.querySelectorAll<HTMLElement>("[data-archive-id]").forEach(chip => {
      this.updateArchiveChip(chip, Number(chip.dataset.archiveId));
    });
    this.updateSelection();
  }

  private onKeyDown(event: KeyboardEvent): void {
    if (!this.editable || event.target !== this.input || this.composing || event.isComposing || event.keyCode === 229) return;
    if (this.onMentionKey(event)) return;
    if (event.key !== "Enter" || event.metaKey || event.ctrlKey || event.altKey) return;
    event.preventDefault();
    if (event.shiftKey) this.insertText("\n");
    else this.onSubmit();
  }

  private onMentionKey(event: KeyboardEvent): boolean {
    if (this.menu.hidden || event.isComposing || event.keyCode === 229) return false;
    switch (event.key) {
      case "Escape": {
        event.preventDefault();
        const explicit = Boolean(this.explicitSelection);
        if (!explicit) this.dismissedMentionStart = this.mention?.start ?? null;
        this.closeMenu();
        if (explicit) this.focus();
        return true;
      }
      case "ArrowDown":
      case "ArrowUp":
        event.preventDefault();
        if (this.candidates.length) {
          const step = event.key === "ArrowDown" ? 1 : -1;
          this.activeIndex = (this.activeIndex + step + this.candidates.length) % this.candidates.length;
          this.updateActiveOption(true);
        }
        return true;
      case "Enter":
        if (event.shiftKey || event.metaKey || event.ctrlKey || event.altKey
          || (!this.candidates.length && !this.referencePopup)) return false;
        event.preventDefault();
        if (this.candidates.length) this.choose(this.candidates[this.activeIndex].reference);
        return true;
      default:
        return false;
    }
  }

  private onBeforeInput(event: InputEvent): void {
    if (!this.editable || this.composing || event.isComposing) return;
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
      if (part.type !== "text" && offset >= start && offset < end) {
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
    if (!this.editable) return;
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
      if (part.type === "attachment" && !this.attachments.has(part.id)) return;
      if (index === 0) nodes.append(caretMark());
      nodes.append(this.makeChip(part));
      if (parts[index + 1]?.type !== "text") nodes.append(caretMark());
    });
    this.input.replaceChildren(nodes);
    this.selection = selection;
    if (document.activeElement === this.input) this.restoreSelection(selection);
    this.setDraft(parts);
    this.updateSelection();
  }

  private makeChip(reference: DraftReference): HTMLElement {
    const attachment = reference.type === "attachment" ? this.attachments.get(reference.id) : undefined;
    const chip = document.createElement("span");
    chip.className = attachment
      ? `assistant-inline-attachment assistant-attachment-${attachment.kind}`
      : `assistant-inline-attachment assistant-inline-${reference.type}`;
    chip.contentEditable = "false";
    const name = document.createElement("span");
    name.className = "assistant-inline-name";
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "assistant-inline-remove";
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
    if (reference.type === "skill") {
      chip.dataset.skillId = reference.id;
      this.updateSkillChip(chip, reference.id);
    } else if (reference.type === "archive") {
      chip.dataset.archiveId = String(reference.id);
      this.updateArchiveChip(chip, reference.id);
    } else if (attachment) {
      chip.dataset.attachmentId = String(attachment.id);
      chip.title = attachment.path;
      chip.classList.toggle("is-unavailable", attachment.unavailable);
      name.textContent = attachment.name;
      remove.setAttribute("aria-label", `删除引用 ${attachment.name}`);
    }
    return chip;
  }

  private updateArchiveChip(chip: HTMLElement, id: number): void {
    const archive = this.archives.get(id);
    const name = archive?.title ?? "已失效的对话归档";
    chip.classList.toggle("is-unavailable", !archive);
    chip.title = archive ? `${name} · ${localDateTime(archive.endedAt)}` : name;
    const label = chip.querySelector(".assistant-inline-name");
    if (label && label.textContent !== name) label.textContent = name;
    chip.querySelector("button")?.setAttribute("aria-label", `删除归档引用 ${name}`);
  }

  private updateSkillChip(chip: HTMLElement, id: string): void {
    const item = this.skills.get(id);
    const name = item?.name ?? "Skill";
    const unavailable = item?.unavailable ?? (item?.enabled ? null : "Skill 已停用或移除");
    chip.classList.toggle("is-unavailable", Boolean(unavailable));
    chip.title = [item?.path, unavailable].filter(Boolean).join("\n");
    const label = chip.querySelector(".assistant-inline-name");
    if (label && label.textContent !== name) label.textContent = name;
    chip.querySelector("button")?.setAttribute("aria-label", `删除 Skill 引用 ${name}`);
  }

  private acceptInput(includeBlurred = false): void {
    this.setDraft(readDraft(this.input));
    this.updateSelection(includeBlurred);
  }

  private setDraft(parts: DraftPart[]): void {
    // A canceled composition can finish without changing the draft.
    this.input.dataset.empty = String(parts.length === 0 && !this.composing);
    if (sameDraft(this.parts, parts)) return;
    const previous = this.parts;
    this.parts = parts;
    this.revision += 1;
    this.onChange(previous);
  }

  private readBefore(node: Node, offset: number): DraftPart[] {
    const prefix = document.createRange();
    prefix.selectNodeContents(this.input);
    prefix.setEnd(node, offset);
    return readDraft(prefix.cloneContents());
  }

  private updateSelection(includeBlurred = false): void {
    if (this.explicitSelection) {
      this.renderMenu();
      return;
    }
    if ((!includeBlurred && document.activeElement !== this.input) || this.composing) return;
    const selection = window.getSelection();
    if (!selection?.rangeCount) return;
    const range = selection.getRangeAt(0);
    if (!this.input.contains(range.startContainer) || !this.input.contains(range.endContainer)) return;
    const start = draftLength(this.readBefore(range.startContainer, range.startOffset));
    const end = range.collapsed ? start : draftLength(this.readBefore(range.endContainer, range.endOffset));
    if (start !== this.selection.start || end !== this.selection.end) {
      this.selection = { start, end };
      this.onSelectionChange?.();
    }
    if (this.editable && document.activeElement === this.input) this.renderMenu();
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
        } else if (node instanceof HTMLElement && ("attachmentId" in node.dataset || "skillId" in node.dataset || "archiveId" in node.dataset)) {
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
    const explicit = this.explicitSelection;
    const mention = explicit ? { ...explicit, query: this.referenceSearch.value }
      : this.selection.start === this.selection.end ? draftMention(this.parts, this.selection.start) : null;
    if (mention?.start !== this.dismissedMentionStart) this.dismissedMentionStart = null;
    if (!mention || (!explicit && mention.start === this.dismissedMentionStart)
      || (!this.referencePopup && !this.attachments.size && !this.skills.size && !this.archives.size)) {
      this.closeMenu();
      return;
    }
    const query = mention.query.toLocaleLowerCase();
    const matches = (...values: string[]) => values.some(value => value.toLocaleLowerCase().includes(query));
    const skills: MentionCandidate[] = [...this.skills.values()]
      .filter(item => item.enabled && !item.unavailable && matches(item.name, item.path, item.description))
      .map(({ id, name, path, description }) => ({ reference: { type: "skill", id }, name, path, description }));
    const attachments: MentionCandidate[] = [...this.attachments.values()]
      .filter(item => !item.unavailable && !this.excluded.has(item.id) && matches(item.name, item.path))
      .map(({ id, name, path }) => ({ reference: { type: "attachment", id }, name, path }));
    const archives: MentionCandidate[] = [...this.archives.values()]
      .filter(item => item.title && matches(item.title))
      .map(({ id, title, endedAt }) => ({ reference: { type: "archive", id }, name: title ?? "", path: localDateTime(endedAt) }));
    const candidates = [...skills, ...attachments, ...archives];
    const key = JSON.stringify([Boolean(explicit), mention, candidates]);
    if (this.mention && this.menuKey === key) return;
    this.mention = mention;
    this.candidates = candidates;
    this.menuKey = key;
    this.activeIndex = 0;
    this.options = [];
    this.menu.replaceChildren();
    if (!candidates.length) {
      const empty = document.createElement("div");
      empty.className = "assistant-mention-empty";
      empty.textContent = "没有匹配的引用";
      this.menu.append(empty);
    }
    this.renderGroup("Skill", skills);
    this.renderGroup("附件", attachments);
    this.renderGroup("对话归档", archives);
    this.menu.hidden = false;
    if (this.referencePopup) {
      this.referenceSearch.hidden = !explicit;
      this.referencePopup.hidden = false;
    }
    this.updateActiveOption(false);
  }

  private renderGroup(label: string, candidates: MentionCandidate[]): void {
    if (!candidates.length) return;
    const group = document.createElement("div");
    group.setAttribute("role", "group");
    group.setAttribute("aria-label", label);
    const heading = document.createElement("div");
    heading.className = "assistant-mention-heading";
    heading.setAttribute("aria-hidden", "true");
    heading.textContent = label;
    group.append(heading);
    for (const item of candidates) {
      const option = document.createElement("div");
      option.setAttribute("role", "option");
      option.id = `assistant-mention-option-${this.options.length}`;
      option.className = "assistant-mention-option";
      const name = document.createElement("span");
      const path = document.createElement("small");
      name.textContent = item.name;
      path.textContent = item.path;
      option.title = [item.description, item.path].filter(Boolean).join("\n");
      option.append(name, path);
      option.addEventListener("mousedown", event => event.preventDefault());
      option.addEventListener("click", () => this.choose(item.reference));
      this.options.push(option);
      group.append(option);
    }
    this.menu.append(group);
  }

  private updateActiveOption(scroll: boolean): void {
    const input = this.explicitSelection ? this.referenceSearch : this.input;
    if (!this.candidates.length) {
      input.removeAttribute("aria-activedescendant");
      return;
    }
    for (const [index, option] of this.options.entries()) {
      option.setAttribute("aria-selected", String(index === this.activeIndex));
    }
    const active = this.options[this.activeIndex];
    input.setAttribute("aria-activedescendant", active.id);
    if (scroll) active.scrollIntoView({ block: "nearest" });
  }

  private choose(reference: DraftReference): void {
    const mention = this.mention;
    if (!mention) return;
    this.closeMenu();
    this.replace(mention, [reference]);
  }

  private closeMenu(): void {
    this.mention = null;
    this.explicitSelection = null;
    this.menu.hidden = true;
    if (this.referencePopup) this.referencePopup.hidden = true;
    this.referenceSearch.removeAttribute("aria-activedescendant");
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
      } else if (child.dataset.skillId !== undefined) {
        result.push({ type: "skill", id: child.dataset.skillId });
      } else if (child.dataset.archiveId !== undefined) {
        result.push({ type: "archive", id: Number(child.dataset.archiveId) });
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
