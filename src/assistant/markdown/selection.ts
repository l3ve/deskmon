import { validMemorySelection } from "../memory-state";

const LINES = new Set(["p", "h1", "h2", "h3", "h4", "h5", "h6", "li", "blockquote", "tr", "pre", "hr", "br"]);

export function markdownSelection(body: HTMLElement, range: Range): { start: number; end: number; text: string } | null {
  let text = "";
  let separator = "";
  let start = -1;
  let end = -1;

  const mark = (node: Node, offset: number, position: number) => {
    if (range.startContainer === node && range.startOffset === offset) start = position;
    if (range.endContainer === node && range.endOffset === offset) end = position;
  };
  const visit = (node: Node) => {
    if (node instanceof Text) {
      if (text && separator && !text.endsWith("\n")) text += separator;
      separator = "";
      if (range.startContainer === node) start = text.length + range.startOffset;
      if (range.endContainer === node) end = text.length + range.endOffset;
      text += node.data;
      return;
    }
    if (!(node instanceof Element) || node.hasAttribute("data-markdown-control")) return;
    const line = LINES.has(node.localName);
    if (line) separator = "\n";
    node.childNodes.forEach((child, index) => {
      mark(node, index, text.length);
      visit(child);
    });
    mark(node, node.childNodes.length, text.length);
    if (line) separator = "\n";
    if ((node.localName === "td" || node.localName === "th") && node.nextElementSibling) separator = "\t";
  };

  visit(body);
  const offsets = validMemorySelection(text, start, end);
  return offsets && { ...offsets, text: text.slice(start, end) };
}
