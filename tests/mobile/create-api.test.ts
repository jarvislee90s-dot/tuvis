import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  createSession,
  fetchCreateProjects,
  fetchCreateStatus,
  sessionOpen,
} from "@/mobile/api";

// setup.ts 的 msw server 会包一层全局 fetch；stub 覆盖其上，结束后还原防止泄漏到其他用例
afterEach(() => {
  vi.unstubAllGlobals();
});

/** 取 mock fetch 第 n 次调用的请求体 JSON（形态断言用） */
function bodyOf(f: ReturnType<typeof vi.fn>, n = 0): Record<string, unknown> {
  const init = f.mock.calls[n]?.[1] as RequestInit | undefined;
  return JSON.parse(String(init?.body)) as Record<string, unknown>;
}

describe("fetchCreateProjects（C10 新建会话目标目录候选）", () => {
  it("默认 days=7，解析 projects 载荷（camelCase 四字段逐项断言）", async () => {
    const payload = {
      projects: [
        {
          path: "E:\\proj\\alpha",
          lastActiveAt: "2026-10-02T03:00:00Z",
          tools: ["claude", "codex"],
          activeTools: ["claude"],
        },
      ],
    };
    const f = vi.fn(async () => new Response(JSON.stringify(payload), { status: 200 }));
    vi.stubGlobal("fetch", f);
    const p = await fetchCreateProjects();
    expect(f).toHaveBeenCalledWith("/m/api/v1/create-projects?days=7");
    expect(p?.projects).toHaveLength(1);
    expect(p?.projects[0].path).toBe("E:\\proj\\alpha");
    expect(p?.projects[0].lastActiveAt).toBe("2026-10-02T03:00:00Z");
    expect(p?.projects[0].tools).toEqual(["claude", "codex"]);
    expect(p?.projects[0].activeTools).toEqual(["claude"]);
  });

  it("自定义 days 透传查询串", async () => {
    const f = vi.fn(async () => new Response('{"projects":[]}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    const p = await fetchCreateProjects(30);
    expect(f).toHaveBeenCalledWith("/m/api/v1/create-projects?days=30");
    expect(p?.projects).toEqual([]);
  });

  it("403 → null（设备失效回配对页，fetchArchivedSessions 同口径）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 403 }))
    );
    expect(await fetchCreateProjects()).toBeNull();
  });

  it("500 → 抛 ApiError(500)（非 403 失败不静默）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"internal"}', { status: 500 }))
    );
    const err = await fetchCreateProjects().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(500);
  });

  it("网络异常 → 抛 ApiError(status=null)", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    const err = await fetchCreateProjects().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBeNull();
  });
});

describe("R08 原请求持久身份", () => {
  it("创建受理保留 requestId，查询按 requestId 而非可复用数字 taskId", async () => {
    const f = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        expect(url).toBe(
          "/m/api/v1/session-create/status?requestId=req-original&expectedHostId=host-a-stable&tool=claude&projectPath=%2Ftmp%2Fp"
        );
        return new Response(
          JSON.stringify({
            requestId: "req-original",
            taskId: 1,
            phase: "done",
            detail: null,
            sessionId: "sess-original",
            spawnedPid: 42,
          }),
          { status: 200 }
        );
      }
      return new Response(
        JSON.stringify({ taskId: 1, requestId: "req-original", hasActiveSession: false }),
        { status: 200 }
      );
    });
    vi.stubGlobal("fetch", f);
    const accepted = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
      requestId: "req-original",
    });
    expect(accepted).toMatchObject({ requestId: "req-original", taskId: 1 });
    await fetchCreateStatus("req-original", {
      expectedHostId: "host-a-stable",
      tool: "claude",
      projectPath: "/tmp/p",
    });
  });

  it("R08：原任务查询同时绑定 expectedHostId 与工具，不能只凭 requestId 认领", async () => {
    const f = vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            requestId: "req-original",
            taskId: 1,
            tool: "claude",
            projectPath: "/tmp/p",
            phase: "done",
            detail: null,
            sessionId: "sess-original",
            spawnedPid: 42,
          }),
          { status: 200 }
        )
    );
    vi.stubGlobal("fetch", f);
    await fetchCreateStatus("req-original", {
      expectedHostId: "host-a-stable",
      tool: "claude",
      projectPath: "/tmp/p",
    });
    const url = new URL(String(f.mock.calls[0][0]), "http://localhost");
    expect(url.searchParams.get("requestId")).toBe("req-original");
    expect(url.searchParams.get("expectedHostId")).toBe("host-a-stable");
    expect(url.searchParams.get("tool")).toBe("claude");
    expect(url.searchParams.get("projectPath")).toBe("/tmp/p");
  });
});

describe("R05 原会话恢复目标", () => {
  it("恢复写请求同时携带核对 hostId 与原工具身份", async () => {
    const f = vi.fn(async () => new Response('{"status":"opening"}', { status: 200 }));
    vi.stubGlobal("fetch", f);
    await sessionOpen("dead-1", { expectedHostId: "host-a-stable", agentType: "codex" });
    expect(bodyOf(f)).toEqual({
      sessionId: "dead-1",
      abandon: false,
      expectedHostId: "host-a-stable",
      agentType: "codex",
    });
  });
});

describe("createSession（C10 新建会话投递）", () => {
  it("未知主机时拒绝创建且不发送请求", async () => {
    const f = vi.fn();
    vi.stubGlobal("fetch", f);
    for (const expectedHostId of [undefined, "", "   "]) {
      expect(
        await createSession({ tool: "claude", projectPath: "/tmp/p", expectedHostId })
      ).toEqual({
        kind: "host_changed",
      });
    }
    expect(f).not.toHaveBeenCalled();
  });

  it("R05：核对时的 hostId 随创建写请求上行，不能用 origin/凭据代替", async () => {
    const f = vi.fn(
      async () => new Response('{"taskId":7,"hasActiveSession":false}', { status: 200 })
    );
    vi.stubGlobal("fetch", f);
    await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    });
    expect(bodyOf(f)).toMatchObject({ expectedHostId: "host-a-stable" });
  });

  it("成功 200 透传 taskId/hasActiveSession，请求体 camelCase 逐键", async () => {
    const f = vi.fn(
      async () => new Response('{"taskId":7,"hasActiveSession":true}', { status: 200 })
    );
    vi.stubGlobal("fetch", f);
    const r = await createSession({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      firstMessage: "hi",
      expectedHostId: "host-a-stable",
    });
    expect(r).toEqual({ taskId: 7, hasActiveSession: true });
    expect(f).toHaveBeenCalledWith(
      "/m/api/v1/session-create/guarded",
      expect.objectContaining({
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          tool: "claude",
          projectPath: "E:\\proj\\alpha",
          firstMessage: "hi",
          expectedHostId: "host-a-stable",
        }),
      })
    );
  });

  it("firstMessage 缺省 → 请求体不含该键（后端缺省探针 hi）", async () => {
    const f = vi.fn(
      async () => new Response('{"taskId":1,"hasActiveSession":false}', { status: 200 })
    );
    vi.stubGlobal("fetch", f);
    await createSession({ tool: "codex", projectPath: "/tmp/p", expectedHostId: "host-a-stable" });
    const body = bodyOf(f);
    expect(body).toEqual({ tool: "codex", projectPath: "/tmp/p", expectedHostId: "host-a-stable" });
    expect("firstMessage" in body).toBe(false);
  });

  it("200 回执非 JSON → 抛 ApiError（不得当作已受理回执）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("not-json", { status: 200 }))
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(200);
  });

  it("200 回执 JSON 但缺合法 taskId（{}）→ 抛 ApiError（不返回残缺回执）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("{}", { status: 200 }))
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(200);
    expect((err as ApiError).data).toEqual({});
  });

  it("200 回执同时带合法 taskId 与 kind → 抛 ApiError（异常 2xx 不得进进度态）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"taskId":7,"kind":"bad_request"}', { status: 200 }))
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(200);
    expect((err as ApiError).data).toEqual({ taskId: 7, kind: "bad_request" });
  });

  it("200 回执 taskId 非正整数（0 / 字符串 / 浮点）→ 抛 ApiError", async () => {
    for (const body of ['{"taskId":0}', '{"taskId":"7"}', '{"taskId":1.5}']) {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => new Response(body, { status: 200 }))
      );
      const err = await createSession({
        tool: "claude",
        projectPath: "/tmp/p",
        expectedHostId: "host-a-stable",
      }).catch((e: unknown) => e);
      expect(err).toBeInstanceOf(ApiError);
      expect((err as ApiError).status).toBe(200);
    }
  });

  it("400 + reasonCode → {kind:'bad_request', reasonCode}（工具门/路径码/建目录失败分診）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response('{"error":"bad_request","reasonCode":"tool_unavailable"}', {
            status: 400,
          })
      )
    );
    expect(
      await createSession({
        tool: "claude",
        projectPath: "/tmp/p",
        expectedHostId: "host-a-stable",
      })
    ).toEqual({
      kind: "bad_request",
      reasonCode: "tool_unavailable",
    });
  });

  it("400 无 reasonCode（超长入参等裸 bad_request）→ {kind:'bad_request'} 且 reasonCode 缺省", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"bad_request"}', { status: 400 }))
    );
    const r = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    });
    expect(r).toEqual({ kind: "bad_request" });
    expect((r as { reasonCode?: string }).reasonCode).toBeUndefined();
  });

  it.each(["same-request", "other-request"])(
    "只接受绑定本次 Windows 创建的起窗前拒绝证据（%s）",
    async (requestId) => {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () =>
          Response.json(
            {
              error: "bad_request",
              reasonCode: "not_absolute",
              requestId,
              retryableBeforeLaunch: true,
            },
            { status: 400 }
          )
        )
      );
      const result = await createSession({
        tool: "opencode",
        projectPath: "relative",
        requestId: "same-request",
        expectedHostId: "host-a-stable",
      });
      expect(result).toEqual({
        kind: "bad_request",
        reasonCode: "not_absolute",
        ...(requestId === "same-request" ? { retryableBeforeLaunch: true } : {}),
      });
    }
  );

  it("409 → {kind:'conflict'}（全局单飞占用，不抛异常）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"conflict"}', { status: 409 }))
    );
    expect(
      await createSession({
        tool: "claude",
        projectPath: "/tmp/p",
        expectedHostId: "host-a-stable",
      })
    ).toEqual({
      kind: "conflict",
    });
  });

  it("409 OC_LEGACY_DISABLED → {kind:'conflict', reasonCode, reason}（策略门拒绝分診，H14 O1）", async () => {
    // 实测形态（H14 §3.2）：reason 带「OC_LEGACY_DISABLED: 」机器前缀——上屏分診在
    // 面板层按码走 i18n，api 层只负责把字段带出（与 400 同构）
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              error: "OC_LEGACY_DISABLED",
              reasonCode: "OC_LEGACY_DISABLED",
              reason: "OC_LEGACY_DISABLED: OpenCode 当前仅允许原生交互，旧终端交互已停用",
            }),
            { status: 409 }
          )
      )
    );
    const r = await createSession({
      tool: "opencode",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
      requestId: "req-policy",
    });
    expect(r).toEqual({
      kind: "conflict",
      reasonCode: "OC_LEGACY_DISABLED",
      reason: "OC_LEGACY_DISABLED: OpenCode 当前仅允许原生交互，旧终端交互已停用",
    });
  });

  it("403 → 抛 ApiError(403)（设备失效，非 400/409 走既有 POST 异常惯例）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"forbidden"}', { status: 403 }))
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(403);
    expect((err as ApiError).data).toEqual({ error: "forbidden" });
  });

  it("500 → 抛 ApiError(500)（错误体解析进 data）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"internal"}', { status: 500 }))
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(500);
  });

  it("网络异常 → 抛 ApiError(status=null)", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    const err = await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBeNull();
  });

  it("R05：核对后创建必须携带确认时的 expectedHostId", async () => {
    const f = vi.fn(
      async () => new Response('{"taskId":7,"hasActiveSession":false}', { status: 200 })
    );
    vi.stubGlobal("fetch", f);
    await createSession({
      tool: "claude",
      projectPath: "/tmp/p",
      expectedHostId: "host-a-stable-id",
    });
    expect(bodyOf(f)).toMatchObject({ expectedHostId: "host-a-stable-id" });
  });
});

describe("fetchCreateStatus（C10 新建任务进度轮询）", () => {
  it("200 透传四字段（运行中：detail 有值、sessionId/spawnedPid 未定）", async () => {
    const f = vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            phase: "injecting_first",
            detail: "已注入首句，等待物化",
            sessionId: null,
            spawnedPid: 4242,
          }),
          { status: 200 }
        )
    );
    vi.stubGlobal("fetch", f);
    const s = await fetchCreateStatus(7, {
      expectedHostId: "host-a",
      tool: "opencode",
      projectPath: "C:/proj",
      requestId: "req-window",
    });
    expect(f).toHaveBeenCalledWith(
      "/m/api/v1/session-create/status?taskId=7&requestId=req-window&expectedHostId=host-a&tool=opencode&projectPath=C%3A%2Fproj"
    );
    expect(s).toEqual({
      phase: "injecting_first",
      detail: "已注入首句，等待物化",
      sessionId: null,
      spawnedPid: 4242,
    });
  });

  it("200 done 终态：sessionId 落地", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              phase: "done",
              detail: null,
              sessionId: "sess-9",
              spawnedPid: 4242,
            }),
            { status: 200 }
          )
      )
    );
    const s = await fetchCreateStatus(1, {
      expectedHostId: "host-a",
      tool: "opencode",
      projectPath: "C:/proj",
      requestId: "req-window",
    });
    expect(s).toEqual({ phase: "done", detail: null, sessionId: "sess-9", spawnedPid: 4242 });
  });

  // C05：状态查询必须原样透传「双路径 + 待核对」三字段——前端据此决定是否
  // 允许自动导航；缺失/篡改会让待核对被当成完成。
  it("C05：200 透传 requestId/tool/projectPath/hostPath/uncertain（双路径分开，待核对可见）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              requestId: "req-c05",
              taskId: 3,
              tool: "claude",
              projectPath: "E:/Proj/Alpha",
              hostPath: "E:\\Proj\\Alpha",
              phase: "failed",
              detail: "结果待核对",
              sessionId: null,
              spawnedPid: 4242,
              uncertain: true,
            }),
            { status: 200 }
          )
      )
    );
    const s = await fetchCreateStatus("req-c05", {
      expectedHostId: "host-a",
      tool: "claude",
      projectPath: "E:/Proj/Alpha",
    });
    expect(s).toMatchObject({
      requestId: "req-c05",
      tool: "claude",
      // 原提交串与宿主实际目录保持分开，不得互相顶替
      projectPath: "E:/Proj/Alpha",
      hostPath: "E:\\Proj\\Alpha",
      phase: "failed",
      uncertain: true,
      sessionId: null,
    });
    const url = String(
      (vi.mocked(fetch) as unknown as { mock: { calls: unknown[][] } }).mock.calls[0][0]
    );
    const q = new URL(url, "http://localhost").searchParams;
    expect(q.get("requestId")).toBe("req-c05");
    expect(q.get("expectedHostId")).toBe("host-a");
    expect(q.get("tool")).toBe("claude");
    // 身份核对只认原提交串（不是 hostPath）
    expect(q.get("projectPath")).toBe("E:/Proj/Alpha");
  });

  it("404 → {kind:'no_task'}（任务失效/主机重启，引导重试）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"no_task"}', { status: 404 }))
    );
    expect(
      await fetchCreateStatus(999, {
        expectedHostId: "host-a",
        tool: "opencode",
        projectPath: "C:/proj",
        requestId: "req-window",
      })
    ).toEqual({ kind: "no_task" });
  });

  it("500 → 抛 ApiError(500)", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response('{"error":"internal"}', { status: 500 }))
    );
    const err = await fetchCreateStatus(7, {
      expectedHostId: "host-a",
      tool: "opencode",
      projectPath: "C:/proj",
      requestId: "req-window",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(500);
  });

  it("网络异常 → 抛 ApiError(status=null)", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("network down");
      })
    );
    const err = await fetchCreateStatus(7, {
      expectedHostId: "host-a",
      tool: "opencode",
      projectPath: "C:/proj",
      requestId: "req-window",
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBeNull();
  });
});

describe("新建请求未查到时的身份核对", () => {
  afterEach(() => vi.unstubAllGlobals());
  it.each([
    [404, "<html>proxy</html>", false],
    [404, JSON.stringify({ error: "no_task", requestId: "other" }), false],
    [404, JSON.stringify({ error: "other", requestId: "original" }), false],
    [404, JSON.stringify({ error: "no_task", requestId: "original" }), true],
  ] as const)("HTTP %i %s", async (status, body, verified) => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(body, { status }))
    );
    const result = await fetchCreateStatus("original", {
      expectedHostId: "host",
      tool: "antigravity",
      projectPath: "/tmp",
    });
    expect(result).toEqual(
      verified ? { kind: "no_task", verifiedRequestId: "original" } : { kind: "no_task" }
    );
  });
});
