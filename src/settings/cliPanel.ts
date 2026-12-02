import { invoke } from "@tauri-apps/api/core";
import type { CliInstallationState } from "../notifications/cliTypes";
import { element } from "./dom";

export class CliSettingsPanel {
  readonly element = element("section", "settings-panel cli-tool-panel");
  private state: CliInstallationState | null = null;
  private cliOperationInFlight = false;
  private cliFeedback: string | null = null;
  private cliFeedbackTone: "neutral" | "success" | "warning" | "error" = "neutral";

  constructor(private readonly onStatusChanged: () => void) {}

  update(state: CliInstallationState): void {
    this.state = state;
    this.render();
  }

  summary(): string {
    return this.state ? cliInstallationLabel(this.state) : "";
  }

  private render(): void {
    const state = this.state;
    if (!state) return;
    const header = element("div", "panel-header cli-tool-header");
    header.append(
      element("h2", "", "命令行工具"),
      element(
        "span",
        `cli-tool-state ${cliInstallationTone(state)}`,
        cliInstallationLabel(state),
      ),
    );

    const body = element("div", "cli-tool-body");
    const copy = element("div", "cli-tool-copy");
    copy.append(
      element("p", "cli-tool-description", cliInstallationDescription(state)),
      element("code", "cli-tool-path", "/usr/local/bin/deskmon"),
    );

    const action = element(
      "button",
      state === "installed" ? "ghost-button cli-tool-action danger" : "ghost-button cli-tool-action",
      this.cliOperationInFlight ? "处理中…" : cliInstallationAction(state),
    ) as HTMLButtonElement;
    action.type = "button";
    action.disabled = this.cliOperationInFlight;
    action.addEventListener("click", () => {
      if (state === "conflict") {
        void this.refreshCliInstallationState();
        return;
      }
      void this.setCliInstalled(state !== "installed");
    });
    body.append(copy, action);

    const feedback = element(
      "p",
      `cli-tool-feedback ${this.cliFeedbackTone}`,
      this.cliFeedback ?? "安装和卸载都会请求一次 macOS 管理员授权。",
    );
    feedback.setAttribute("aria-live", "polite");
    this.element.replaceChildren(header, body, feedback);
  }

  private async setCliInstalled(installed: boolean): Promise<void> {
    if (!this.state || this.cliOperationInFlight) {
      return;
    }
    this.cliOperationInFlight = true;
    this.cliFeedback = installed ? "正在等待安装授权…" : "正在等待卸载授权…";
    this.cliFeedbackTone = "neutral";
    this.render();
    try {
      this.state = await invoke<CliInstallationState>(
        "set_cli_installed",
        { installed },
      );
      this.cliFeedback = installed ? "命令行工具已安装。" : "命令行工具已卸载。";
      this.cliFeedbackTone = "success";
    } catch (error) {
      this.cliFeedback = String(error);
      this.cliFeedbackTone = "error";
    } finally {
      this.cliOperationInFlight = false;
      this.render();
      this.onStatusChanged();
    }
  }

  private async refreshCliInstallationState(): Promise<void> {
    if (!this.state || this.cliOperationInFlight) {
      return;
    }
    this.cliOperationInFlight = true;
    this.cliFeedback = "正在重新检查安装路径…";
    this.cliFeedbackTone = "neutral";
    this.render();
    try {
      this.state = await invoke<CliInstallationState>(
        "get_cli_installation_state",
      );
      this.cliFeedback =
        this.state === "conflict"
          ? "路径仍被其他程序占用。"
          : "安装状态已更新。";
      this.cliFeedbackTone =
        this.state === "conflict" ? "warning" : "success";
    } catch (error) {
      this.cliFeedback = String(error);
      this.cliFeedbackTone = "error";
    } finally {
      this.cliOperationInFlight = false;
      this.render();
      this.onStatusChanged();
    }
  }
}

function cliInstallationLabel(state: CliInstallationState): string {
  return {
    notInstalled: "未安装",
    installed: "已安装",
    updatable: "需要更新",
    conflict: "路径冲突",
  }[state];
}

function cliInstallationTone(
  state: CliInstallationState,
): "neutral" | "success" | "warning" | "error" {
  return {
    notInstalled: "neutral",
    installed: "success",
    updatable: "warning",
    conflict: "error",
  }[state] as "neutral" | "success" | "warning" | "error";
}

function cliInstallationDescription(state: CliInstallationState): string {
  return {
    notInstalled: "安装后，本机工具可以通过 deskmon notify 调用宠物提醒。",
    installed: "命令已连接到当前 Deskmon，可直接从终端或自动化脚本调用。",
    updatable: "当前命令指向旧版 Deskmon，更新后会连接到这个应用。",
    conflict: "该路径已被其他程序占用。移走冲突文件后再重新检查。",
  }[state];
}

function cliInstallationAction(state: CliInstallationState): string {
  return {
    notInstalled: "安装…",
    installed: "卸载…",
    updatable: "更新…",
    conflict: "重新检查",
  }[state];
}
