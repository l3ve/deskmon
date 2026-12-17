import {
  clamp,
  rectFromPoints,
  type ScreenshotPoint,
  type ScreenshotRect,
  type ScreenshotSize,
} from "./geometry";

export type ScreenshotTool = "select" | "rectangle" | "arrow" | "text";

export type ScreenshotAnnotation =
  | {
      kind: "rectangle";
      start: ScreenshotPoint;
      end: ScreenshotPoint;
    }
  | {
      kind: "arrow";
      start: ScreenshotPoint;
      end: ScreenshotPoint;
    }
  | {
      kind: "text";
      position: ScreenshotPoint;
      text: string;
    };

export type ScreenshotDraft = Extract<
  ScreenshotAnnotation,
  { kind: "rectangle" | "arrow" }
>;

const RED = "#e43e45";
const WHITE = "rgba(255, 255, 255, 0.96)";
const FONT_SIZE = 18;
const LINE_HEIGHT = 24;
const FONT = `700 ${FONT_SIZE}px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif`;
const HIT_SLOP = 6;
const RECTANGLE_OUTLINE = 7;
const ARROW_OUTLINE = 8;
const TEXT_OUTLINE = 5;

const pathWithOutline = (
  context: CanvasRenderingContext2D,
  drawPath: () => void,
  whiteWidth: number,
  redWidth: number,
) => {
  context.save();
  context.lineCap = "round";
  context.lineJoin = "round";
  context.strokeStyle = WHITE;
  context.lineWidth = whiteWidth;
  drawPath();
  context.stroke();
  context.strokeStyle = RED;
  context.lineWidth = redWidth;
  drawPath();
  context.stroke();
  context.restore();
};

const drawRectangle = (
  context: CanvasRenderingContext2D,
  start: ScreenshotPoint,
  end: ScreenshotPoint,
) => {
  const rect = rectFromPoints(start, end);
  pathWithOutline(
    context,
    () => {
      context.beginPath();
      context.rect(rect.x, rect.y, rect.width, rect.height);
    },
    RECTANGLE_OUTLINE,
    4,
  );
};

const arrowHead = (
  start: ScreenshotPoint,
  end: ScreenshotPoint,
): ScreenshotPoint[] => {
  const angle = Math.atan2(end.y - start.y, end.x - start.x);
  const headLength = 14;
  return [angle - Math.PI / 6, angle + Math.PI / 6].map((direction) => ({
    x: end.x - headLength * Math.cos(direction),
    y: end.y - headLength * Math.sin(direction),
  }));
};

const drawArrow = (
  context: CanvasRenderingContext2D,
  start: ScreenshotPoint,
  end: ScreenshotPoint,
) => {
  const head = arrowHead(start, end);
  const drawPath = () => {
    context.beginPath();
    context.moveTo(start.x, start.y);
    context.lineTo(end.x, end.y);
    for (const point of head) {
      context.moveTo(end.x, end.y);
      context.lineTo(point.x, point.y);
    }
  };
  pathWithOutline(context, drawPath, ARROW_OUTLINE, 4);
};

const drawText = (
  context: CanvasRenderingContext2D,
  position: ScreenshotPoint,
  text: string,
) => {
  context.save();
  context.font = FONT;
  context.textBaseline = "top";
  context.lineJoin = "round";
  context.strokeStyle = WHITE;
  context.lineWidth = TEXT_OUTLINE;
  context.fillStyle = RED;
  text.split("\n").forEach((line, index) => {
    const y = position.y + index * LINE_HEIGHT;
    context.strokeText(line, position.x, y);
    context.fillText(line, position.x, y);
  });
  context.restore();
};

const inset = (rect: ScreenshotRect, amount: number): ScreenshotRect => ({
  x: rect.x + amount,
  y: rect.y + amount,
  width: rect.width - 2 * amount,
  height: rect.height - 2 * amount,
});

const contains = (rect: ScreenshotRect, point: ScreenshotPoint) =>
  point.x >= rect.x && point.x <= rect.x + rect.width
  && point.y >= rect.y && point.y <= rect.y + rect.height;

const textLines = (
  context: CanvasRenderingContext2D,
  annotation: Extract<ScreenshotAnnotation, { kind: "text" }>,
): ScreenshotRect[] => {
  context.save();
  context.font = FONT;
  const lines = annotation.text.split("\n").flatMap((line, index) => line.trim() ? [{
    x: annotation.position.x,
    y: annotation.position.y + index * LINE_HEIGHT,
    width: context.measureText(line).width,
    height: FONT_SIZE,
  }] : []);
  context.restore();
  return lines;
};

export const annotationBounds = (
  context: CanvasRenderingContext2D,
  annotation: ScreenshotAnnotation,
): ScreenshotRect => {
  if (annotation.kind === "text") {
    const lines = textLines(context, annotation);
    const first = lines[0];
    const last = lines[lines.length - 1];
    if (!first) return { ...annotation.position, width: 0, height: 0 };
    return inset({
      x: first.x,
      y: first.y,
      width: Math.max(...lines.map((line) => line.width)),
      height: last.y + last.height - first.y,
    }, -TEXT_OUTLINE / 2);
  }
  if (annotation.kind === "rectangle") {
    return inset(rectFromPoints(annotation.start, annotation.end), -RECTANGLE_OUTLINE / 2);
  }
  const points = [annotation.start, annotation.end, ...arrowHead(annotation.start, annotation.end)];
  const xs = points.map((point) => point.x);
  const ys = points.map((point) => point.y);
  return inset(rectFromPoints(
    { x: Math.min(...xs), y: Math.min(...ys) },
    { x: Math.max(...xs), y: Math.max(...ys) },
  ), -ARROW_OUTLINE / 2);
};

const nearSegment = (point: ScreenshotPoint, start: ScreenshotPoint, end: ScreenshotPoint) => {
  const dx = end.x - start.x;
  const dy = end.y - start.y;
  const lengthSquared = dx * dx + dy * dy;
  const fraction = lengthSquared === 0 ? 0 : clamp(
    ((point.x - start.x) * dx + (point.y - start.y) * dy) / lengthSquared, 0, 1,
  );
  return Math.hypot(point.x - start.x - dx * fraction, point.y - start.y - dy * fraction) <= HIT_SLOP;
};

const hitsAnnotation = (
  context: CanvasRenderingContext2D, annotation: ScreenshotAnnotation, point: ScreenshotPoint,
) => {
  if (annotation.kind === "text") {
    return textLines(context, annotation).some((line) => contains(inset(line, -HIT_SLOP), point));
  }
  if (annotation.kind === "arrow") {
    const { start, end } = annotation;
    return nearSegment(point, start, end)
      || arrowHead(start, end).some((head) => nearSegment(point, end, head));
  }
  const rect = rectFromPoints(annotation.start, annotation.end);
  return contains(inset(rect, -HIT_SLOP), point) && !contains(inset(rect, HIT_SLOP), point);
};

export const findAnnotation = (
  context: CanvasRenderingContext2D,
  annotations: ScreenshotAnnotation[],
  point: ScreenshotPoint,
): number | null => {
  for (let index = annotations.length - 1; index >= 0; index--) {
    if (hitsAnnotation(context, annotations[index], point)) return index;
  }
  return null;
};

export const moveAnnotation = (
  annotation: ScreenshotAnnotation,
  bounds: ScreenshotRect,
  delta: ScreenshotPoint,
  selection: ScreenshotSize,
): ScreenshotAnnotation => {
  // A shape already clipped at an edge can move inward without jumping.
  const x = clamp(delta.x, Math.min(0, -bounds.x), Math.max(0, selection.width - bounds.x - bounds.width));
  const y = clamp(delta.y, Math.min(0, -bounds.y), Math.max(0, selection.height - bounds.y - bounds.height));
  if (!x && !y) return annotation;

  const shifted = (point: ScreenshotPoint) => ({ x: point.x + x, y: point.y + y });
  return annotation.kind === "text"
    ? { ...annotation, position: shifted(annotation.position) }
    : { ...annotation, start: shifted(annotation.start), end: shifted(annotation.end) };
};

const drawAnnotation = (
  context: CanvasRenderingContext2D,
  annotation: ScreenshotAnnotation,
) => {
  if (annotation.kind === "rectangle") {
    drawRectangle(context, annotation.start, annotation.end);
  } else if (annotation.kind === "arrow") {
    drawArrow(context, annotation.start, annotation.end);
  } else {
    drawText(context, annotation.position, annotation.text);
  }
};

export const renderAnnotations = (
  canvas: HTMLCanvasElement,
  cssWidth: number,
  cssHeight: number,
  annotations: ScreenshotAnnotation[],
  draft: ScreenshotDraft | null,
) => {
  const context = canvas.getContext("2d");
  if (!context || cssWidth <= 0 || cssHeight <= 0) {
    return;
  }
  context.setTransform(1, 0, 0, 1, 0, 0);
  context.clearRect(0, 0, canvas.width, canvas.height);
  context.save();
  context.scale(canvas.width / cssWidth, canvas.height / cssHeight);
  annotations.forEach((annotation) => drawAnnotation(context, annotation));
  if (draft) {
    drawAnnotation(context, draft);
  }
  context.restore();
};
