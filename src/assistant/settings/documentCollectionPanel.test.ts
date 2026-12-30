// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { DOCUMENT_COLLECTION_CHANGED, type DocumentCollectionRetrievalMode } from "../../documentCollectionClient";
import { DocumentCollectionPanel } from "./documentCollectionPanel";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

it("资料集状态加载恢复后能查看文件和目录的处理结果", async () => {
  mockWindows("assistant");
  let failing = true;
  const status = {
    revision: 1,
    directory: "/Users/example/materials",
    enabledByDefault: true,
    updating: false,
    usable: true,
    error: null,
    semanticModel: { kind: "checking" },
    retrievalMode: "hybrid",
    semanticIndex: { kind: "waiting" },
    files: {
      readableCount: 2,
      issues: [
        { relativePath: "ticket.pdf", kind: "partial", reason: "第 1 页无可提取文字层（扫描页或空白页）" },
        { relativePath: "old.doc", kind: "failed", reason: "暂不支持旧版 Word（.doc）格式" },
      ],
      unreadableDirectories: [{ relativePath: "restricted", reason: "Permission denied" }],
    },
  };
  mockIPC(command => {
    if (command !== "document_collection_status") return undefined;
    if (failing) throw "资料集状态暂不可用";
    return status;
  }, { shouldMockEvents: true });
  const panel = new DocumentCollectionPanel();
  document.body.append(panel.element);
  await panel.start();

  await vi.waitFor(() => expect(panel.element.textContent).toContain("资料集状态暂不可用"));
  failing = false;
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("已收录 2 份资料"));
  expect(panel.element.textContent).not.toContain("资料集状态暂不可用");
  const details = panel.element.querySelector("details")!;
  details.querySelector("summary")!.click();
  expect(details.open).toBe(true);
  expect(details.querySelector("summary")?.textContent).toBe("1 项部分可读，1 项读取失败，1 处目录无法读取");
  expect(Array.from(details.querySelectorAll("li"), item => item.textContent)).toEqual([
    "ticket.pdf · 部分可读 · 第 1 页无可提取文字层（扫描页或空白页）",
    "old.doc · 读取失败 · 暂不支持旧版 Word（.doc）格式",
    "restricted · 无法读取目录 · Permission denied",
  ]);
});

it("只有主动点击才下载模型，后台失败可重试且关键词状态持续可见", async () => {
  mockWindows("assistant");
  let model: unknown = { kind: "missing", totalBytes: 24_449_967 };
  let downloads = 0;
  mockIPC(command => {
    if (command === "document_collection_download_model") {
      downloads++;
      return undefined;
    }
    if (command === "document_collection_status") return {
      revision: 1,
      directory: "/Users/example/materials",
      enabledByDefault: true,
      updating: false,
      usable: true,
      error: null,
      files: { readableCount: 2, issues: [], unreadableDirectories: [] },
      semanticModel: model,
      retrievalMode: "hybrid",
      semanticIndex: { kind: "waiting" },
    };
  }, { shouldMockEvents: true });
  const panel = new DocumentCollectionPanel();
  document.body.append(panel.element);
  await panel.start();
  const button = (text: string) =>
    Array.from(panel.element.querySelectorAll("button")).find(item => !item.hidden && item.textContent === text);

  await vi.waitFor(() => expect(button("下载模型")).toBeDefined());
  expect(downloads).toBe(0);
  button("下载模型")!.click();
  await vi.waitFor(() => expect(downloads).toBe(1));

  model = { kind: "downloading", downloadedBytes: 12_224_984, totalBytes: 24_449_967 };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("正在下载本地模型 50%"));
  expect(button("下载模型")).toBeUndefined();
  expect(panel.element.textContent).toContain("已收录 2 份资料");

  model = { kind: "failed", error: "模型文件校验失败" };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(button("重试下载")).toBeDefined());
  expect(panel.element.textContent).toContain("模型文件校验失败");
  button("重试下载")!.click();
  await vi.waitFor(() => expect(downloads).toBe(2));

  model = { kind: "ready", version: "bge/v1", label: "BGE", update: null };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("正在准备语义索引"));
});

it("检索三档独立于对话默认启用，仅向量需要就绪的索引", async () => {
  mockWindows("assistant");
  let mode: DocumentCollectionRetrievalMode = "hybrid";
  let retries = 0;
  let index: unknown = { kind: "building", completed: 1, total: 2 };
  mockIPC((command, args) => {
    if (command === "document_collection_set_retrieval_mode") {
      mode = (args as { mode: DocumentCollectionRetrievalMode }).mode;
    }
    if (command === "document_collection_retry_semantic_index") {
      retries++;
      index = { kind: "building", completed: 0, total: 2 };
    }
    if (command === "document_collection_status") return {
      revision: 1,
      directory: "/Users/example/materials",
      enabledByDefault: true,
      updating: false,
      usable: true,
      error: null,
      files: { readableCount: 2, issues: [], unreadableDirectories: [] },
      semanticModel: { kind: "ready", version: "bge/v1", label: "BGE", update: null },
      retrievalMode: mode,
      semanticIndex: index,
    };
  }, { shouldMockEvents: true });
  const panel = new DocumentCollectionPanel();
  document.body.append(panel.element);
  await panel.start();
  const checkbox = (text: string) =>
    Array.from(panel.element.querySelectorAll("label")).find(
      label => label.textContent === text,
    )?.querySelector("input");

  const selector = panel.element.querySelector("select")!;
  const vector = selector.querySelector<HTMLOptionElement>('[value="vector"]')!;
  const chooseMode = (value: DocumentCollectionRetrievalMode) => {
    selector.value = value;
    selector.dispatchEvent(new Event("change"));
  };
  await vi.waitFor(() => expect(selector.disabled).toBe(false));
  expect(selector.value).toBe("hybrid");
  expect(vector.disabled).toBe(true);
  expect(panel.element.textContent).toContain("正在建立语义索引 1/2");
  chooseMode("bm25");
  await vi.waitFor(() => expect(mode).toBe("bm25"));
  expect(checkbox("新对话默认启用")?.checked).toBe(true);

  index = { kind: "failed", error: "无法建立语义索引" };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("无法建立语义索引"));
  const retry = Array.from(panel.element.querySelectorAll("button")).find(
    button => button.textContent === "重试建立索引",
  )!;
  expect(retry.hidden).toBe(false);
  retry.click();
  await vi.waitFor(() => expect(panel.element.textContent).toContain("正在建立语义索引 0/2"));
  expect(retries).toBe(1);

  index = { kind: "ready" };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("语义索引已就绪"));
  expect(selector.value).toBe("bm25");
  expect(vector.disabled).toBe(false);
  chooseMode("vector");
  await vi.waitFor(() => expect(mode).toBe("vector"));

  index = { kind: "building", completed: 1, total: 2 };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("仅向量检索暂不可用"));
  expect(selector.value).toBe("vector");
  expect(vector.disabled).toBe(true);
});

it("显示当前模型和可用新版本，更新失败后可主动重试", async () => {
  mockWindows("assistant");
  let update: unknown = { kind: "available", version: "bge/v2", label: "新版 BGE" };
  let updates = 0;
  mockIPC(command => {
    if (command === "document_collection_update_model") updates++;
    if (command === "document_collection_status") return {
      revision: 1,
      directory: "/Users/example/materials",
      enabledByDefault: true,
      updating: false,
      usable: true,
      error: null,
      files: { readableCount: 2, issues: [], unreadableDirectories: [] },
      semanticModel: { kind: "ready", version: "bge/v1", label: "当前 BGE", update },
      retrievalMode: "hybrid",
      semanticIndex: { kind: "ready" },
    };
  }, { shouldMockEvents: true });
  const panel = new DocumentCollectionPanel();
  document.body.append(panel.element);
  await panel.start();
  const button = (text: string) =>
    Array.from(panel.element.querySelectorAll("button")).find(item => !item.hidden && item.textContent === text);

  await vi.waitFor(() => expect(button("更新模型")).toBeDefined());
  expect(panel.element.textContent).toContain("当前 BGE");
  expect(panel.element.textContent).toContain("新版 BGE");
  expect(updates).toBe(0);
  button("更新模型")!.click();
  await vi.waitFor(() => expect(updates).toBe(1));

  update = { kind: "downloading", version: "bge/v2", label: "新版 BGE", downloadedBytes: 5_000_000, totalBytes: 20_000_000 };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("正在下载新版模型 25%"));
  expect(button("更新模型")).toBeUndefined();

  update = { kind: "building", version: "bge/v2", label: "新版 BGE", completed: 2, total: 3 };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("正在建立新版语义索引 2/3"));
  expect(panel.element.textContent).toContain("语义索引已就绪");

  update = { kind: "failed", version: "bge/v2", label: "新版 BGE", error: "候选模型校验失败" };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(button("重试更新")).toBeDefined());
  expect(panel.element.textContent).toContain("候选模型校验失败");
  expect(panel.element.textContent).toContain("当前 BGE");
  button("重试更新")!.click();
  await vi.waitFor(() => expect(updates).toBe(2));
});
