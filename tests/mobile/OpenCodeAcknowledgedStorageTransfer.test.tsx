import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import {
  actionAnchorStorageKey,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

let session: string;
let sendKey: string;
let listKey: string;
let testSequence = 0;
const windowIdentity = "transfer-window";

beforeEach(() => {
  // 刷新模拟会保留静态导入面板的内存副本，用不同会话隔离各测试。
  session = `ack-storage-transfer-${++testSequence}`;
  sendKey = `tuvis.opencodeNative.action.${session}.window.${windowIdentity}`;
  listKey = actionAnchorStorageKey(session);
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
});

function installFetch() {
  const sends: string[] = [];
  const verifies: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/opencode/actions") && init?.method === "POST") {
        const id = JSON.parse(String(init.body)).actionId as string;
        expect(sessionStorage.getItem(sendKey)).toBe(id);
        sends.push(id);
        return Response.json({ actionId: id, state: "acknowledged", nativeId: "native-id" });
      }
      const action = url.pathname.match(/\/opencode\/actions\/([^/]+)(\/verify)?$/);
      if (action) {
        const id = decodeURIComponent(action[1]);
        if (action[2]) verifies.push(id);
        return Response.json({ actionId: id, state: "unconfirmed" });
      }
      if (url.pathname.endsWith("/opencode/view"))
        return Response.json({
          sessionId: session,
          bindingToken: "binding",
          revision: 1,
          complete: true,
          capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          readCapabilities: { readActionList: false },
          messages: [],
          pending: [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      if (url.pathname.endsWith("/opencode/agents"))
        return Response.json({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.pathname.endsWith("/opencode/outbox"))
        return Response.json({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.pathname.endsWith("/opencode/actions")) return Response.json([]);
      throw new Error(`Unexpected request: ${url}`);
    })
  );
  return { sends, verifies };
}

async function sendMessage() {
  const panel = render(<OpenCodeNativePanel sessionId={session} windowIdentity={windowIdentity} />);
  fireEvent.change(await within(panel.container).findByTestId("native-input"), {
    target: { value: "测试消息" },
  });
  await waitFor(() => expect(within(panel.container).getByTestId("native-send")).toBeEnabled());
  fireEvent.click(within(panel.container).getByTestId("native-send"));
  return panel;
}

it("受理动作列表写入失败时保留已持久发送锚，刷新后仍可核对", async () => {
  const { sends, verifies } = installFetch();
  const originalSet = Storage.prototype.setItem;
  const write = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (key, value) {
    if (key === listKey) throw new DOMException("quota", "QuotaExceededError");
    return originalSet.call(this, key, value);
  });
  const panel = await sendMessage();
  await waitFor(() => expect(write.mock.calls.some(([key]) => key === listKey)).toBe(true));
  const id = sends[0];
  expect.soft(sessionStorage.getItem(sendKey)).toBe(id);
  expect(sessionStorage.getItem(listKey)).toBeNull();
  panel.unmount();
  resetActionAnchorMemoryForTests();
  vi.resetModules();
  const ReloadedPanel = (await import("@/mobile/OpenCodeNativePanel")).default;
  const reloaded = render(<ReloadedPanel sessionId={session} windowIdentity={windowIdentity} />);
  await waitFor(() => expect(verifies).toContain(id));
  expect(await within(reloaded.container).findByTestId("native-receipt-unconfirmed")).toBeVisible();
  expect(sends).toEqual([id]);
});

it("受理动作列表成功持久化后才删除原发送锚", async () => {
  const { sends } = installFetch();
  const originalRemove = Storage.prototype.removeItem;
  let listWhenRemoved: string | null = null;
  const remove = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (key) {
    if (key === sendKey) listWhenRemoved = sessionStorage.getItem(listKey);
    return originalRemove.call(this, key);
  });
  await sendMessage();
  await waitFor(() => expect(remove.mock.calls.some(([key]) => key === sendKey)).toBe(true));
  expect(sessionStorage.getItem(sendKey)).toBeNull();
  expect(JSON.parse(listWhenRemoved ?? "[]")).toEqual(
    expect.arrayContaining([expect.objectContaining({ actionId: sends[0], kind: "send" })])
  );
  expect(JSON.parse(sessionStorage.getItem(listKey)!)).toEqual(
    expect.arrayContaining([
      expect.objectContaining({ actionId: sends[0], kind: "send", windowIdentity }),
    ])
  );
});
