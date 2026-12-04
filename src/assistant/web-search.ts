import { createExternalLink } from "./external-link";

export interface WebSearch {
  query: string;
  results: {
    title: string;
    url: string;
    summary: string;
    date?: string | null;
  }[];
}

const renderedKeys = new WeakMap<Element, string>();

export function renderWebSearches(
  container: HTMLElement,
  searches: readonly WebSearch[],
  openLink: (url: string) => void,
): void {
  while (container.children.length > searches.length) container.lastElementChild?.remove();
  const document = container.ownerDocument;
  searches.forEach((search, index) => {
    const previous = container.children[index];
    const key = JSON.stringify([search.query, search.results.map(result => [result.title, result.url])]);
    if (previous && renderedKeys.get(previous) === key) return;

    const details = document.createElement("details");
    const summary = document.createElement("summary");
    summary.textContent = `网页搜索 · ${search.query} · ${search.results.length} 条结果`;
    details.append(summary);
    if (search.results.length) {
      const list = document.createElement("ul");
      for (const result of search.results) {
        const item = document.createElement("li");
        const link = createExternalLink(document, result.url, openLink);
        if (link) {
          link.textContent = result.title;
          item.append(link);
        } else {
          item.textContent = result.title;
        }
        list.append(item);
      }
      details.append(list);
    } else {
      const empty = document.createElement("p");
      empty.textContent = "没有搜索结果。";
      details.append(empty);
    }

    renderedKeys.set(details, key);
    if (previous) previous.replaceWith(details);
    else container.append(details);
  });
}
