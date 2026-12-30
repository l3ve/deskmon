import { X } from "lucide";
import { action, element, setActionIcon } from "./dom";

export class AssistantDrawer {
  readonly dialog = element("dialog", "assistant-drawer");
  private readonly title = element("h2", "assistant-drawer-title");
  private readonly actions = element("div", "assistant-drawer-actions");
  private readonly body = element("div", "assistant-drawer-body");
  private readonly closeButton = action("关闭", "assistant-icon-button");
  private readonly request = action("有操作待确认", "assistant-drawer-request");

  constructor(onRequest: () => void) {
    this.title.id = "assistant-drawer-title";
    this.title.tabIndex = -1;
    this.dialog.setAttribute("aria-labelledby", this.title.id);
    const header = element("header", "assistant-drawer-header");
    setActionIcon(this.closeButton, "关闭", X);
    this.request.hidden = true;
    header.append(this.title, this.actions, this.request, this.closeButton);
    this.dialog.append(header, this.body);
    this.closeButton.addEventListener("click", () => this.close());
    this.request.addEventListener("click", onRequest);
    this.dialog.addEventListener("click", event => {
      if (event.target === this.dialog && event.clientX < this.dialog.getBoundingClientRect().left) this.close();
    });
  }

  open(title: string, content: HTMLElement, headerAction?: HTMLButtonElement): void {
    this.title.textContent = title;
    this.actions.replaceChildren(...(headerAction ? [headerAction] : []));
    if (this.body.firstElementChild !== content) {
      this.body.replaceChildren(content);
      this.body.scrollTop = 0;
    }
    if (!this.dialog.open) {
      this.dialog.showModal();
      this.title.focus({ preventScroll: true });
    }
  }

  close(): void {
    if (this.dialog.open) this.dialog.close();
  }

  setPendingRequest(visible: boolean): void {
    this.request.hidden = !visible;
  }
}
