import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { drawFrame, svgNamespace } from "./frame";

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

function button(label: string, className = ""): HTMLButtonElement {
  const element = document.createElement("button");
  element.type = "button";
  element.className = className;
  element.textContent = label;
  return element;
}

export async function mountGlobalNotification(root: HTMLElement): Promise<void> {
  root.className = "global-notification-root";
  const article = document.createElement("article");
  article.className = "global-notification-card";
  article.setAttribute("aria-label", "Deskmon 全局通知");
  const svg = document.createElementNS(svgNamespace, "svg");
  svg.classList.add("global-notification-frame");
  svg.setAttribute("aria-hidden", "true");
  const outer = document.createElementNS(svgNamespace, "polygon");
  const inner = document.createElementNS(svgNamespace, "polygon");
  svg.append(outer, inner);

  const heading = document.createElement("header");
  const title = document.createElement("h1");
  const count = document.createElement("span");
  count.className = "global-notification-count";
  const close = button("×", "global-notification-close");
  close.setAttribute("aria-label", "关闭通知");
  heading.append(title, count, close);
  const body = document.createElement("div");
  body.className = "global-notification-body";
  body.id = "global-notification-body";
  body.tabIndex = 0;
  const footer = document.createElement("footer");
  const open = button("查看请求");
  const expand = button("展开全文");
  expand.setAttribute("aria-controls", body.id);
  const status = document.createElement("p");
  status.className = "global-notification-status";
  status.setAttribute("role", "status");
  status.hidden = true;
  footer.append(status, open, expand);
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
    const outline = drawFrame(outer, width, height, 1);
    drawFrame(inner, width, height, 4);
    call("notification_layout", { width, height, outline });
  }

  function render(): void {
    if (!current) return;
    const previousScroll = body.scrollTop;
    article.dataset.tone = current.tone;
    title.hidden = !current.title;
    title.textContent = current.title ?? "";
    title.classList.remove("global-notification-title-expanded");
    title.style.removeProperty("max-height");
    count.hidden = current.count === 1;
    count.textContent = count.hidden ? "" : `×${current.count}`;
    count.setAttribute("aria-label", `${current.count} 条相同通知`);
    heading.classList.toggle("global-notification-heading-empty", title.hidden && count.hidden);
    // Keep the original text, including Unicode clusters and explicit line breaks.
    body.textContent = current.text;
    body.style.removeProperty("max-height");
    body.classList.add("global-notification-preview");
    const longTitle = !title.hidden && title.scrollWidth > title.clientWidth + 1;
    const overflow = longTitle || body.scrollHeight > body.clientHeight + 1;
    expand.hidden = !overflow;
    expand.textContent = expanded ? "收起" : "展开全文";
    expand.setAttribute("aria-expanded", String(expanded));
    open.hidden = !current.hasRequest;
    footer.hidden = open.hidden && expand.hidden && status.hidden;
    body.classList.toggle("global-notification-preview", !expanded);
    if (expanded) {
      title.classList.add("global-notification-title-expanded");
      title.style.maxHeight = `${Math.max(28, maxHeight * 0.3)}px`;
      const otherHeight = article.offsetHeight - body.offsetHeight;
      body.style.maxHeight = `${Math.max(20, maxHeight - otherHeight)}px`;
      body.scrollTop = previousScroll;
    }
    measure();
  }

  async function dismiss(): Promise<void> {
    if (!current || close.disabled) return;
    const { id } = current;
    close.disabled = true;
    try {
      await invoke("notification_close", { id });
    } catch {
      if (current?.id === id) {
        status.textContent = "无法关闭通知，请重试";
        status.hidden = false;
        close.disabled = false;
        render();
      }
    }
  }

  close.addEventListener("click", () => void dismiss());
  article.addEventListener("dblclick", event => {
    if (event.button === 0 && event.target instanceof Element && !event.target.closest("button")) {
      void dismiss();
    }
  });
  open.addEventListener("click", async () => {
    if (!current) return;
    const { id } = current;
    open.disabled = true;
    status.hidden = true;
    call("notification_engaged", { engaged: true });
    try {
      await invoke("notification_open_request", { id });
    } catch {
      if (current?.id === id) {
        status.textContent = "无法打开请求，请重试";
        status.hidden = false;
        render();
      }
    } finally {
      if (current?.id === id) {
        open.disabled = false;
        call("notification_engaged", { engaged: expanded });
      }
    }
  });
  expand.addEventListener("click", () => {
    expanded = !expanded;
    call("notification_engaged", { engaged: expanded });
    render();
  });

  await listen<Projection>("deskmon-global-notification", ({ payload }) => {
    if (payload.card.id !== current?.id) {
      expanded = false;
      body.scrollTop = 0;
      status.hidden = true;
      open.disabled = false;
      close.disabled = false;
    }
    current = payload.card;
    maxHeight = payload.maxHeight;
    article.style.setProperty("--notification-max-width", `${payload.maxWidth}px`);
    render();
  });
  await invoke("notification_ready");
}
