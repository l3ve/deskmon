export type DraftReference = { type: "attachment"; id: number } | { type: "skill"; id: string } | { type: "archive"; id: number };
export type DraftPart = { type: "text"; text: string } | DraftReference;

export interface DraftSelection {
  start: number;
  end: number;
}

export interface DraftMention extends DraftSelection {
  query: string;
}

export function partLength(part: DraftPart): number {
  return part.type === "text" ? part.text.length : 1;
}

export function draftLength(parts: readonly DraftPart[]): number {
  return parts.reduce((length, part) => length + partLength(part), 0);
}

export function normalizeDraft(parts: readonly DraftPart[]): DraftPart[] {
  const result: DraftPart[] = [];
  for (const part of parts) {
    if (part.type !== "text") {
      result.push(part);
    } else if (part.text) {
      const previous = result[result.length - 1];
      if (previous?.type === "text") previous.text += part.text;
      else result.push({ ...part });
    }
  }
  return result;
}

function sliceDraft(parts: readonly DraftPart[], start: number, end: number): DraftPart[] {
  if (start >= end) return [];
  let offset = 0;
  const result: DraftPart[] = [];
  for (const part of parts) {
    const next = offset + partLength(part);
    if (next > start && offset < end) {
      result.push(part.type === "text"
        ? { type: "text", text: part.text.slice(Math.max(start - offset, 0), end - offset) }
        : part);
    }
    if (next >= end) break;
    offset = next;
  }
  return result;
}

export function replaceDraft(
  parts: readonly DraftPart[], start: number, end: number, insertion: readonly DraftPart[],
): DraftPart[] {
  return normalizeDraft([
    ...sliceDraft(parts, 0, start), ...insertion, ...sliceDraft(parts, end, Infinity),
  ]);
}

export function prepareDraft(parts: readonly DraftPart[]): DraftPart[] {
  const result = normalizeDraft(parts);
  const first = result[0];
  if (first?.type === "text") first.text = first.text.trimStart();
  const last = result[result.length - 1];
  if (last?.type === "text") last.text = last.text.trimEnd();
  return result.filter(part => part.type !== "text" || part.text.length > 0);
}

export function attachmentIds(parts: readonly DraftPart[]): Set<number> {
  const ids = new Set<number>();
  for (const part of parts) if (part.type === "attachment") ids.add(part.id);
  return ids;
}

export function droppedReferences(parts: readonly DraftPart[], ids: readonly number[]): DraftPart[] {
  const used = attachmentIds(parts);
  const result: DraftPart[] = [];
  for (const id of ids) {
    if (used.has(id)) continue;
    used.add(id);
    result.push({ type: "attachment", id });
  }
  return result;
}

export function draftMention(parts: readonly DraftPart[], caret: number): DraftMention | null {
  const prefix = sliceDraft(parts, 0, caret);
  const last = prefix[prefix.length - 1];
  if (last?.type !== "text") return null;

  const at = last.text.lastIndexOf("@");
  if (at <= last.text.lastIndexOf("\n")) return null;
  return { start: caret - last.text.length + at, end: caret, query: last.text.slice(at + 1) };
}

export function sameDraft(left: readonly DraftPart[], right: readonly DraftPart[]): boolean {
  return left.length === right.length && left.every((part, index) => {
    const other = right[index];
    if (part.type === "text") return other.type === "text" && part.text === other.text;
    return other.type !== "text" && part.type === other.type && part.id === other.id;
  });
}
