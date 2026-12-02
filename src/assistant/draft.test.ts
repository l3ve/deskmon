import { describe, expect, it } from "vitest";
import {
  attachmentIds,
  attachmentMention,
  droppedReferences,
  prepareDraft,
  replaceDraft,
  type DraftPart,
} from "./draft";

describe("助手附件草稿", () => {
  it("在光标处保留原文，将文件表示为独立引用", () => {
    expect(replaceDraft([{ type: "text", text: "比较和总结" }], 2, 2, [
      { type: "attachment", id: 7 },
      { type: "attachment", id: 11 },
    ])).toEqual([
      { type: "text", text: "比较" },
      { type: "attachment", id: 7 },
      { type: "attachment", id: 11 },
      { type: "text", text: "和总结" },
    ]);
  });

  it("删除选中的引用时保留同一文件的其他引用", () => {
    const draft: DraftPart[] = [
      { type: "text", text: "a" },
      { type: "attachment", id: 2 },
      { type: "text", text: "b" },
      { type: "attachment", id: 2 },
    ];
    const updated = replaceDraft(draft, 1, 2, []);
    expect(updated).toEqual([{ type: "text", text: "ab" }, { type: "attachment", id: 2 }]);
    expect([...attachmentIds(updated)]).toEqual([2]);
  });

  it("重复拖入已引用的附件时不会再插入引用", () => {
    expect(droppedReferences([{ type: "attachment", id: 2 }], [2, 3, 3])).toEqual([
      { type: "attachment", id: 3 },
    ]);
  });

  it("允许仅发送附件并保留多个引用的位置", () => {
    expect(prepareDraft([
      { type: "text", text: "  \n" },
      { type: "attachment", id: 4 },
      { type: "text", text: " \n " },
      { type: "attachment", id: 6 },
      { type: "text", text: "  " },
    ])).toEqual([
      { type: "attachment", id: 4 },
      { type: "text", text: " \n " },
      { type: "attachment", id: 6 },
    ]);
    expect(prepareDraft([{ type: "text", text: " \n " }])).toEqual([]);
  });

  it("在行内定位 @ 后的文件名查询，不跨附件或换行", () => {
    const draft: DraftPart[] = [
      { type: "text", text: "@旧" },
      { type: "attachment", id: 3 },
      { type: "text", text: "下一行\n参考@我的 笔记尾部" },
    ];
    expect(attachmentMention(draft, 14)).toEqual({ start: 9, end: 14, query: "我的 笔" });
    expect(attachmentMention(draft, 5)).toBeNull();
    expect(attachmentMention([{ type: "text", text: "@旧\n新行" }], 5)).toBeNull();
  });
});
