import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createElement, Trash2 } from "lucide";
import { drawFrame, svgNamespace } from "./frame";

interface Message {
  id: string;
  title: string;
  text: string;
  hasRequest: boolean;
}

export async function mountNotificationMessages(root: HTMLElement): Promise<void> {
  root.className = "notification-messages-root";
  const panel = document.createElement("section");
  panel.className = "notification-messages-panel";
  panel.setAttribute("aria-labelledby", "notification-messages-title");
  const frame = document.createElementNS(svgNamespace, "svg");
  frame.classList.add("global-notification-frame");
  frame.setAttribute("aria-hidden", "true");
  const outer = document.createElementNS(svgNamespace, "polygon");
  const inner = document.createElementNS(svgNamespace, "polygon");
  frame.append(outer, inner);

  const title = document.createElement("h1");
  title.id = "notification-messages-title";
  title.textContent = "消息";
  const list = document.createElement("ul");
  list.className = "notification-messages-list";
  const empty = document.createElement("p");
  empty.className = "notification-messages-empty";
  empty.textContent = "暂无消息";
  empty.hidden = true;
  const status = document.createElement("p");
  status.className = "notification-messages-status";
  status.setAttribute("role", "status");
  status.hidden = true;
  panel.append(frame, title, list, empty, status);
  root.append(panel);

  new ResizeObserver(() => {
    const {width, height} = panel.getBoundingClientRect();
    frame.setAttribute("viewBox", `0 0 ${width} ${height}`);
    drawFrame(outer, width, height, 1);
    drawFrame(inner, width, height, 4);
  }).observe(panel);

  function showError(message: string): void {
    status.textContent = message;
    status.hidden = false;
  }

  function row(message: Message): HTMLLIElement {
    const item = document.createElement("li");
    const content = message.hasRequest ? document.createElement("button") : document.createElement("div");
    content.className = "notification-message-content";
    if (content instanceof HTMLButtonElement) {
      content.type = "button";
      content.addEventListener("click", async () => {
        status.hidden = true;
        content.disabled = true;
        try {
          await invoke("notification_open_message", { id: message.id });
        } catch {
          showError("无法打开请求，请重试");
        } finally {
          content.disabled = false;
        }
      });
    }
    const heading = document.createElement("span");
    heading.className = "notification-message-heading";
    heading.textContent = message.title;
    const text = document.createElement("span");
    text.textContent = message.text;
    content.append(heading, text);

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "notification-message-delete";
    remove.title = "删除消息";
    remove.setAttribute("aria-label", `删除消息：${message.title}`);
    remove.append(createElement(Trash2, { "aria-hidden": "true", width: 16, height: 16 }));
    remove.addEventListener("click", async () => {
      status.hidden = true;
      remove.disabled = true;
      try {
        await invoke("notification_delete_message", { id: message.id });
        item.remove();
        empty.hidden = list.childElementCount > 0;
      } catch {
        showError("无法删除消息，请重试");
        remove.disabled = false;
      }
    });
    item.append(content, remove);
    return item;
  }

  let latestRefresh = 0;
  async function refresh(): Promise<void> {
    const refreshId = ++latestRefresh;
    try {
      const messages = await invoke<Message[]>("notification_messages");
      if (refreshId === latestRefresh) {
        list.replaceChildren(...messages.map(row));
        empty.hidden = messages.length > 0;
      }
    } catch {
      if (refreshId === latestRefresh) {
        showError("无法加载消息，请重新打开");
      }
    }
  }

  window.addEventListener("keydown", event => {
    if (event.key === "Escape") {
      void invoke("notification_hide_messages").catch(console.error);
    }
  });
  await listen("deskmon-notification-messages-changed", () => void refresh());
  await refresh();
}
