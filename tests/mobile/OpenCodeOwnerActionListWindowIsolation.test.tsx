import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import {
  actionAnchorStorageKey,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "owner-list-same-session";
const foreignId = "window-a-action";
const legacyId = "legacy-action";
const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
let requests: Array<{ url: string; search: string; method: string }>;
/** 服务端清单实际返回（按 windowIdentity 过滤后的模拟）：A 窗只回 A 行，B 窗只回 B 行。 */
let serverRowsByWindow: Record<string, Array<Record<string, unknown>>>;

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  requests = [];
  serverRowsByWindow = {};
  sessionStorage.setItem(
    actionAnchorStorageKey(sessionId),
    JSON.stringify([
      {
        actionId: foreignId,
        kind: "decide",
        targetId: "permission-a",
        at: Date.now(),
        windowIdentity: "A",
      },
      { actionId: legacyId, kind: "decide", targetId: "legacy-permission", at: Date.now() },
    ])
  );
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      const method = init?.method ?? "GET";
      requests.push({ url: url.pathname, search: url.search, method });
      if (method !== "GET") throw new Error(`Unexpected write: ${url}`);
      if (url.pathname.endsWith("/opencode/actions")) {
        const identity = url.searchParams.get("windowIdentity") ?? "";
        const rows = serverRowsByWindow[identity] ?? [
          { actionId: foreignId, operation: "decide", state: "unconfirmed", runtimeDead: true },
          { actionId: legacyId, operation: "decide", state: "unconfirmed", runtimeDead: true },
        ];
        return json(rows);
      }
      if (url.pathname.endsWith("/opencode/view"))
        return json({
          sessionId,
          bindingToken: "binding-b",
          revision: 1,
          complete: true,
          capabilities: {},
          readCapabilities: { readActionList: true, confirmUnknown: true },
          messages: [],
          pending: [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
        });
      if (url.pathname.endsWith("/opencode/agents")) return json({ current: null, options: [] });
      if (url.pathname.endsWith("/opencode/outbox"))
        return json({ sessionId, revision: 0, paused: false, items: [] });
      if (url.pathname.endsWith("/channel")) return json({ via: "lan", limited: false });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetActionAnchorMemoryForTests();
  sessionStorage.clear();
  MockEventSource.reset();
});

describe("同会话服务端动作清单的窗口隔离", () => {
  it("窗口 B 不显示、核对或归档已知归属 A 的动作", async () => {
    render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="B" />);
    await waitFor(() =>
      expect(requests.some((request) => request.url.endsWith("/opencode/actions"))).toBe(true)
    );
    // 任务 7a：清单请求带窗身份（后端据此只回本窗行）
    const listRequest = requests.find((request) => request.url.endsWith("/opencode/actions"));
    expect(new URLSearchParams(listRequest!.search).get("windowIdentity")).toBe("B");
    await screen.findAllByTestId("native-action-anchor");
    expect(
      screen.queryAllByTestId("native-action-anchor").map((row) => row.dataset.actionId)
    ).not.toContain(foreignId);
    expect(requests.filter((request) => request.url.includes(foreignId))).toEqual([]);
    expect(
      screen.queryAllByTestId("native-action-verify").map((button) => button.dataset.actionId)
    ).not.toContain(foreignId);
    expect(
      screen
        .queryAllByTestId("native-action-confirm-unknown")
        .map((button) => button.dataset.actionId)
    ).not.toContain(foreignId);
  });

  it("清掉本地锚后服务端按窗过滤：B 窗不展示 A 窗的服务端行", async () => {
    // 模拟后端按 windowIdentity 过滤后的权威清单：B 窗只看到未归属旧账本行。
    serverRowsByWindow = {
      B: [{ actionId: legacyId, operation: "decide", state: "unconfirmed", runtimeDead: true }],
      A: [{ actionId: foreignId, operation: "decide", state: "unconfirmed", runtimeDead: true }],
    };
    // 清掉本地锚（只保留服务端发现路径）
    sessionStorage.removeItem(actionAnchorStorageKey(sessionId));
    render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="B" />);
    await waitFor(() =>
      expect(requests.some((request) => request.url.endsWith("/opencode/actions"))).toBe(true)
    );
    const listRequest = requests.find((request) => request.url.endsWith("/opencode/actions"));
    expect(new URLSearchParams(listRequest!.search).get("windowIdentity")).toBe("B");
    await screen.findAllByTestId("native-action-anchor");
    const ids = screen.queryAllByTestId("native-action-anchor").map((row) => row.dataset.actionId);
    expect(ids).toContain(legacyId);
    expect(ids).not.toContain(foreignId);
    expect(requests.filter((request) => request.url.includes(foreignId))).toEqual([]);
  });

  it("来源未知的旧账本独立保留并明确标识来源未知", async () => {
    render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="B" />);
    await waitFor(() =>
      expect(requests.some((request) => request.url.endsWith("/opencode/actions"))).toBe(true)
    );
    const row = (await screen.findAllByTestId("native-action-anchor")).find(
      (item) => item.dataset.actionId === legacyId
    );
    expect(row).toBeDefined();
    expect(within(row!).getByText(/来源未知|unknown (origin|source)/i)).toBeVisible();
    expect(JSON.parse(sessionStorage.getItem(actionAnchorStorageKey(sessionId))!)).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ actionId: legacyId, targetId: "legacy-permission" }),
        expect.objectContaining({ actionId: foreignId, windowIdentity: "A" }),
      ])
    );
  });
});
