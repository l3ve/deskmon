import { describe, expect, it } from "vitest";
import { appendDroppedFilePaths } from "./assistant";

describe("AI 对话拖入文件", () => {
  it("把多个路径逐行追加到草稿，并为含空格的路径加引号", () => {
    expect(appendDroppedFilePaths("帮我分析这两个文件", [
      "/tmp/notes.md",
      "/tmp/我的 笔记.md",
    ])).toBe('帮我分析这两个文件\n/tmp/notes.md\n"/tmp/我的 笔记.md"');
  });

  it("使用路径中没有的引号，保留路径原文", () => {
    expect(appendDroppedFilePaths("分析\n", ['/tmp/带"引号" 的笔记.md']))
      .toBe('分析\n`/tmp/带"引号" 的笔记.md`');
  });

  it("空拖放保持原稿，无法在一行表示的路径会明确失败", () => {
    expect(appendDroppedFilePaths("分析", [])).toBe("分析");
    expect(() => appendDroppedFilePaths("分析", ["/tmp/第一行\n第二行.md"]))
      .toThrow("文件路径包含无法插入的字符");
  });
});
