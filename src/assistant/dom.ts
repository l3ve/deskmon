export function element<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

export function action(label: string, className = ""): HTMLButtonElement {
  const button = element("button", `ghost-button ${className}`, label);
  button.type = "button";
  return button;
}
import { createElement, type IconNode } from "lucide";


export function setActionIcon(button: HTMLButtonElement, label: string, icon: IconNode): void {
  button.setAttribute("aria-label", label);
  button.title = label;
  button.dataset.tooltip = label;
  button.replaceChildren(createElement(icon, { width: 18, height: 18, "aria-hidden": "true" }));
}
