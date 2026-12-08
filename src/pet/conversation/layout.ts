import type { Dimensions, Point, Rect } from "../../geometry";
import { centerOf, clamp } from "../geometry";
import type { MonitorPayload } from "../types";

export interface ConversationEnvironment {
  petPosition: Point;
  petDimensions: Dimensions;
  petWindowDimensions: Dimensions;
  monitors: MonitorPayload[];
  fallbackArea: Rect;
  alwaysOnTop: boolean;
  visible: boolean;
}

export type ConversationPlacement = "right" | "left" | "below";

export function conversationWorkspace(environment: ConversationEnvironment) {
  const center = centerOf(environment.petPosition, environment.petWindowDimensions);
  const monitor = environment.monitors.find(({ position, size }) =>
    center.x >= position.x && center.x < position.x + size.width &&
    center.y >= position.y && center.y < position.y + size.height);
  return {
    area: monitor?.workArea ?? environment.fallbackArea,
    scale: monitor?.scaleFactor ?? Math.max(1, environment.petWindowDimensions.width / environment.petDimensions.width),
  };
}

export function conversationLayout(
  environment: ConversationEnvironment,
  measured: Dimensions,
  composerCenter: number,
  locked?: ConversationPlacement,
) {
  const { area, scale } = conversationWorkspace(environment);
  const pet = { ...environment.petPosition, width: environment.petDimensions.width * scale,
    height: environment.petDimensions.height * scale };
  const { x: centerX, y: centerY } = centerOf(pet, pet);
  const width = measured.width * scale;
  const height = measured.height * scale;
  const gap = 8 * scale;
  const gutter = 8 * scale;
  const left = area.x + gutter;
  const right = area.x + area.width - gutter;
  const top = area.y + gutter;
  const bottom = area.y + area.height - gutter;
  const rightX = pet.x + pet.width + gap;
  const leftEdge = pet.x - gap;
  const belowY = pet.y + pet.height + gap;
  let placement = locked;
  if (!placement) {
    if (rightX + width <= right) placement = "right";
    else if (leftEdge - width >= left) placement = "left";
    else if (belowY + height <= bottom) placement = "below";
    else placement = right - rightX >= leftEdge - left ? "right" : "left";
  }
  const sideSpace = placement === "left" ? leftEdge - left : right - rightX;
  const panelWidth = locked || placement === "below" ? width : Math.min(width, Math.max(scale, sideSpace));
  const belowX = locked ? centerX - panelWidth / 2 : clamp(centerX - panelWidth / 2, left, right - panelWidth);
  const panelX = placement === "right" ? rightX : placement === "left" ? leftEdge - panelWidth : belowX;
  const sideY = centerY - composerCenter * scale;
  const panelY = placement === "below" ? belowY : locked ? sideY : clamp(sideY, top, bottom - height);
  const origin = { x: Math.min(pet.x, panelX) - gutter, y: Math.min(pet.y, panelY) - gutter };
  const petOffset = { x: (pet.x - origin.x) / scale, y: (pet.y - origin.y) / scale };
  const panelOffset = { x: (panelX - origin.x) / scale, y: (panelY - origin.y) / scale };
  return {
    origin, placement, petOffset, panelOffset, panelWidth: panelWidth / scale,
    width: (Math.max(pet.x + pet.width, panelX + panelWidth) - origin.x + gutter) / scale,
    height: (Math.max(pet.y + pet.height, panelY + height) - origin.y + gutter) / scale,
  };
}
