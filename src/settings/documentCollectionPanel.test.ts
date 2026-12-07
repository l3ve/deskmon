// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { DOCUMENT_COLLECTION_CHANGED } from "../documentCollectionClient";
import { DocumentCollectionPanel } from "./documentCollectionPanel";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

it("资料集状态加载恢复后能查看文件和目录的处理结果", async () => {
  mockWindows("settings");
  let failing = true;
  const status = {
    revision: 1,
    directory: "/Users/example/materials",
    enabledByDefault: true,
    updating: false,
    usable: true,
    error: null,
    semanticModel: { kind: "checking" },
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
  mockWindows("settings");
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

  model = { kind: "ready" };
  await emit(DOCUMENT_COLLECTION_CHANGED);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("本地模型已就绪"));
});
