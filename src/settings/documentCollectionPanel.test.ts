// @vitest-environment jsdom
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { DocumentCollectionPanel } from "./documentCollectionPanel";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

it("打开资料集文件处理结果，能区分部分可读和读取失败并核对原因", async () => {
  mockWindows("settings");
  mockIPC(command => command === "document_collection_status" ? {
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
    },
  } : undefined, { shouldMockEvents: true });
  const panel = new DocumentCollectionPanel();
  document.body.append(panel.element);
  await panel.start();

  await vi.waitFor(() => expect(panel.element.textContent).toContain("已收录 2 份资料"));
  const details = panel.element.querySelector("details")!;
  details.querySelector("summary")!.click();
  expect(details.open).toBe(true);
  expect(details.querySelector("summary")?.textContent).toBe("1 项部分可读，1 项读取失败");
  expect(Array.from(details.querySelectorAll("li"), item => item.textContent)).toEqual([
    "ticket.pdf · 部分可读 · 第 1 页无可提取文字层（扫描页或空白页）",
    "old.doc · 读取失败 · 暂不支持旧版 Word（.doc）格式",
  ]);
});
