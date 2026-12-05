import type { LineChart } from "./data";
import { describePoint, legendItem, lineStroke, svg, valueWithUnit, type InspectPoint } from "./plot";

const HEIGHT = 184;
const LEFT = 52;
const RIGHT = 34;
const TOP = 12;
const BOTTOM = 153;
const LABEL_WIDTH = 64;
const POINT_TARGET_SIZE = 16;

interface LinePoint {
  labelIndex: number;
  y: number;
  color: string;
  texts: string[];
}

function extent(chart: LineChart): { min: number; max: number } {
  let min = Infinity;
  let max = -Infinity;
  for (const { values } of chart.series) {
    for (const value of values) {
      if (value === null) continue;
      min = Math.min(min, value);
      max = Math.max(max, value);
    }
  }
  return { min, max };
}

function yScale(min: number, max: number): (value: number) => number {
  if (min === max) return () => (TOP + BOTTOM) / 2;
  const height = BOTTOM - TOP;
  if (Number.isFinite(max - min)) return value => BOTTOM - height * ((value - min) / (max - min));
  // Opposite signed finite endpoints can have an infinite difference.
  const scale = Math.max(-min, max);
  return value => BOTTOM - height * ((value / scale - min / scale) / (max / scale - min / scale));
}

function axisLabel(value: number): string {
  const magnitude = Math.abs(value);
  return magnitude && (magnitude < 0.001 || magnitude >= 1e6)
    ? value.toExponential(1)
    : String(Number(value.toPrecision(4)));
}

function drawGrid(plot: SVGSVGElement, right: number, min: number, max: number): void {
  const document = plot.ownerDocument;
  const fractions = min === max ? [0.5] : [0, 0.25, 0.5, 0.75, 1];
  const drawn = new Set<string>();
  for (const fraction of fractions) {
    const value = min === max ? min : min * (1 - fraction) + max * fraction;
    const label = axisLabel(value);
    if (drawn.has(label)) continue;
    drawn.add(label);
    const y = BOTTOM - (BOTTOM - TOP) * fraction;
    const tick = svg(document, "text", { x: LEFT - 7, y: y + 3.5, "text-anchor": "end" });
    tick.textContent = label;
    plot.append(svg(document, "line", { x1: LEFT, x2: right, y1: y, y2: y, stroke: "#e2ddec" }), tick);
  }
  plot.append(svg(document, "path", {
    d: `M ${LEFT} ${TOP} V ${BOTTOM} H ${right}`,
    fill: "none", stroke: "#b4aabc",
  }));
}

export function renderLine(document: Document, chart: LineChart, inspect: InspectPoint): HTMLElement {
  const container = document.createElement("div");
  const scroll = document.createElement("div");
  scroll.className = "assistant-markdown-scroll";
  const surface = document.createElement("div");
  surface.className = "assistant-chart-line-surface";
  const width = Math.max(300, LEFT + RIGHT + LABEL_WIDTH * (chart.labels.length - 1));
  surface.style.width = `${width}px`;
  surface.style.setProperty("--point-target-size", `${POINT_TARGET_SIZE}px`);
  const plot = svg(document, "svg", { viewBox: `0 0 ${width} ${HEIGHT}`, "aria-hidden": "true" });
  plot.classList.add("assistant-chart-line-plot");
  surface.append(plot);
  scroll.append(surface);

  const right = width - RIGHT;
  const x = (index: number) => chart.labels.length === 1
    ? (LEFT + right) / 2
    : LEFT + (right - LEFT) * index / (chart.labels.length - 1);
  const { min, max } = extent(chart);
  const y = yScale(min, max);
  drawGrid(plot, right, min, max);
  chart.labels.forEach((label, index) => {
    const tick = document.createElement("span");
    tick.className = "assistant-chart-line-label";
    tick.textContent = label;
    tick.title = label;
    tick.style.left = `${x(index)}px`;
    tick.setAttribute("aria-hidden", "true");
    surface.append(tick);
  });

  const legend = document.createElement("ul");
  legend.className = "assistant-chart-legend";
  legend.setAttribute("role", "list");
  const columns = chart.labels.map(() => new Map<number, LinePoint>());
  const points: LinePoint[] = [];
  chart.series.forEach(({ name, values }, index) => {
    const stroke = lineStroke(index);
    const swatch = svg(document, "svg", { viewBox: "0 0 24 8", class: "assistant-chart-line-swatch" });
    swatch.append(svg(document, "path", { d: "M 0 4 H 24", ...stroke }));
    const item = document.createElement("li");
    item.append(legendItem(document, name, swatch));
    legend.append(item);

    let connected = false;
    const path: string[] = [];
    values.forEach((value, labelIndex) => {
      if (value === null) {
        connected = false;
        return;
      }
      const px = x(labelIndex);
      const py = y(value);
      path.push(`${connected ? "L" : "M"} ${px} ${py}`);
      connected = true;
      const column = columns[labelIndex];
      let point = column.get(py);
      if (!point) {
        point = { labelIndex, y: py, color: stroke.stroke, texts: [] };
        column.set(py, point);
        points.push(point);
      }
      point.texts.push(`${name} · ${chart.labels[labelIndex]}：${valueWithUnit(value, chart.unit)}`);
    });
    if (path.length) {
      plot.append(svg(document, "path", {
        d: path.join(" "), fill: "none", "stroke-linejoin": "round", ...stroke,
      }));
    }
  });

  for (const { labelIndex, y: py, color, texts } of points) {
    const point = document.createElement("span");
    point.className = "assistant-chart-line-point";
    point.style.left = `${x(labelIndex)}px`;
    point.style.top = `${py}px`;
    point.style.setProperty("--point-color", color);
    // Mouse targets can overlap at this x position even when keyboard targets are distinct.
    const column = columns[labelIndex];
    const hoverText = () => [...column.values()].flatMap(other =>
      Math.abs(py - other.y) < POINT_TARGET_SIZE ? other.texts : []
    ).join("\n");
    surface.append(describePoint(point, texts.join("\n"), inspect, hoverText));
  }

  container.append(scroll, legend);
  return container;
}
