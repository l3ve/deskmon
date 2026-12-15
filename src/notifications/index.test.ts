// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { beforeEach, expect, it, vi } from "vitest";
import { mountGlobalNotification } from ".";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

const invokeMock = vi.mocked(invoke);
const listenMock = vi.mocked(listen);

beforeEach(() => {
  vi.resetAllMocks();
  invokeMock.mockResolvedValue(undefined);
  listenMock.mockResolvedValue(() => {});
});

async function showNotification(): Promise<HTMLElement> {
  const root = document.createElement("main");
  await mountGlobalNotification(root);
  const [event, publish] = listenMock.mock.calls[0];
  publish({
    event,
    id: 0,
    payload: {
      card: { id: 42, title: "Deskmon", text: "有操作需要确认", tone: "normal", count: 1, hasRequest: true },
      maxWidth: 440,
      maxHeight: 600,
    },
  });
  invokeMock.mockClear();
  return root;
}

it("uses the close command once when the card body is double-clicked", async () => {
  const root = await showNotification();
  const body = root.querySelector("#global-notification-body")!;
  body.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
  root.querySelector<HTMLButtonElement>("[aria-label='关闭通知']")!.click();

  expect(invokeMock.mock.calls).toEqual([["notification_close", { id: 42 }]]);
});

it("leaves the card controls out of the double-click shortcut", async () => {
  const root = await showNotification();
  for (const button of root.querySelectorAll("button")) {
    button.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
  }
  expect(invokeMock).not.toHaveBeenCalled();

  root.querySelector<HTMLButtonElement>("[aria-label='关闭通知']")!.click();
  expect(invokeMock.mock.calls).toEqual([["notification_close", { id: 42 }]]);
});
