import type { RootContent } from "mdast";
import type { ConversationTarget, Message } from "../../assistant/conversation";
import { parseMarkdownTree } from "../../assistant/markdown/syntax";

const previewSourceLimit = 2_048;

function previewText(source: string): { text: string; rich: boolean } {
  let rich = false;
  const blocks = (nodes: RootContent[]): string => nodes.map(text).filter(Boolean).join("\n");
  function text(node: RootContent): string {
    switch (node.type) {
      case "code":
      case "table":
        rich = true;
        return "";
      case "definition": return "";
      case "text":
      case "html":
      case "inlineCode": return node.value;
      case "image":
      case "imageReference": return node.alt ?? "";
      case "break": return "\n";
      case "blockquote":
      case "listItem": return blocks(node.children);
      case "list": return node.children.map((item, index) => {
        const body = text(item);
        if (!body) return "";
        const marker = node.ordered ? `${(node.start ?? 1) + index}.` : "•";
        return `${marker} ${body}`;
      }).filter(Boolean).join("\n");
      default: return "children" in node ? node.children.map(text).join("") : "";
    }
  }
  const body = blocks(parseMarkdownTree(source).children);
  return { text: body.trim(), rich };
}

export class CompactReply {
  readonly root = document.createElement("section");
  private readonly body = document.createElement("p");
  private readonly actions = document.createElement("div");
  private readonly expand = document.createElement("button");
  private readonly citations = document.createElement("button");
  private replyId: number | undefined;
  private source = "";
  private preview = { text: "", rich: false };
  private hasMore = false;

  constructor(open: (target: ConversationTarget) => void) {
    this.root.className = "pet-conversation-reply";
    this.root.dataset.petHitRegion = "";
    this.root.hidden = true;
    this.body.className = "pet-conversation-reply-text";
    this.actions.className = "pet-conversation-reply-actions";
    this.expand.type = this.citations.type = "button";
    this.expand.textContent = "展开全文";
    this.expand.addEventListener("click", () => open({ kind: "reply", id: this.replyId }));
    this.citations.addEventListener("click", () => open({ kind: "citations", id: this.replyId }));
    this.actions.append(this.expand, this.citations);
    this.root.append(this.body, this.actions);
  }

  update(reply: Message | null, running: boolean, hasPendingRequest: boolean): void {
    const raw = reply?.text ?? "";
    const source = raw.slice(0, previewSourceLimit);
    if (source !== this.source) {
      this.source = source;
      this.preview = previewText(source);
    }
    this.replyId = reply?.replyId;
    const citationCount = reply?.documentCitations?.length ?? 0;
    this.hasMore = raw.length > source.length || this.preview.rich || Boolean(reply?.webSearches?.length);
    const waiting = running && !hasPendingRequest;
    const body = this.preview.text || (waiting && !this.hasMore && !citationCount ? "正在等待回复…" : "");
    if (this.body.textContent !== body) this.body.textContent = body;
    this.body.hidden = !body;
    this.root.hidden = !body && !this.hasMore && !citationCount && !hasPendingRequest;
    this.root.setAttribute("aria-busy", String(waiting));
    this.citations.hidden = this.replyId === undefined || citationCount === 0;
    if (citationCount) this.citations.textContent = `资料引用 · ${citationCount}`;
    this.measureOverflow();
  }

  measureOverflow(): void {
    this.expand.hidden = this.replyId === undefined || !this.hasMore;
    this.actions.hidden = this.expand.hidden && this.citations.hidden;
    if (this.replyId !== undefined && this.expand.hidden && this.body.scrollHeight > this.body.clientHeight) {
      this.expand.hidden = false;
      this.actions.hidden = false;
    }
  }
}
