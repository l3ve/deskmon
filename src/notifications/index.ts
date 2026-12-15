import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type NotificationPosition = "topLeft" | "topCenter" | "topRight" | "bottomLeft" | "bottomRight";

interface NotificationCard {
  id: number;
  title: string | null;
  text: string;
  tone: "normal" | "error";
  count: number;
  hasRequest: boolean;
}

interface Projection {
  card: NotificationCard;
  maxWidth: number;
  maxHeight: number;
}

const svgNamespace = "http://www.w3.org/2000/svg";

function button(label: string, className = ""): HTMLButtonElement {
  const element = document.createElement("button");
  element.type = "button";
  element.className = className;
  element.textContent = label;
  return element;
}

function drawFrame(path: SVGPathElement, width: number, height: number, inset: number): void {
  const x = inset;
  const y = inset;
  const right = width - inset;
  const bottom = height - inset;
  path.setAttribute("d", [
    `M ${x + 8} ${y} H ${right - 6} L ${right} ${y + 6}`,
    `V ${bottom - 8} H ${right - 3} V ${bottom - 4} H ${right - 7} V ${bottom}`,
    `H ${x + 6} L ${x} ${bottom - 6} V ${y + 8} H ${x + 3} V ${y + 4} H ${x + 7} V ${y} Z`,
  ].join(" "));
}

export async function mountGlobalNotification(root: HTMLElement): Promise<void> {
  root.className = "global-notification-root";
  const article = document.createElement("article");
  article.className = "global-notification-card";
  article.setAttribute("aria-label", "Deskmon 全局通知");
  const svg = document.createElementNS(svgNamespace, "svg");
  svg.classList.add("global-notification-frame");
  svg.setAttribute("aria-hidden", "true");
  const outer = document.createElementNS(svgNamespace, "path");
  const inner = document.createElementNS(svgNamespace, "path");
  svg.append(outer, inner);

  const heading = document.createElement("header");
  const title = document.createElement("h1");
  const count = document.createElement("span");
  count.className = "global-notification-count";
  const close = button("关闭", "global-notification-close");
  heading.append(title, count, close);
  const body = document.createElement("div");
  body.className = "global-notification-body";
  body.id = "global-notification-body";
  body.tabIndex = 0;
  const footer = document.createElement("footer");
  const open = button("查看请求");
  const expand = button("展开全文");
  expand.setAttribute("aria-controls", body.id);
  footer.append(open, expand);
  article.append(svg, heading, body, footer);
  root.append(article);

  let current: NotificationCard | null = null;
  let expanded = false;
  let maxHeight = 0;

  function call(command: string, fields: Record<string, unknown> = {}): void {
    if (current) void invoke(command, { id: current.id, ...fields }).catch(console.error);
  }

  function measure(): void {
    const width = Math.ceil(article.getBoundingClientRect().width);
    const height = Math.ceil(article.getBoundingClientRect().height);
    svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
    drawFrame(outer, width, height, 1);
    drawFrame(inner, width, height, 4);
    call("notification_layout", { width, height });
  }

  function render(): void {
    if (!current) return;
    const previousScroll = body.scrollTop;
    article.dataset.tone = current.tone;
    title.hidden = !current.title;
    title.textContent = current.title ?? "";
    count.hidden = current.count === 1;
    count.textContent = count.hidden ? "" : `×${current.count}`;
    count.setAttribute("aria-label", `${current.count} 条相同通知`);
    heading.classList.toggle("global-notification-heading-empty", title.hidden && count.hidden);
    // Keep the original text, including Unicode clusters and explicit line breaks.
    body.textContent = current.text;
    body.style.removeProperty("max-height");
    body.classList.add("global-notification-preview");
    const overflow = body.scrollHeight > body.clientHeight + 1;
    expand.hidden = !overflow;
    expand.textContent = expanded ? "收起" : "展开全文";
    expand.setAttribute("aria-expanded", String(expanded));
    open.hidden = !current.hasRequest;
    footer.hidden = open.hidden && expand.hidden;
    body.classList.toggle("global-notification-preview", !expanded);
    if (expanded) {
      const otherHeight = article.offsetHeight - body.offsetHeight;
      body.style.maxHeight = `${Math.max(20, maxHeight - otherHeight)}px`;
      body.scrollTop = previousScroll;
    }
    measure();
  }

  close.addEventListener("click", () => call("notification_close"));
  open.addEventListener("click", () => call("notification_open_request"));
  expand.addEventListener("click", () => {
    expanded = !expanded;
    call("notification_engaged", { engaged: expanded });
    render();
  });

  await listen<Projection>("deskmon-global-notification", ({ payload }) => {
    if (payload.card.id !== current?.id) {
      expanded = false;
      body.scrollTop = 0;
    }
    current = payload.card;
    maxHeight = payload.maxHeight;
    article.style.maxWidth = `${payload.maxWidth}px`;
    render();
  });
  await invoke("notification_ready");
}
