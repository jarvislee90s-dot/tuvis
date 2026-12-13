// C04 / R05：C04 保护写端点的跨版本路由偏斜测试（仅测试，零生产改动）。
//
// 背景：C04 主机门只存在于新宿主。旧宿主会**忽略** JSON/查询串里的
// `expectedHostId`（或根本没有该字段）并照常执行旧路由上的动作。因此客户端只
// 携带 `expectedHostId` 还不够：
//
// 1. 每个 C04 保护写必须只尝试新受保护路由（`<legacy>/guarded`）；
// 2. 旧宿主未注册该子路由（403/404/405）时必须**失败关闭**，绝不回退旧路由；
// 3. 旧宿主因此零动作（假宿主记录 legacy 副作用，断言必须为空）；
// 4. 新宿主受保护路由正例必须执行一次，且请求携带发起时冻结的 hostId。
//
// 已由 `C04LegacyHostRouteSkew.test.tsx` 覆盖的四个端点（sessions-archived DELETE /
// session-close / session-hide / session-unhide）不在此重复。本文件补齐 C04 简报
// 范围内通用发送、队列操作、新建及会话恢复的写端点。
//
// 隔离性：fetch 假体代替真实宿主；不依赖 ~/.tuvis、真实网络或 Rust 服务。

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createSession,
  queueJump,
  queueRetract,
  rememberConfirmedHostId,
  resetConfirmedHostIdForTests,
  sessionOpen,
  sessionSend,
} from "@/mobile/api";

const HOST_A = "c04-write-route-host-a";
const SESSION_ID = "c04-write-route-session";
const ACTION_ID = "c04-write-route-action";
const REQUEST_ID = "c04-write-route-request";
type EndpointCategory = "发送" | "会话队列写" | "会话恢复" | "新建";

interface EndpointSpec {
  category: EndpointCategory;
  name: string;
  /** 旧宿主认识且会照常执行的原路由。 */
  legacyPath: string;
  /** 新宿主才注册的受保护路由；旧宿主应返回 403/404/405。 */
  guardedPath: string;
  /** 旧路由上若有副作用，假宿主记录到 legacyCalls；正例断言它为空。 */
  invoke: (hostId: string) => Promise<unknown>;
  /** 旧宿主成功执行旧路由时的响应（保证「回退」真的被执行，而不是因解析失败
   *  碰巧红——红证据必须是旧动作已发生）。 */
  legacyResponse: unknown;
  /** 新宿主受保护路由的响应（正例按原语义成功一次）。 */
  guardedResponse: unknown;
}

const ENDPOINTS: EndpointSpec[] = [
  // ---- 发送（注入写）----
  {
    category: "发送",
    name: "session-send",
    legacyPath: "/m/api/v1/session-send",
    guardedPath: "/m/api/v1/session-send/guarded",
    invoke: (hostId) =>
      sessionSend(SESSION_ID, "跨版本写测试", {
        actionId: ACTION_ID,
        expectedHostId: hostId,
        agentType: "claude",
      }),
    legacyResponse: { status: "delivered" },
    guardedResponse: { status: "delivered" },
  },

  // ---- 会话队列写 ----
  {
    category: "会话队列写",
    name: "session-queue/jump",
    legacyPath: "/m/api/v1/session-queue/jump",
    guardedPath: "/m/api/v1/session-queue/jump/guarded",
    invoke: (hostId) => queueJump(SESSION_ID, 7, false, hostId, "claude"),
    legacyResponse: { status: "delivered" },
    guardedResponse: { status: "delivered" },
  },
  {
    category: "会话队列写",
    name: "session-queue/retract",
    legacyPath: "/m/api/v1/session-queue/retract",
    guardedPath: "/m/api/v1/session-queue/retract/guarded",
    invoke: (hostId) => queueRetract(SESSION_ID, 7, hostId, "claude"),
    legacyResponse: { ok: true },
    guardedResponse: { ok: true },
  },

  // C04 简报不授权扩围到 Codex / ZCode 专用队列、控制和题卡写入。

  // ---- 会话恢复 ----
  {
    category: "会话恢复",
    name: "session-open",
    legacyPath: "/m/api/v1/session-open",
    guardedPath: "/m/api/v1/session-open/guarded",
    invoke: (hostId) => sessionOpen(SESSION_ID, { expectedHostId: hostId, agentType: "claude" }),
    legacyResponse: { status: "opening" },
    guardedResponse: { status: "opening" },
  },

  // ---- 新建 ----
  {
    category: "新建",
    name: "session-create",
    legacyPath: "/m/api/v1/session-create",
    guardedPath: "/m/api/v1/session-create/guarded",
    invoke: (hostId) =>
      createSession({
        tool: "claude",
        projectPath: "/tmp/c04-write-route",
        firstMessage: "跨版本写测试",
        expectedHostId: hostId,
        requestId: REQUEST_ID,
      }),
    legacyResponse: { taskId: 1 },
    guardedResponse: { taskId: 1 },
  },

  // C04 简报未纳入 Codex 审批应答与 session-approve 专项写入。
];

interface FetchCall {
  url: string;
  pathname: string;
  method: string;
  body: string;
  headers: string;
}

interface FakeHost {
  guardedCalls: FetchCall[];
  legacyCalls: FetchCall[];
  /** 版本协商允许的只读探针（如 GET /host）；不参与写路由断言。 */
  probeCalls: FetchCall[];
  unknownCalls: FetchCall[];
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function headersToText(headers: HeadersInit | undefined): string {
  if (headers === undefined) return "";
  if (typeof Headers !== "undefined" && headers instanceof Headers) {
    return JSON.stringify(Object.fromEntries(headers.entries()));
  }
  if (Array.isArray(headers)) return JSON.stringify(headers);
  return JSON.stringify(headers);
}

function recordCall(input: RequestInfo | URL, init: RequestInit | undefined): FetchCall {
  const raw = String(input);
  const url = new URL(raw, "http://localhost");
  return {
    url: raw,
    pathname: url.pathname,
    method: init?.method ?? "GET",
    body: typeof init?.body === "string" ? init.body : "",
    headers: headersToText(init?.headers),
  };
}

/**
 * 旧宿主假体：只认识 legacy 路由，照常执行并记录副作用；guarded 子路由未注册。
 * 新宿主假体：guarded 路由按原语义成功；legacy 也保留（模拟兼容入口），但正例
 * 断言必须零触达。
 */
function installFakeHost(kind: "old" | "new", endpoints: EndpointSpec[]): FakeHost {
  const endpointByGuardedPath = new Map(endpoints.map((e) => [e.guardedPath, e]));
  const endpointByLegacyPath = new Map(endpoints.map((e) => [e.legacyPath, e]));
  const host: FakeHost = {
    guardedCalls: [],
    legacyCalls: [],
    probeCalls: [],
    unknownCalls: [],
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const call = recordCall(input, init);
      // 版本协商的只读探针允许存在（新旧宿主都认识），但它不得替代写路由。
      if (call.method === "GET" && call.pathname === "/m/api/v1/host") {
        host.probeCalls.push(call);
        return jsonResponse({
          host: { hostId: HOST_A, name: "c04-fake-host", platform: "macos", version: "0.0.0" },
          enabledTools: [],
          installedTools: [],
        });
      }
      const endpoint = endpointByGuardedPath.get(call.pathname);
      if (endpoint !== undefined) {
        host.guardedCalls.push(call);
        if (kind === "old") {
          // 旧宿主未注册该子路径：gate 内层 fallback 的典型形态。
          return jsonResponse({ error: "unsupported_route" }, 403);
        }
        return jsonResponse(endpoint.guardedResponse, 200);
      }
      const legacyEndpoint = endpointByLegacyPath.get(call.pathname);
      if (legacyEndpoint !== undefined) {
        host.legacyCalls.push(call);
        // 关键威胁：旧宿主忽略 expectedHostId，照常执行旧动作。
        return jsonResponse(legacyEndpoint.legacyResponse, 200);
      }
      host.unknownCalls.push(call);
      return jsonResponse({ error: "not_found" }, 404);
    })
  );
  return host;
}

type Outcome = { kind: "resolved"; value: unknown } | { kind: "rejected"; error: unknown };

async function settle(promise: Promise<unknown>): Promise<Outcome> {
  try {
    return { kind: "resolved", value: await promise };
  } catch (error) {
    return { kind: "rejected", error };
  }
}

function rejectedStatus(outcome: Outcome): number | null {
  if (outcome.kind !== "rejected") return null;
  const status = (outcome.error as { status?: unknown } | null)?.status;
  return typeof status === "number" ? status : null;
}

/** hostId 可出现在 URL 查询串、JSON 正文或请求头——测试锁行为，不锁具体运输层。 */
function carriesHostId(call: FetchCall): boolean {
  return `${call.url}\n${call.body}\n${call.headers}`.includes(HOST_A);
}

function assertOnlyGuardedRoute(host: FakeHost, spec: EndpointSpec): void {
  expect(host.unknownCalls, "不得请求未登记路由").toEqual([]);
  expect(
    host.legacyCalls,
    `旧路由 ${spec.legacyPath} 会被旧宿主忽略 expectedHostId 并真正执行，禁止回退`
  ).toEqual([]);
  expect(host.guardedCalls, "必须恰好尝试一次受保护路由").toHaveLength(1);
  expect(host.guardedCalls[0].method, "写动作必须是 POST").toBe("POST");
  expect(host.guardedCalls[0].pathname).toBe(spec.guardedPath);
  expect(
    carriesHostId(host.guardedCalls[0]),
    `受保护请求必须携带发起时冻结的 hostId（实际：${host.guardedCalls[0].url} / ${host.guardedCalls[0].body} / ${host.guardedCalls[0].headers}）`
  ).toBe(true);
}

beforeEach(() => {
  resetConfirmedHostIdForTests();
  rememberConfirmedHostId(HOST_A);
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetConfirmedHostIdForTests();
});

describe("C04 跨版本写路由：旧宿主上零旧动作、失败关闭", () => {
  it.each(ENDPOINTS)("$category · $name：旧宿主拒绝 guarded 时不得回退 legacy", async (spec) => {
    const host = installFakeHost("old", ENDPOINTS);
    const outcome = await settle(spec.invoke(HOST_A));

    // 先看危险副作用：旧宿主的 legacy 路由若被触达，A 的旧确认已在 B 上生效。
    expect(host.legacyCalls, `旧宿主会执行 ${spec.legacyPath}；新客户端不得回退`).toEqual([]);
    expect(outcome, "旧宿主不支持受保护路由时必须失败关闭").toMatchObject({
      kind: "rejected",
    });
    expect(rejectedStatus(outcome)).toBeGreaterThanOrEqual(403);
    expect(rejectedStatus(outcome)).toBeLessThanOrEqual(405);

    assertOnlyGuardedRoute(host, spec);
  });
});

describe("C04 跨版本写路由：新宿主受保护路由正例", () => {
  it.each(ENDPOINTS)(
    "$category · $name：新宿主 guarded 路由执行一次且不触达 legacy",
    async (spec) => {
      const host = installFakeHost("new", ENDPOINTS);
      const outcome = await settle(spec.invoke(HOST_A));

      expect(host.legacyCalls, "正例也不得走旧路由").toEqual([]);
      expect(outcome, "受保护路由正例必须按原语义成功").toMatchObject({
        kind: "resolved",
      });
      assertOnlyGuardedRoute(host, spec);
    }
  );
});
