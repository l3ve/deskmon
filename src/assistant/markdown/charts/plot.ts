const COLORS = ["#6547bd", "#077e73", "#b14664", "#926019", "#216ca3", "#805390", "#547328", "#a05130"];

export function chartColor(index: number): string {
  return COLORS[index % COLORS.length];
}

export function lineStroke(index: number) {
  const cycle = Math.floor(index / COLORS.length);
  const dash = 2 + 3 * (cycle % 2);
  const gap = 2 + Math.ceil(cycle / 2);
  return {
    stroke: chartColor(index),
    "stroke-width": 2,
    "stroke-dasharray": cycle ? `${dash} ${gap}` : "none",
  };
}

export function svg<K extends keyof SVGElementTagNameMap>(
  document: Document,
  tag: K,
  attributes: Record<string, string | number>,
): SVGElementTagNameMap[K] {
  const element = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, String(value));
  return element;
}

export function valueWithUnit(value: number, unit?: string): string {
  return unit ? `${value} ${unit}` : String(value);
}

export function legendItem(document: Document, label: string, swatch: Element): HTMLSpanElement {
  const item = document.createElement("span");
  item.className = "assistant-chart-legend-item";
  swatch.setAttribute("aria-hidden", "true");
  item.append(swatch, label);
  return item;
}

export type InspectPoint = (target: Element, text: string, hoverText?: () => string) => void;

export function chartDetails(document: Document): { panel: HTMLElement; inspect: InspectPoint } {
  const panel = document.createElement("div");
  panel.className = "assistant-chart-details";
  const tooltip = document.createElement("div");
  tooltip.setAttribute("role", "tooltip");
  panel.append(tooltip);

  type ActivePoint = { target: Element; text: string };
  let hovered: ActivePoint | undefined;
  let focused: ActivePoint | undefined;
  const show = () => {
    const point = hovered ?? focused;
    tooltip.hidden = !point;
    tooltip.textContent = point?.text ?? "";
  };
  show();

  return {
    panel,
    inspect(target, text, hoverText) {
      target.addEventListener("mouseenter", () => {
        hovered = { target, text: hoverText?.() ?? text };
        show();
      });
      target.addEventListener("mouseleave", () => {
        if (hovered?.target === target) hovered = undefined;
        show();
      });
      target.addEventListener("focus", () => {
        focused = { target, text };
        hovered = undefined;
        show();
      });
      target.addEventListener("blur", () => {
        if (focused?.target === target) focused = undefined;
        show();
      });
      target.addEventListener("keydown", event => {
        if (event instanceof KeyboardEvent && event.key === "Escape") {
          hovered = focused = undefined;
          show();
        }
      });
    },
  };
}

export function describePoint<T extends HTMLElement>(
  target: T, text: string, inspect: InspectPoint, hoverText?: () => string,
): T {
  target.tabIndex = 0;
  target.setAttribute("role", "img");
  target.setAttribute("aria-label", text);
  inspect(target, text, hoverText);
  return target;
}
