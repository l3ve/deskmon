import type { ApprovalCard, BashApproval } from "./conversation";
import { action, element } from "./dom";

type ApprovalChoice =
  | { decision: "deny" | "once" | "sessionFile" | "sessionBash" }
  | { decision: "sessionDirectory"; directory: string };

export type ApprovalResponse = { approvalId: number } & ApprovalChoice;

export class ApprovalView {
  readonly root = element("section", "assistant-approval");
  private readonly heading = element("h2", "");
  private readonly details = element("div", "assistant-approval-details");
  private readonly footer = element("div", "");
  private readonly actions = element("div", "assistant-actions");
  private id: number | null = null;

  constructor(private readonly onDecide: (response: ApprovalResponse) => void, scrollableDetails = false) {
    this.root.tabIndex = -1;
    this.root.hidden = true;
    this.root.setAttribute("aria-label", "工具操作授权");
    if (scrollableDetails) {
      this.details.tabIndex = 0;
      this.details.setAttribute("role", "region");
      this.details.setAttribute("aria-label", "授权详情");
    }
    this.root.append(this.heading, this.details, this.footer);
  }

  update(card: ApprovalCard | null, provider: string): void {
    this.root.hidden = !card;
    const id = card?.id ?? null;
    if (this.id === id) return;
    this.id = id;
    this.details.replaceChildren();
    this.actions.replaceChildren();
    this.footer.replaceChildren(this.actions);
    if (!card) {
      this.heading.textContent = "";
      return;
    }
    this.details.scrollTop = 0;
    this.actions.append(this.button("拒绝", card.id, () => ({ decision: "deny" })));
    switch (card.kind) {
      case "bash":
        this.renderBash(card.id, card.bash);
        break;
      case "webSearch":
        this.renderWebSearch(card.id, card.webSearch);
        break;
      case "conversationArchive":
        this.heading.textContent = "对话归档回读授权";
        if (card.archive) {
          const started = card.archive.startedAt;
          const source = card.archive.sourceTitle
            ? `归档 · ${card.archive.sourceTitle}`
            : started === null ? "当前对话" : `当前对话 · ${new Date(started).toLocaleString()}`;
          this.details.append(
            element("p", "", source),
            element("p", "assistant-approval-path", card.archive.description),
            element("p", "", `授权范围内的原文将发送给 ${provider}。`),
          );
          this.actions.append(this.button("允许本次", card.id, () => ({ decision: "once" })));
        }
        break;
      default:
        this.renderFile(card, provider);
        break;
    }
  }

  setDisabled(disabled: boolean): void {
    for (const control of this.footer.querySelectorAll<HTMLButtonElement | HTMLSelectElement>("button, select")) {
      control.disabled = disabled;
    }
  }

  private button(label: string, id: number, choice: () => ApprovalChoice): HTMLButtonElement {
    const button = action(label);
    button.addEventListener("click", () => {
      if (this.id === id) this.onDecide({ approvalId: id, ...choice() });
    });
    return button;
  }

  private renderFile(card: ApprovalCard, provider: string): void {
    const editing = card.kind === "fileEdit";
    const directoryRead = card.kind === "directoryRead";
    this.heading.textContent = directoryRead ? "目录读取授权" : editing ? "文件修改授权" : "文件读取授权";
    this.details.append(
      element("p", "assistant-approval-tool", card.toolName),
      element("p", "assistant-approval-path", card.path),
    );
    if (editing) {
      const diff = element("div", "assistant-approval-diff");
      diff.append(
        element("p", "", "修改前"), element("pre", "assistant-diff-before", card.oldText ?? ""),
        element("p", "", "修改后"), element("pre", "assistant-diff-after", card.newText ?? ""),
      );
      this.details.append(diff);
    } else {
      this.details.append(element("p", "", `读取结果会发送给 ${provider}。`));
    }
    const capability = card.requiredLevel === 2 ? "读写" : "读取";
    this.details.append(element("p", "assistant-approval-tool",
      `本会话授权为 ${card.requiredLevel} 级，覆盖匹配范围的持久设置。${card.requiredLevel === 2 ? "读写包含覆盖、清空内容及删除文件。" : "读取包含搜索文件和列出目录。"}`));
    this.actions.append(this.button("允许本次", card.id, () => ({ decision: "once" })));
    if (!directoryRead) {
      this.actions.append(this.button(`本会话允许${capability}此文件`, card.id, () => ({ decision: "sessionFile" })));
    }
    if (card.directories.length) {
      const row = element("div", "assistant-directory-approval");
      const label = element("label", "", "目录授权范围（包含子目录）");
      const directory = element("select", "assistant-permission-select");
      directory.id = "approval-directory-scope";
      label.htmlFor = directory.id;
      for (const path of card.directories) {
        const option = element("option", "", path);
        option.value = path;
        directory.append(option);
      }
      const allow = this.button(`本会话允许${capability}所选目录`, card.id, () => ({
        decision: "sessionDirectory", directory: directory.value,
      }));
      row.append(label, directory, allow);
      this.footer.append(row);
    }
  }

  private renderBash(id: number, command?: BashApproval): void {
    this.heading.textContent = "Bash 命令授权";
    if (!command) {
      this.details.append(element("p", "", "无法显示命令详情，请拒绝后重新发起。"));
      return;
    }
    this.details.append(
      element("p", "assistant-approval-path", `工作目录 ${command.cwd}`),
      element("pre", "assistant-bash-command", command.command),
    );
    const directoryList = element("ul", "assistant-bash-scopes");
    for (const directory of command.directories) {
      directoryList.append(element("li", "assistant-approval-path",
        `${directory.access === 2 ? "读写" : "只读"} · ${directory.path}`));
    }
    if (directoryList.childElementCount) this.details.append(directoryList);
    this.details.append(element("p", "", command.network ? "本次命令申请联网。" : "本次命令在断网沙箱中运行。"));
    this.actions.append(this.button("允许本次", id, () => ({ decision: "once" })));
    if (command.directories.length) {
      this.actions.append(this.button("允许本次并保存会话目录授权", id, () => ({ decision: "sessionBash" })));
    }
  }

  private renderWebSearch(id: number, search: ApprovalCard["webSearch"]): void {
    this.heading.textContent = "网页搜索授权";
    if (!search) {
      this.details.append(element("p", "", "无法显示查询详情，请拒绝后重新发起。"));
      return;
    }
    this.details.append(
      element("p", "", `本次查询词将发送给 ${search.provider}。`),
      element("p", "assistant-approval-path", search.query),
    );
    this.actions.append(this.button("允许本次", id, () => ({ decision: "once" })));
  }
}
