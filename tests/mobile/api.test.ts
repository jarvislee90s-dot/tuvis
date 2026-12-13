import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  deleteArchivedSession,
  fetchArchivedSessions,
  fetchFile,
  fetchHost,
  fetchSessionFiles,
  fetchSessions,
  isPositiveQueueItemId,
  pairWithPin,
  queueJump,
  sessionSend,
} from "@/mobile/api";

// setup.ts 的 msw server 会包一层全局 fetch；stub 覆盖其上，结束后还原防止泄漏到其他用例
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("mobile api", () => {
  const identity = { expectedHostId: "host-api", agentType: "codex" };
  it("队列条目身份只接受正安全整数，避免超安全范围数字碰撞", () => {
    expect(isPositiveQueueItemId(1)).toBe(true);
    expect(isPositiveQueueItemId(Number.MAX_SAFE_INTEGER)).toBe(true);
    for (const id of [undefined, null, 0, -1, 1.5, Infinity, Number.MAX_SAFE_INTEGER + 1, "7"]) {
      expect(isPositiveQueueItemId(id)).toBe(false);
    }
    expect(Number.MAX_SAFE_INTEGER + 1).toBe(Number.MAX_SAFE_INTEGER + 2);
  });

  it("fetchSessionFiles 兼容旧载荷并透传新 fileKey", async () => {
    const legacy = {
      path: "old.txt",
      lastSeq: 1,
      lastTs: null,
      hits: 1,
      modified: false,
      origin: "tool_read",
    };
    const keyed = { ...legacy, path: "new.txt", fileKey: "/project/new.txt" };
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              hostId: identity.expectedHostId,
              files: [legacy, keyed],
              truncated: false,
            })
          )
      )
    );
    const result = await fetchSessionFiles("codex", "session", 200, identity);
    expect(result.files[0].path).toBe("old.txt");
    expect(result.files[0].fileKey).toBeUndefined();
    expect(result.files[1].fileKey).toBe("/project/new.txt");
    const previewFetch = vi.fn(
      async () =>
        new Response(JSON.stringify({ content: "old", mime: "text/plain" }), {
          headers: { "content-type": "application/json" },
        })
    );
    vi.stubGlobal("fetch", previewFetch);
    expect(await fetchFile("session", result.files[0].path, { identity })).toEqual({
      kind: "text",
      content: "old",
      mime: "text/plain",
    });
    expect(previewFetch).toHaveBeenCalledWith(
      "/m/api/v1/file?session_id=session&path=old.txt&expected_host_id=host-api&agent_type=codex",
      expect.objectContaining({ redirect: "error" })
    );
  });

  it("fetchSessionFiles 用 degraded 区分成功空表与拉取失败", async () => {
    // HTTP 非 2xx：degraded=true（空表不是权威名单）
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("no", { status: 500 }))
    );
    expect(await fetchSessionFiles("codex", "session", 200, identity)).toEqual({
      files: [],
      truncated: false,
      degraded: true,
    });

    // 网络异常：同样 degraded=true
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    expect(await fetchSessionFiles("codex", "session", 200, identity)).toEqual({
      files: [],
      truncated: false,
      degraded: true,
    });

    // 成功空表：degraded=false（这才是权威的「没有文件」）
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ hostId: identity.expectedHostId, files: [], truncated: false })
          )
      )
    );
    expect(await fetchSessionFiles("codex", "session", 200, identity)).toEqual({
      files: [],
      truncated: false,
      degraded: false,
    });
  });

  it("pairWithPin POST /pair/pin 携带 pin，成功透传 ok", async () => {
    const f = vi.fn(async () => new Response('{"ok":true}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    expect((await pairWithPin("4827")).ok).toBe(true);
    expect(f).toHaveBeenCalledWith(
      "/m/api/v1/pair/pin",
      expect.objectContaining({
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ pin: "4827" }),
      })
    );
  });

  it("pairWithPin 错误体 JSON 挂到 ApiError.data（error/remaining/retryAfter 分診依据）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"invalid_pin","remaining":2}', { status: 401 }))
    );
    const err = await pairWithPin("0000").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(401);
    expect((err as ApiError).data).toEqual({ error: "invalid_pin", remaining: 2 });
  });

  it("pairWithPin 网络异常 → ApiError status=null（PairPage 网络文案分診依据）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    const err = await pairWithPin("4827").catch((e: unknown) => e);
    expect((err as ApiError).status).toBeNull();
  });

  it("403 返回 null 触发回配对页", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 403 }))
    );
    expect(await fetchSessions()).toBeNull();
  });

  it("fetchSessions 遇到 503 抛出带状态码的 ApiError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"snapshot_unavailable"}', { status: 503 }))
    );
    const error = await fetchSessions().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).status).toBe(503);
  });

  it("fetchHost GET /m/api/v1/host，透传载荷；403 同样返回 null（设备失效语义一致）", async () => {
    const host = {
      host: { name: "JARVIS-Win", platform: "windows", version: "0.4.1" },
      enabledTools: ["claude"],
    };
    const f = vi.fn(async () => new Response(JSON.stringify(host), { status: 200 }));
    vi.stubGlobal("fetch", f);
    expect(await fetchHost<typeof host>()).toEqual(host);
    expect(f).toHaveBeenCalledWith("/m/api/v1/host");

    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 403 }))
    );
    expect(await fetchHost()).toBeNull();
  });

  it("queueJump 200 queued 回执透传（F7④：守卫忙 / Deferred / Suspended 排队语义，与后端契约对齐）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(JSON.stringify({ status: "queued", itemId: 7, position: 2 }), {
            status: 200,
          })
      )
    );
    const r = await queueJump("sess-1", 7, undefined, identity.expectedHostId, identity.agentType);
    // queued 变体必须携带 itemId/position（类型层契约）；运行期透传校验
    if (r.status === "queued") {
      expect(r.itemId).toBe(7);
      expect(r.position).toBe(2);
    } else {
      throw new Error("queued 变体丢失：回执未按排队语义透传");
    }
  });

  it("queueJump 200 unavailable 回执透传（F03：未证实回合已停/目标已变，非失败）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              status: "unavailable",
              itemId: 7,
              position: 1,
              reason: "stop_unconfirmed",
            }),
            { status: 200 }
          )
      )
    );
    const r = await queueJump("sess-1", 7, undefined, identity.expectedHostId, identity.agentType);
    if (r.status === "unavailable") {
      expect(r.itemId).toBe(7);
      expect(r.position).toBe(1);
      expect(r.reason).toBe("stop_unconfirmed");
    } else {
      throw new Error("unavailable 变体丢失：回执未按不可用语义透传");
    }
  });

  it("queueJump 请求体携带 interruptConfirmed（缺省 false，确认后 true）", async () => {
    const f = vi.fn(
      async (_url: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ status: "delivered" }), { status: 200 })
    );
    vi.stubGlobal("fetch", f);
    await queueJump("sess-1", 7, undefined, identity.expectedHostId, identity.agentType);
    expect(JSON.parse(String((f.mock.calls[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      itemId: 7,
      ...identity,
      interruptConfirmed: false,
    });
    await queueJump("sess-1", 7, true, identity.expectedHostId, identity.agentType);
    expect(JSON.parse(String((f.mock.calls[1][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      itemId: 7,
      ...identity,
      interruptConfirmed: true,
    });
  });

  it.each([
    ["sessionSend", () => sessionSend("sess-1", "消息", identity)],
    [
      "queueJump",
      () => queueJump("sess-1", 7, undefined, identity.expectedHostId, identity.agentType),
    ],
  ])("%s 透传 HTTP 200 unknown 的条目身份和错误", async (_name, request) => {
    const receipt = { status: "unknown", itemId: 7, error: "delivery_unknown" };
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json(receipt))
    );
    expect(await request()).toEqual(receipt);
  });

  it("并发发送的乱序响应分别归属原调用，不自动重发未知结果", async () => {
    const pending: Array<(response: Response) => void> = [];
    const fetchStub = vi.fn(
      (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Promise<Response>((resolve) => pending.push(resolve))
    );
    vi.stubGlobal("fetch", fetchStub);
    const first = sessionSend("session-A", "消息 A", identity);
    const second = sessionSend("session-B", "消息 B", identity);
    expect(fetchStub).toHaveBeenCalledTimes(2);
    expect(JSON.parse(String((fetchStub.mock.calls[0][1] as RequestInit).body))).toMatchObject({
      sessionId: "session-A",
      text: "消息 A",
    });
    expect(JSON.parse(String((fetchStub.mock.calls[1][1] as RequestInit).body))).toMatchObject({
      sessionId: "session-B",
      text: "消息 B",
    });
    pending[1](Response.json({ status: "delivered" }));
    expect(await second).toMatchObject({ status: "delivered" });
    pending[0](Response.json({ status: "unknown", itemId: 7, error: "delivery_unknown" }));
    expect(await first).toMatchObject({ status: "unknown", itemId: 7 });
    expect(fetchStub).toHaveBeenCalledTimes(2);
  });

  it("未确认主机或工具不得发出请求", async () => {
    const stub = vi.fn();
    vi.stubGlobal("fetch", stub);
    await expect(
      sessionSend("shared-sid", "消息", { ...identity, agentType: "" })
    ).rejects.toMatchObject({ reasonCode: "agent_type_required" });
    await expect(
      sessionSend("shared-sid", "消息", { ...identity, expectedHostId: "" })
    ).rejects.toMatchObject({ reasonCode: "host_required" });
    expect(stub).not.toHaveBeenCalled();
  });

  it("旧客户端遇到多工具歧义时透传拒绝，不自动重发", async () => {
    const fetchStub = vi.fn(async () =>
      Response.json({ error: "ambiguous_session" }, { status: 409 })
    );
    vi.stubGlobal("fetch", fetchStub);
    const error = await sessionSend("shared-sid", "消息", identity).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).status).toBe(409);
    expect((error as ApiError).data).toEqual({ error: "ambiguous_session" });
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  // 待接线：普通发送目前没有可验证的服务端持久 scope / idempotency 契约。
  it.todo("跨重挂及存储丢失的同一动作由后端按目标作用域持久去重");

  it("fetchArchivedSessions 携带 days 且解析载荷", async () => {
    const f = vi.fn(
      async () =>
        new Response(JSON.stringify({ hostId: "host-list", archived: [], projects: ["p1"] }), {
          status: 200,
          headers: { "content-type": "application/json" },
        })
    );
    vi.stubGlobal("fetch", f);
    const p = await fetchArchivedSessions(7);
    expect(f).toHaveBeenCalledWith("/m/api/v1/sessions-archived?days=7");
    expect(p?.hostId).toBe("host-list");
    expect(p?.projects).toEqual(["p1"]);
  });

  it("fetchArchivedSessions 403 → null（回配对页口径与 fetchSessions 一致）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 403 }))
    );
    expect(await fetchArchivedSessions(1)).toBeNull();
  });

  it("deleteArchivedSession 带 id 走单条、缺省走 all=1，均走受保护路由并携带 hostId + 身份", async () => {
    const f = vi.fn(async () => new Response('{"ok":true,"deleted":2}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    const hostId = "host-api";
    // T01：单删必须带用户确认的原记录版本（lastSeenAt 原文，不做格式转换）。
    const seen = "2026-11-30T00:00:00Z";
    // I6：单删必须带工具身份（agent_type 可被生产注册路径原地改写，裸 id 会误删新行）。
    expect(
      await deleteArchivedSession("sess-1", {
        expectedHostId: hostId,
        agentType: "codex",
        lastSeenAt: seen,
      })
    ).toBe(2);
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?session_id=sess-1&expectedHostId=${hostId}&agent_type=codex&expected_last_seen=${encodeURIComponent(seen)}`,
      expect.objectContaining({ method: "DELETE" })
    );
    // projectPath 提供即参与条件；版本原文原样带在查询串里。
    await deleteArchivedSession("sess-1", {
      expectedHostId: hostId,
      agentType: "codex",
      projectPath: "/tmp/proj",
      lastSeenAt: seen,
    });
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?session_id=sess-1&expectedHostId=${hostId}&agent_type=codex&project_path=%2Ftmp%2Fproj&expected_last_seen=${encodeURIComponent(seen)}`,
      expect.objectContaining({ method: "DELETE" })
    );
    // 批量清空同样要作用域声明（后端缺字段即 400 identity_required）。
    await deleteArchivedSession(undefined, { expectedHostId: hostId, agentType: "all" });
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?all=1&expectedHostId=${hostId}&agent_type=all`,
      expect.objectContaining({ method: "DELETE" })
    );
  });

  it("deleteArchivedSession 缺工具身份在本地即拒绝，不发 DELETE（I6 fail-closed）", async () => {
    const f = vi.fn(async () => new Response('{"ok":true,"deleted":0}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    await expect(
      deleteArchivedSession("sess-1", { expectedHostId: "host-api", agentType: "" })
    ).rejects.toMatchObject({
      status: 400,
      message: "identity_required",
    });
    await expect(
      deleteArchivedSession(undefined, { expectedHostId: "host-api", agentType: "" })
    ).rejects.toMatchObject({
      status: 400,
      message: "identity_required",
    });
    expect(f).not.toHaveBeenCalled();
  });
});
