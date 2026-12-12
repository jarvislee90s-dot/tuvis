// C04 / R05：新客户端连接旧宿主的版本偏斜安全测试。
//
// 背景（旧宿主 = 尚未实现 C04 主机门的历史版本）：
// - 旧宿主的原 `DELETE /m/api/v1/sessions-archived` **忽略**查询串里的
//   `expectedHostId`——新客户端若仍走原路径，旧 A 的删除确认会在 B 上照常执行；
// - 旧宿主的原 `/session-close`、`/session-hide`、`/session-unhide` 同样忽略
//   JSON 正文里的 `expectedHostId`（serde 忽略未知字段）。
//
// 期望契约（本文件锁定的目标行为，当前生产实现尚未满足 → 先红灯）：
// 1. 破坏性动作只走「新受保护路由」（旧宿主未注册这些子路径，落 403/404/405）：
//      DELETE /m/api/v1/sessions-archived/guarded
//      POST   /m/api/v1/session-close/guarded
//      POST   /m/api/v1/session-hide/guarded
//      POST   /m/api/v1/session-unhide/guarded
// 2. 新受保护路由不被旧宿主支持时失败关闭（抛错），**绝不回退**原端点；
//    旧宿主的原 DELETE 因此零调用，B 的历史不会被 A 的旧确认删除。
// 3. 单删空 sessionId 在客户端即拒绝（400），不得被改写成 `all=1` 触发清空全部。
// 4. 新宿主支持受保护路由时按原语义成功一次（防止「一律失败」的假修复）。
//
// 独立文件：只新增测试，不改生产；旧宿主行为由 fetch 假体模拟，零真实后端。

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  closeSession,
  deleteArchivedSession,
  hideSession,
  resetConfirmedHostIdForTests,
  unhideSession,
} from "@/mobile/api";

const HOST_A = "c04-legacy-host-a";
const HOST_B = "c04-legacy-host-b";
const SESSION_ID = "c04-legacy-target";
/** T01：单删必须带用户确认的原记录版本（lastSeenAt 原文）。 */
const SEEN = "2026-12-01T00:00:00Z";

/** 新受保护路由（旧宿主不认识 → 403/404/405，新宿主实现后返回原语义）。 */
const GUARDED_ARCHIVE_DELETE = "/m/api/v1/sessions-archived/guarded";
const GUARDED_CLOSE = "/m/api/v1/session-close/guarded";
const GUARDED_HIDE = "/m/api/v1/session-hide/guarded";
const GUARDED_UNHIDE = "/m/api/v1/session-unhide/guarded";
const GUARDED_PATHS = new Set([
  GUARDED_ARCHIVE_DELETE,
  GUARDED_CLOSE,
  GUARDED_HIDE,
  GUARDED_UNHIDE,
]);

/** 旧宿主的原端点（只用于证明新客户端没有回退）。 */
const LEGACY_ARCHIVE_DELETE = "/m/api/v1/sessions-archived";
const LEGACY_ACTION_PATHS = new Map<string, string>([
  ["/m/api/v1/session-close", "close"],
  ["/m/api/v1/session-hide", "hide"],
  ["/m/api/v1/session-unhide", "unhide"],
]);

interface FetchCall {
  url: string;
  method: string;
  body?: string;
}

interface LegacyHostHarness {
  calls: FetchCall[];
  /** 旧 B 实际执行的删除目标（single=sessionId，clear=null）。红证据。 */
  legacyDeletes: Array<string | null>;
  /** 旧 B 实际执行的原端点动作（close/hide/unhide）。红证据。 */
  legacyActions: string[];
  /** 新受保护路由收到的请求（旧宿主回 403/404/405）。 */
  guardedCalls: FetchCall[];
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function urlOf(raw: string): URL {
  return new URL(raw, "http://localhost");
}

/** 执行并吞掉结果：失败断言先看副作用，再看「应拒绝」——红时第一现场是旧端点被调用。 */
async function settle<T>(
  promise: Promise<T>
): Promise<{ kind: "resolved"; value: T } | { kind: "rejected"; error: unknown }> {
  try {
    return { kind: "resolved", value: await promise };
  } catch (error) {
    return { kind: "rejected", error };
  }
}

function archivedPayload(hostId: string) {
  return {
    hostId,
    archived: [
      {
        sessionId: SESSION_ID,
        agentType: "codex",
        projectPath: "/tmp/c04-legacy",
        projectName: "c04-legacy",
        title: "旧宿主归档目标",
        lastStatus: "idle",
        lastSeenAt: "2026-12-01T00:00:00Z",
      },
    ],
    projects: ["c04-legacy"],
  };
}

/**
 * 旧宿主假体：**故意忽略** expectedHostId。
 * - 原 DELETE 收到任何 expectedHostId 都照单删除（模拟旧版 B 的危险行为）；
 * - 原 close/hide/unhide 忽略正文新增字段并返回成功；
 * - 新受保护路由未注册 → 由 `guardedStatus` 模拟旧宿主的拒绝形态。
 */
function installLegacyHostHarness(guardedStatus = 403): LegacyHostHarness {
  const harness: LegacyHostHarness = {
    calls: [],
    legacyDeletes: [],
    legacyActions: [],
    guardedCalls: [],
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const rawUrl = String(input);
      const method = init?.method ?? "GET";
      const url = urlOf(rawUrl);
      const call: FetchCall = {
        url: rawUrl,
        method,
        body: typeof init?.body === "string" ? init.body : undefined,
      };
      harness.calls.push(call);

      if (GUARDED_PATHS.has(url.pathname)) {
        harness.guardedCalls.push(call);
        // 旧宿主不认识这些子路径：nest 内层 fallback 为 403；也允许 404/405 形态。
        return jsonResponse({ error: "unsupported_route" }, guardedStatus);
      }

      if (url.pathname === "/m/api/v1/host") {
        return jsonResponse({
          host: {
            hostId: HOST_B,
            name: "legacy-B",
            platform: "macos",
            version: "0.4.1-legacy",
          },
          enabledTools: ["codex"],
          installedTools: ["codex"],
        });
      }

      // 旧宿主的原 DELETE：不读 expectedHostId，直接执行。
      if (url.pathname === LEGACY_ARCHIVE_DELETE && method === "DELETE") {
        harness.legacyDeletes.push(
          url.searchParams.get("all") === "1" ? null : url.searchParams.get("session_id")
        );
        return jsonResponse({ ok: true, deleted: 1 });
      }

      if (url.pathname === LEGACY_ARCHIVE_DELETE) {
        return jsonResponse(archivedPayload(HOST_B));
      }

      const legacyAction = LEGACY_ACTION_PATHS.get(url.pathname);
      if (legacyAction !== undefined) {
        // 旧宿主忽略正文里的 expectedHostId，照旧执行。
        harness.legacyActions.push(legacyAction);
        return jsonResponse({ ok: true });
      }

      return jsonResponse({ error: "not_found" }, 404);
    })
  );
  return harness;
}

/**
 * 支持新受保护路由的新宿主假体：按原语义执行并记录目标。
 * 用于正例，确保客户端不是「一律失败」。
 */
interface GuardedHostHarness {
  calls: FetchCall[];
  legacyDeletes: Array<string | null>;
  legacyActions: string[];
  guardedDeletes: Array<string | null>;
  guardedActions: string[];
}

function installGuardedHostHarness(): GuardedHostHarness {
  const harness: GuardedHostHarness = {
    calls: [],
    legacyDeletes: [],
    legacyActions: [],
    guardedDeletes: [],
    guardedActions: [],
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const rawUrl = String(input);
      const method = init?.method ?? "GET";
      const url = urlOf(rawUrl);
      const call: FetchCall = {
        url: rawUrl,
        method,
        body: typeof init?.body === "string" ? init.body : undefined,
      };
      harness.calls.push(call);

      if (url.pathname === GUARDED_ARCHIVE_DELETE && method === "DELETE") {
        harness.guardedDeletes.push(
          url.searchParams.get("all") === "1" ? null : url.searchParams.get("session_id")
        );
        return jsonResponse({ ok: true, deleted: 1 });
      }
      if (LEGACY_ARCHIVE_DELETE === url.pathname && method === "DELETE") {
        harness.legacyDeletes.push(
          url.searchParams.get("all") === "1" ? null : url.searchParams.get("session_id")
        );
        return jsonResponse({ ok: true, deleted: 1 });
      }

      const actionNames = new Map([
        [GUARDED_CLOSE, "close"],
        [GUARDED_HIDE, "hide"],
        [GUARDED_UNHIDE, "unhide"],
      ]);
      const guardedAction = actionNames.get(url.pathname);
      if (guardedAction !== undefined) {
        harness.guardedActions.push(guardedAction);
        return jsonResponse({ ok: true });
      }

      // 旧端点也照常接受（模拟新宿主仍保留旧客户端兼容入口）——正例断言不得触达它。
      const legacyAction = LEGACY_ACTION_PATHS.get(url.pathname);
      if (legacyAction !== undefined) {
        harness.legacyActions.push(legacyAction);
        return jsonResponse({ ok: true });
      }

      return jsonResponse({ error: "not_found" }, 404);
    })
  );
  return harness;
}

beforeEach(() => {
  resetConfirmedHostIdForTests();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("C04 新客户端 × 旧宿主：删除只走受保护路由", () => {
  it.each([403, 404, 405])(
    "旧宿主以 %s 拒绝受保护单删路由时，不回退原 DELETE（A 的旧确认不在 B 生效）",
    async (guardedStatus) => {
      const harness = installLegacyHostHarness(guardedStatus);

      // A 下建立的确认：携带 A 的稳定 hostId 与用户确认的原记录版本，旧 B 会忽略它。
      const outcome = await settle(
        deleteArchivedSession(SESSION_ID, {
          expectedHostId: HOST_A,
          agentType: "codex",
          lastSeenAt: SEEN,
        })
      );

      // 先看危险副作用：旧宿主的原 DELETE 若被触达，B 的历史已经被删。
      expect(
        harness.legacyDeletes,
        "旧宿主的原 DELETE 忽略 expectedHostId：回退它就会真的删掉 B 的历史"
      ).toEqual([]);
      expect(outcome, "受保护路由不被支持时必须失败关闭").toMatchObject({
        kind: "rejected",
        error: { status: guardedStatus },
      });

      expect(harness.guardedCalls, "必须恰好尝试一次新受保护路由").toHaveLength(1);
      const guarded = urlOf(harness.guardedCalls[0].url);
      expect(guarded.pathname).toBe(GUARDED_ARCHIVE_DELETE);
      expect(guarded.searchParams.get("session_id")).toBe(SESSION_ID);
      expect(guarded.searchParams.get("expectedHostId")).toBe(HOST_A);
      expect(guarded.searchParams.get("all"), "单删不得夹带 all=1").toBeNull();
      // I6：身份作用域必须在场（后端缺字段即 400，旧客户端的裸 session_id 形态
      // 不再可用）。
      expect(guarded.searchParams.get("agent_type")).toBe("codex");
    }
  );

  it("旧宿主拒绝受保护清空路由时，不回退原 DELETE（A 的旧确认不得清空 B）", async () => {
    const harness = installLegacyHostHarness(403);

    const outcome = await settle(
      deleteArchivedSession(undefined, { expectedHostId: HOST_A, agentType: "all" })
    );

    expect(harness.legacyDeletes, "清空确认不得回退旧宿主的原 DELETE").toEqual([]);
    expect(outcome).toMatchObject({
      kind: "rejected",
      error: { status: 403 },
    });

    expect(harness.guardedCalls).toHaveLength(1);
    const guarded = urlOf(harness.guardedCalls[0].url);
    expect(guarded.pathname).toBe(GUARDED_ARCHIVE_DELETE);
    expect(guarded.searchParams.get("all")).toBe("1");
    expect(guarded.searchParams.get("expectedHostId")).toBe(HOST_A);
    // I6：批量清空同样带作用域声明。
    expect(guarded.searchParams.get("agent_type")).toBe("all");
  });

  it("单删时 sessionId 为空串/空白：客户端拒绝，且绝不改写成 all=1", async () => {
    const harness = installLegacyHostHarness(403);

    for (const bad of ["", "   "]) {
      await expect(
        deleteArchivedSession(bad, { expectedHostId: HOST_A, agentType: "codex", lastSeenAt: SEEN })
      ).rejects.toMatchObject({
        status: 400,
      });
    }

    expect(harness.calls, "空 sessionId 必须在发请求前拒绝").toEqual([]);
    expect(
      harness.calls.some((call) => urlOf(call.url).searchParams.get("all") === "1"),
      "单删空 sessionId 不得变成清空全部"
    ).toBe(false);
  });
});

describe("C04 新客户端 × 旧宿主：close/hide/unhide 只走受保护路由", () => {
  it.each([
    ["closeSession", closeSession, GUARDED_CLOSE, "close"],
    ["hideSession", hideSession, GUARDED_HIDE, "hide"],
    ["unhideSession", unhideSession, GUARDED_UNHIDE, "unhide"],
  ] as const)(
    "%s 在旧宿主上只尝试受保护路由，不回退旧端点",
    async (_name, action, guardedPath, legacyAction) => {
      const harness = installLegacyHostHarness(403);

      const outcome = await settle(
        action(SESSION_ID, { expectedHostId: HOST_A, agentType: "codex" })
      );

      expect(
        harness.legacyActions,
        `旧宿主会忽略 expectedHostId 并执行 ${legacyAction}；不得回退旧端点`
      ).toEqual([]);
      expect(outcome).toMatchObject({
        kind: "rejected",
        error: { status: 403 },
      });

      expect(harness.guardedCalls, "必须恰好尝试一次新受保护路由").toHaveLength(1);
      const guarded = urlOf(harness.guardedCalls[0].url);
      expect(guarded.pathname).toBe(guardedPath);
      const body = JSON.parse(String(harness.guardedCalls[0].body)) as Record<string, unknown>;
      expect(body).toMatchObject({ sessionId: SESSION_ID, expectedHostId: HOST_A });
    }
  );
});

describe("C04 新客户端 × 新宿主：受保护路由正例", () => {
  it("新宿主支持受保护单删路由：删除一次且不触达原 DELETE", async () => {
    const harness = installGuardedHostHarness();

    const outcome = await settle(
      deleteArchivedSession(SESSION_ID, {
        expectedHostId: HOST_A,
        agentType: "codex",
        lastSeenAt: SEEN,
      })
    );

    expect(harness.legacyDeletes, "正例也不得走旧路径").toEqual([]);
    expect(outcome).toEqual({ kind: "resolved", value: 1 });
    expect(harness.guardedDeletes).toEqual([SESSION_ID]);
  });

  it("新宿主支持受保护 close/hide/unhide 路由：各执行一次", async () => {
    const harness = installGuardedHostHarness();

    const outcomes = [
      await settle(closeSession(SESSION_ID, { expectedHostId: HOST_A, agentType: "codex" })),
      await settle(hideSession(SESSION_ID, { expectedHostId: HOST_A, agentType: "codex" })),
      await settle(unhideSession(SESSION_ID, { expectedHostId: HOST_A, agentType: "codex" })),
    ];

    expect(harness.legacyActions, "正例也不得走旧端点").toEqual([]);
    expect(outcomes).toEqual([
      { kind: "resolved", value: undefined },
      { kind: "resolved", value: undefined },
      { kind: "resolved", value: undefined },
    ]);
    expect(harness.guardedActions).toEqual(["close", "hide", "unhide"]);
  });
});
