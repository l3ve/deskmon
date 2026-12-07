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
