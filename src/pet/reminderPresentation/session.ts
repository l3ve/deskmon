import { invoke } from "@tauri-apps/api/core";
import type { Dimensions, Point, Rect } from "../../geometry";
import type { MonitorPayload } from "../types";
import {
  createReminderDialog,
  type ReminderDialogController,
  type ReminderDialogHandlers,
} from "./dialog";
import { createReminderLayout, type ReminderLayout } from "./layout";
import {
  advanceReminder,
  clearReminders,
  completeReminderReveal,
  createReminderState,
  enqueueReminder,
  pauseReminders,
  reminderLayerCount,
  reminderRevealComplete,
  remindersExpired,
  resumeReminders,
  startReminders,
  type PetNotificationTone,
  type ReminderPayload,
  type ReminderState,
} from "./state";

export type ReminderPauseReason = "hover" | "drag" | "screenshot" | "conversation";

export interface ReminderPresentationEnvironment {
  petPosition: Point;
  petDimensions: Dimensions;
  petWindowDimensions: Dimensions;
  monitors: MonitorPayload[];
  fallbackArea: Rect;
  alwaysOnTop: boolean;
  visible: boolean;
}

export interface ReminderPresentationStatus {
  active: boolean;
  tone: PetNotificationTone | null;
}

export interface ReminderPresentationSession {
  anchorChanged(environment: ReminderPresentationEnvironment): void;
  dispose(): void;
  pause(reason: ReminderPauseReason): void;
  receive(payload: ReminderPayload): void;
  resume(reason: ReminderPauseReason): void;
  suspendForConversation(): Promise<ReminderPayload[]>;
}

interface WindowProjection {
  x: number;
  y: number;
  width: number;
  height: number;
  alwaysOnTop: boolean;
  visible: boolean;
  ignoreCursorEvents: boolean;
}

interface FrameScheduler {
  cancel(frameId: number): void;
  now(): number;
  request(callback: FrameRequestCallback): number;
}

interface ReminderPresentationAdapters {
  createDialog?(handlers: ReminderDialogHandlers): ReminderDialogController;
  projectWindow?(projection: WindowProjection): Promise<void>;
  scheduler?: FrameScheduler;
}

interface CreateReminderPresentationSessionOptions {
  canvas: HTMLCanvasElement;
  onStatusChanged(status: ReminderPresentationStatus): void;
  onCountdownPresented?(id: number): void;
  root: HTMLElement;
}

const browserScheduler: FrameScheduler = {
  cancel: (frameId) => cancelAnimationFrame(frameId),
  now: () => performance.now(),
  request: (callback) => requestAnimationFrame(callback),
};

export function createReminderPresentationSession(
  options: CreateReminderPresentationSessionOptions,
  adapters: ReminderPresentationAdapters = {},
): ReminderPresentationSession {
  const scheduler = adapters.scheduler ?? browserScheduler;
  const projectWindow =
    adapters.projectWindow ??
    ((projection: WindowProjection) =>
      invoke<void>("set_pet_temporary_presentation", { ...projection }));

  let disposed = false;
  let environment: ReminderPresentationEnvironment | null = null;
  let frameId: number | null = null;
  let layout: ReminderLayout | null = null;
  let pendingProjection: WindowProjection | null = null;
  let projectionInFlight: Promise<void> | null = null;
  let suspendedForConversation = false;
  let state: ReminderState = createReminderState();
  let lastPresentedCountdown: number | undefined;
  let status: ReminderPresentationStatus = { active: false, tone: null };
  const pauseReasons = new Set<ReminderPauseReason>();

  const dialogHandlers: ReminderDialogHandlers = {
    onActivate: () => activateCurrent(),
    onHoverChanged: (hovered) => {
      if (hovered) {
        pause("hover");
      } else {
        resume("hover");
      }
    },
  };
  const dialog =
    adapters.createDialog?.(dialogHandlers) ??
    createReminderDialog(options.root, options.canvas, dialogHandlers);

  function emitStatus(): void {
    const next: ReminderPresentationStatus = {
      active: state.presenting,
      tone: state.items[0]?.tone ?? null,
    };
    if (next.active === status.active && next.tone === status.tone) {
      return;
    }
    status = next;
    options.onStatusChanged(next);
  }

  function queueProjection(projection: WindowProjection): void {
    if (pauseReasons.has("conversation")) return;
    pendingProjection = projection;
    if (!projectionInFlight) {
      projectionInFlight = flushProjection().finally(() => {
        projectionInFlight = null;
        if (pendingProjection) queueProjection(pendingProjection);
      });
    }
  }

  async function flushProjection(): Promise<void> {
    while (pendingProjection) {
      const projection = pendingProjection;
      pendingProjection = null;
      try {
        await projectWindow(projection);
      } catch {
        // A transient native resize must not stall the reminder queue.
      }
    }
  }

  function restorePetWindow(): void {
    if (!environment) {
      return;
    }
    queueProjection({
      x: environment.petPosition.x,
      y: environment.petPosition.y,
      width: environment.petDimensions.width,
      height: environment.petDimensions.height,
      alwaysOnTop: environment.alwaysOnTop,
      visible: environment.visible,
      ignoreCursorEvents: false,
    });
  }

  function cancelFrame(): void {
    if (frameId === null) {
      return;
    }
    scheduler.cancel(frameId);
    frameId = null;
  }

  function scheduleFrame(): void {
    if (
      disposed ||
      frameId !== null ||
      !state.presenting ||
      hasHardPauseReason()
    ) {
      return;
    }
    frameId = scheduler.request(onFrame);
  }

  function onFrame(time: number): void {
    frameId = null;
    if (disposed || !state.presenting) {
      return;
    }
    reconcileHover();
    if (hasHardPauseReason()) {
      return;
    }
    const current = state.items[0];
    const revealTime = state.pausedAt ?? time;
    if (
      current &&
      pauseReasons.has("hover") &&
      reminderRevealComplete(current, revealTime)
    ) {
      render(time);
      if (state.pausedAt === null) {
        state = pauseReminders(state, time);
      }
      scheduleFrame();
      return;
    }
    if (remindersExpired(state, time)) {
      state = advanceReminder(state, time);
      if (!state.presenting) {
        finishPresentation();
        return;
      }
      syncPresentation();
    } else {
      render(time);
    }
    scheduleFrame();
  }

  function hasHardPauseReason(): boolean {
    return pauseReasons.has("drag") || pauseReasons.has("screenshot") || pauseReasons.has("conversation");
  }

  function reconcileHover(): void {
    const hovered = dialog.isHovered();
    if (hovered && !pauseReasons.has("hover")) {
      pause("hover");
    } else if (!hovered && pauseReasons.has("hover")) {
      resume("hover");
    }
  }

  function render(time: number): void {
    if (pauseReasons.has("conversation")) return;
    const current = state.items[0];
    const revealTime = state.pausedAt ?? time;
    dialog.render(current ?? null, reminderLayerCount(state), revealTime);
    if (current?.countdownId !== undefined && current.countdownId !== lastPresentedCountdown &&
        reminderRevealComplete(current, revealTime)) {
      lastPresentedCountdown = current.countdownId;
      options.onCountdownPresented?.(current.countdownId);
    }
  }

  function syncPresentation(): void {
    if (!environment || !state.presenting || pauseReasons.has("conversation")) {
      return;
    }
    const current = state.items[0];
    if (!current) {
      return;
    }
    const layerCount = reminderLayerCount(state);
    const notificationHeight = dialog.measureHeight(current, layerCount);
    suspendedForConversation = false;
    layout = createReminderLayout({
      petPosition: environment.petPosition,
      petDimensions: environment.petDimensions,
      petWindowDimensions: environment.petWindowDimensions,
      monitors: environment.monitors,
      fallbackArea: environment.fallbackArea,
      notificationHeight,
      lockedPlacement: pauseReasons.has("drag")
        ? layout?.notificationPlacement
        : undefined,
    });
    dialog.applyLayout(layout);
    render(scheduler.now());
    queueProjection({
      x: layout.windowPosition.x,
      y: layout.windowPosition.y,
      width: layout.windowLogicalDimensions.width,
      height: layout.windowLogicalDimensions.height,
      alwaysOnTop: true,
      visible: true,
      ignoreCursorEvents: false,
    });
    emitStatus();
    scheduleFrame();
  }

  function startIfReady(): void {
    if (
      disposed ||
      state.presenting ||
      state.items.length === 0 ||
      hasHardPauseReason() ||
      environment?.visible !== true
    ) {
      return;
    }
    state = startReminders(state, scheduler.now());
    syncPresentation();
  }

  function finishPresentation(): void {
    cancelFrame();
    pauseReasons.delete("hover");
    if (!pauseReasons.has("conversation")) dialog.clear();
    layout = null;
    suspendedForConversation = false;
    emitStatus();
    restorePetWindow();
  }

  function clearPresentation(): void {
    state = clearReminders(state);
    finishPresentation();
  }

  function pause(reason: ReminderPauseReason): void {
    if (disposed || pauseReasons.has(reason)) {
      return;
    }
    pauseReasons.add(reason);
    if (!state.presenting) {
      return;
    }
    const now = scheduler.now();
    const current = state.items[0];
    const shouldPauseNow =
      reason !== "hover" ||
      (current !== undefined && reminderRevealComplete(current, state.pausedAt ?? now));
    if (shouldPauseNow && state.pausedAt === null) {
      state = pauseReminders(state, now);
    }
    render(now);
    if (reason === "hover") {
      scheduleFrame();
    } else {
      cancelFrame();
    }
  }

  function resume(reason: ReminderPauseReason): void {
    if (disposed || !pauseReasons.delete(reason)) {
      return;
    }
    if (state.presenting) {
      if (hasHardPauseReason()) {
        return;
      }
      const now = scheduler.now();
      const current = state.items[0];
      const keepPausedForHover =
        pauseReasons.has("hover") &&
        current !== undefined &&
        reminderRevealComplete(current, state.pausedAt ?? now);
      if (state.pausedAt !== null && !keepPausedForHover) {
        state = resumeReminders(state, now);
      }
      if (reason === "drag" || suspendedForConversation) {
        syncPresentation();
      } else {
        render(now);
        scheduleFrame();
      }
      return;
    }
    startIfReady();
  }

  function activateCurrent(): void {
    const current = state.items[0];
    if (disposed || !state.presenting || !current) {
      return;
    }
    const now = scheduler.now();
    const revealTime = state.pausedAt ?? now;
    if (!reminderRevealComplete(current, revealTime)) {
      state = completeReminderReveal(state);
      render(now);
      return;
    }
    state = advanceReminder(state, now);
    if (!state.presenting) {
      finishPresentation();
      return;
    }
    if (hasHardPauseReason()) {
      state = pauseReminders(state, now);
    }
    syncPresentation();
  }

  return {
    anchorChanged(nextEnvironment): void {
      if (disposed) {
        return;
      }
      environment = nextEnvironment;
      if (!nextEnvironment.visible) {
        pauseReasons.delete("hover");
        pauseReasons.delete("drag");
        clearPresentation();
        return;
      }
      if (state.presenting) {
        syncPresentation();
      } else {
        startIfReady();
      }
    },
    dispose(): void {
      if (disposed) {
        return;
      }
      clearPresentation();
      pauseReasons.clear();
      disposed = true;
      dialog.destroy();
    },
    pause,
    async suspendForConversation(): Promise<ReminderPayload[]> {
      pause("conversation");
      suspendedForConversation = true;
      pauseReasons.delete("hover");
      dialog.clear();
      pendingProjection = null;
      const canMove = (item: ReminderPayload) =>
        item.countdownId !== undefined && item.countdownId !== lastPresentedCountdown;
      const waiting = state.items.filter(canMove);
      if (waiting.length > 0) {
        const items = state.items.filter(item => !canMove(item));
        if (state.items[0] !== items[0]) {
          state = { ...state, presenting: false, expiresAt: null, pausedAt: null };
        }
        state = { ...state, items };
        emitStatus();
      }
      await projectionInFlight;
      return waiting;
    },
    receive(payload): void {
      if (disposed || environment?.visible !== true) {
        return;
      }
      const result = enqueueReminder(state, payload, scheduler.now());
      state = result.state;
      if (!result.accepted) {
        return;
      }
      if (state.presenting) {
        syncPresentation();
      } else {
        startIfReady();
      }
    },
    resume,
  };
}

export type { PetNotificationTone, ReminderPayload };
export { normalizeReminder } from "./state";
