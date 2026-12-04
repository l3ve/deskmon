import type { Definition, RootContent, Table } from "mdast";
import type { HighlightedCode, ParsedMarkdown } from "./parser";

export interface Actions {
  openLink(url: string): void;
  copyCode(text: string): Promise<void>;
}

interface Block {
  source: string;
  node: Node;
}

interface RenderedReply {
  source: string;
  definitions: string;
  blocks: Block[];
}

const rendered = new WeakMap<HTMLElement, RenderedReply>();

export function displaysReply(body: HTMLElement, source: string): boolean {
  return rendered.get(body)?.source === source;
}

export function renderReply(body: HTMLElement, source: string, parsed: ParsedMarkdown | null, actions: Actions): void {
  const previous = rendered.get(body);
  if (previous?.source === source) return;
  const document = body.ownerDocument;
  if (!parsed) {
    const node = document.createTextNode(source);
    body.replaceChildren(node);
    rendered.set(body, { source, definitions: "", blocks: [{ source, node }] });
    return;
  }
  const { tree, highlights } = parsed;
  const definitions = new Map<string, Definition>();
  collectDefinitions(tree.children, definitions);
  const definitionKey = JSON.stringify([...definitions].map(([id, node]) => [id, node.url, node.title]));
  const blocks: Block[] = [];
  const context = { document, source, actions, definitions, highlights };

  for (const node of tree.children) {
    if (node.type === "definition") continue;
    const index = blocks.length;
    const old = previous?.blocks[index];
    const key = node.type + ":" + literal(node, source);
    if (definitionKey === previous?.definitions && old?.source === key) {
      blocks.push(old);
      continue;
    }
    const next = renderNode(node, context);
    if (old) {
      const scrollLeft = scrollSurface(old.node)?.scrollLeft ?? 0;
      body.replaceChild(next, old.node);
      const scroll = scrollLeft ? scrollSurface(next) : null;
      if (scroll) scroll.scrollLeft = scrollLeft;
    } else {
      body.append(next);
    }
    blocks.push({ source: key, node: next });
  }
  while (body.childNodes.length > blocks.length) body.lastChild?.remove();
  rendered.set(body, { source, definitions: definitionKey, blocks });
}

function scrollSurface(node: Node): Element | null {
  if (!(node instanceof HTMLElement)) return null;
  return node.matches(".assistant-markdown-scroll") ? node : node.querySelector(".assistant-markdown-scroll");
}

interface Context {
  document: Document;
  source: string;
  actions: Actions;
  definitions: Map<string, Definition>;
  highlights: Map<number, HighlightedCode>;
}

function literal(node: RootContent, source: string): string {
  return source.slice(node.position?.start.offset, node.position?.end.offset);
}

function collectDefinitions(nodes: RootContent[], definitions: Map<string, Definition>): void {
  for (const node of nodes) {
    if (node.type === "definition" && !definitions.has(node.identifier)) definitions.set(node.identifier, node);
    if ("children" in node) collectDefinitions(node.children, definitions);
  }
}

function renderNode(node: RootContent, context: Context): Node {
  const { document } = context;
  const tag = (name: string, children: RootContent[] = []) => {
    const element = document.createElement(name);
    for (const child of children) {
      if (child.type !== "definition") element.append(renderNode(child, context));
    }
    return element;
  };
  switch (node.type) {
    case "text": return document.createTextNode(node.value.replace(/\n/g, " "));
    case "paragraph": return tag("p", node.children);
    case "heading": return tag(`h${node.depth}`, node.children);
    case "strong": return tag("strong", node.children);
    case "emphasis": return tag("em", node.children);
    case "delete": return tag("del", node.children);
    case "blockquote": return tag("blockquote", node.children);
    case "thematicBreak": return tag("hr");
    case "break": return tag("br");
    case "list": {
      const list = tag(node.ordered ? "ol" : "ul", node.children);
      if (node.ordered && node.start != null && node.start !== 1) list.setAttribute("start", String(node.start));
      if (node.children.some(item => item.checked != null)) list.classList.add("assistant-markdown-tasks");
      return list;
    }
    case "listItem": {
      const item = tag("li", node.children);
      if (node.checked != null) {
        item.classList.add("assistant-markdown-task");
        const check = document.createElement("input");
        check.type = "checkbox";
        check.checked = node.checked;
        check.disabled = true;
        check.setAttribute("aria-label", node.checked ? "已完成" : "未完成");
        item.prepend(check);
      }
      return item;
    }
    case "inlineCode": {
      const code = tag("code");
      code.textContent = node.value;
      return code;
    }
    case "code": {
      const offset = node.position?.start.offset;
      const tokens = offset === undefined ? undefined : context.highlights.get(offset);
      return renderCode(document, node.value, node.lang, tokens, context.actions);
    }
    case "table": return renderTable(node, context);
    case "link":
    case "linkReference": {
      const destination = node.type === "link" ? node : context.definitions.get(node.identifier);
      const url = webUrl(destination?.url);
      if (!url) return tag("span", node.children);
      const link = tag("a", node.children) as HTMLAnchorElement;
      link.href = url;
      if (destination?.title) link.title = destination.title;
      link.addEventListener("click", event => {
        event.preventDefault();
        context.actions.openLink(url);
      });
      link.addEventListener("auxclick", event => {
        event.preventDefault();
        if (event.button === 1) context.actions.openLink(url);
      });
      return link;
    }
    case "image":
    case "imageReference": return document.createTextNode(node.alt || literal(node, context.source));
    default: return document.createTextNode(literal(node, context.source));
  }
}

function webUrl(value?: string): string | null {
  if (!value || !/^https?:\/\//i.test(value)) return null;
  try {
    const url = new URL(value);
    return url.href;
  } catch {
    return null;
  }
}

function renderTable(node: Table, context: Context): HTMLElement {
  const { document } = context;
  const wrapper = document.createElement("div");
  wrapper.className = "assistant-markdown-scroll";
  const table = document.createElement("table");
  const header = table.createTHead();
  const body = table.createTBody();
  const width = node.children[0]?.children.length ?? 0;
  node.children.forEach((row, rowIndex) => {
    const line = (rowIndex === 0 ? header : body).insertRow();
    for (let column = 0; column < width; column++) {
      const cell = document.createElement(rowIndex === 0 ? "th" : "td");
      if (rowIndex === 0) cell.setAttribute("scope", "col");
      const alignment = node.align?.[column];
      if (alignment) cell.style.textAlign = alignment;
      for (const content of row.children[column]?.children ?? []) cell.append(renderNode(content, context));
      line.append(cell);
    }
  });
  wrapper.append(table);
  return wrapper;
}

function renderCode(
  document: Document,
  source: string,
  language: string | null | undefined,
  tokens: HighlightedCode | undefined,
  actions: Actions,
): HTMLElement {
  const block = document.createElement("div");
  block.className = "assistant-markdown-code";
  const toolbar = document.createElement("div");
  toolbar.className = "assistant-markdown-code-toolbar";
  toolbar.dataset.markdownControl = "";
  const label = document.createElement("span");
  label.textContent = language || "代码";
  const copy = document.createElement("button");
  copy.type = "button";
  copy.textContent = "复制代码";
  copy.addEventListener("click", async () => {
    try {
      await actions.copyCode(source);
      copy.textContent = "已复制";
    } catch {
      copy.textContent = "复制失败 · 重试";
    }
  });
  toolbar.append(label, copy);
  const pre = document.createElement("pre");
  pre.className = "assistant-markdown-scroll";
  const code = document.createElement("code");
  if (tokens) {
    for (const child of tokens.children) code.append(highlightNode(document, child));
  } else {
    code.textContent = source;
  }
  pre.append(code);
  block.append(toolbar, pre);
  return block;
}

function highlightNode(document: Document, node: HighlightedCode["children"][number]): Node {
  if (node.type === "text") return document.createTextNode(node.value);
  if (node.type !== "element") return document.createTextNode("");
  const span = document.createElement("span");
  const classes = node.properties.className;
  if (Array.isArray(classes)) span.className = classes.join(" ");
  for (const child of node.children) span.append(highlightNode(document, child));
  return span;
}
