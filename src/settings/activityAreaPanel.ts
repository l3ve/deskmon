import type { Dimensions, Point, Rect } from "../geometry";
import type { PetLayout } from "../pet/types";
import { element } from "./dom";

type ActivityAreaLayout = Pick<PetLayout, "monitors" | "defaultActivityArea" | "petWindowDimensions" | "activityAreaMinimumDimensions">;

export class ActivityAreaPanel {
  readonly element = element("section", "settings-panel area-panel");
  private readonly canvas = document.createElement("canvas");
  private readonly status = document.createElement("p");
  private layout: ActivityAreaLayout | null = null;
  private customArea: Rect | null = null;
  private dragStart: Point | null = null;
  private draftArea: Rect | null = null;
  private hasStatus = false;

  constructor(private readonly saveArea: (area: Rect | null) => void) {
    const areaHeader = element("div", "panel-header");
    areaHeader.append(element("h2", "", "活动区域"));
    const resetButton = element("button", "ghost-button", "重置默认");
    resetButton.addEventListener("click", () => {
      this.customArea = null;
      this.draftArea = null;
      this.draw();
      this.saveArea(null);
    });
    areaHeader.append(resetButton);

    const canvasWrap = element("div", "canvas-wrap");
    this.canvas.className = "area-canvas";
    canvasWrap.append(this.canvas);
    this.element.append(areaHeader, canvasWrap, this.status);

    this.installCanvasHandlers();
    window.addEventListener("resize", () => this.draw());
  }

  update(layout: ActivityAreaLayout): void {
    this.layout = layout;
    if (!this.hasStatus) {
      this.status.className = "settings-status neutral";
      this.status.textContent = this.savedAreaMessage();
    }
  }

  acceptSavedArea(area: Rect | null): void {
    this.customArea = area;
  }

  summary(): string {
    return this.customArea ? formatDimensions(this.customArea) : "默认";
  }

  private installCanvasHandlers(): void {
    this.canvas.addEventListener("pointerdown", (event) => {
      if (!this.layout || event.button !== 0) {
        return;
      }
      this.canvas.setPointerCapture(event.pointerId);
      this.dragStart = clampPointToRect(
        this.canvasToWorld(event),
        this.layout.defaultActivityArea,
      );
      this.draftArea = normalizeRect(this.dragStart, this.dragStart);
      this.setStatus(this.draftAreaMessage(this.draftArea), "warning");
      this.draw();
    });
    this.canvas.addEventListener("pointermove", (event) => {
      if (!this.dragStart || !this.layout) {
        return;
      }
      const current = clampPointToRect(
        this.canvasToWorld(event),
        this.layout.defaultActivityArea,
      );
      this.draftArea = normalizeRect(this.dragStart, current);
      this.setStatus(
        this.draftAreaMessage(this.draftArea),
        this.areaLargeEnough(this.draftArea) ? "neutral" : "warning",
      );
      this.draw();
    });
    this.canvas.addEventListener("pointerup", (event) => {
      if (!this.dragStart || !this.layout) {
        return;
      }
      try {
        this.canvas.releasePointerCapture(event.pointerId);
      } catch {
        // Pointer capture may already be released by the OS.
      }
      const current = clampPointToRect(
        this.canvasToWorld(event),
        this.layout.defaultActivityArea,
      );
      const area = normalizeRect(this.dragStart, current);
      this.dragStart = null;
      this.draftArea = null;
      if (!this.areaLargeEnough(area)) {
        this.setStatus(`区域太小，${this.draftAreaMessage(area)}`, "warning");
        this.draw();
        return;
      }
      this.customArea = area;
      this.setStatus("保存中");
      this.draw();
      this.saveArea(area);
    });
    this.canvas.addEventListener("pointercancel", (event) => {
      if (!this.dragStart) {
        return;
      }
      try {
        this.canvas.releasePointerCapture(event.pointerId);
      } catch {
        // Pointer capture may already be released by the OS.
      }
      this.dragStart = null;
      this.draftArea = null;
      this.setStatus(this.savedAreaMessage());
      this.draw();
    });
  }

  private canvasToWorld(event: PointerEvent): Point {
    const transform = this.getTransform();
    const bounds = this.canvas.getBoundingClientRect();
    return {
      x: (event.clientX - bounds.left - transform.offset.x) / transform.scale + transform.world.x,
      y: (event.clientY - bounds.top - transform.offset.y) / transform.scale + transform.world.y,
    };
  }

  draw(): void {
    if (!this.layout) {
      return;
    }
    const bounds = this.canvas.getBoundingClientRect();
    const cssWidth = Math.max(1, Math.floor(bounds.width || 620));
    const cssHeight = Math.max(1, Math.floor(bounds.height || 190));
    const dpr = window.devicePixelRatio || 1;
    this.canvas.width = Math.round(cssWidth * dpr);
    this.canvas.height = Math.round(cssHeight * dpr);

    const ctx = this.canvas.getContext("2d");
    if (!ctx) {
      return;
    }
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, cssWidth, cssHeight);
    ctx.fillStyle = "#f8faf7";
    ctx.fillRect(0, 0, cssWidth, cssHeight);

    const transform = this.getTransform();
    const drawRect = (rect: Rect, fill: string, stroke: string): void => {
      const x = transform.offset.x + (rect.x - transform.world.x) * transform.scale;
      const y = transform.offset.y + (rect.y - transform.world.y) * transform.scale;
      const width = rect.width * transform.scale;
      const height = rect.height * transform.scale;
      ctx.fillStyle = fill;
      ctx.strokeStyle = stroke;
      ctx.lineWidth = 2;
      ctx.fillRect(x, y, width, height);
      ctx.strokeRect(x, y, width, height);
    };

    for (const monitor of this.layout.monitors) {
      drawRect(monitor.workArea, "#e8f0ea", "#7a9182");
    }

    drawRect(this.layout.defaultActivityArea, "rgba(74, 144, 226, 0.12)", "#4a90e2");
    if (this.customArea) {
      drawRect(this.customArea, "rgba(64, 171, 103, 0.2)", "#2f9d61");
    }
    if (this.draftArea) {
      const draftValid = this.areaLargeEnough(this.draftArea);
      drawRect(
        this.draftArea,
        draftValid ? "rgba(242, 180, 73, 0.24)" : "rgba(226, 88, 88, 0.18)",
        draftValid ? "#d28b1d" : "#c94646",
      );
    }

    const active = this.customArea ?? this.layout.defaultActivityArea;
    const pet = this.layout.petWindowDimensions;
    drawRect(
      {
        x: active.x + active.width - pet.width,
        y: active.y + active.height - pet.height,
        width: pet.width,
        height: pet.height,
      },
      "rgba(88, 197, 127, 0.28)",
      "#248052",
    );
  }

  private areaLargeEnough(area: Rect): boolean {
    const min = this.layout?.activityAreaMinimumDimensions;
    return !!min && area.width >= min.width && area.height >= min.height;
  }

  savedAreaMessage(): string {
    if (this.customArea) {
      return `已保存自定义区域 ${formatDimensions(this.customArea)}`;
    }
    const min = this.layout?.activityAreaMinimumDimensions;
    return min ? `使用默认区域，最小 ${formatDimensions(min)}` : "使用默认区域";
  }

  private draftAreaMessage(area: Rect): string {
    const size = `当前 ${formatDimensions(area)}`;
    const min = this.layout?.activityAreaMinimumDimensions;
    return min ? `${size}，至少 ${formatDimensions(min)}` : size;
  }

  setStatus(
    message: string,
    tone: "neutral" | "success" | "warning" | "error" = "neutral",
  ): void {
    this.hasStatus = true;
    this.status.className = `settings-status ${tone}`;
    this.status.textContent = message;
  }

  private getTransform(): {
    world: Rect;
    scale: number;
    offset: Point;
  } {
    const bootstrap = this.layout;
    const fallback: Rect = { x: 0, y: 0, width: 1200, height: 800 };
    const areas = bootstrap?.monitors.map((monitor) => monitor.workArea) ?? [fallback];
    const world = unionRects(areas);
    const bounds = this.canvas.getBoundingClientRect();
    const width = Math.max(1, bounds.width || 620);
    const height = Math.max(1, bounds.height || 190);
    const scale = Math.min((width - 36) / world.width, (height - 36) / world.height);
    return {
      world,
      scale,
      offset: {
        x: (width - world.width * scale) / 2,
        y: (height - world.height * scale) / 2,
      },
    };
  }
}

function normalizeRect(a: Point, b: Point): Rect {
  const x = Math.min(a.x, b.x);
  const y = Math.min(a.y, b.y);
  return {
    x,
    y,
    width: Math.abs(a.x - b.x),
    height: Math.abs(a.y - b.y),
  };
}

function formatDimensions(size: Dimensions): string {
  return `${Math.round(size.width)} x ${Math.round(size.height)}`;
}

function unionRects(rects: Rect[]): Rect {
  const left = Math.min(...rects.map((rect) => rect.x));
  const top = Math.min(...rects.map((rect) => rect.y));
  const right = Math.max(...rects.map((rect) => rect.x + rect.width));
  const bottom = Math.max(...rects.map((rect) => rect.y + rect.height));
  return {
    x: left,
    y: top,
    width: right - left,
    height: bottom - top,
  };
}

function clampPointToRect(point: Point, rect: Rect): Point {
  return {
    x: clamp(point.x, rect.x, rect.x + rect.width),
    y: clamp(point.y, rect.y, rect.y + rect.height),
  };
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}
