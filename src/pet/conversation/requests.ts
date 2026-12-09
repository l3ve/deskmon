import "./requests.css";
import type { ApprovalCard, ConversationSnapshot, ConversationTarget } from "../../assistant/conversation";

const approvalLabels: Record<ApprovalCard["kind"], string> = {
  fileRead: "读取文件授权",
  fileEdit: "修改文件授权",
  directoryRead: "读取目录授权",
  bash: "Bash 命令授权",
  webSearch: "网页搜索授权",
};

export function createPendingRequestView(
  root: HTMLElement,
  canvas: HTMLCanvasElement,
  openRequest: (target: ConversationTarget) => void,
) {
  const row = document.createElement("div");
  row.className = "pet-conversation-request";
  row.hidden = true;
  const label = document.createElement("span");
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
    get hasPending(): boolean { return target !== null; },
    update(snapshot: ConversationSnapshot | null, petVisible: boolean): void {
      const conflict = snapshot?.attachmentConflict;
      const approval = snapshot?.approval;
      const requestLabel = conflict ? "附件修改冲突" : approval ? approvalLabels[approval.kind] : "";
      target = conflict ? { kind: "conflict", id: conflict.id }
        : approval ? { kind: "approval", id: approval.id } : null;
      if (label.textContent !== requestLabel) label.textContent = requestLabel;
      row.hidden = !target;
      indicator.hidden = !target || !petVisible || snapshot?.presentation !== "closed";
      positionIndicator();
    },
  };
}
