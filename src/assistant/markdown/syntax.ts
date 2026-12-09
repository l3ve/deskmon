import type { Root } from "mdast";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified, type Processor } from "unified";
import { CHART_LANGUAGE } from "./charts/data";

const parser = unified().use(remarkParse).use(remarkGfm).use(markClosedCharts).freeze();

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

export function parseMarkdownTree(source: string): Root {
  return parser.parse(source);
}
