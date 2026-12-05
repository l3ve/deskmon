import type { Root, RootContent } from "mdast";
import { common, createLowlight } from "lowlight";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified, type Processor } from "unified";
import { CHART_LANGUAGE } from "./charts/data";

const parser = unified().use(remarkParse).use(remarkGfm).use(markClosedCharts).freeze();
const highlighter = createLowlight(common);

declare module "mdast" {
  interface CodeData {
    closedReplyChart?: true;
  }
}

function markClosedCharts(this: Processor): void {
  const extensions = this.data("fromMarkdownExtensions") ?? [];
  extensions.push({
    enter: {
      codeFencedFence() {
        const node = this.stack.find(node => node.type === "code");
        // The parser has read the language when it enters a matching closing fence.
        if (node?.type === "code" && node.lang === CHART_LANGUAGE) {
          node.data = { ...node.data, closedReplyChart: true };
        }
      },
    },
  });
  this.data("fromMarkdownExtensions", extensions);
}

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
