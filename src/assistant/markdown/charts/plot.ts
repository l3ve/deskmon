const COLORS = ["#6547bd", "#077e73", "#b14664", "#926019", "#216ca3", "#805390", "#547328", "#a05130"];

export function chartColor(index: number): string {
  return COLORS[index % COLORS.length];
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

export function legendItem(document: Document, label: string, color: string): HTMLSpanElement {
  const item = document.createElement("span");
  item.className = "assistant-chart-legend-item";
  const swatch = document.createElement("span");
  swatch.className = "assistant-chart-swatch";
  swatch.style.backgroundColor = color;
  swatch.setAttribute("aria-hidden", "true");
  item.append(swatch, label);
  return item;
}

export type InspectPoint = (target: Element, text: string) => void;

export function chartDetails(document: Document): { panel: HTMLElement; inspect: InspectPoint } {
  const panel = document.createElement("div");
  panel.className = "assistant-chart-details";
  const tooltip = document.createElement("div");
  tooltip.setAttribute("role", "tooltip");
  panel.append(tooltip);

  let hovered: Element | undefined;
  let focused: Element | undefined;
  const labels = new WeakMap<Element, string>();
  const show = () => {
    const target = hovered ?? focused;
    tooltip.hidden = !target;
    tooltip.textContent = target ? labels.get(target)! : "";
  };
  show();

  return {
    panel,
    inspect(target, text) {
      labels.set(target, text);
      target.addEventListener("mouseenter", () => {
        hovered = target;
        show();
      });
      target.addEventListener("mouseleave", () => {
        if (hovered === target) hovered = undefined;
        show();
      });
      target.addEventListener("focus", () => {
        focused = target;
        hovered = undefined;
        show();
      });
      target.addEventListener("blur", () => {
        if (focused === target) focused = undefined;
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

export function describePoint<T extends HTMLElement>(target: T, text: string, inspect: InspectPoint): T {
  target.tabIndex = 0;
  target.setAttribute("role", "img");
  target.setAttribute("aria-label", text);
  inspect(target, text);
  return target;
}
