import type { Root, RootContent } from "mdast";
import { common, createLowlight } from "lowlight";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";

const parser = unified().use(remarkParse).use(remarkGfm).freeze();
const highlighter = createLowlight(common);

export type HighlightedCode = ReturnType<typeof highlighter.highlight>;

export interface ParsedMarkdown {
  tree: Root;
  highlights: Map<number, HighlightedCode>;
}

interface CodeHighlight {
  language: string;
  source: string;
  tokens: HighlightedCode;
}

let lastHighlights = new Map<number, CodeHighlight>();

export function parseMarkdown(source: string): ParsedMarkdown {
  const tree = parser.parse(source);
  const current = new Map<number, CodeHighlight>();
  const highlights = new Map<number, HighlightedCode>();
  const visit = (node: RootContent) => {
    if (node.type === "code") {
      const offset = node.position?.start.offset;
      const language = node.lang?.toLowerCase();
      if (offset == null || !language || !highlighter.registered(language)) return;
      const previous = lastHighlights.get(offset);
      try {
        const match = previous?.language === language && previous.source === node.value
          ? previous
          : { language, source: node.value, tokens: highlighter.highlight(language, node.value) };
        current.set(offset, match);
        highlights.set(offset, match.tokens);
      } catch {
        // A grammar failure leaves this block as readable, copyable code.
      }
    } else if ("children" in node) {
      node.children.forEach(visit);
    }
  };
  tree.children.forEach(visit);
  lastHighlights = current;
  return { tree, highlights };
}
