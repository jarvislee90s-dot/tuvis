import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  deleteArchivedSession,
  fetchArchivedSessions,
  fetchFile,
  fetchHost,
  fetchSessionFiles,
  fetchSessions,
  pairWithPin,
  queueJump,
} from "@/mobile/api";

// setup.ts 的 msw server 会包一层全局 fetch；stub 覆盖其上，结束后还原防止泄漏到其他用例
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("mobile api", () => {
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
      vi.fn(async () => new Response(JSON.stringify({ files: [legacy, keyed], truncated: false })))
    );
    const result = await fetchSessionFiles("codex", "session", 200);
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
    expect(await fetchFile("session", result.files[0].path)).toEqual({
      kind: "text",
      content: "old",
      mime: "text/plain",
    });
    expect(previewFetch).toHaveBeenCalledWith("/m/api/v1/file?session_id=session&path=old.txt");
  });

  it("fetchSessionFiles 用 degraded 区分成功空表与拉取失败", async () => {
    // HTTP 非 2xx：degraded=true（空表不是权威名单）
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("no", { status: 500 }))
    );
    expect(await fetchSessionFiles("codex", "session", 200)).toEqual({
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
    expect(await fetchSessionFiles("codex", "session", 200)).toEqual({
      files: [],
      truncated: false,
      degraded: true,
    });

    // 成功空表：degraded=false（这才是权威的「没有文件」）
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(JSON.stringify({ files: [], truncated: false })))
    );
    expect(await fetchSessionFiles("codex", "session", 200)).toEqual({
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
    const r = await queueJump("sess-1", 7);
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
    const r = await queueJump("sess-1", 7);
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
    await queueJump("sess-1", 7);
    expect(JSON.parse(String((f.mock.calls[0][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      itemId: 7,
      interruptConfirmed: false,
    });
    await queueJump("sess-1", 7, true);
    expect(JSON.parse(String((f.mock.calls[1][1] as RequestInit).body))).toEqual({
      sessionId: "sess-1",
      itemId: 7,
      interruptConfirmed: true,
    });
  });

  it("fetchArchivedSessions 携带 days 且解析带 hostId 的载荷", async () => {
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
      await deleteArchivedSession("sess-1", hostId, { agentType: "codex", lastSeenAt: seen })
    ).toBe(2);
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?session_id=sess-1&expectedHostId=${hostId}&agent_type=codex&expected_last_seen=${encodeURIComponent(seen)}`,
      expect.objectContaining({ method: "DELETE" })
    );
    // projectPath 提供即参与条件；版本原文原样带在查询串里。
    await deleteArchivedSession("sess-1", hostId, {
      agentType: "codex",
      projectPath: "/tmp/proj",
      lastSeenAt: seen,
    });
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?session_id=sess-1&expectedHostId=${hostId}&agent_type=codex&project_path=%2Ftmp%2Fproj&expected_last_seen=${encodeURIComponent(seen)}`,
      expect.objectContaining({ method: "DELETE" })
    );
    // 批量清空同样要作用域声明（后端缺字段即 400 identity_required）。
    await deleteArchivedSession(undefined, hostId, { agentType: "all" });
    expect(f).toHaveBeenLastCalledWith(
      `/m/api/v1/sessions-archived/guarded?all=1&expectedHostId=${hostId}&agent_type=all`,
      expect.objectContaining({ method: "DELETE" })
    );
  });

  it("deleteArchivedSession 缺工具身份在本地即拒绝，不发 DELETE（I6 fail-closed）", async () => {
    const f = vi.fn(async () => new Response('{"ok":true,"deleted":0}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    await expect(deleteArchivedSession("sess-1", "host-api")).rejects.toMatchObject({
      status: 400,
      message: "identity_required",
    });
    await expect(deleteArchivedSession(undefined, "host-api")).rejects.toMatchObject({
      status: 400,
      message: "identity_required",
    });
    expect(f).not.toHaveBeenCalled();
  });
});
