import { openDocumentCitation, type DocumentCitation, type DocumentLocation } from "../documentCollectionClient";

function locationLabel(location: DocumentLocation): string {
  const labels: string[] = [];
  if ("heading" in location && location.heading) labels.push(location.heading);
  switch (location.kind) {
    case "lines": {
      const { startLine, endLine } = location;
      labels.push(startLine === endLine ? `第 ${startLine} 行` : `第 ${startLine}–${endLine} 行`);
      break;
    }
    case "pdfPage":
      labels.push(`第 ${location.page} 页`);
      break;
    case "wordParagraph":
      labels.push(`正文第 ${location.paragraph} 段`);
      break;
    case "wordTableRow": {
      const { table, row, startCell, endCell, parentCells } = location;
      const cells = startCell === endCell ? String(startCell) : `${startCell}–${endCell}`;
      labels.push([...parentCells.map(parent => `表 ${parent.table} / 行 ${parent.row} / 单元格 ${parent.cell}`),
        `表 ${table} / 行 ${row} / 单元格 ${cells}`].join(" / "));
      break;
    }
  }
  return labels.join(" · ");
}

const renderedKeys = new WeakMap<Element, string>();

export function renderDocumentCitations(
  container: HTMLElement,
  citations: readonly DocumentCitation[],
  replyId: number | undefined,
): void {
  while (container.children.length > citations.length) container.lastElementChild?.remove();
  if (replyId === undefined) return;
  const doc = container.ownerDocument;
  citations.forEach((citation, index) => {
    const key = JSON.stringify([replyId, citation]);
    const previous = container.children[index];
    if (previous && renderedKeys.get(previous) === key) return;

    const card = doc.createElement("details");
    const summary = doc.createElement("summary");
    const name = citation.relativePath.slice(citation.relativePath.lastIndexOf("/") + 1);
    summary.textContent = `${citation.marker} · ${name}`;
    const meta = doc.createElement("p");
    meta.textContent = [citation.relativePath, locationLabel(citation.location)].join(" · ");

    const excerpt = doc.createElement("pre");
    excerpt.textContent = citation.excerpt;
    const open = doc.createElement("button");
    open.className = "ghost-button";
    open.type = "button";
    open.textContent = "打开原文件";
    const feedback = doc.createElement("p");
    feedback.setAttribute("role", "status");
    feedback.hidden = true;
    open.addEventListener("click", async () => {
      open.disabled = true;
      feedback.hidden = true;
      try {
        await openDocumentCitation(replyId, citation.id);
      } catch (error) {
        feedback.textContent = String(error);
        feedback.hidden = false;
      } finally {
        open.disabled = false;
      }
    });
    card.append(summary, meta, excerpt, open, feedback);
    renderedKeys.set(card, key);
    if (previous) previous.replaceWith(card);
    else container.append(card);
  });
}
