// @vitest-environment jsdom
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { mountAssistant } from "./index";

Element.prototype.scrollIntoView = vi.fn();

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

function conversation(state: Record<string, unknown>) {
  let snapshot = {
    revision: 1,
    scopeId: 1,
    presentation: "full",
    presentationRevision: 1,
    target: null,
    targetRevision: 0,
    draft: { parts: [], selection: { start: 0, end: 0 }, revision: 0 },
    keyConfigured: true,
    providerName: "DeepSeek",
    messages: [],
    replyRunning: false,
    error: null,
    attachments: [],
    attachmentConflict: null,
    contextRevision: 0,
    ...state,
  };
  const receive = vi.fn((command: string) => {
    if (command === "assistant_snapshot") return snapshot;
    if (command === "assistant_list_skills") return [];
    return undefined;
  });
  mockIPC(receive, { shouldMockEvents: true });
  mockWindows("assistant");
  const root = document.createElement("main");
  document.body.append(root);
  mountAssistant(root);
  return {
    root,
    receive,
    update: async (changes: Record<string, unknown>) => {
      snapshot = { ...snapshot, ...changes, revision: snapshot.revision + 1 };
      await emit("deskmon-assistant-state", snapshot);
    },
  };
}

it.each([["拒绝", "deny"], ["允许本次", "once"]])(
  "向用户预览实际查询和接收方并支持「%s」",
  async (label, decision) => {
    const query = "Tauri <最新版>  发布记录";
    const { root, receive } = conversation({
      replyRunning: true,
      approval: {
        id: 8,
        kind: "webSearch",
        toolName: "web_search",
        path: "",
        oldText: null,
        newText: null,
        requiredLevel: null,
        directories: [],
        webSearch: { query, provider: "DeepSeek" },
      },
    });

    const approval = root.querySelector('[aria-label="工具操作授权"]')!;
    await vi.waitFor(() => expect(approval.querySelector("h2")?.textContent).toBe("网页搜索授权"));
    expect(approval.textContent).toContain(query);
    expect(approval.textContent).toContain("DeepSeek");
    expect(root.querySelector('.assistant-reply-status[role="status"]')?.textContent).toBe("等待网页搜索授权…");
    const buttons = [...approval.querySelectorAll("button")];
    expect(buttons.map(button => button.textContent)).toEqual(["拒绝", "允许本次"]);

    buttons.find(button => button.textContent === label)!.click();
    await vi.waitFor(() => expect(receive).toHaveBeenCalledWith("assistant_resolve_approval", {
      approvalId: 8,
      presentationRevision: 1,
      decision,
    }));
  },
);

it("在回答正文之外按次折叠实际命中，并保留后续更新前已展开的查询", async () => {
  const search = {
    query: "Tauri 最新发布",
    results: [
      { title: "Tauri Release", url: "https://tauri.example/release" },
      { title: "完整变更记录", url: "https://tauri.example/changelog" },
    ],
  };
  const reply = { role: "assistant", replyId: 4, text: "", webSearches: [search] };
  const { root, update } = conversation({ messages: [reply], replyRunning: true });

  await vi.waitFor(() => expect(root.querySelector("article details")).not.toBeNull());
  const article = root.querySelector("article")!;
  const first = article.querySelector("details")!;
  expect(article.hidden).toBe(false);
  expect(first.open).toBe(false);
  expect(first.querySelector("summary")?.textContent).toContain("Tauri 最新发布");
  first.querySelector("summary")!.click();
  expect(first.open).toBe(true);
  expect([...first.querySelectorAll("a")].map(link => link.textContent)).toEqual(["Tauri Release", "完整变更记录"]);

  await update({
    messages: [{
      ...reply,
      text: "找到发布说明。",
      webSearches: [search, { query: "Tauri 未发布版本", results: [] }],
    }],
  });
  const [retained, empty] = article.querySelectorAll("details");
  expect(retained.open).toBe(true);
  expect(empty.open).toBe(false);
  expect(empty.querySelector("summary")?.textContent).toContain("Tauri 未发布版本");
  empty.querySelector("summary")!.click();
  expect(empty.textContent).toContain("没有搜索结果");
});

it("在默认浏览器打开实际网页来源，其他地址只保留结果标题", async () => {
  const url = "https://tauri.example/release?channel=stable";
  const { root, receive } = conversation({
    messages: [{
      role: "assistant",
      replyId: 4,
      text: "找到发布说明。",
      completed: true,
      webSearches: [{
        query: "Tauri 最新发布",
        results: [
          { title: "Tauri <发布说明>", url },
          { title: "脚本地址", url: "javascript:alert(1)" },
          { title: "本地文件", url: "file:///tmp/release.html" },
        ],
      }],
    }],
  });

  await vi.waitFor(() => expect(root.querySelector("article details")).not.toBeNull());
  const results = root.querySelector("article details")!;
  results.querySelector("summary")!.click();
  expect([...results.querySelectorAll("li")].map(item => item.textContent))
    .toEqual(["Tauri <发布说明>", "脚本地址", "本地文件"]);
  const [link] = results.querySelectorAll("a");
  expect(results.querySelectorAll("a")).toHaveLength(1);
  expect(link.textContent).toBe("Tauri <发布说明>");
  expect(link.href).toBe(url);
  link.click();
  expect(receive).toHaveBeenCalledWith("plugin:opener|open_url", { url, with: undefined });
});
