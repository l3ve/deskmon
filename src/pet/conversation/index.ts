import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ArrowUp, createElement as createLucideElement, Maximize2, Square } from "lucide";
import { DraftComposer } from "../../assistant/composer";
import {
  completePresentationHandoff, CONVERSATION_STATE_EVENT, ConversationDraft,
  PRESENTATION_HANDOFF_EVENT, PRESENTATION_RESUME_EVENT,
  type ConversationSnapshot, type ConversationTarget,
  type ConversationPresentation, type PresentationHandoff,
} from "../../assistant/conversation";
import type { DraftPart } from "../../assistant/draft";
import type { Point } from "../../geometry";
import { PetConversationContext } from "./context";
import type { WindowFramePayload } from "../types";
import {
  conversationLayout, conversationWorkspace, type ConversationEnvironment, type ConversationPlacement,
} from "./layout";
import { CompactReply } from "./reply";
import { createPendingRequestView } from "./requests";

interface PetConversationOptions {
  root: HTMLElement;
  canvas: HTMLCanvasElement;
  onVisibilityChanged(open: boolean): void | Promise<void>;
}

const panelWidth = 360;
const nativeSampleInterval = 32;

export function createPetConversation(options: PetConversationOptions): PetConversation {
  return new PetConversation(options);
}

class PetConversation {
  private readonly panel = document.createElement("section");
  private readonly reply = new CompactReply(target => void this.switchTo("full", target));
  private readonly requests: ReturnType<typeof createPendingRequestView>;
  private readonly composerBar = document.createElement("div");
  private readonly expandDraft = document.createElement("button");
  private readonly send = document.createElement("button");
  private readonly feedback = document.createElement("div");
  private readonly countdownHint = document.createElement("div");
  private readonly referencePopup = document.createElement("div");
  private readonly editor = new DraftComposer(
    previous => this.onDraftChanged(previous),
    () => void this.submit(),
    () => this.draft.changed(),
    this.referencePopup,
  );
  private readonly context: PetConversationContext;
  private readonly input = this.editor.root.querySelector<HTMLElement>('[role="textbox"]')!;
  private readonly draft = new ConversationDraft("pet", this.editor, message => this.report(message));
  private environment: ConversationEnvironment | null = null;
  private snapshot: ConversationSnapshot | null = null;
  private initialSnapshotLoaded = false;
  private opening: Promise<void> | null = null;
  private switching = false;
  private handoffEpoch: number | null = null;
  private sending = false;
  private stopping = false;
  private screenshotActive = false;
  private dragging = false;
  private placement: ConversationPlacement = "right";
  private focusPending = false;
  private projectionPending = false;
  private projection: Promise<void> | null = null;
  private projectionKey = "";
  private cursorSampleInFlight = false;
  private lastCursorSample = 0;
  private nativeFocused = false;
  private nativeReady = false;
  private localFeedback = "";
  private attachmentKey = "";
  private countdownHintTimer = 0;

  constructor(private readonly options: PetConversationOptions) {
    this.panel.className = "pet-conversation";
    this.panel.setAttribute("aria-label", "桌宠对话");
    this.panel.hidden = true;
    this.requests = createPendingRequestView(options.root, options.canvas, target => void this.switchTo("full", target));
    this.reply.root.append(this.requests.row);
    this.composerBar.className = "pet-conversation-bar";
    this.composerBar.dataset.petHitRegion = "";
    this.send.type = "button";
    this.send.className = "pet-conversation-icon";
    this.send.addEventListener("click", () => {
      if (this.snapshot?.replyRunning) void this.stop();
      else void this.submit();
    });
    this.input.removeAttribute("aria-describedby");
    this.input.setAttribute("aria-placeholder", "问点什么…");
    this.input.dataset.placeholder = "问点什么…";
    this.expandDraft.type = "button";
    this.expandDraft.className = "pet-conversation-icon";
    this.expandDraft.hidden = true;
    this.expandDraft.setAttribute("aria-label", "展开编辑");
    this.expandDraft.dataset.tooltip = "展开编辑";
    this.expandDraft.append(createLucideElement(Maximize2, { width: 16, height: 16 }));
    this.expandDraft.addEventListener("click", () => void this.switchTo("full", { kind: "editor" }));
    this.composerBar.append(this.editor.root, this.expandDraft, this.send);
    const popovers = document.createElement("div");
    popovers.className = "pet-conversation-popovers";
    this.referencePopup.className = "pet-conversation-references pet-conversation-popover";
    this.referencePopup.dataset.petHitRegion = "";
    popovers.append(this.referencePopup);
    this.context = new PetConversationContext(this.panel, this.composerBar, popovers, this.editor, {
      snapshot: () => this.snapshot,
      refreshSnapshot: async () => this.accept(await invoke<ConversationSnapshot>("assistant_snapshot", { loadKey: false })),
      isInteractive: () => this.isOpen && !this.screenshotActive && this.handoffEpoch === null,
      flushDraft: () => this.draft.flush(),
      feedback: message => this.report(message),
      changed: () => this.render(),
    });
    this.feedback.className = "pet-conversation-feedback";
    this.feedback.dataset.petHitRegion = "";
    this.feedback.setAttribute("role", "status");
    this.countdownHint.className = "pet-conversation-countdown-hint";
    this.countdownHint.setAttribute("role", "status");
    this.countdownHint.hidden = true;
    this.panel.append(this.reply.root, this.composerBar, popovers, this.feedback, this.countdownHint);
    options.root.append(this.panel);
    if (typeof ResizeObserver === "function") {
      new ResizeObserver(() => void this.project()).observe(this.panel);
    }
    options.root.addEventListener("keydown", event => {
      if (
        !this.isOpen || this.screenshotActive || this.context.hasOwnedDialog || event.key !== "Escape" || event.defaultPrevented ||
        event.isComposing || event.keyCode === 229 || this.editor.isComposing
      ) return;
      event.preventDefault();
      void this.switchTo("closed");
    });
  }

  get isOpen(): boolean { return !this.panel.hidden; }
  get waiting(): boolean { return !!this.snapshot?.replyRunning; }
  get facing(): "left" | "right" { return this.placement === "left" ? "left" : "right"; }

  async start(): Promise<void> {
    await Promise.all([
      this.context.start(),
      listen<ConversationSnapshot>(CONVERSATION_STATE_EVENT, ({ payload }) => this.accept(payload)),
      listen<PresentationHandoff>(PRESENTATION_HANDOFF_EVENT, ({ payload }) => void this.handoff(payload)),
      listen<number>(PRESENTATION_RESUME_EVENT, ({ payload }) => {
        if (this.snapshot?.presentation === "pet" && this.snapshot.presentationRevision === payload) {
          this.handoffEpoch = null;
          this.draft.resume(payload);
          if (!this.isOpen && this.environment?.visible) void this.open().catch(error => this.report(String(error)));
        }
      }),
    ]);
    this.accept(await invoke<ConversationSnapshot>("assistant_snapshot", { loadKey: false }));
  }

  async toggle(): Promise<void> {
    await this.switchTo(this.isOpen ? "closed" : "pet");
  }

  anchorChanged(environment: ConversationEnvironment): Promise<void> {
    this.environment = environment;
    this.requests.update(this.snapshot, environment.visible);
    if (!environment.visible && this.isOpen) void this.switchTo("closed");
    return this.project();
  }

  setDragging(dragging: boolean): void {
    this.dragging = dragging;
  }

  setScreenshotActive(active: boolean): void {
    this.screenshotActive = active;
    if (active) this.nativeFocused = false;
  }

  showCountdownFinished(): void {
    if (!this.isOpen) return;
    this.countdownHint.hidden = false;
    this.countdownHint.textContent = "倒计时结束";
    window.clearTimeout(this.countdownHintTimer);
    this.countdownHintTimer = window.setTimeout(() => this.clearCountdownHint(), 3200);
  }

  private clearCountdownHint(): void {
    window.clearTimeout(this.countdownHintTimer);
    this.countdownHint.hidden = true;
    this.countdownHint.textContent = "";
  }

  sampleCursor(time: number): void {
    if (this.screenshotActive || !this.isOpen || !this.nativeReady || this.projection || this.cursorSampleInFlight ||
      time - this.lastCursorSample < nativeSampleInterval) return;
    this.lastCursorSample = time;
    this.cursorSampleInFlight = true;
    const presentationRevision = this.snapshot?.presentationRevision;
    const dialogWasOpen = this.context.hasOwnedDialog;
    const hitRegions = [this.options.canvas, ...this.panel.querySelectorAll<HTMLElement>("[data-pet-hit-region]")]
      .filter(element => !element.hidden)
      .map(element => {
        const { x, y, width, height } = element.getBoundingClientRect();
        return { x, y, width, height };
      });
    void invoke<WindowFramePayload>("get_pet_window_frame", { hitRegions: this.dragging ? null : hitRegions })
      .then(frame => {
        if (this.snapshot?.presentationRevision !== presentationRevision || !this.isOpen || this.screenshotActive) return;
        if (frame.windowFocused) this.nativeFocused = true;
        if (this.nativeFocused && frame.otherApplicationActive && !this.dragging && !dialogWasOpen && !this.context.hasOwnedDialog) {
          void this.switchTo("closed");
        }
      })
      .catch(() => {})
      .finally(() => { this.cursorSampleInFlight = false; });
  }

  private accept(snapshot: ConversationSnapshot): void {
    const current = this.snapshot;
    if (current && snapshot.revision <= current.revision) return;
    if (this.handoffEpoch !== snapshot.presentationRevision) this.handoffEpoch = null;
    this.snapshot = snapshot;
    this.requests.update(snapshot, this.environment?.visible === true);
    const attachmentKey = JSON.stringify(snapshot.attachments);
    if (attachmentKey !== this.attachmentKey) {
      this.attachmentKey = attachmentKey;
      this.editor.setAttachments(snapshot.attachments, new Set());
    }
    this.draft.accept(snapshot);
    if (snapshot.presentation === "pet" && this.environment?.visible) {
      if (!this.isOpen && this.handoffEpoch === null) {
        this.opening = this.open();
        void this.opening.catch(error => {
          this.report(String(error));
          void this.switchTo("closed");
        });
      }
      this.render();
      if (!this.initialSnapshotLoaded) void this.refresh();
    } else if (this.isOpen) {
      void this.hide().catch(error => this.report(String(error)));
    }
  }

  private async refresh(): Promise<void> {
    if (this.initialSnapshotLoaded) return;
    this.initialSnapshotLoaded = true;
    try {
      this.accept(await invoke<ConversationSnapshot>("assistant_snapshot"));
      this.render();
    } catch (error) {
      this.report(String(error));
    }
  }

  private async switchTo(presentation: ConversationPresentation, target?: ConversationTarget): Promise<void> {
    if (this.switching || this.screenshotActive || (presentation === "pet" && this.environment?.visible !== true)) return;
    this.switching = true;
    this.localFeedback = "";
    try {
      await invoke("assistant_set_presentation", {
        presentation, target, presentationRevision: this.snapshot?.presentationRevision,
      });
      await this.opening;
    } catch (error) {
      this.report(String(error));
    } finally {
      this.switching = false;
    }
  }

  private async open(): Promise<void> {
    this.nativeFocused = false;
    this.focusPending = true;
    const visibility = this.options.onVisibilityChanged(true);
    this.panel.hidden = false;
    this.context.open();
    this.render();
    await visibility;
    this.nativeReady = true;
    await this.project();
  }

  private async hide(): Promise<void> {
    this.panel.hidden = true;
    this.context.close();
    this.clearCountdownHint();
    this.nativeReady = false;
    this.focusPending = false;
    this.projectionPending = false;
    this.projectionKey = "";
    await this.projection;
    const environment = this.environment;
    if (environment) {
      const { petPosition, petDimensions, alwaysOnTop, visible } = environment;
      await invoke("set_pet_temporary_presentation", {
        ...petPosition, ...petDimensions, alwaysOnTop, visible, ignoreCursorEvents: false, focusable: false,
      });
      this.options.canvas.style.left = "0px";
      this.options.canvas.style.top = "0px";
    }
    await this.options.onVisibilityChanged(false);
  }

  private async handoff(request: PresentationHandoff): Promise<void> {
    if (this.handoffEpoch !== null || this.snapshot?.presentation !== "pet" ||
      this.snapshot.presentationRevision !== request.presentationRevision) return;
    this.handoffEpoch = request.presentationRevision;
    let ready = false;
    try {
      await this.draft.release(request.presentationRevision);
      if (this.isOpen) await this.hide();
      ready = true;
    } catch (error) {
      this.report(String(error));
    } finally {
      try {
        await completePresentationHandoff(request, ready);
      } catch (error) {
        this.report(String(error));
      }
    }
  }

  private project(): Promise<void> {
    if (!this.isOpen || !this.nativeReady || !this.environment?.visible) return Promise.resolve();
    this.projectionPending = true;
    if (!this.projection) {
      this.projection = Promise.resolve().then(() => this.flushProjection()).finally(() => {
        this.projection = null;
        if (this.projectionPending) return this.project();
      });
    }
    return this.projection;
  }

  private async flushProjection(): Promise<void> {
    while (this.projectionPending && this.isOpen && this.environment?.visible) {
      this.projectionPending = false;
      const environment = this.environment;
      const { area, scale } = conversationWorkspace(environment);
      if (!this.dragging) {
        const petCenterY = environment.petPosition.y + environment.petWindowDimensions.height / 2;
        this.panel.dataset.popovers = petCenterY - area.y > area.height / 2 ? "above" : "below";
      }
      const unlockedWidth = Math.max(1, Math.min(panelWidth, area.width / scale - 16));
      const width = this.dragging ? this.panel.offsetWidth || unlockedWidth : unlockedWidth;
      this.panel.style.width = `${width}px`;
      this.panel.style.setProperty("--pet-conversation-available-height", `${Math.max(1, Math.floor(area.height / scale - 16))}px`);
      const measure = (measuredWidth: number) => {
        this.expandDraft.hidden = true;
        this.expandDraft.hidden = this.input.scrollHeight <= this.input.clientHeight;
        this.reply.measureOverflow();
        const scrollable = this.panel.scrollHeight > this.panel.clientHeight;
        this.panel.classList.toggle("pet-conversation-scrollable", scrollable);
        return { width: measuredWidth, height: this.panel.offsetHeight || 42 };
      };
      const composerCenter = () => this.composerBar.offsetTop + (this.composerBar.offsetHeight || 42) / 2;
      let layout = conversationLayout(environment, measure(width), composerCenter(), this.dragging ? this.placement : undefined);
      if (layout.panelWidth !== width) {
        this.panel.style.width = `${layout.panelWidth}px`;
        layout = conversationLayout(environment, measure(layout.panelWidth), composerCenter());
      }
      const focus = this.focusPending && !this.screenshotActive;
      this.focusPending = false;
      this.placement = layout.placement;
      const projection = {
        ...layout.origin,
        width: Math.ceil(layout.width),
        height: Math.ceil(layout.height),
        anchor: environment.petPosition,
        alwaysOnTop: environment.alwaysOnTop,
        visible: true,
        focusable: true,
        focus,
      };
      const key = JSON.stringify(projection);
      if (key !== this.projectionKey || focus) {
        await invoke("set_pet_temporary_presentation", projection);
        this.projectionKey = JSON.stringify({ ...projection, focus: false });
      }
      if (!this.isOpen) continue;
      this.positionElement(this.panel, layout.panelOffset);
      this.positionElement(this.options.canvas, layout.petOffset);
      this.panel.dataset.placement = layout.placement;
      if (focus && !this.screenshotActive) this.editor.focus();
    }
  }

  private positionElement(element: HTMLElement, point: Point): void {
    element.style.left = `${point.x}px`;
    element.style.top = `${point.y}px`;
  }

  private onDraftChanged(previous: readonly DraftPart[]): void {
    if (this.localFeedback.includes("上下文容量")) this.localFeedback = "";
    this.draft.changed();
    this.context.draftChanged(previous);
    if (this.isOpen) this.render();
  }

  private async submit(): Promise<void> {
    if (!this.isOpen || this.handoffEpoch !== null || this.sending || this.editor.isComposing || this.send.disabled ||
      this.snapshot?.replyRunning) return;
    this.sending = true;
    this.localFeedback = "";
    this.render();
    try {
      const draft = await this.draft.flush();
      const usage = await invoke<{ blocked: boolean } | null>("assistant_send", { ...draft });
      if (usage?.blocked) this.report("消息超过当前对话的上下文容量。请缩短草稿，或在完整对话中继续。");
    } catch (error) {
      this.report(String(error));
    } finally {
      this.sending = false;
      this.render();
    }
  }

  private async stop(): Promise<void> {
    if (this.stopping) return;
    this.stopping = true;
    this.render();
    try {
      await invoke("assistant_stop_reply");
    } catch (error) {
      this.report(String(error));
    } finally {
      this.stopping = false;
      this.render();
    }
  }

  private report(message: string): void {
    this.localFeedback = message;
    this.render();
  }

  private render(): void {
    const snapshot = this.snapshot;
    if (!snapshot) return;
    const latest = snapshot.messages[snapshot.messages.length - 1];
    const reply = latest?.role === "assistant" ? latest : null;
    this.reply.update(reply, snapshot.replyRunning, this.requests.hasPending);
    const running = snapshot.replyRunning;
    const label = running ? "停止回复" : "发送";
    if (this.send.getAttribute("aria-label") !== label) {
      this.send.setAttribute("aria-label", label);
      this.send.dataset.tooltip = label;
      this.send.replaceChildren(createLucideElement(running ? Square : ArrowUp, { width: 19, height: 19 }));
    }
    this.context.renderCollection(this.sending);
    const validation = this.context.validateDraft(snapshot, this.sending);
    this.send.disabled = running ? this.stopping : !snapshot.keyConfigured || snapshot.compacting ||
      snapshot.submitting || this.sending || this.context.attachmentBusy || this.context.collectionBusy
      || validation.blocked || !validation.parts.length;
    this.feedback.replaceChildren();
    const error = this.localFeedback || snapshot.error || validation.message;
    if (error) {
      this.feedback.append(document.createTextNode(error));
      if (this.localFeedback.includes("上下文容量") || validation.blocked) {
        const full = document.createElement("button");
        full.type = "button";
        full.textContent = "打开完整对话";
        full.addEventListener("click", () => void this.switchTo("full", { kind: "editor" }));
        this.feedback.append(full);
      }
    }
    if (!error && this.context.addingAttachments) this.feedback.append("正在添加附件…");
    if (!snapshot.keyConfigured && this.initialSnapshotLoaded) {
      this.feedback.append(document.createTextNode("配置模型服务后即可开始对话。"));
      const settings = document.createElement("button");
      settings.type = "button";
      settings.textContent = "打开设置";
      settings.addEventListener("click", () => void invoke("assistant_open_settings").catch(error => this.report(String(error))));
      this.feedback.append(settings);
    }
    this.feedback.hidden = !this.feedback.childNodes.length;
    void this.project();
  }
}
