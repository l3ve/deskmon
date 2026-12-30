import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  ArrowUpRight,
  createElement as createLucideElement,
  MessageSquarePlus,
  MousePointer2,
  Save,
  ScanText,
  Square,
  Type,
  Undo2,
  X,
} from "lucide";
import {
  annotationBounds,
  findAnnotation,
  moveAnnotation,
  renderAnnotations,
  type ScreenshotAnnotation,
  type ScreenshotDraft,
  type ScreenshotTool,
} from "./annotations";
import {
  clamp,
  clampPoint,
  isValidSelection,
  placeToolbar,
  rectFromPoints,
  type ScreenshotPoint,
  type ScreenshotRect,
} from "./geometry";
import {
  screenshotShadeState,
  type ScreenshotVisualMode,
} from "./visualState";

interface ScreenshotCapturePayload {
  captureId: string;
  dataUrl: string;
  pixelWidth: number;
  pixelHeight: number;
  providerName: string;
}

interface ScreenshotEditingPayload {
  ownerLabel: string;
}

interface ScreenshotSaveError {
  message: string;
  directoryUnavailable: boolean;
}

interface FeedbackState extends ScreenshotSaveError {
  repaired: boolean;
  missingKey?: boolean;
}

interface TextDraft {
  position: ScreenshotPoint;
}

type AnnotationEdit =
  | { kind: "create"; index: number }
  | { kind: "move" | "delete"; index: number; previous: ScreenshotAnnotation };

interface AnnotationMove {
  index: number;
  pointerId: number;
  start: ScreenshotPoint;
  bounds: ScreenshotRect;
  original: ScreenshotAnnotation;
  preview: ScreenshotAnnotation;
}

type LucideIcon = Parameters<typeof createLucideElement>[0];

const createDiv = (className: string) => {
  const element = document.createElement("div");
  element.className = className;
  return element;
};

const createIconButton = (
  label: string,
  icon: LucideIcon,
  className = "screenshot-icon-button",
) => {
  const button = document.createElement("button");
  button.type = "button";
  button.className = className;
  button.title = label;
  button.setAttribute("aria-label", label);
  const iconElement = createLucideElement(icon);
  iconElement.setAttribute("aria-hidden", "true");
  button.append(iconElement);
  return button;
};

const nextPaint = () =>
  new Promise<void>((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  });

const normalizeSaveError = (error: unknown): ScreenshotSaveError => {
  if (typeof error === "object" && error !== null) {
    const candidate = error as Partial<ScreenshotSaveError>;
    if (typeof candidate.message === "string") {
      return {
        message: candidate.message,
        directoryUnavailable: Boolean(candidate.directoryUnavailable),
      };
    }
  }
  if (typeof error === "string") {
    try {
      return normalizeSaveError(JSON.parse(error));
    } catch {
      return { message: error, directoryUnavailable: false };
    }
  }
  return { message: "截图保存失败，请重试", directoryUnavailable: false };
};

const canvasPngBase64 = (canvas: HTMLCanvasElement) =>
  new Promise<string>((resolve, reject) => {
    canvas.toBlob((blob) => {
      if (!blob) {
        reject(new Error("无法生成 PNG"));
        return;
      }
      const reader = new FileReader();
      reader.onerror = () => reject(new Error("无法读取 PNG"));
      reader.onload = () => {
        const result = String(reader.result ?? "");
        const separator = result.indexOf(",");
        if (separator < 0) {
          reject(new Error("PNG 数据格式错误"));
          return;
        }
        resolve(result.slice(separator + 1));
      };
      reader.readAsDataURL(blob);
    }, "image/png");
  });

export const mountScreenshot = (root: HTMLElement) => {
  document.body.classList.add("screenshot-body");
  const windowLabel = getCurrentWindow().label;
  const overlay = createDiv("screenshot-overlay");
  overlay.setAttribute("aria-label", "区域截图");

  const fullMask = createDiv("screenshot-full-mask");
  const selectionFrame = createDiv("screenshot-selection-frame");
  selectionFrame.hidden = true;
  const sizeLabel = document.createElement("span");
  sizeLabel.className = "screenshot-size-label";
  selectionFrame.append(sizeLabel);

  const editingMask = createDiv("screenshot-editing-mask");
  editingMask.hidden = true;

  const editor = createDiv("screenshot-editor");
  editor.hidden = true;
  const image = document.createElement("img");
  image.className = "screenshot-frozen-image";
  image.alt = "";
  image.draggable = false;
  const annotationCanvas = document.createElement("canvas");
  annotationCanvas.className = "screenshot-annotation-canvas";
  const annotationSelection = createDiv("screenshot-annotation-selection");
  annotationSelection.hidden = true;
  const deleteAnnotationButton = createIconButton(
    "删除标注", X, "screenshot-annotation-delete",
  );
  deleteAnnotationButton.hidden = true;
  const textArea = document.createElement("textarea");
  textArea.className = "screenshot-text-input";
  textArea.maxLength = 200;
  textArea.setAttribute("aria-label", "截图文字标注");
  textArea.hidden = true;
  editor.append(image, annotationCanvas, annotationSelection, textArea);

  const toolbarStack = createDiv("screenshot-toolbar-stack");
  toolbarStack.hidden = true;
  const toolbar = createDiv("screenshot-toolbar");
  toolbar.setAttribute("role", "toolbar");
  toolbar.setAttribute("aria-label", "截图标注工具");

  const selectButton = createIconButton("选择", MousePointer2);
  const rectangleButton = createIconButton("矩形", Square);
  const arrowButton = createIconButton("箭头", ArrowUpRight);
  const textButton = createIconButton("文字", Type);
  const toolDivider = createDiv("screenshot-toolbar-divider");
  const undoButton = createIconButton("撤销", Undo2);
  const commandDivider = createDiv("screenshot-toolbar-divider");
  const extractButton = createIconButton(
    "AI 文字提取",
    ScanText,
    "screenshot-action-button",
  );
  const extractLabel = document.createElement("span");
  extractButton.append(extractLabel);
  const addButton = createIconButton("添加到对话", MessageSquarePlus, "screenshot-action-button");
  const addLabel = document.createElement("span");
  addButton.append(addLabel);
  const discardButton = createIconButton(
    "丢弃截图",
    X,
    "screenshot-icon-button screenshot-discard-button",
  );
  const saveButton = createIconButton(
    "保存截图",
    Save,
    "screenshot-save-button",
  );
  const saveLabel = document.createElement("span");
  saveLabel.textContent = "保存";
  saveButton.append(saveLabel);
  toolbar.append(
    selectButton,
    rectangleButton,
    arrowButton,
    textButton,
    toolDivider,
    undoButton,
    commandDivider,
    extractButton,
    addButton,
    discardButton,
    saveButton,
  );

  const feedback = createDiv("screenshot-save-feedback");
  feedback.setAttribute("role", "status");
  feedback.hidden = true;
  const feedbackMessage = document.createElement("p");
  const feedbackActions = createDiv("screenshot-save-feedback-actions");
  const chooseDirectoryButton = document.createElement("button");
  chooseDirectoryButton.type = "button";
  chooseDirectoryButton.textContent = "重新选择目录";
  const restoreDesktopButton = document.createElement("button");
  restoreDesktopButton.type = "button";
  restoreDesktopButton.textContent = "恢复桌面";
  const configureKeyButton = document.createElement("button");
  configureKeyButton.type = "button";
  configureKeyButton.textContent = "配置 API Key";
  configureKeyButton.setAttribute("aria-label", "配置 API Key");
  const keyActions = createDiv("screenshot-save-feedback-actions");
  keyActions.hidden = true;
  configureKeyButton.hidden = true;
  keyActions.append(configureKeyButton);
  feedbackActions.append(chooseDirectoryButton, restoreDesktopButton);
  feedback.append(feedbackMessage, feedbackActions, keyActions);
  toolbarStack.append(toolbar, feedback);
  overlay.append(fullMask, selectionFrame, editingMask, editor, toolbarStack, deleteAnnotationButton);
  root.replaceChildren(overlay);

  const toolButtons = new Map<ScreenshotTool, HTMLButtonElement>([
    ["select", selectButton],
    ["rectangle", rectangleButton],
    ["arrow", arrowButton],
    ["text", textButton],
  ]);

  let mode: ScreenshotVisualMode = "selecting";
  let dragStart: ScreenshotPoint | null = null;
  let dragCurrent: ScreenshotPoint | null = null;
  let activePointerId: number | null = null;
  let claimPromise: Promise<boolean> | null = null;
  let selection: ScreenshotRect | null = null;
  let capture: ScreenshotCapturePayload | null = null;
  let activeTool: ScreenshotTool | null = null;
  const annotations: ScreenshotAnnotation[] = [];
  const annotationEdits: AnnotationEdit[] = [];
  let selectedAnnotation: number | null = null;
  let annotationMove: AnnotationMove | null = null;
  let draft: ScreenshotDraft | null = null;
  let drawingPointerId: number | null = null;
  let textDraft: TextDraft | null = null;
  let saving = false;
  let extracting = false;
  let addingToConversation = false;
  let repairingDirectory = false;
  let feedbackState: FeedbackState | null = null;

  const isBusy = () => saving || extracting || addingToConversation;

  const viewportSize = () => ({
    width: window.innerWidth,
    height: window.innerHeight,
  });

  const currentDragRect = () =>
    dragStart && dragCurrent ? rectFromPoints(dragStart, dragCurrent) : null;

  const positionRect = (element: HTMLElement, rect: ScreenshotRect) => {
    element.style.left = `${rect.x}px`;
    element.style.top = `${rect.y}px`;
    element.style.width = `${rect.width}px`;
    element.style.height = `${rect.height}px`;
  };

  const updateToolbarPosition = () => {
    if (!selection || toolbarStack.hidden) {
      return;
    }
    const bounds = toolbarStack.getBoundingClientRect();
    const placement = placeToolbar(
      selection,
      { width: bounds.width, height: bounds.height },
      viewportSize(),
    );
    toolbarStack.style.left = `${placement.x}px`;
    toolbarStack.style.top = `${placement.y}px`;
    toolbarStack.dataset.insideSelection = String(placement.insideSelection);
  };

  const redrawAnnotations = () => {
    if (!selection || !capture) {
      return;
    }
    const move = annotationMove;
    const visibleAnnotations = move
      ? annotations.map((annotation, index) => index === move.index ? move.preview : annotation)
      : annotations;
    renderAnnotations(
      annotationCanvas,
      selection.width,
      selection.height,
      visibleAnnotations,
      draft,
    );
  };

  const renderAnnotationSelection = () => {
    const annotation = annotationMove?.preview
      ?? (selectedAnnotation === null ? null : annotations[selectedAnnotation]);
    const context = annotationCanvas.getContext("2d");
    if (mode !== "editing" || !selection || !annotation || !context) {
      annotationSelection.hidden = true;
      deleteAnnotationButton.hidden = true;
      return;
    }

    const bounds = annotationBounds(context, annotation);
    positionRect(annotationSelection, bounds);
    annotationSelection.hidden = false;
    deleteAnnotationButton.hidden = false;
    deleteAnnotationButton.disabled = isBusy() || repairingDirectory || Boolean(annotationMove);
    const button = deleteAnnotationButton.getBoundingClientRect();
    const viewport = viewportSize();
    const left = clamp(selection.x + bounds.x + bounds.width - button.width / 2, 0, viewport.width - button.width);
    const bottomLimit = viewport.height - button.height;
    let top = clamp(selection.y + bounds.y - button.height / 2, 0, bottomLimit);
    const toolbar = toolbarStack.getBoundingClientRect();
    if (
      left < toolbar.right && left + button.width > toolbar.left
      && top < toolbar.bottom && top + button.height > toolbar.top
    ) {
      const above = toolbar.top - button.height;
      const below = toolbar.bottom;
      if (above >= 0 && (below > bottomLimit || top - above <= below - top)) {
        top = above;
      } else if (below <= bottomLimit) {
        top = below;
      }
    }
    deleteAnnotationButton.style.left = `${left}px`;
    deleteAnnotationButton.style.top = `${top}px`;
  };

  const updateEditorControlsPosition = () => {
    updateToolbarPosition();
    renderAnnotationSelection();
  };

  const render = () => {
    const busy = isBusy();
    const editingGesture = Boolean(draft || annotationMove);
    overlay.dataset.mode = mode;
    overlay.classList.toggle("is-busy", busy);
    const shadeState = screenshotShadeState(mode, Boolean(selection));
    fullMask.hidden = !shadeState.showFullMask;
    editingMask.hidden = !shadeState.showSelectionMask;
    if (selection && shadeState.showSelectionMask) {
      positionRect(editingMask, selection);
    }

    const dragRect = currentDragRect();
    selectionFrame.hidden = mode !== "dragging" || !dragRect;
    if (dragRect) {
      positionRect(selectionFrame, dragRect);
      sizeLabel.textContent = `${Math.round(dragRect.width)} × ${Math.round(dragRect.height)}`;
    }

    const editing = (mode === "editing" || mode === "capturing") && Boolean(capture);
    editor.hidden = !editing;
    toolbarStack.hidden = mode !== "editing";
    if (selection && editing) {
      positionRect(editor, selection);
      redrawAnnotations();
    }

    toolButtons.forEach((button, tool) => {
      const active = activeTool === tool;
      button.classList.toggle("is-active", active);
      button.setAttribute("aria-pressed", String(active));
      button.disabled = busy;
    });
    renderAnnotationSelection();
    undoButton.disabled =
      busy || (!editingGesture && !textDraft && annotationEdits.length === 0);
    discardButton.disabled = saving;
    saveButton.disabled = busy || repairingDirectory || editingGesture;
    saveButton.setAttribute("aria-busy", String(saving));
    saveLabel.textContent = saving ? "保存中" : "保存";
    extractButton.disabled = busy || repairingDirectory || editingGesture;
    extractButton.setAttribute("aria-busy", String(extracting));
    extractLabel.textContent = extracting ? "识别中…" : "AI 文字提取";
    extractButton.title = `AI 文字提取 · 将选区发送给 ${capture?.providerName ?? "模型服务"}`;
    addButton.disabled = busy || repairingDirectory || editingGesture;
    addButton.setAttribute("aria-busy", String(addingToConversation));
    addLabel.textContent = addingToConversation ? "添加中…" : "添加到对话";

    feedback.hidden = !feedbackState;
    configureKeyButton.hidden = !feedbackState?.missingKey;
    keyActions.hidden = configureKeyButton.hidden;
    if (feedbackState) {
      feedback.classList.toggle("is-repaired", feedbackState.repaired);
      feedbackMessage.textContent = feedbackState.message;
      feedbackActions.hidden =
        !feedbackState.directoryUnavailable || feedbackState.repaired;
    }
    chooseDirectoryButton.disabled = repairingDirectory || busy;
    restoreDesktopButton.disabled = repairingDirectory || busy;

    if (!toolbarStack.hidden) {
      requestAnimationFrame(updateEditorControlsPosition);
    }
  };

  const resetSelection = () => {
    mode = "selecting";
    dragStart = null;
    dragCurrent = null;
    activePointerId = null;
    claimPromise = null;
    selection = null;
    render();
  };

  const cancelText = () => {
    textDraft = null;
    textArea.value = "";
    textArea.hidden = true;
  };

  const addAnnotation = (annotation: ScreenshotAnnotation) => {
    annotationEdits.push({ kind: "create", index: annotations.length });
    annotations.push(annotation);
  };

  const commitText = () => {
    if (!textDraft) {
      return;
    }
    const text = textArea.value.slice(0, 200);
    const position = textDraft.position;
    cancelText();
    if (text.trim()) {
      addAnnotation({ kind: "text", position, text });
    }
    redrawAnnotations();
  };

  const startText = (point: ScreenshotPoint) => {
    if (!selection) {
      return;
    }
    const minimumWidth = Math.min(80, selection.width);
    const x = clamp(point.x, 0, Math.max(0, selection.width - minimumWidth));
    const y = clamp(point.y, 0, Math.max(0, selection.height - 34));
    const width = Math.max(40, Math.min(220, selection.width - x));
    const height = Math.max(32, Math.min(96, selection.height - y));
    textDraft = { position: { x, y } };
    textArea.value = "";
    textArea.style.left = `${x}px`;
    textArea.style.top = `${y}px`;
    textArea.style.width = `${width}px`;
    textArea.style.height = `${height}px`;
    textArea.hidden = false;
    textArea.focus();
  };

  const editorPoint = (event: PointerEvent): ScreenshotPoint => {
    const bounds = annotationCanvas.getBoundingClientRect();
    return clampPoint(
      { x: event.clientX - bounds.left, y: event.clientY - bounds.top },
      { width: bounds.width, height: bounds.height },
    );
  };

  const beginSelection = (event: PointerEvent) => {
    if (mode !== "selecting" || event.button !== 0) {
      return;
    }
    const point = clampPoint(
      { x: event.clientX, y: event.clientY },
      viewportSize(),
    );
    dragStart = point;
    dragCurrent = point;
    activePointerId = event.pointerId;
    mode = "dragging";
    overlay.setPointerCapture(event.pointerId);
    claimPromise = invoke<boolean>("screenshot_claim_selection", {
      windowLabel,
    }).catch(() => false);
    render();
  };

  const updateSelection = (event: PointerEvent) => {
    if (mode !== "dragging" || activePointerId !== event.pointerId) {
      return;
    }
    dragCurrent = clampPoint(
      { x: event.clientX, y: event.clientY },
      viewportSize(),
    );
    render();
  };

  const finishSelection = async (event: PointerEvent) => {
    if (mode !== "dragging" || activePointerId !== event.pointerId) {
      return;
    }
    dragCurrent = clampPoint(
      { x: event.clientX, y: event.clientY },
      viewportSize(),
    );
    if (overlay.hasPointerCapture(event.pointerId)) {
      overlay.releasePointerCapture(event.pointerId);
    }
    const claimed = await (claimPromise ?? Promise.resolve(false));
    const rect = currentDragRect();
    if (!claimed || !rect) {
      resetSelection();
      return;
    }
    if (!isValidSelection(rect)) {
      await invoke("screenshot_release_selection", { windowLabel }).catch(() => undefined);
      resetSelection();
      return;
    }

    selection = rect;
    mode = "capturing";
    dragStart = null;
    dragCurrent = null;
    activePointerId = null;
    claimPromise = null;
    render();
    await nextPaint();

    try {
      capture = await invoke<ScreenshotCapturePayload>(
        "capture_screenshot_selection",
        { windowLabel, rect },
      );
      image.src = capture.dataUrl;
      await image.decode();
      annotationCanvas.width = capture.pixelWidth;
      annotationCanvas.height = capture.pixelHeight;
      mode = "editing";
      render();
    } catch {
      // The backend closes all screenshot layers and presents the actionable failure.
    }
  };

  const beginAnnotation = (event: PointerEvent) => {
    if (
      mode !== "editing" ||
      isBusy() ||
      draft ||
      annotationMove ||
      !activeTool ||
      event.button !== 0
    ) {
      return;
    }
    event.preventDefault();
    const point = editorPoint(event);
    if (activeTool === "select") {
      const context = annotationCanvas.getContext("2d");
      selectedAnnotation = context ? findAnnotation(context, annotations, point) : null;
      if (context && selectedAnnotation !== null) {
        const original = annotations[selectedAnnotation];
        annotationMove = {
          index: selectedAnnotation,
          pointerId: event.pointerId,
          start: point,
          bounds: annotationBounds(context, original),
          original,
          preview: original,
        };
        annotationCanvas.setPointerCapture(event.pointerId);
      }
      render();
      return;
    }
    if (activeTool === "text") {
      commitText();
      startText(point);
      render();
      return;
    }
    cancelText();
    drawingPointerId = event.pointerId;
    draft = { kind: activeTool, start: point, end: point };
    annotationCanvas.setPointerCapture(event.pointerId);
    redrawAnnotations();
    render();
  };

  const releaseAnnotationPointer = (pointerId: number) => {
    if (annotationCanvas.hasPointerCapture(pointerId)) {
      annotationCanvas.releasePointerCapture(pointerId);
    }
  };

  const cancelAnnotationGesture = () => {
    const pointerId = annotationMove?.pointerId ?? drawingPointerId;
    annotationMove = null;
    draft = null;
    drawingPointerId = null;
    if (pointerId !== null) releaseAnnotationPointer(pointerId);
  };

  const movePreview = (move: AnnotationMove, event: PointerEvent) => {
    if (!selection) return move.original;
    const point = editorPoint(event);
    return moveAnnotation(move.original, move.bounds, {
      x: point.x - move.start.x,
      y: point.y - move.start.y,
    }, selection);
  };

  const updateAnnotation = (event: PointerEvent) => {
    if (annotationMove?.pointerId === event.pointerId) {
      annotationMove.preview = movePreview(annotationMove, event);
      redrawAnnotations();
      renderAnnotationSelection();
      return;
    }
    if (!draft || drawingPointerId !== event.pointerId) {
      return;
    }
    draft = { ...draft, end: editorPoint(event) };
    redrawAnnotations();
  };

  const finishAnnotation = (event: PointerEvent) => {
    if (annotationMove?.pointerId === event.pointerId) {
      const { index, original } = annotationMove;
      const moved = movePreview(annotationMove, event);
      cancelAnnotationGesture();
      if (moved !== original) {
        annotationEdits.push({ kind: "move", index, previous: original });
        annotations[index] = moved;
      }
      render();
      return;
    }
    if (!draft || drawingPointerId !== event.pointerId) {
      return;
    }
    const completed = { ...draft, end: editorPoint(event) };
    cancelAnnotationGesture();
    const width = Math.abs(completed.end.x - completed.start.x);
    const height = Math.abs(completed.end.y - completed.start.y);
    const valid =
      completed.kind === "rectangle"
        ? width >= 2 && height >= 2
        : Math.hypot(width, height) >= 4;
    if (valid) {
      addAnnotation(completed);
    }
    redrawAnnotations();
    render();
  };

  const selectTool = (tool: ScreenshotTool) => {
    if (isBusy()) {
      return;
    }
    commitText();
    cancelAnnotationGesture();
    selectedAnnotation = null;
    activeTool = tool;
    redrawAnnotations();
    render();
  };

  const deleteSelectedAnnotation = () => {
    if (
      mode !== "editing" || activeTool !== "select" || selectedAnnotation === null
      || annotationMove || isBusy() || repairingDirectory
    ) {
      return;
    }
    const index = selectedAnnotation;
    const [previous] = annotations.splice(index, 1);
    annotationEdits.push({ kind: "delete", index, previous });
    selectedAnnotation = null;
    render();
  };

  const undo = () => {
    if (isBusy()) {
      return;
    }
    if (textDraft) {
      cancelText();
    } else if (draft || annotationMove) {
      cancelAnnotationGesture();
    } else {
      const edit = annotationEdits.pop();
      if (edit?.kind === "create") {
        annotations.splice(edit.index, 1);
        if (selectedAnnotation === edit.index) selectedAnnotation = null;
      } else if (edit?.kind === "move") {
        annotations[edit.index] = edit.previous;
      } else if (edit?.kind === "delete") {
        annotations.splice(edit.index, 0, edit.previous);
        selectedAnnotation = activeTool === "select" ? edit.index : null;
      }
    }
    redrawAnnotations();
    render();
  };

  const canFinishEditing = () =>
    mode === "editing" && !isBusy() && !repairingDirectory && !draft && !annotationMove;

  const exportPng = ({ pixelWidth, pixelHeight }: ScreenshotCapturePayload) => {
    const exportCanvas = document.createElement("canvas");
    exportCanvas.width = pixelWidth;
    exportCanvas.height = pixelHeight;
    const context = exportCanvas.getContext("2d");
    if (!context) throw new Error("无法创建截图画布");
    context.drawImage(image, 0, 0, pixelWidth, pixelHeight);
    context.drawImage(annotationCanvas, 0, 0);
    return canvasPngBase64(exportCanvas);
  };

  const save = async () => {
    if (!capture || !canFinishEditing()) return;
    commitText();
    feedbackState = null;
    saving = true;
    render();
    await nextPaint();

    try {
      const pngBase64 = await exportPng(capture);
      await invoke("save_screenshot_png", { captureId: capture.captureId, pngBase64 });
    } catch (error) {
      const normalized = normalizeSaveError(error);
      feedbackState = { ...normalized, repaired: false };
      saving = false;
      render();
    }
  };

  const addToConversation = async () => {
    const current = capture;
    if (!current || !canFinishEditing()) return;
    commitText();
    feedbackState = null;
    addingToConversation = true;
    render();
    try {
      const scopeId = await invoke<number>("screenshot_attachment_scope", { captureId: current.captureId });
      const pngBase64 = await exportPng(current);
      await invoke("add_screenshot_to_conversation", { captureId: current.captureId, scopeId, pngBase64 });
    } catch (error) {
      const message = typeof error === "string" ? error : error instanceof Error ? error.message : "无法添加截图，请重试";
      feedbackState = { message, directoryUnavailable: false, repaired: false };
      addingToConversation = false;
      render();
    }
  };

  const extractText = async () => {
    if (!capture || !canFinishEditing()) return;
    commitText();
    feedbackState = null;
    extracting = true;
    render();
    try {
      await invoke("extract_screenshot_text", { captureId: capture.captureId });
    } catch (error) {
      const missing = error && typeof error === "object" && "missingKey" in error && error.missingKey === true
        && "message" in error && typeof error.message === "string" ? error.message : null;
      const message = missing ?? (typeof error === "string" && error ? error : "AI 文字提取失败，请重试");
      feedbackState = { message, directoryUnavailable: false, repaired: false, missingKey: missing !== null };
      extracting = false;
      render();
    }
  };

  configureKeyButton.addEventListener("click", async () => {
    if (!capture || !feedbackState?.missingKey || configureKeyButton.disabled) return;
    configureKeyButton.disabled = true;
    try {
      await invoke("open_screenshot_model_service", { captureId: capture.captureId });
    } catch (error) {
      if (feedbackState?.missingKey) feedbackState = { ...feedbackState, message: String(error) };
      render();
    } finally {
      configureKeyButton.disabled = false;
    }
  });

  const repairDirectory = async (action: "choose" | "desktop") => {
    if (repairingDirectory || isBusy()) {
      return;
    }
    repairingDirectory = true;
    render();
    try {
      const path = await invoke<string | null>("repair_screenshot_directory", {
        action,
      });
      if (path) {
        feedbackState = {
          message: "保存目录已更新，请再次点击保存",
          directoryUnavailable: false,
          repaired: true,
        };
      }
    } catch (error) {
      feedbackState = {
        ...normalizeSaveError(error),
        directoryUnavailable: true,
        repaired: false,
      };
    } finally {
      repairingDirectory = false;
      render();
    }
  };

  overlay.addEventListener("pointerdown", beginSelection);
  overlay.addEventListener("pointermove", updateSelection);
  overlay.addEventListener("pointerup", (event) => void finishSelection(event));
  overlay.addEventListener("pointercancel", () => {
    if (mode === "dragging") {
      void invoke("screenshot_release_selection", { windowLabel });
      resetSelection();
    }
  });
  overlay.addEventListener("pointerdown", (event) => {
    if (
      mode === "editing" &&
      textDraft &&
      !editor.contains(event.target as Node) &&
      !toolbarStack.contains(event.target as Node)
    ) {
      commitText();
      render();
    }
  });

  annotationCanvas.addEventListener("pointerdown", beginAnnotation);
  annotationCanvas.addEventListener("pointermove", updateAnnotation);
  annotationCanvas.addEventListener("pointerup", finishAnnotation);
  const onAnnotationPointerLost = (event: PointerEvent) => {
    if (annotationMove?.pointerId !== event.pointerId && drawingPointerId !== event.pointerId) return;
    cancelAnnotationGesture();
    render();
  };
  annotationCanvas.addEventListener("pointercancel", onAnnotationPointerLost);
  annotationCanvas.addEventListener("lostpointercapture", onAnnotationPointerLost);
  textArea.addEventListener("pointerdown", (event) => event.stopPropagation());
  textArea.addEventListener("blur", () => {
    commitText();
    render();
  });

  toolbar.querySelectorAll("button").forEach((button) => {
    button.addEventListener("pointerdown", (event) => event.preventDefault());
  });
  selectButton.addEventListener("click", () => selectTool("select"));
  deleteAnnotationButton.addEventListener("click", deleteSelectedAnnotation);
  rectangleButton.addEventListener("click", () => selectTool("rectangle"));
  arrowButton.addEventListener("click", () => selectTool("arrow"));
  textButton.addEventListener("click", () => selectTool("text"));
  undoButton.addEventListener("click", undo);
  discardButton.addEventListener("click", () => {
    if (!saving) {
      void invoke("cancel_screenshot_task");
    }
  });
  extractButton.addEventListener("click", () => void extractText());
  addButton.addEventListener("click", () => void addToConversation());
  saveButton.addEventListener("click", () => void save());
  chooseDirectoryButton.addEventListener("click", () =>
    void repairDirectory("choose"),
  );
  restoreDesktopButton.addEventListener("click", () =>
    void repairDirectory("desktop"),
  );

  document.addEventListener("keydown", (event) => {
    if (
      event.key === "Escape" &&
      (extracting || mode === "selecting" || mode === "dragging")
    ) {
      event.preventDefault();
      void invoke("cancel_screenshot_task");
    }
  });
  window.addEventListener("resize", updateEditorControlsPosition);

  void listen<ScreenshotEditingPayload>(
    "deskmon-screenshot-capturing",
    ({ payload }) => {
      mode = payload.ownerLabel === windowLabel ? "capturing" : "blocked";
      render();
    },
  );
  void listen<ScreenshotEditingPayload>(
    "deskmon-screenshot-editing",
    ({ payload }) => {
      if (payload.ownerLabel !== windowLabel) {
        mode = "blocked";
        render();
      }
    },
  );

  render();
};
