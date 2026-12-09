import type { Dimensions, Rect } from "../../geometry";
import { centerOf, clamp, distance } from "../geometry";

export interface ConversationMonitor {
  frame: Rect;
  workArea: Rect;
}

export type ConversationPlacement = "right" | "left" | "below";

const fallbackWorkArea: Rect = { x: 0, y: 0, width: 1200, height: 800 };
const gutter = 8;

export function conversationWorkspace(pet: Rect, monitors: ConversationMonitor[]): Rect {
  const center = centerOf(pet, pet);
  const containing = monitors.find(({ frame }) =>
    center.x >= frame.x && center.x < frame.x + frame.width &&
    center.y >= frame.y && center.y < frame.y + frame.height);
  if (containing) return containing.workArea;

  // A pointer can be in the gap between staggered displays when a drag ends.
  const distanceToFrame = (frame: Rect) => distance(center, {
    x: clamp(center.x, frame.x, frame.x + frame.width),
    y: clamp(center.y, frame.y, frame.y + frame.height),
  });
  return monitors.reduce<ConversationMonitor | null>((nearest, monitor) =>
    !nearest || distanceToFrame(monitor.frame) < distanceToFrame(nearest.frame) ? monitor : nearest,
  null)?.workArea ?? fallbackWorkArea;
}

export function conversationLayout(
  pet: Rect,
  area: Rect,
  { width, height }: Dimensions,
  composerCenter: number,
  previous?: ReturnType<typeof arrangement>,
) {
  if (previous) {
    return arrangement(pet, {
      x: pet.x + previous.panelOffset.x - previous.petOffset.x,
      y: pet.y + previous.panelOffset.y - previous.petOffset.y,
      width, height,
    }, previous.placement);
  }

  const { x: centerX, y: centerY } = centerOf(pet, pet);
  const gap = 8;
  const left = area.x + gutter;
  const right = area.x + area.width - gutter;
  const top = area.y + gutter;
  const bottom = area.y + area.height - gutter;
  const rightX = pet.x + pet.width + gap;
  const leftEdge = pet.x - gap;
  const belowY = pet.y + pet.height + gap;
  let placement: ConversationPlacement;
  if (rightX + width <= right) placement = "right";
  else if (leftEdge - width >= left) placement = "left";
  else if (belowY + height <= bottom) placement = "below";
  else placement = right - rightX >= leftEdge - left ? "right" : "left";

  const sideSpace = placement === "left" ? leftEdge - left : right - rightX;
  const panelWidth = placement === "below" ? width : Math.min(width, Math.max(1, sideSpace));
  const belowX = clamp(centerX - panelWidth / 2, left, right - panelWidth);
  const x = placement === "right" ? rightX : placement === "left" ? leftEdge - panelWidth : belowX;
  const y = placement === "below" ? belowY : clamp(centerY - composerCenter, top, Math.max(top, bottom - height));
  return arrangement(pet, { x, y, width: panelWidth, height }, placement);
}

function arrangement(pet: Rect, panel: Rect, placement: ConversationPlacement) {
  const origin = { x: Math.min(pet.x, panel.x) - gutter, y: Math.min(pet.y, panel.y) - gutter };
  return {
    origin, placement,
    petOffset: { x: pet.x - origin.x, y: pet.y - origin.y },
    panelOffset: { x: panel.x - origin.x, y: panel.y - origin.y },
    panelWidth: panel.width,
    width: Math.max(pet.x + pet.width, panel.x + panel.width) - origin.x + gutter,
    height: Math.max(pet.y + pet.height, panel.y + panel.height) - origin.y + gutter,
  };
}
