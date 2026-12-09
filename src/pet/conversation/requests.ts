import "./requests.css";
import type { ConversationSnapshot, ConversationTarget } from "../../assistant/conversation";

export function createPendingRequestView(
  root: HTMLElement,
  canvas: HTMLCanvasElement,
  openRequest: (target: ConversationTarget) => void,
) {
  const row = document.createElement("div");
  row.className = "pet-conversation-request";
  row.hidden = true;
  const label = document.createElement("span");
  label.textContent = "附件修改冲突";
  const review = document.createElement("button");
  review.type = "button";
  review.textContent = "查看请求";
  row.append(label, review);

  const indicator = document.createElement("button");
  indicator.type = "button";
  indicator.className = "pet-conversation-request-dot";
  indicator.setAttribute("aria-label", "查看待处理请求");
  indicator.title = "查看待处理请求";
  indicator.hidden = true;
  root.append(indicator);

  let target: ConversationTarget | null = null;
  const open = () => { if (target) openRequest(target); };
  review.addEventListener("click", open);
  indicator.addEventListener("click", open);

  const positionIndicator = () => {
    if (indicator.hidden) return;
    indicator.style.left = `${canvas.offsetLeft + canvas.offsetWidth - indicator.offsetWidth - 4}px`;
    indicator.style.top = `${canvas.offsetTop + 4}px`;
  };
  new MutationObserver(positionIndicator).observe(canvas, { attributeFilter: ["style"] });

  return {
    row,
    update(snapshot: ConversationSnapshot | null, petVisible: boolean): void {
      const conflict = snapshot?.attachmentConflict;
      const approval = snapshot?.approval;
      target = conflict ? { kind: "conflict", id: conflict.id }
        : approval ? { kind: "approval", id: approval.id } : null;
      row.hidden = !conflict;
      indicator.hidden = !target || !petVisible || snapshot?.presentation !== "closed";
      positionIndicator();
    },
  };
}
