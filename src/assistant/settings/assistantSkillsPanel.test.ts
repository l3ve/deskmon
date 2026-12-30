// @vitest-environment jsdom
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { AssistantSkillsPanel } from "./assistantSkillsPanel";
import type { SkillEntry } from "../skills";

afterEach(() => {
  document.body.replaceChildren();
  clearMocks();
});

it.each(["upgrade", "skip"] as const)("待判断 Skill 可查看差异并执行 %s", async action => {
  mockWindows("assistant");
  const entry: SkillEntry = {
    id: "news", name: "每日资讯", description: "", path: "/example/news", enabled: true, unavailable: null,
    evolution: {
      automatic: true, current: null, history: [],
      candidate: { id: "candidate", reason: "过滤旧闻", review: { status: "missingData", reason: "缺少原始搜索结果" } },
    },
  };
  const update = vi.fn();
  const second = { ...entry, id: "copy", name: "文档校对", evolution: null };
  mockIPC((command, args) => {
    if (command === "assistant_list_skills") return [entry, second];
    if (command === "assistant_skill_review") {
      expect(args).toEqual({ id: "news", version: "candidate" });
      return {
        reason: "过滤旧闻", review: entry.evolution!.candidate!.review,
        changes: [{ path: "SKILL.md", before: "收集资讯", after: "收集当天资讯" }],
      };
    }
    if (command === "assistant_update_skill_version") {
      update(args);
      entry.evolution!.candidate = null;
      return [entry, second];
    }
    return undefined;
  }, { shouldMockEvents: true });

  const panel = new AssistantSkillsPanel();
  document.body.append(panel.element);
  await panel.start();
  const button = (text: string) => Array.from(panel.element.querySelectorAll("button")).find(item => item.textContent === text);
  await vi.waitFor(() => expect(panel.element.textContent).toContain("待判断"));
  const otherSkill = panel.element.querySelector<HTMLButtonElement>('button[aria-label="文档校对"]');
  expect(otherSkill).not.toBeNull();
  otherSkill!.click();
  expect(button("查看改动")).toBeUndefined();
  panel.element.querySelector<HTMLButtonElement>('button[aria-label="每日资讯"]')!.click();
  button("查看改动")!.click();
  await vi.waitFor(() => expect(panel.element.textContent).toContain("缺少验证数据"));
  expect(Array.from(panel.element.querySelectorAll("pre"), element => element.textContent))
    .toEqual(["收集资讯", "收集当天资讯"]);
  button(action === "upgrade" ? "升级" : "跳过")!.click();
  await vi.waitFor(() => expect(update).toHaveBeenCalledWith({ id: "news", action: { action, version: "candidate" } }));
  await vi.waitFor(() => expect(panel.element.textContent).not.toContain("待判断"));
});
