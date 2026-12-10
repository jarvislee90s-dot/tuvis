import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import Board from "@/mobile/Board";
import CreateSessionSheet from "@/mobile/CreateSessionSheet";
import { MockEventSource } from "./eventSourceMock";
import type { CreateProjectView } from "@/mobile/api";
import type { OpenCodeCreateReceipt } from "@/mobile/opencodeNativeApi";
import type { Session } from "@/types/session";

// 文案走 mobile.* 双语键后按 zh 断言（Board.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：jsdom 默认 en-US 会在语言重评估时翻回 en——浏览器
// 语言一并钉到 zh（language-toggle 同款）
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// C11：新建会话 UI（表单 + 进度 + 跳转）。fetch 全量 stub（盖过 setup.ts 的 msw），
// 按 URL 分路到 create-projects / session-create / session-create/status 三族端点
// （判序：/session-create/status 是 /session-create 的前缀扩展，长路径先判）。
// 轮询与等待上板用 fake timers 驱动（2s 轮询节奏、15s 上板时限）。

/** 目录候选夹具（C10 CreateProjectView camelCase 契约） */
function project(overrides: Partial<CreateProjectView> = {}): CreateProjectView {
  return {
    path: "E:\\proj\\alpha",
    lastActiveAt: "2026-10-01T10:00:00Z",
    tools: ["claude", "codex"],
    activeTools: [],
    ...overrides,
  };
}

/** 看板卡夹具（done 后「快照见新卡」用） */
function boardSession(overrides: Partial<Session> & Pick<Session, "id" | "agentType">): Session {
  return {
    projectName: "alpha",
    projectPath: "E:\\proj\\alpha",
    title: null,
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-10-02T10:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

const nativeCreatePath = "/m/api/v1/opencode/create-native";
const nativeRequestKey = "tuvis.opencode.createRequest";
const nativeDirectory = "/projects/alpha";
const nativeSessionId = "ses_native_alpha";

interface Routes {
  openCodePolicy?: () => Response | Promise<Response>;
  nativeCreate?: (url: string, init?: RequestInit) => Response | Promise<Response>;
  requestStatus?: (url: string, init?: RequestInit) => Response | Promise<Response>;
  projects?: CreateProjectView[];
  projectsStatus?: number;
  /** POST /session-create 的 200 回执 */
  createAccepted?: { taskId: number; hasActiveSession: boolean };
  /** POST /session-create 非 2xx（400/409）+ 响应体 */
  createStatus?: number;
  createBody?: Record<string, unknown>;
  /** GET /session-create/status 的 200 快照 */
  status?: {
    /** Windows 窗口起窗任务：done 只表示已请求打开窗口，不代表已生成会话 */
    windowRequested?: boolean;
    /** 后端证明「起窗前失败」：仅此时允许清除该目录持久 requestId（可安全重生成） */
    retryableBeforeLaunch?: boolean;
    phase: string;
    detail: string | null;
    sessionId: string | null;
    spawnedPid: number | null;
  };
  statusStatus?: number;
  /** status 端点网络层异常（单拍失败不终止轮询的回归锁） */
  statusReject?: boolean;
  /** POST /session-create 网络层异常（ApiError 分診测试用） */
  createReject?: boolean;
}

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;

function installFetch() {
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/m/api/v1/opencode/policy") {
      return (
        routes.openCodePolicy?.() ??
        Response.json({
          policy: "native_only",
          platform: "macos",
          createRoute: "opencode_native",
        })
      );
    }
    if (url.startsWith(nativeCreatePath) && routes.nativeCreate) {
      return routes.nativeCreate(url, init);
    }
    if (url.startsWith("/m/api/v1/session-create/request-status")) {
      return routes.requestStatus?.(url, init) ?? new Response(null, { status: 404 });
    }
    if (url.includes("/session-create/status")) {
      if (routes.statusReject) throw new TypeError("network down");
      if (routes.statusStatus) {
        return new Response(JSON.stringify({ error: "no_task" }), { status: routes.statusStatus });
      }
      const requestId = new URL(url, "http://localhost").searchParams.get("requestId");
      return new Response(
        JSON.stringify({ ...routes.status, ...(requestId ? { requestId } : {}) }),
        {
          status: 200,
        }
      );
    }
    if (url.includes("/session-create")) {
      if (routes.createReject) throw new TypeError("network down");
      if (routes.createStatus) {
        return new Response(JSON.stringify(routes.createBody ?? {}), {
          status: routes.createStatus,
        });
      }
      return new Response(
        JSON.stringify(routes.createAccepted ?? { taskId: 1, hasActiveSession: false }),
        { status: 200 }
      );
    }
    if (url.includes("/create-projects")) {
      if (routes.projectsStatus) return new Response("", { status: routes.projectsStatus });
      return new Response(JSON.stringify({ projects: routes.projects ?? [] }), { status: 200 });
    }
    return new Response("{}", { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
}

// fake timers 下推进定时器并让微任务落地（act 包裹消状态更新警告）
async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

/** 取 POST /session-create 的请求体（camelCase 形态断言用；多次提交时取第 n 次，缺省最后一次） */
function createBody(n = -1): Record<string, unknown> {
  const posts = fetchMock.mock.calls.filter(([u]) => String(u) === "/m/api/v1/session-create");
  const call = posts.at(n);
  expect(call).toBeTruthy();
  const init = call[1] as RequestInit;
  return JSON.parse(String(init.body)) as Record<string, unknown>;
}

/** status 端点被轮询的次数 */
function statusCalls(): number {
  return fetchMock.mock.calls.filter(([u]) => String(u).includes("/session-create/status")).length;
}

/** 挂载 → 选工具 claude → 手填路径 → 提交（进度态/错误分診测试的公共前导） */
async function submitWithManualPath(first?: string) {
  render(
    <CreateSessionSheet
      enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
      installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
      boardSessions={[]}
      onClose={vi.fn()}
    />
  );
  await advance(0);
  fireEvent.click(screen.getByTestId("create-tool-claude"));
  fireEvent.click(screen.getByTestId("create-manual-toggle"));
  fireEvent.change(screen.getByTestId("create-manual-input"), {
    target: { value: "E:\\proj\\alpha" },
  });
  if (first !== undefined) {
    fireEvent.change(screen.getByTestId("create-first-message"), { target: { value: first } });
  }
  fireEvent.click(screen.getByTestId("create-submit"));
  await advance(0); // 提交落地 + 首拍轮询（挂入即拍）
}

beforeEach(() => {
  vi.useFakeTimers();
  // 固定时钟：目录候选的相对时长断言（1 天前）可确定
  vi.setSystemTime(new Date("2026-10-02T10:00:00Z"));
  routes = {};
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.removeItem(nativeRequestKey);
  localStorage.removeItem("tuvis.opencode.terminalCreatePending");
  sessionStorage.clear();
});

describe("CreateSessionSheet OpenCode 原生创建", () => {
  function renderNativeSheet(onOpenSession = vi.fn()) {
    return render(
      <CreateSessionSheet
        enabledTools={new Set(["opencode"])}
        installedTools={new Set(["opencode"])}
        boardSessions={[boardSession({ id: nativeSessionId, agentType: "opencode" })]}
        onClose={vi.fn()}
        onOpenSession={onOpenSession}
      />
    );
  }

  async function prepareSubmit() {
    const sheet = renderNativeSheet();
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    return sheet;
  }

  function receipt(requestId: string, window: OpenCodeCreateReceipt["window"]) {
    return Response.json({
      requestId,
      sessionId: window === "pending" ? null : nativeSessionId,
      directory: nativeDirectory,
      creation: window === "pending" ? "unconfirmed" : "created",
      window,
      reasonCode: null,
      reason: null,
      firstSentenceStatus: null,
    } satisfies OpenCodeCreateReceipt);
  }

  function nativeCalls() {
    return fetchMock.mock.calls
      .filter(([url]) => String(url).startsWith(nativeCreatePath))
      .map(([url, init]) => [String(url), init?.method ?? "GET"]);
  }

  /** Windows 共享创建入口的策略载荷（窗口起窗语义仍走旧入口，但不再只支持空白首句） */
  function windowsLegacyPolicy() {
    return () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
  }

  it("Windows OpenCode 共享创建：留空首句省略 firstMessage 键（服务端按 hi 发送），只提交旧创建入口", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "legacy_compatible",
        platform: "windows",
        createRoute: "legacy",
      });
    installFetch();
    await prepareSubmit();
    await advance(0);
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    const createCalls = fetchMock.mock.calls
      .filter(
        ([url]) => url === "/m/api/v1/session-create" || String(url).startsWith(nativeCreatePath)
      )
      .map(([url, init]) => [String(url), init?.method ?? "GET"]);
    expect(createCalls).toEqual([["/m/api/v1/session-create", "POST"]]);
    const body = createBody();
    expect(body).toMatchObject({ tool: "opencode", projectPath: nativeDirectory });
    expect(body.requestId).toMatch(/^[a-f0-9]{32}$/);
    expect(body).not.toHaveProperty("firstMessage");
  });

  it("Windows 窗口起窗不依赖交互策略：policy=native_only 也放行旧创建入口", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    installFetch();
    await prepareSubmit();
    await advance(0);
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    const createCalls = fetchMock.mock.calls
      .filter(
        ([url]) => url === "/m/api/v1/session-create" || String(url).startsWith(nativeCreatePath)
      )
      .map(([url, init]) => [String(url), init?.method ?? "GET"]);
    expect(createCalls).toEqual([["/m/api/v1/session-create", "POST"]]);
    const body = createBody();
    expect(body.requestId).toMatch(/^[a-f0-9]{32}$/);
    expect(body).not.toHaveProperty("firstMessage");
  });

  it("Windows OpenCode 共享创建：显式首句透传提交，不在客户端拦下", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    installFetch();
    await prepareSubmit();
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "先帮我看看" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    // 共享生命周期：Windows OpenCode 也可以带显式首句提交（后端负责发送），
    // 不能再走「只能空白终端」的前端拦截。
    expect(createPosts().map(([url]) => String(url))).toEqual(["/m/api/v1/session-create"]);
    const body = createBody();
    expect(body).toMatchObject({
      tool: "opencode",
      projectPath: nativeDirectory,
      firstMessage: "先帮我看看",
    });
    expect(body.requestId).toMatch(/^[a-f0-9]{32}$/);
    expect(screen.queryByTestId("create-error")).toBeNull();
  });

  it("Windows OpenCode 共享创建：只起窗的旧 done（无真实 SID）不假成功、不导航、给出可解释出路且不再无界轮询", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    routes.status = {
      windowRequested: true,
      phase: "done",
      detail: null,
      sessionId: null,
      spawnedPid: 4242,
    };
    installFetch();
    const onOpenSession = vi.fn();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["opencode"])}
        installedTools={new Set(["opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
        onOpenSession={onOpenSession}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    // 共享生命周期：起窗只是过程，真实 SID 才是成功。旧服务端在纯 spawn done
    // 且无 SID 时语义是「无法确认」，不得渲染任何成功终态。
    expect(screen.queryByText("已请求打开 OpenCode 窗口")).toBeNull();
    expect(screen.queryByText("请在电脑上确认窗口。未发送消息，也未生成会话记录。")).toBeNull();
    expect(screen.queryByText("会话已创建，请到看板查看")).toBeNull();
    expect(screen.queryByText("等待会话上板后自动打开…")).toBeNull();
    expect(screen.queryByRole("button", { name: "查看会话" })).toBeNull();
    expect(onOpenSession).not.toHaveBeenCalled();

    // 必须给出可解释出路（错误说明 + 返回重试），而不是停在无限等待。
    expect(screen.getByTestId("create-error")).toBeInTheDocument();
    expect(screen.getByTestId("create-retry")).toBeInTheDocument();
    expect(screen.getByTestId("create-error").textContent).not.toContain("已创建");

    // 终态已到：不得继续无界轮询 status（永久等待）。
    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBe(calls);
    expect(onOpenSession).not.toHaveBeenCalled();
  });

  it("Windows OpenCode 共享创建：等真实 SID 和精确窗口上板后才跳转", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    routes.requestStatus = (url) =>
      Response.json({
        requestId: new URL(url, "http://localhost").searchParams.get("requestId"),
        status: "confirmed",
        sessionId: nativeSessionId,
        windowIdentity: "window-exact",
      });
    routes.status = {
      phase: "waiting_materialize",
      detail: null,
      sessionId: null,
      spawnedPid: 4242,
    };
    installFetch();
    const onOpenSession = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["opencode"])}
        installedTools={new Set(["opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
        onOpenSession={onOpenSession}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();

    routes.status = {
      phase: "done",
      detail: null,
      sessionId: nativeSessionId,
      spawnedPid: 4242,
    };
    await advance(2000);
    // 有 SID 但看板快照尚无该卡：不伪造 Session 强制跳转
    expect(onOpenSession).not.toHaveBeenCalled();

    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["opencode"])}
        installedTools={new Set(["opencode"])}
        boardSessions={[
          boardSession({
            id: nativeSessionId,
            agentType: "opencode",
            windowIdentity: "window-sibling",
          }),
          boardSession({
            id: nativeSessionId,
            agentType: "opencode",
            windowIdentity: "window-exact",
          }),
        ]}
        onClose={vi.fn()}
        onOpenSession={onOpenSession}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
    expect(onOpenSession.mock.calls[0][0]).toMatchObject({
      id: nativeSessionId,
      agentType: "opencode",
      windowIdentity: "window-exact",
    });
  });

  it("Windows OpenCode 409 结果未知显示核对入口，不能冒充普通冲突", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    routes.createStatus = 409;
    routes.createBody = { reasonCode: "opencode_window_delivery_unknown" };
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(screen.getByTestId("create-error")).toHaveTextContent("结果未知");
    expect(screen.getByTestId("create-error")).not.toHaveTextContent("已有创建任务进行中");
    fireEvent.click(screen.getByRole("button", { name: /核对/ }));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
  });

  it.each(["unknown", "not_started", "confirmed"] as const)(
    "Windows 创建回执丢失后只读核对 %s，不自动重新提交",
    async (status) => {
      routes.openCodePolicy = windowsLegacyPolicy();
      routes.createReject = true;
      routes.requestStatus = (url) =>
        Response.json({
          requestId: new URL(url, "http://localhost").searchParams.get("requestId"),
          status,
          ...(status === "confirmed"
            ? { sessionId: nativeSessionId, windowIdentity: "window-1" }
            : {}),
        });
      installFetch();
      await prepareSubmit();
      fireEvent.click(screen.getByTestId("create-submit"));
      await advance(0);
      const originalId = createBody(0).requestId;
      fireEvent.click(screen.getByRole("button", { name: /核对/ }));
      await advance(0);
      const reads = fetchMock.mock.calls.filter(
        ([url, init]) =>
          String(url).startsWith("/m/api/v1/session-create/request-status?") &&
          (init?.method ?? "GET") === "GET"
      );
      expect(reads).toHaveLength(1);
      const url = new URL(String(reads[0][0]), "http://localhost");
      expect([...url.searchParams.entries()]).toEqual([["requestId", originalId]]);
      expect(createPosts()).toHaveLength(1);
      if (status === "unknown") {
        expect(screen.getByTestId("create-error")).toHaveTextContent("未知");
        expect(screen.queryByRole("button", { name: /新建请求/ })).toBeNull();
      } else if (status === "not_started") {
        routes.createReject = false;
        fireEvent.click(screen.getByRole("button", { name: /新建请求/ }));
        await advance(0);
        expect(createPosts()).toHaveLength(1);
        fireEvent.click(screen.getByTestId("create-submit"));
        await advance(0);
        expect(createBody(1).requestId).not.toBe(originalId);
      } else {
        expect(screen.getByRole("button", { name: "查看会话" })).toBeInTheDocument();
      }
    }
  );

  it("Windows OpenCode 创建回执丢失后只能只读核对，不能再次 POST", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    routes.createReject = true;
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(createPosts()).toHaveLength(1);
    expect(screen.getByTestId("create-error")).toHaveTextContent("结果未知");
    const verify = screen.getByRole("button", { name: /核对/ });
    fireEvent.click(verify);
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(
      fetchMock.mock.calls.some(([url, init]) => {
        const parsed = new URL(String(url), "http://localhost");
        return (
          (init?.method ?? "GET") === "GET" &&
          parsed.pathname === "/m/api/v1/session-create/request-status" &&
          [...parsed.searchParams.keys()].join(",") === "requestId" &&
          parsed.searchParams.get("requestId") === createBody(0).requestId
        );
      })
    ).toBe(true);
  });

  it("Windows OpenCode 共享创建：显式首句在提交失败后仍保留可见输入，可原样重试", async () => {
    routes.openCodePolicy = windowsLegacyPolicy();
    routes.createReject = true;
    installFetch();
    await prepareSubmit();
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "先帮我看看" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(screen.getByTestId("create-error").textContent).toContain("创建请求失败");
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe(
      "先帮我看看"
    );
    // 只发一次旧创建入口，未把显式首句误送原生创建
    expect(createPosts().map(([url]) => String(url))).toEqual(["/m/api/v1/session-create"]);
  });

  it("非 OpenCode 工具 done 且无 windowRequested 时仍走普通「完成」文案", async () => {
    // 通用终态文案回归（窗口起窗语义只作用于 OpenCode）：claude 的 done 仍按
    // C11 原口径显示「完成 + 会话已创建」。
    routes.status = { phase: "done", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(screen.getByText("会话已创建，请到看板查看")).toBeInTheDocument();
    expect(screen.queryByText("已请求打开 OpenCode 窗口")).toBeNull();
  });

  it("Windows 取消跟踪后同目录只读核对，其他目录可单独创建", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    // 取消跟踪后原请求仍未知，同目录不得再次 POST。
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(screen.getByRole("button", { name: /核对/ })).toBeInTheDocument();

    // 改目录 → 新窗目标，换新 requestId

    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/projects/beta" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const second = createBody(1).requestId as string;
    expect(second).toMatch(/^[a-f0-9]{32}$/);
    expect(second).not.toBe(first);
  });

  it("Windows 窗口起窗卸载重挂后只核对原 requestId，不重复 POST", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    const sheet = await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);
    sheet.unmount();

    // 重挂后恢复原请求，用户只能只读核对，不能再 POST。
    routes.requestStatus = (url) =>
      Response.json({
        requestId: new URL(url, "http://localhost").searchParams.get("requestId"),
        status: "unknown",
      });
    await prepareSubmit();
    await advance(0);
    fireEvent.click(screen.getByRole("button", { name: /核对/ }));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(
      fetchMock.mock.calls.some(
        ([url]) => String(url) === `/m/api/v1/session-create/request-status?requestId=${first}`
      )
    ).toBe(true);
  });

  it("Windows 窗口起窗 A 未知后创建 B，回到 A 只核对原 ID", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    // A 结果未知（服务端已受理但手机仍在轮询）：点「取消跟踪」回表单模拟
    // 「结果未知」后继续操作另一目录。
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const idA = createBody(0).requestId as string;
    expect(idA).toMatch(/^[a-f0-9]{32}$/);

    // 结果未知 → 取消跟踪回表单，换 B 目录提交（B 拿到独立新 ID）。
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/projects/beta" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const idB = createBody(1).requestId as string;
    expect(idB).toMatch(/^[a-f0-9]{32}$/);
    expect(idB).not.toBe(idA);

    // 回到 A 只能核对原 ID，不能第三次 POST。
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(createPosts()).toHaveLength(2);
    expect(screen.getByRole("button", { name: /核对/ })).toBeInTheDocument();
    expect(localStorage.getItem("tuvis.opencode.terminalCreatePending")).toContain(idA);
  });

  it("Windows 窗口起窗 localStorage 写失败：零创建 POST、保留已填输入并显示可见失败", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    installFetch();
    await prepareSubmit();
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "存储不可用时也别发" },
    });

    // A/B 映射写入抛错（隐私模式/配额满）：未持久化就绝不能 POST——否则重开后
    // 无法凭 requestId 核对本次起窗，用户再点会起第二个窗。
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation((key) => {
      if (key === "tuvis.opencode.terminalCreatePending") {
        throw new DOMException("QuotaExceededError", "QuotaExceededError");
      }
    });
    try {
      fireEvent.click(screen.getByTestId("create-submit"));
      await advance(0);
    } finally {
      setItem.mockRestore();
    }

    expect(createPosts()).toEqual([]);
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.getByTestId("create-error").textContent).toContain("创建请求失败");
    // 已填输入原样保留（放宽存储后可直接重试，无需重填）
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe(
      "存储不可用时也别发"
    );
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      nativeDirectory
    );
  });

  it("Windows 窗口起窗 failed+retryableBeforeLaunch：清除该目录持久 ID，回表同目录再提生成新 ID", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    // 首拍：主机证明尚未起窗（可重试）→ 该目录的未知请求 ID 已无核对价值。
    routes.status = {
      phase: "failed",
      detail: "终端启动失败",
      sessionId: null,
      spawnedPid: null,
      retryableBeforeLaunch: true,
    };
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    // 终态失败 → 返回重试 → 同目录再提交：必须生成新 requestId（旧 ID 已清除，
    // 不复用已证明未起窗的请求，避免服务端把新尝试当成旧请求重放）。
    fireEvent.click(screen.getByTestId("create-retry"));
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const second = createBody(1).requestId as string;
    expect(second).toMatch(/^[a-f0-9]{32}$/);
    expect(second).not.toBe(first);
  });

  it("Windows 起窗失败但未证明未起窗时保留原 ID 且不再次 POST", async () => {
    routes.openCodePolicy = () =>
      Response.json({
        policy: "native_only",
        platform: "windows",
        createRoute: "legacy",
      });
    // 失败但后端未证明「起窗前失败」：结果仍可能已起窗，必须保留原 ID 供核对，
    // 同目录只能只读核对，不能再提交。
    routes.status = {
      phase: "failed",
      detail: "无法确认是否已起窗",
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    fireEvent.click(screen.getByTestId("create-retry"));
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(localStorage.getItem("tuvis.opencode.terminalCreatePending")).toContain(first);
    expect(screen.getByRole("button", { name: /核对/ })).toBeInTheDocument();
  });

  function createPosts() {
    return fetchMock.mock.calls.filter(
      ([url, init]) =>
        init?.method === "POST" &&
        (url === "/m/api/v1/session-create" || String(url).startsWith(nativeCreatePath))
    );
  }

  function requestStatusCalls(): string[] {
    return fetchMock.mock.calls
      .filter(([url]) => String(url).startsWith("/m/api/v1/session-create/request-status"))
      .map(([url]) => String(url));
  }

  function seedPending(map: Record<string, string>) {
    localStorage.setItem("tuvis.opencode.terminalCreatePending", JSON.stringify(map));
  }

  /** 手填切到候选（经手填开关关闭）：在途 A 核对必须被取消，B 能自动核对，
   *  旧 A 迟到真值不得污染 B，零额外 POST。 */
  it("手填切回候选目录：取消 A 在途核对、B 能核对、迟到 A 不污染 B 且零额外 POST", async () => {
    const a = "E:\\proj\\alpha";
    const b = "E:\\proj\\beta";
    seedPending({ [a]: "a".repeat(32), [b]: "b".repeat(32) });
    routes.projects = [project({ path: a }), project({ path: b })];
    const pendingA = Promise.withResolvers<Response>();
    const pendingB = Promise.withResolvers<Response>();
    const signals = new Map<string, AbortSignal | undefined>();
    routes.requestStatus = (url, init) => {
      const id = new URL(url, "http://localhost").searchParams.get("requestId") ?? "";
      signals.set(id, init?.signal ?? undefined);
      if (id === "a".repeat(32)) return pendingA.promise;
      if (id === "b".repeat(32)) return pendingB.promise;
      return new Response(null, { status: 404 });
    };
    installFetch();
    renderNativeSheet();
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), { target: { value: a } });
    await advance(350);
    expect(requestStatusCalls()).toHaveLength(1);
    expect(signals.get("a".repeat(32))?.aborted).toBe(false);

    // 关掉手填 → 实际目标变化：A 的在途核对必须被取消（旧 GET 不得继续占锁）。
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    expect(signals.get("a".repeat(32))?.aborted).toBe(true);

    // 选候选 B：B 自己的核对必须能发出去（早退闸不能吞掉新请求）。
    fireEvent.click(screen.getByTestId("create-project-1"));
    await advance(350);
    expect(requestStatusCalls().some((url) => url.includes("b".repeat(32)))).toBe(true);

    // A 迟到「已确认」不得把 B 的核对卡改写成 A 的确认。
    pendingA.resolve(
      Response.json({
        requestId: "a".repeat(32),
        status: "confirmed",
        sessionId: "ses-A",
        windowIdentity: "win-A",
      })
    );
    await advance(0);
    expect(screen.getByTestId("create-request-verify").textContent).toContain("b".repeat(32));
    expect(screen.queryByTestId("create-view-session")).toBeNull();

    pendingB.resolve(Response.json({ requestId: "b".repeat(32), status: "unknown", detail: null }));
    await advance(0);
    expect(screen.getByTestId("create-error").textContent).toContain("结果未知");
    expect(screen.getByTestId("create-stop-checking")).toBeInTheDocument();
    expect(createPosts()).toHaveLength(0);
    // 两个目录的原 ID 都留在本机：迟到 A 的确认不得替 B 或 A 清记录。
    const stored = JSON.parse(localStorage.getItem("tuvis.opencode.terminalCreatePending")!);
    expect(stored[a]).toBe("a".repeat(32));
    expect(stored[b]).toBe("b".repeat(32));
  });

  /** 候选切候选：A 在途时切 B，A 的迟到真值不得覆盖 B；B 的核对能发出。 */
  it("候选 A→B：取消 A 在途核对、B 能核对、旧 GET 迟到不污染 B 且零额外 POST", async () => {
    const a = "E:\\proj\\alpha";
    const b = "E:\\proj\\beta";
    seedPending({ [a]: "a".repeat(32), [b]: "b".repeat(32) });
    routes.projects = [project({ path: a }), project({ path: b })];
    const pendingA = Promise.withResolvers<Response>();
    const pendingB = Promise.withResolvers<Response>();
    const signals = new Map<string, AbortSignal | undefined>();
    routes.requestStatus = (url, init) => {
      const id = new URL(url, "http://localhost").searchParams.get("requestId") ?? "";
      signals.set(id, init?.signal ?? undefined);
      if (id === "a".repeat(32)) return pendingA.promise;
      if (id === "b".repeat(32)) return pendingB.promise;
      return new Response(null, { status: 404 });
    };
    installFetch();
    renderNativeSheet();
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-project-0"));
    await advance(350);
    expect(requestStatusCalls()).toHaveLength(1);

    fireEvent.click(screen.getByTestId("create-project-1"));
    expect(signals.get("a".repeat(32))?.aborted).toBe(true);
    await advance(350);
    expect(requestStatusCalls().some((url) => url.includes("b".repeat(32)))).toBe(true);

    pendingA.resolve(
      Response.json({
        requestId: "a".repeat(32),
        status: "confirmed",
        sessionId: "ses-A",
        windowIdentity: "win-A",
      })
    );
    await advance(0);
    expect(screen.getByTestId("create-request-verify").textContent).toContain("b".repeat(32));
    expect(screen.queryByTestId("create-view-session")).toBeNull();

    pendingB.resolve(Response.json({ requestId: "b".repeat(32), status: "unknown", detail: null }));
    await advance(0);
    expect(screen.getByTestId("create-error").textContent).toContain("结果未知");
    expect(createPosts()).toHaveLength(0);
  });

  it("旧表单在等待策略时卸载，策略返回后不提交创建", async () => {
    const pending = Promise.withResolvers<Response>();
    const readPolicy = vi.fn(() => pending.promise);
    routes.openCodePolicy = readPolicy;
    installFetch();
    const sheet = await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(readPolicy).toHaveBeenCalledTimes(1);
    expect(createPosts()).toEqual([]);

    sheet.unmount();
    pending.resolve(
      Response.json({
        policy: "legacy_compatible",
        platform: "windows",
        createRoute: "legacy",
      })
    );
    await advance(0);

    expect(createPosts()).toEqual([]);
  });

  it.each([
    ["403", () => new Response(null, { status: 403 })],
    ["无效 JSON", () => new Response("{", { status: 200 })],
    [
      "未知路由",
      () =>
        Response.json({
          policy: "native_only",
          platform: "macos",
          createRoute: "future_route",
        }),
    ],
    ["缺少路由", () => Response.json({ policy: "native_only" })],
  ] as const)("策略返回%s时不提交创建", async (_label, response) => {
    const readPolicy = vi.fn(response);
    routes.openCodePolicy = readPolicy;
    installFetch();
    await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(readPolicy).toHaveBeenCalledTimes(1);
    expect(createPosts()).toEqual([]);
  });

  it("连续点击提交只发送一次原生创建请求", async () => {
    const pending = Promise.withResolvers<Response>();
    routes.nativeCreate = () => pending.promise;
    installFetch();
    await prepareSubmit();

    const submit = screen.getByTestId("create-submit");
    act(() => {
      fireEvent.click(submit);
      fireEvent.click(submit);
    });
    await advance(0); // 等写前策略读取完成，原生请求 ID 持久化后再核对。
    const requestId = localStorage.getItem(nativeRequestKey)!;
    expect(requestId).toMatch(/^[a-f0-9]{32}$/);
    pending.resolve(receipt(requestId, "pending"));
    await advance(0);

    expect(nativeCalls().filter(([, method]) => method === "POST")).toEqual([
      [nativeCreatePath, "POST"],
    ]);
  });

  it.each([
    ["failed", "起窗失败"],
    ["pending", "结果待确认"],
  ] as const)("收到 %s 回执时按实际状态显示", async (window, statusText) => {
    routes.nativeCreate = (_url, init) => {
      const { requestId } = JSON.parse(String(init?.body));
      return receipt(requestId, window);
    };
    installFetch();
    await prepareSubmit();

    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(screen.getByText(nativeDirectory)).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent(statusText);
    expect(screen.queryByText("桌面窗口已打开")).not.toBeInTheDocument();
  });

  it("读取到创建未确认且窗口状态为 created 时显示「结果待确认」", async () => {
    const requestId = "a".repeat(32);
    const readUrl = `${nativeCreatePath}?requestId=${requestId}`;
    localStorage.setItem(nativeRequestKey, requestId);
    routes.nativeCreate = (url, init) =>
      url === readUrl && (init?.method ?? "GET") === "GET"
        ? Response.json({
            requestId,
            sessionId: nativeSessionId,
            directory: nativeDirectory,
            creation: "unconfirmed",
            window: "created",
            reasonCode: null,
            reason: null,
            firstSentenceStatus: null,
          } satisfies OpenCodeCreateReceipt)
        : new Response(null, { status: 404 });
    installFetch();
    renderNativeSheet();
    await advance(0);

    expect(nativeCalls()).toEqual([[readUrl, "GET"]]);
    expect(screen.getByRole("status")).toHaveTextContent("结果待确认");
  });

  it("已确认会话的窗口待处理时提供「继续窗口与首句」操作", async () => {
    routes.nativeCreate = (_url, init) => {
      const { requestId } = JSON.parse(String(init?.body));
      return Response.json({
        requestId,
        sessionId: nativeSessionId,
        directory: nativeDirectory,
        creation: "created",
        window: "pending",
        reasonCode: null,
        reason: null,
        firstSentenceStatus: "pending",
      } satisfies OpenCodeCreateReceipt);
    };
    installFetch();
    await prepareSubmit();
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "首句" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);

    expect(screen.getByRole("button", { name: "继续窗口与首句" })).toBeEnabled();
  });

  it("重新挂载后按保存的请求 ID 仅读取并查看原会话", async () => {
    routes.nativeCreate = (_url, init) => {
      const { requestId } = JSON.parse(String(init?.body));
      return receipt(requestId, "failed");
    };
    installFetch();
    const sheet = await prepareSubmit();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(screen.getByText(nativeSessionId)).toBeInTheDocument();
    sheet.unmount();

    const requestId = localStorage.getItem(nativeRequestKey)!;
    expect(requestId).toMatch(/^[a-f0-9]{32}$/);
    const readUrl = `${nativeCreatePath}?requestId=${requestId}`;
    routes.nativeCreate = (url, init) =>
      url === readUrl && (init?.method ?? "GET") === "GET"
        ? receipt(requestId, "opened")
        : new Response(null, { status: 404 });
    fetchMock.mockClear();

    const onOpenSession = vi.fn();
    renderNativeSheet(onOpenSession);
    await advance(0);

    expect(nativeCalls()).toEqual([[readUrl, "GET"]]);
    expect(fetchMock.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent("桌面窗口已打开");
    fireEvent.click(screen.getByRole("button", { name: "查看会话" }));
    expect(onOpenSession).toHaveBeenCalledWith(
      expect.objectContaining({ id: nativeSessionId, agentType: "opencode" })
    );
  });
});

// ==== 表单（工具四选 / 目录候选 / 手填 / 黄字）====
describe("CreateSessionSheet 表单", () => {
  it("工具四选：enabledTools 之外置灰并标「未启用」", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.getByTestId("create-tool-claude")).toBeEnabled();
    expect(screen.getByTestId("create-tool-codex")).toBeDisabled();
    expect(screen.getByTestId("create-tool-codex").textContent).toContain("未启用");
    expect(screen.getByTestId("create-tool-kimi")).toBeDisabled();
    expect(screen.getByTestId("create-tool-opencode")).toBeDisabled();
  });

  it("enabledTools 未到（null）时不猜：四工具全可点（对齐 Board chips 竞态口径）", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={null}
        installedTools={null}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    for (const t of ["claude", "codex", "kimi", "opencode"]) {
      expect(screen.getByTestId(`create-tool-${t}`)).toBeEnabled();
    }
  });

  it("installedTools 之外置灰并标「未安装」（P1-9：spec §2 置灰数据源 = enabledTools ∩ 安装探测）", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.getByTestId("create-tool-claude")).toBeEnabled();
    expect(screen.getByTestId("create-tool-codex")).toBeDisabled();
    expect(screen.getByTestId("create-tool-codex").textContent).toContain("未安装");
    expect(screen.getByTestId("create-tool-kimi")).toBeDisabled();
    expect(screen.getByTestId("create-tool-kimi").textContent).toContain("未安装");
    expect(screen.getByTestId("create-tool-opencode")).toBeDisabled();
    expect(screen.getByTestId("create-tool-opencode").textContent).toContain("未安装");
  });

  it("目录候选：条目展示 path + 相对时间 + 工具名；点选后回显已选目录", async () => {
    routes.projects = [
      project({
        path: "E:\\proj\\alpha",
        lastActiveAt: "2026-10-01T10:00:00Z", // 距固定时钟恰好 1 天
        tools: ["claude", "codex"],
      }),
    ];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    const item = screen.getByTestId("create-project-0");
    expect(item.textContent).toContain("E:\\proj\\alpha");
    expect(item.textContent).toContain("1 天前");
    expect(item.textContent).toContain("Claude");
    expect(item.textContent).toContain("Codex");

    fireEvent.click(item);
    expect(screen.getByTestId("create-selected-path").textContent).toContain("E:\\proj\\alpha");
  });

  it("手填切换：文本输入；Windows 盘符非 X:\\ 形态时前端提示（服务端权威校验）", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:/proj/beta" },
    });
    expect(screen.getByTestId("create-win-hint").textContent).toContain(
      "Windows 路径须为 X:\\ 形态"
    );
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\beta" },
    });
    expect(screen.queryByTestId("create-win-hint")).not.toBeInTheDocument();
  });

  it("黄字按 activeTools 触发（≥1 语义）：选中工具在 activeTools → 显示；不在 → 消失；手填路径无数据 → 不显示", async () => {
    routes.projects = [project({ activeTools: ["claude"] })];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-project-0"));
    expect(screen.getByTestId("create-active-hint").textContent).toContain(
      "该项目已有该工具的活跃会话"
    );
    expect(screen.getByTestId("create-active-hint").textContent).toContain(
      "多实例下后续消息路由可能混淆"
    );

    // 切到不在 activeTools 的工具：黄字消失
    fireEvent.click(screen.getByTestId("create-tool-codex"));
    expect(screen.queryByTestId("create-active-hint")).not.toBeInTheDocument();

    // 手填路径：无 activeTools 数据，即使切回 claude 也不显示（与回执黄字分层）
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\beta" },
    });
    expect(screen.queryByTestId("create-active-hint")).not.toBeInTheDocument();
  });

  it("提交请求体：camelCase 逐键；首句为空省 firstMessage 键（后端缺省探针 hi），有值透传", async () => {
    installFetch();
    await submitWithManualPath("帮我跑一遍测试");
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      firstMessage: "帮我跑一遍测试",
    });

    // 取消回表单 → 清空首句重提：firstMessage 键省略（undefined 不序列化）
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-first-message"), { target: { value: "" } });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(createBody()).toEqual({ tool: "claude", projectPath: "E:\\proj\\alpha" });
  });
});

// ==== 最近项目快捷 chips（置顶加速器行）====
describe("CreateSessionSheet 最近项目快捷 chips", () => {
  it("有候选 → chips 置顶渲染：文案 = 路径末段，title = 完整路径", async () => {
    routes.projects = [
      project({ path: "E:\\proj\\alpha" }),
      project({ path: "E:\\proj\\beta", lastActiveAt: "2026-09-30T10:00:00Z" }),
    ];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.getByTestId("create-recent-chips")).toBeInTheDocument();
    expect(screen.getByTestId("create-recent-chip-0").textContent).toBe("alpha");
    expect(screen.getByTestId("create-recent-chip-0")).toHaveAttribute("title", "E:\\proj\\alpha");
    expect(screen.getByTestId("create-recent-chip-1").textContent).toBe("beta");
  });

  it("非手填态点 chip → 直接选中该候选（回显 + aria-pressed，与候选列表同口径）", async () => {
    routes.projects = [project()];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-recent-chip-0"));
    expect(screen.getByTestId("create-selected-path").textContent).toContain("E:\\proj\\alpha");
    expect(screen.getByTestId("create-recent-chip-0")).toHaveAttribute("aria-pressed", "true");
    // 与候选列表选中态同步
    expect(screen.getByTestId("create-project-0")).toHaveAttribute("aria-pressed", "true");
  });

  it("手填态点 chip → 只灌入手填框、不退出手填态（以候选为起点可再微调）", async () => {
    routes.projects = [project({ path: "E:\\proj\\alpha" })];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.click(screen.getByTestId("create-recent-chip-0"));
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\alpha"
    );
    expect(screen.getByTestId("create-manual-toggle")).toHaveAttribute("aria-pressed", "true");
    // 手填态不亮 chip 选中（选中权威在输入框，不双高亮）
    expect(screen.getByTestId("create-recent-chip-0")).toHaveAttribute("aria-pressed", "false");
    expect(screen.queryByTestId("create-selected-path")).not.toBeInTheDocument();
  });

  it("候选为空 → chips 整节不渲染（空态不占位，候选区已有文案）", async () => {
    routes.projects = [];
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.queryByTestId("create-recent-chips")).not.toBeInTheDocument();
  });
});

// ==== 提交错误分診（400 reasonCode / 409 / 网络异常）====
describe("CreateSessionSheet 提交错误分診", () => {
  it("409 conflict →「已有创建任务进行中」", async () => {
    routes.createStatus = 409;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("已有创建任务进行中");
    // 仍停留表单态（未进入进度轮询）
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(statusCalls()).toBe(0);
  });

  it("409 OC_LEGACY_DISABLED → 明确原因 + 指向桌面端（H14 O1：不再折叠为进行时态）", async () => {
    // 实测形态（H14 §3.2）：策略门 409 带 reasonCode + reason（机器前缀串）——
    // 呈现按码走 i18n 明确文案；服务端 reason 原串含机器前缀不上屏（H05 纪律）
    routes.createStatus = 409;
    routes.createBody = {
      error: "OC_LEGACY_DISABLED",
      reasonCode: "OC_LEGACY_DISABLED",
      reason: "OC_LEGACY_DISABLED: OpenCode 当前仅允许原生交互，旧终端交互已停用",
    };
    installFetch();
    await submitWithManualPath();
    const text = screen.getByTestId("create-error").textContent ?? "";
    // 明确原因 + 可执行下一步（去桌面端），确定态措辞
    expect(text).toBe(
      "远程新建当前不可用：OpenCode 原生专测期间旧终端交互已停用，请在桌面端打开 OpenCode 新建会话"
    );
    // 无进行时态残留、无机器串上屏
    expect(text).not.toContain("进行中");
    expect(text).not.toContain("OC_LEGACY_DISABLED");
    // 仍停留表单态（未进入进度轮询；关闭按钮即「返回」出路）
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.getByTestId("create-close")).toBeInTheDocument();
    expect(statusCalls()).toBe(0);
  });

  it("400 + reasonCode=blacklisted →「路径命中危险目录黑名单」", async () => {
    routes.createStatus = 400;
    routes.createBody = { reasonCode: "blacklisted" };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("路径命中危险目录黑名单");
  });

  it("400 + reason 定位详情 → 后端 reason 优先于本地码表（修复批 I1）", async () => {
    routes.createStatus = 400;
    routes.createBody = {
      reasonCode: "blacklisted",
      reason: "路径命中危险目录黑名单（命中段「.ssh」，凭据表）",
    };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe(
      "路径命中危险目录黑名单（命中段「.ssh」，凭据表）"
    );
  });

  it("400 + reasonCode=non_ascii_path →「v1 路径限纯 ASCII」", async () => {
    routes.createStatus = 400;
    routes.createBody = { reasonCode: "non_ascii_path" };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("v1 路径限纯 ASCII");
  });

  it("400 + reasonCode=path_too_long → 码表映射「路径超长」（评审 P1-7：端点三码全集补齐）", async () => {
    routes.createStatus = 400;
    routes.createBody = { reasonCode: "path_too_long" };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("路径超长（上限 10000 字符）");
  });

  it("网络/服务异常（ApiError）→ 通用失败文案，仍留表单", async () => {
    routes.createReject = true;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toContain("创建请求失败");
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
  });

  it("提交 403（设备失效）→「设备已失效，请重新配对」，留表单（评审修复④）", async () => {
    routes.createStatus = 403;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("设备已失效，请重新配对");
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
  });

  it("首句超长（>10000）→ 前端预检提示，不发起请求（评审修复⑥）", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "x".repeat(10001) },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(screen.getByTestId("create-error").textContent).toBe(
      "首句超长（上限 10000 字符），请精简后重试"
    );
    expect(
      fetchMock.mock.calls.filter(([u]) => String(u) === "/m/api/v1/session-create").length
    ).toBe(0);
  });
});

// ==== 进度轮询与终态 ====
describe("CreateSessionSheet 进度轮询", () => {
  it.each([
    ["opening_terminal", "开终端"],
    ["dialog_handling", "处置弹窗"],
    ["injecting_first", "注入首句"],
    ["waiting_materialize", "等待上板"],
    ["done", "完成"],
    ["failed", "失败"],
  ])("phase %s → 中文映射「%s」（逐值经 UI 渲染断言）", async (phase, label) => {
    routes.status = { phase, detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe(label);
  });

  it("2s 节奏轮询：相变实时跟上（opening_terminal → dialog_handling）", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");
    routes.status = { phase: "dialog_handling", detail: null, sessionId: null, spawnedPid: null };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("处置弹窗");
  });

  it("detail 有值即展示——done 相也展示（codex hooks 信任提示挂在 done.detail，C10 交接）", async () => {
    routes.status = {
      phase: "done",
      detail: "codex 需在 TUI 内 /hooks 审阅并信任 兔维斯 钩子一次，事件才会触发",
      sessionId: null,
      spawnedPid: 4242,
    };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(screen.getByTestId("create-detail").textContent).toContain(
      "codex 需在 TUI 内 /hooks 审阅并信任 兔维斯 钩子一次"
    );
  });

  it("回执黄字（hasActiveSession=true）在进度态展示，不拦截", async () => {
    routes.createAccepted = { taskId: 3, hasActiveSession: true };
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-active-hint").textContent).toContain(
      "该项目已有该工具的活跃会话"
    );
  });

  it("轮询单拍网络失败不终止轮询（任务仍在主机侧跑，下一拍恢复）", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    routes.statusReject = true;
    installFetch();
    await submitWithManualPath();
    // 单拍失败：相未知 → 如实显示占位，不假装有进度
    expect(screen.getByTestId("create-phase").textContent).toBe("正在获取进度…");
    routes.statusReject = false;
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");
  });

  it("跟踪满 120s 无终态 → 停滞提示亮起且轮询不停（评审 P1-8：主机进程死亡收不到 failed 的场景说破）", async () => {
    routes.status = {
      phase: "waiting_materialize",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    await submitWithManualPath();
    // 119s：预算+裕量内，不提示
    await advance(119_000);
    expect(screen.queryByTestId("create-stalled-hint")).not.toBeInTheDocument();
    // 推过 120s 阈值（下个 2s 拍 >120s）：提示亮起
    await advance(5_000);
    expect(screen.getByTestId("create-stalled-hint").textContent).toContain("创建耗时已超 2 分钟");
    // 提示不等于停拍：轮询照旧 2s 推进
    const calls = statusCalls();
    await advance(4_000);
    expect(statusCalls()).toBeGreaterThan(calls);
  });

  it("终态先到 → 停滞提示永不亮（阈值只作用于非终态跟踪）", async () => {
    routes.status = { phase: "failed", detail: "现场", sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    await advance(130_000);
    expect(screen.queryByTestId("create-stalled-hint")).not.toBeInTheDocument();
  });

  it("404 no_task →「任务已失效（主机可能重启），请重试」，停轮询，返回重试保留已填项", async () => {
    routes.statusStatus = 404;
    installFetch();
    await submitWithManualPath("第一句");
    expect(screen.getByTestId("create-error").textContent).toBe(
      "任务已失效（主机可能重启），请重试"
    );
    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBe(calls); // 停轮询

    fireEvent.click(screen.getByTestId("create-retry"));
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe("第一句");
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\alpha"
    );
  });

  it("轮询 403（设备失效）→「设备已失效，请重新配对」，停拍（评审修复④）", async () => {
    routes.statusStatus = 403;
    installFetch();
    await submitWithManualPath("第一句");
    expect(screen.getByTestId("create-error").textContent).toBe("设备已失效，请重新配对");
    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBe(calls); // 停拍：403 空转无意义
  });
});

// ==== 终态分支（failed 重试 / done 跳转 / 取消）====
describe("CreateSessionSheet 终态与跳转", () => {
  it("failed：展示后端中文 detail（分阶段原因），重试回表单且已填项保留，停轮询", async () => {
    routes.status = {
      phase: "failed",
      detail: "终端启动失败：terminal not found（终端窗口保留供查看现场）",
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    await submitWithManualPath("第一句");
    expect(screen.getByTestId("create-phase").textContent).toBe("失败");
    expect(screen.getByTestId("create-detail").textContent).toContain("终端启动失败");
    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBe(calls); // 终态停轮询

    fireEvent.click(screen.getByTestId("create-retry"));
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.getByTestId("create-tool-claude")).toHaveAttribute("aria-pressed", "true");
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe("第一句");
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\alpha"
    );
  });

  it("done + sessionId：看板快照见新卡 → 以真实 Session 对象触发跳转回调（复用既有导航）并关闭", async () => {
    routes.status = {
      phase: "waiting_materialize",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    const onOpenSession = vi.fn();
    const onClose = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("等待上板");

    // 下一拍 done + sessionId：快照尚无新卡 → 不跳转，等待
    routes.status = { phase: "done", detail: null, sessionId: "s9", spawnedPid: 1 };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(onOpenSession).not.toHaveBeenCalled();

    // 看板快照出现新卡（boardSessions prop 更新）→ 跳转 + 关闭
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[boardSession({ id: "s9", agentType: "claude" })]}
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
    expect(onOpenSession.mock.calls[0][0]).toMatchObject({ id: "s9", agentType: "claude" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("done 后 15s 仍未上板：不伪造跳转，如实提示去看板查看；上板后仍自动跳", async () => {
    routes.status = { phase: "done", detail: null, sessionId: "s9", spawnedPid: 1 };
    installFetch();
    const onOpenSession = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onOpenSession={onOpenSession}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");

    await advance(15_000 + 100);
    expect(screen.getByTestId("create-wait-hint").textContent).toContain("尚未在看板出现");
    expect(onOpenSession).not.toHaveBeenCalled();

    // 迟到的上板仍触发跳转（提示不阻断既有导航路径）
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[boardSession({ id: "s9", agentType: "claude" })]}
        onOpenSession={onOpenSession}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
  });

  it("轮询中取消：回表单 + 如实提示「主机侧创建仍将继续」，轮询停止", async () => {
    routes.status = { phase: "dialog_handling", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe("处置弹窗");
    const calls = statusCalls();
    fireEvent.click(screen.getByTestId("create-cancel"));
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.getByTestId("create-notice").textContent).toContain("主机侧创建仍将继续");
    await advance(6000);
    expect(statusCalls()).toBe(calls); // 停轮询
  });
});

// ==== Board 头部入口（C11 集成面）====
describe("Board 新建会话入口", () => {
  it("头部「新建」打开创建面板（受管名单透传置灰）；关闭回看板", async () => {
    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(
          () => this.emit("snapshot", { sessions: [], totalCount: 0, waitingCount: 0 }),
          0
        );
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);
    const f = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: { name: "JARVIS-Win", platform: "windows", version: "0.5.0" },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response(JSON.stringify({ sessions: [], totalCount: 0, waitingCount: 0 }), {
        status: 200,
      });
    });
    vi.stubGlobal("fetch", f);

    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={() => {}} />);
    await advance(0);
    expect(screen.queryByTestId("create-sheet")).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId("create-open"));
    expect(screen.getByTestId("create-sheet")).toBeInTheDocument();
    await advance(0); // 候选拉取落地
    expect(f.mock.calls.some(([u]) => String(u).includes("/create-projects"))).toBe(true);
    // 受管名单自 host 透传：claude 可点，codex 置灰标「未启用」
    expect(screen.getByTestId("create-tool-claude")).toBeEnabled();
    expect(screen.getByTestId("create-tool-codex")).toBeDisabled();

    fireEvent.click(screen.getByTestId("create-close"));
    expect(screen.queryByTestId("create-sheet")).not.toBeInTheDocument();
  });
});
