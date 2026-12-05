import type { PieChart } from "./data";
import { chartColor, describePoint, legendItem, svg, valueWithUnit, type InspectPoint } from "./plot";

const CENTER = 74;
const RADIUS = 70;
const FULL_CIRCLE = 2 * Math.PI;
const percent = new Intl.NumberFormat("zh-CN", { style: "percent", maximumFractionDigits: 1 });

function point(angle: number): string {
  return `${CENTER + RADIUS * Math.sin(angle)} ${CENTER - RADIUS * Math.cos(angle)}`;
}

export function renderPie(document: Document, chart: PieChart, inspect: InspectPoint): HTMLElement {
  const container = document.createElement("div");
  container.className = "assistant-chart-pie";
  const plot = svg(document, "svg", { viewBox: "0 0 148 148", "aria-hidden": "true" });
  const legend = document.createElement("ul");
  legend.className = "assistant-chart-legend";
  legend.setAttribute("role", "list");

  // Scaling first keeps the sum finite for every finite positive input.
  const max = chart.slices.reduce((largest, { value }) => Math.max(largest, value), 0);
  const total = chart.slices.reduce((sum, { value }) => sum + value / max, 0);
  let angle = 0;
  chart.slices.forEach(({ label, value }, index) => {
    const share = value / max / total;
    const percentage = value > 0 && share < 0.001 ? "<0.1%" : percent.format(share);
    const text = `${label}：${valueWithUnit(value, chart.unit)}（${percentage}）`;
    const fill = chartColor(index);
    const swatch = document.createElement("span");
    swatch.className = "assistant-chart-swatch";
    swatch.style.backgroundColor = fill;
    const row = document.createElement("li");
    const item = describePoint(legendItem(document, label, swatch), text, inspect);
    item.append(` ${percentage}`);
    row.append(item);
    legend.append(row);

    const end = angle + FULL_CIRCLE * share;
    if (end > angle) {
      const slice = share === 1
        ? svg(document, "circle", { cx: CENTER, cy: CENTER, r: RADIUS, fill })
        : svg(document, "path", {
          d: `M ${CENTER} ${CENTER} L ${point(angle)} A ${RADIUS} ${RADIUS} 0 ${share > 0.5 ? 1 : 0} 1 ${point(end)} Z`,
          fill,
        });
      plot.append(slice);
      inspect(slice, text);
    }
    angle = end;
  });

  container.append(plot, legend);
  return container;
}
