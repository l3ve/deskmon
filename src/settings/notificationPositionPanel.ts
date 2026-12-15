import "./notificationPositionPanel.css";
import { invoke } from "@tauri-apps/api/core";
import type { NotificationPosition } from "../notifications";
import { element } from "./dom";

const positions = [
  ["topLeft", "左上"], ["topCenter", "顶部居中"], ["topRight", "右上"],
  ["bottomLeft", "左下"], ["bottomRight", "右下"],
] as const;

export class NotificationPositionPanel {
  readonly element = element("section", "settings-panel notification-position-panel");
  private readonly options = new Map<NotificationPosition, HTMLButtonElement>();
  private readonly preview = element("button", "ghost-button", "试发通知");
  private readonly status = element("p", "settings-status");
  private saved: NotificationPosition = "topRight";
  private pending: NotificationPosition | null = null;

  constructor(private readonly save: (position: NotificationPosition, onError: (message: string) => void) => Promise<unknown>) {
    const header = element("div", "panel-header");
    header.append(element("h2", "", "通知位置"), this.preview);
    const screen = element("div", "notification-position-screen");
    screen.setAttribute("role", "group");
    screen.setAttribute("aria-label", "主显示器上的通知位置");
    for (const [position, label] of positions) {
      const option = element("button", "ghost-button", label);
      option.type = "button";
      option.dataset.position = position;
      option.addEventListener("click", () => void this.select(position));
      this.options.set(position, option);
      screen.append(option);
    }
    this.preview.type = "button";
    this.preview.addEventListener("click", () => {
      this.status.textContent = "";
      void invoke("preview_global_notification").catch((error) => this.report(String(error)));
    });
    this.status.setAttribute("role", "status");
    this.element.append(header, screen, this.status);
    this.render();
  }

  update(position: NotificationPosition): void {
    this.saved = position;
    this.render();
  }

  private async select(position: NotificationPosition): Promise<void> {
    if (this.pending || position === this.saved) return;
    this.pending = position;
    this.status.textContent = "";
    this.render();
    try {
      await this.save(position, (message) => this.report(message));
    } finally {
      this.pending = null;
      this.render();
    }
  }

  private report(message: string): void {
    this.status.classList.add("error");
    this.status.textContent = message;
  }

  private render(): void {
    for (const [position, option] of this.options) {
      option.setAttribute("aria-pressed", String(position === (this.pending ?? this.saved)));
      option.disabled = this.pending !== null;
    }
    this.preview.disabled = this.pending !== null;
  }
}
