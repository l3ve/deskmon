import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ArrowUp, createElement as createLucideElement, Maximize2, Square } from "lucide";
import { ApprovalView, type ApprovalResponse } from "../../assistant/approval";
import { DraftComposer } from "../../assistant/composer";
import {
  completePresentationHandoff, CONVERSATION_STATE_EVENT, ConversationDraft,
  PRESENTATION_HANDOFF_EVENT, PRESENTATION_RESUME_EVENT,
  type ConversationSnapshot, type ConversationTarget,
  type ConversationPresentation, type PresentationHandoff,
} from "../../assistant/conversation";
import type { DraftPart } from "../../assistant/draft";
import type { Dimensions, Point } from "../../geometry";
import { clampPointToRect } from "../geometry";
import { normalizeReminder, type ReminderPayload } from "../reminderPresentation/session";
import { PetConversationContext } from "./context";
import {
  conversationLayout, conversationWorkspace, type ConversationMonitor,
} from "./layout";
import { CompactReply } from "./reply";
import { createPendingRequestView } from "./requests";

interface ConversationEnvironment {
  petDimensions: Dimensions;
  alwaysOnTop: boolean;
  visible: boolean;
  legacyAnchor?: Point;
}

interface ConversationDesktopFrame {
  position: Point;
  cursor: Point;
  monitors?: ConversationMonitor[];
  windowFocused: boolean;
  otherApplicationActive: boolean;
  leftButtonDown: boolean;
}

interface TrackedPetPosition {
  position: Point;
  scaleFactor: number;
}

interface PetWindowReset {
  position: Point;
  monitors: ConversationMonitor[];
  visible: boolean;
}

interface PetConversationOptions {
  root: HTMLElement;
  canvas: HTMLCanvasElement;
  onCountdownWaiting?(payload: ReminderPayload): void;
  onCountdownPresented?(id: number): void;
  onVisibilityChanged(open: boolean, tracked?: TrackedPetPosition): void | Promise<void>;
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
  private readonly approval = new ApprovalView(response => void this.resolveApproval(response), true);
  private readonly composerBar = document.createElement("div");
  private readonly expandDraft = document.createElement("button");
  private readonly send = document.createElement("button");
  private readonly feedback = document.createElement("div");
  private readonly countdownHint = document.createElement("div");
  private readonly countdownTitle = document.createElement("strong");
  private readonly countdownText = document.createElement("span");
  private readonly countdownHints: ReminderPayload[] = [];
  private readonly referencePopup = document.createElement("div");
  private readonly editor = new DraftComposer(
    previous => this.onDraftChanged(previous),
    () => void this.submit(),
    () => this.draft.selectionChanged(),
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
  private pendingHandoff: PresentationHandoff | null = null;
  private sending = false;
  private stopping = false;
  private resolvingApproval = false;
  private screenshotActive = false;
  private dragging = false;
  private dragRequest = 0;
  private monitors: ConversationMonitor[] = [];
  private petPosition: Point | null = null;
  private settledPosition: Point | null = null;
  private anchorToPersist: Point | null = null;
  private anchorVersion = 0;
  private layout: ReturnType<typeof conversationLayout> | undefined;
  private focusPending: "editor" | number | null = null;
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
    this.requests = createPendingRequestView(options.root, options.canvas, target => {
      void this.switchTo(target.kind === "approval" ? "pet" : "full", target);
    });
    this.approval.root.classList.add("pet-conversation-approval");
    this.approval.root.dataset.petHitRegion = "";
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
    this.composerBar.append(this.editor.root, this.expandDraft);
    this.referencePopup.className = "pet-conversation-references pet-conversation-popover";
    this.referencePopup.dataset.petHitRegion = "";
    this.context = new PetConversationContext(this.composerBar, this.editor, {
      snapshot: () => this.snapshot,
      refreshSnapshot: async () => this.accept(await invoke<ConversationSnapshot>("assistant_snapshot", { loadKey: false })),
      isInteractive: () => this.isOpen && !this.screenshotActive && this.pendingHandoff === null,
      flushDraft: () => this.draft.flush(),
      focusConversation: () => {
        this.focusPending = "editor";
        void this.project().catch(error => this.report(String(error)));
      },
      feedback: message => this.report(message),
      changed: () => this.render(),
    });
    this.composerBar.append(this.send);
    this.feedback.className = "pet-conversation-feedback";
    this.feedback.dataset.petHitRegion = "";
    this.feedback.setAttribute("role", "status");
    this.countdownHint.className = "pet-conversation-countdown-hint";
    this.countdownHint.setAttribute("role", "status");
    this.countdownHint.hidden = true;
    this.countdownHint.append(this.countdownTitle, this.countdownText);
    this.panel.append(this.reply.root, this.approval.root, this.composerBar, this.referencePopup, this.feedback, this.countdownHint);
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
  get facing(): "left" | "right" { return this.layout?.placement === "left" ? "left" : "right"; }

  async start(): Promise<void> {
    await Promise.all([
      this.context.start(),
      listen<ConversationSnapshot>(CONVERSATION_STATE_EVENT, ({ payload }) => this.accept(payload)),
      listen<PetWindowReset>("deskmon-pet-window-reset", ({ payload }) => this.resetAnchor(payload)),
      listen<PresentationHandoff>(PRESENTATION_HANDOFF_EVENT, ({ payload }) => void this.handoff(payload)),
      listen<number>(PRESENTATION_RESUME_EVENT, ({ payload }) => {
        if (this.snapshot?.presentation === "pet" && this.snapshot.presentationRevision === payload) {
          this.pendingHandoff = null;
          this.panel.inert = false;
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

  private resetAnchor({ position, monitors, visible }: PetWindowReset): void {
    if (!this.isOpen) return;
    this.anchorVersion += 1;
    this.dragRequest += 1;
    this.dragging = false;
    this.anchorToPersist = null;
    this.petPosition = position;
    this.settledPosition = position;
    this.monitors = monitors;
    this.layout = undefined;
    this.projectionKey = "";
    this.nativeReady = visible;
    if (visible) void this.project().catch(error => this.report(String(error)));
  }

  setDragging(dragging: boolean): void {
    if (this.dragging === dragging) return;
    this.dragging = dragging;
    if (!dragging) {
      this.dragRequest += 1;
      this.petPosition = this.settledPosition;
      void this.project().catch(() => {});
    }
  }

  async moveDrag(offset: Point, released: boolean): Promise<void> {
    if (!this.dragging || !this.isOpen) return;
    const request = ++this.dragRequest;
    try {
      const frame = await invoke<ConversationDesktopFrame>("get_pet_conversation_frame", { includeMonitors: released });
      if (request !== this.dragRequest || !this.isOpen || !this.environment) return;
      const position = { x: frame.cursor.x - offset.x, y: frame.cursor.y - offset.y };
      if (released) {
        this.dragging = false;
        this.monitors = frame.monitors ?? this.monitors;
        const dimensions = this.environment.petDimensions;
        const area = conversationWorkspace({ ...position, ...dimensions }, this.monitors);
        this.settledPosition = clampPointToRect(position, area, dimensions);
        this.anchorToPersist = this.settledPosition;
        this.petPosition = this.settledPosition;
      } else {
        this.petPosition = position;
      }
      await this.project();
    } catch {
      if (released && request === this.dragRequest) this.setDragging(false);
    }
  }

  setScreenshotActive(active: boolean): void {
    this.screenshotActive = active;
    if (active) this.nativeFocused = false;
  }

  showCountdownFinished(payload: ReminderPayload): void {
    if (!this.isOpen) return;
    const reminder = normalizeReminder(payload);
    if (!reminder) return;
    if (reminder.countdownId !== undefined &&
        this.countdownHints.some(item => item.countdownId === reminder.countdownId)) return;
    this.countdownHints.push(reminder);
    if (this.countdownHints.length === 1) this.renderCountdownHint();
  }

  private renderCountdownHint(): void {
    const reminder = this.countdownHints[0];
    this.countdownHint.hidden = !reminder;
    this.countdownTitle.textContent = reminder?.title ?? "";
    this.countdownText.textContent = reminder?.text ?? "";
    if (reminder) {
      if (reminder.countdownId !== undefined) this.options.onCountdownPresented?.(reminder.countdownId);
      this.countdownHintTimer = window.setTimeout(() => {
        this.countdownHints.shift();
        this.renderCountdownHint();
      }, 3200);
    }
  }

  private closeCountdownHints(): void {
    window.clearTimeout(this.countdownHintTimer);
    const [, ...waiting] = this.countdownHints.splice(0);
    this.renderCountdownHint();
    for (const reminder of waiting) this.options.onCountdownWaiting?.(reminder);
  }

  sampleCursor(time: number): void {
    if (this.screenshotActive || this.dragging || !this.isOpen || !this.nativeReady || this.projection || this.cursorSampleInFlight ||
      time - this.lastCursorSample < nativeSampleInterval) return;
    this.lastCursorSample = time;
    this.cursorSampleInFlight = true;
    const presentationRevision = this.snapshot?.presentationRevision;
    const focusWasProtected = this.context.protectsAutoCollapse;
    const hitRegions = [this.options.canvas, ...this.panel.querySelectorAll<HTMLElement>("[data-pet-hit-region]")]
      .filter(element => !element.hidden)
      .map(element => {
        const { x, y, width, height } = element.getBoundingClientRect();
        return { x, y, width, height };
      });
    void invoke<ConversationDesktopFrame>("get_pet_conversation_frame", { hitRegions })
      .then(frame => {
        if (this.snapshot?.presentationRevision !== presentationRevision || !this.isOpen || this.screenshotActive) return;
        if (frame.windowFocused) this.nativeFocused = true;
        if (this.nativeFocused && frame.otherApplicationActive && !this.dragging && !frame.leftButtonDown
          && !focusWasProtected && !this.context.protectsAutoCollapse) {
          void this.switchTo("closed");
        }
      })
      .catch(() => {})
      .finally(() => { this.cursorSampleInFlight = false; });
  }

  private accept(snapshot: ConversationSnapshot): void {
    const current = this.snapshot;
    if (current && snapshot.revision <= current.revision) return;
    if (this.pendingHandoff?.presentationRevision !== snapshot.presentationRevision) {
      this.pendingHandoff = null;
      this.panel.inert = false;
    }
    this.snapshot = snapshot;
    this.requests.update(snapshot, this.environment?.visible === true);
    const attachmentKey = JSON.stringify(snapshot.attachments);
    if (attachmentKey !== this.attachmentKey) {
      this.attachmentKey = attachmentKey;
      this.editor.setAttachments(snapshot.attachments, new Set());
    }
    this.draft.accept(snapshot);
    if (snapshot.presentation === "pet" && this.environment?.visible) {
      if (snapshot.targetRevision !== current?.targetRevision && snapshot.target?.kind === "approval") {
        if (snapshot.target.id != null && snapshot.target.id === snapshot.approval?.id) {
          this.focusPending = snapshot.target.id;
        } else {
          this.localFeedback = "该请求已结束。";
        }
      }
      if (!this.isOpen && this.pendingHandoff === null) {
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
    if (this.switching || this.pendingHandoff || this.screenshotActive ||
      (presentation === "pet" && this.environment?.visible !== true)) return;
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
    this.focusPending ??= "editor";
    const visibility = this.options.onVisibilityChanged(true);
    this.panel.hidden = false;
    this.context.open();
    this.render();
    await visibility;
    if (!this.isOpen) return;
    const anchorVersion = this.anchorVersion;
    if (this.nativeReady) return this.project();
    const frame = await invoke<ConversationDesktopFrame>("get_pet_conversation_frame", {
      includeMonitors: true,
      legacyAnchor: this.environment?.legacyAnchor,
    });
    if (!this.isOpen || anchorVersion !== this.anchorVersion) return;
    this.monitors = frame.monitors ?? [];
    this.petPosition = frame.position;
    this.settledPosition = frame.position;
    this.nativeReady = true;
    await this.project();
  }

  private async hide(): Promise<void> {
    this.panel.hidden = true;
    this.context.close();
    this.closeCountdownHints();
    this.nativeReady = false;
    this.focusPending = null;
    this.dragging = false;
    this.dragRequest += 1;
    this.projectionPending = false;
    this.projectionKey = "";
    this.layout = undefined;
    await this.projection?.catch(() => {});
    const environment = this.environment;
    const position = this.settledPosition;
    this.petPosition = null;
    this.settledPosition = null;
    let tracked: TrackedPetPosition | undefined;
    if (environment && position) {
      const { petDimensions, alwaysOnTop, visible } = environment;
      tracked = await invoke<TrackedPetPosition>("set_pet_temporary_presentation", {
        ...position, ...petDimensions, alwaysOnTop, visible, logicalPosition: true,
        ignoreCursorEvents: false, focusable: false, anchor: position,
      }) ?? undefined;
      if (this.anchorToPersist) await invoke("persist_pet_position");
      this.options.canvas.style.left = "0px";
      this.options.canvas.style.top = "0px";
    }
    this.anchorToPersist = null;
    await this.options.onVisibilityChanged(false, tracked);
  }

  private async handoff(request: PresentationHandoff): Promise<void> {
    if (this.pendingHandoff || this.snapshot?.presentation !== "pet" ||
      this.snapshot.presentationRevision !== request.presentationRevision) return;
    this.pendingHandoff = request;
    this.panel.inert = true;
    let ready = false;
    try {
      await this.context.settleAttachments();
      if (this.pendingHandoff !== request) return;
      await this.draft.release(request.presentationRevision);
      if (this.pendingHandoff !== request) return;
      if (this.isOpen) await this.hide();
      ready = true;
    } catch (error) {
      if (this.pendingHandoff === request) this.report(String(error));
    } finally {
      if (this.pendingHandoff === request) {
        await completePresentationHandoff(request, ready).catch(error => this.report(String(error)));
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
    while (this.projectionPending && this.isOpen && this.nativeReady && this.environment?.visible && this.petPosition) {
      this.projectionPending = false;
      const anchorVersion = this.anchorVersion;
      const environment = this.environment;
      const pet = { ...this.petPosition, ...environment.petDimensions };
      const area = conversationWorkspace(pet, this.monitors);
      if (!this.dragging) {
        const petCenterY = pet.y + pet.height / 2;
        this.panel.dataset.popovers = petCenterY - area.y > area.height / 2 ? "above" : "below";
      }
      const unlockedWidth = Math.max(1, Math.min(panelWidth, area.width - 16));
      const previous = this.dragging ? this.layout : undefined;
      const width = previous?.panelWidth ?? unlockedWidth;
      this.panel.style.width = `${width}px`;
      this.panel.style.setProperty("--pet-conversation-available-height", `${Math.max(1, Math.floor(area.height - 16))}px`);
      const measure = (measuredWidth: number) => {
        this.expandDraft.hidden = true;
        this.expandDraft.hidden = this.input.scrollHeight <= this.input.clientHeight;
        this.reply.measureOverflow();
        const scrollable = this.panel.scrollHeight > this.panel.clientHeight;
        this.panel.classList.toggle("pet-conversation-scrollable", scrollable);
        return { width: measuredWidth, height: this.panel.offsetHeight || 42 };
      };
      const composerCenter = () => this.composerBar.offsetTop + (this.composerBar.offsetHeight || 42) / 2;
      let layout = conversationLayout(pet, area, measure(width), composerCenter(), previous);
      if (layout.panelWidth !== width) {
        this.panel.style.width = `${layout.panelWidth}px`;
        layout = conversationLayout(pet, area, measure(layout.panelWidth), composerCenter());
      }
      const focusTarget = this.screenshotActive ? null : this.focusPending;
      const focus = focusTarget !== null;
      this.focusPending = null;
      const projection = {
        ...layout.origin,
        width: Math.ceil(layout.width),
        height: Math.ceil(layout.height),
        alwaysOnTop: environment.alwaysOnTop,
        visible: true,
        focusable: true,
        logicalPosition: true,
        focus,
      };
      const anchor = this.anchorToPersist;
      const key = JSON.stringify(projection);
      if (key !== this.projectionKey || focus || anchor) {
        await invoke("set_pet_temporary_presentation", { ...projection, anchor });
        if (anchorVersion !== this.anchorVersion) continue;
        if (anchor) {
          await invoke("persist_pet_position");
          if (anchorVersion !== this.anchorVersion) continue;
          if (anchor === this.anchorToPersist) this.anchorToPersist = null;
        }
        this.projectionKey = JSON.stringify({ ...projection, focus: false });
      }
      if (!this.isOpen) continue;
      this.layout = layout;
      this.positionElement(this.panel, layout.panelOffset);
      this.positionElement(this.options.canvas, layout.petOffset);
      this.panel.dataset.placement = layout.placement;
      if (focus && !this.screenshotActive) {
        if (typeof focusTarget === "number" && this.snapshot?.approval?.id === focusTarget) {
          this.approval.root.focus({ preventScroll: true });
        } else {
          this.editor.focus();
        }
      }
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
    if (!this.isOpen || this.pendingHandoff || this.sending || this.editor.isComposing || this.send.disabled ||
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

  private async resolveApproval(response: ApprovalResponse): Promise<void> {
    const snapshot = this.snapshot;
    if (!this.isOpen || this.screenshotActive || this.switching || this.pendingHandoff ||
      this.resolvingApproval || this.stopping ||
      snapshot?.presentation !== "pet" || snapshot.approval?.id !== response.approvalId) return;
    this.resolvingApproval = true;
    if (this.approval.root.contains(document.activeElement)) this.approval.root.focus({ preventScroll: true });
    this.report("");
    const stillOpen = () => this.isOpen && this.snapshot?.presentation === "pet"
      && this.snapshot.presentationRevision === snapshot.presentationRevision
      && this.snapshot.scopeId === snapshot.scopeId;
    try {
      await invoke("assistant_resolve_approval", { ...response, presentationRevision: snapshot.presentationRevision });
      if (stillOpen() && this.snapshot?.approval?.id === response.approvalId) {
        this.accept(await invoke<ConversationSnapshot>("assistant_snapshot", { loadKey: false }));
      }
    } catch (error) {
      if (stillOpen()) this.report(String(error));
    } finally {
      this.resolvingApproval = false;
      this.render();
    }
  }

  private async stop(): Promise<void> {
    if (this.pendingHandoff || this.stopping) return;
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
    const approval = snapshot.presentation === "pet" ? snapshot.approval ?? null : null;
    const approvalHadFocus = this.approval.root.contains(document.activeElement);
    this.approval.update(approval, snapshot.providerName ?? "模型服务");
    this.approval.setDisabled(this.resolvingApproval || this.stopping);
    if (approvalHadFocus && !approval && this.isOpen && snapshot.presentation === "pet") this.editor.focus();
    this.reply.update(reply, snapshot.replyRunning && !approval, !this.requests.row.hidden);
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
