import { invoke } from "@tauri-apps/api/core";
import { element } from "../dom";

interface KeyStatus {
  configured: boolean;
  providerName: string;
}

export class ModelServicePanel {
  readonly element = element("section", "settings-assistant-form settings-model-service");
  private configured: boolean | null = null;
  private busy = false;
  private providerName = "模型服务";
  private readonly label = element("label", "field-label");
  private readonly keyInput = element("input", "settings-model-key-input");
  private readonly status = element("span", "cli-tool-state");
  private readonly feedback = element("p", "cli-tool-feedback");
  private readonly save = element("button", "ghost-button", "保存 Key");
  private readonly clear = element("button", "ghost-button", "清除 Key");

  constructor() {
    const heading = element("h3", "field-label", "模型服务");
    heading.id = "settings-model-service-heading";
    this.element.setAttribute("aria-labelledby", heading.id);

    const form = element("form", "settings-model-service-form");
    const description = element("p", "cli-tool-description", "AI 对话和截图文字识别共用此 Key。Key 保存在 macOS 钥匙串中。");
    description.id = "settings-model-service-description";
    this.keyInput.id = "settings-model-service-key";
    this.keyInput.type = "password";
    this.keyInput.autocomplete = "off";
    this.keyInput.spellcheck = false;
    this.keyInput.placeholder = "输入新的 API Key";
    this.keyInput.autocapitalize = "none";
    this.keyInput.setAttribute("aria-describedby", description.id);
    this.label.htmlFor = this.keyInput.id;

    const actions = element("div", "screenshot-directory-actions settings-model-service-actions");
    this.save.type = "submit";
    this.clear.type = "button";
    actions.append(this.save, this.clear);
    const label = element("div", "settings-model-service-label");
    label.append(this.label, this.status);
    const controls = element("div", "settings-model-service-controls");
    controls.append(this.keyInput, actions);
    form.append(label, controls, description);
    this.feedback.setAttribute("role", "status");
    this.feedback.hidden = true;
    this.element.append(heading, form, this.feedback);

    this.keyInput.addEventListener("input", () => this.render());
    form.addEventListener("submit", event => {
      event.preventDefault();
      void this.updateKey(true);
    });
    this.clear.addEventListener("click", () => void this.updateKey(false));
    this.render();
  }

  focus(): void {
    this.keyInput.scrollIntoView({ block: "nearest", inline: "nearest" });
    this.keyInput.focus({ preventScroll: true });
  }

  async refresh(): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.render();
    try {
      const status = await invoke<KeyStatus>("assistant_key_status");
      this.configured = status.configured;
      this.providerName = status.providerName;
    } catch (error) {
      this.configured = null;
      this.setFeedback(String(error), "error");
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private async updateKey(save: boolean): Promise<void> {
    if ((save ? this.save : this.clear).disabled) return;
    this.busy = true;
    this.feedback.hidden = true;
    this.render();
    try {
      if (save) {
        await invoke<void>("assistant_save_key", { key: this.keyInput.value.trim() });
      } else {
        await invoke<void>("assistant_clear_key");
      }
      this.configured = save;
      this.keyInput.value = "";
      this.setFeedback(`${this.providerName} API Key 已${save ? "保存" : "清除"}。`, "success");
    } catch (error) {
      this.setFeedback(String(error), "error");
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private render(): void {
    this.label.textContent = `${this.providerName} API Key`;
    this.status.textContent = this.configured === null
      ? (this.busy ? "正在读取…" : "状态未知")
      : this.configured ? "已配置" : "未配置";
    this.status.classList.toggle("success", this.configured === true);
    this.keyInput.readOnly = this.busy;
    this.save.disabled = this.busy || !this.keyInput.value.trim();
    this.clear.disabled = this.busy || this.configured === false;
  }

  private setFeedback(message: string, tone: "error" | "success"): void {
    this.feedback.className = `cli-tool-feedback ${tone}`;
    this.feedback.textContent = message;
    this.feedback.hidden = false;
  }
}
