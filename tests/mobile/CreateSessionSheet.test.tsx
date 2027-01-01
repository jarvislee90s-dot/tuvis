import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import Board from "@/mobile/Board";
import App from "@/mobile/App";
import ActualCreateSessionSheet from "@/mobile/CreateSessionSheet";
import type { ComponentProps } from "react";
import { MockEventSource } from "./eventSourceMock";
import { resetConfirmedHostIdForTests, type CreateProjectView } from "@/mobile/api";
import type { OpenCodeCreateReceipt } from "@/mobile/opencodeNativeApi";
import type { Session } from "@/types/session";

// 文案走 mobile.* 双语键后按 zh 断言（Board.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：jsdom 默认 en-US 会在语言重评估时翻回 en——浏览器
// 语言一并钉到 zh（language-toggle 同款）
import { pinZhNavigator } from "./pinZhNavigator";

function CreateSessionSheet(props: ComponentProps<typeof ActualCreateSessionSheet>) {
  return <ActualCreateSessionSheet hostId="host-test" {...props} />;
}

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
  /** POST /session-create 200 回执 JSON 覆盖（非法回执回归：{} / 缺 taskId / 带 kind） */
  createAcceptedBody?: Record<string, unknown>;
  /** POST /session-create 200 但响应体非 JSON（回执不可解析回归） */
  createRawBody?: string;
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
    requestId?: string;
    tool?: string;
    projectPath?: string;
    uncertain?: boolean;
    /** C-8：已证实的启动归属来源（缺省/null = 未证明，不得自动导航）。 */
    launchAttribution?: string | null;
    hostPath?: string | null;
  };
  /** GET /host 的主机平台（C-7 平台能力门回归；缺省不提供 = 平台未知） */
  hostPlatform?: string;
  /** GET /host 回执里的 hostId（与面板 hostId 对齐；平台缓存按身份隔离） */
  hostId?: string;
  statusStatus?: number;
  /** status 端点网络层异常（单拍失败不终止轮询的回归锁） */
  statusReject?: boolean;
  /** POST /session-create 网络层异常（ApiError 分診测试用） */
  createReject?: boolean;
  /** POST /session-create 已被主机受理、但客户端回执丢失（先记账再抛网络错） */
  createAcceptedThenDrop?: boolean;
  /** POST /session-create 挂起（不返回）——双击/连按确认只发一次请求的回归锁 */
  createPending?: boolean;
}

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;
/** 主机已受理的 create POST 次数（回执丢失场景：请求送达并记账后才断响应） */
let acceptedCreatePosts = 0;
/** createPending 时挂起请求的收敛器（测试末尾手动 resolve，避免悬挂 promise） */
let resolvePendingCreate: ((r: Response) => void) | null = null;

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
      if (routes.createAcceptedThenDrop) {
        // 主机已完整受理并记账，随后回执在网络上丢失（客户端只能看到 fetch 异常）
        acceptedCreatePosts += 1;
        throw new TypeError("network down after host accepted");
      }
      if (routes.createReject) throw new TypeError("network down");
      if (routes.createPending) {
        return new Promise<Response>((resolve) => {
          resolvePendingCreate = resolve;
        });
      }
      if (routes.createStatus) {
        return new Response(JSON.stringify(routes.createBody ?? {}), {
          status: routes.createStatus,
        });
      }
      if (routes.createRawBody !== undefined) {
        return new Response(routes.createRawBody, { status: 200 });
      }
      return new Response(
        JSON.stringify(
          routes.createAcceptedBody ??
            routes.createAccepted ?? { taskId: 1, hasActiveSession: false }
        ),
        { status: 200 }
      );
    }
    if (url.includes("/create-projects")) {
      if (routes.projectsStatus) return new Response("", { status: routes.projectsStatus });
      return new Response(JSON.stringify({ projects: routes.projects ?? [] }), { status: 200 });
    }
    if (url.includes("/m/api/v1/pair/status")) {
      return new Response(
        JSON.stringify({ paired: true, approved: true, hostId: routes.hostId ?? "host-test" }),
        { status: 200 }
      );
    }
    if (url.includes("/m/api/v1/host")) {
      return new Response(
        JSON.stringify({
          host: {
            hostId: routes.hostId ?? "host-test",
            name: "test-host",
            platform: routes.hostPlatform ?? "windows",
            version: "0.0.0-test",
            bootId: "boot-test",
          },
          enabledTools: ["claude", "codex", "kimi", "opencode"],
          installedTools: ["claude", "codex", "kimi", "opencode"],
        }),
        { status: 200 }
      );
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
  const posts = fetchMock.mock.calls.filter(
    ([u]) => String(u) === "/m/api/v1/session-create/guarded"
  );
  const call = posts.at(n);
  expect(call).toBeTruthy();
  const init = call[1] as RequestInit;
  return JSON.parse(String(init.body)) as Record<string, unknown>;
}

/** status 端点被轮询的次数 */
function statusCalls(): number {
  return fetchMock.mock.calls.filter(([u]) => String(u).includes("/session-create/status")).length;
}

/** POST /session-create 的 HTTP POST 次数（重复确认/停止跟踪回归锁用） */
function createCalls(): number {
  return fetchMock.mock.calls.filter(([u, init]) => {
    const method = (init as RequestInit | undefined)?.method ?? "GET";
    return String(u) === "/m/api/v1/session-create/guarded" && method === "POST";
  }).length;
}

/** 挂载 → 选工具 claude → 手填路径 → 检查并继续 → 启动会话
 *  （进度态/错误分診测试的公共前导；核对页本身不发起网络） */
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
  fireEvent.click(screen.getByTestId("create-confirm"));
  await advance(0); // 提交落地 + 首拍轮询（挂入即拍）
}

beforeEach(() => {
  // C-7：平台能力缓存是模块级状态——逐用例清空，避免上一用例的主机平台串味。
  resetConfirmedHostIdForTests();
  vi.useFakeTimers();
  // 固定时钟：目录候选的相对时长断言（1 天前）可确定
  vi.setSystemTime(new Date("2026-10-02T10:00:00Z"));
  routes = {};
  acceptedCreatePosts = 0;
  resolvePendingCreate = null;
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
  function confirmReviewedCreate() {
    const review = screen.queryByTestId("create-submit");
    if (review) fireEvent.click(review);
    const confirm = screen.queryByTestId("create-confirm");
    if (confirm) fireEvent.click(confirm);
  }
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

  it("macOS 上终端工具不可提交，切换 OpenCode 三步核对后只走原生创建", async () => {
    routes.hostPlatform = "macos";
    routes.nativeCreate = (_url, init) =>
      receipt(JSON.parse(String(init?.body)).requestId, "pending");
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "opencode"])}
        installedTools={new Set(["claude", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    expect(screen.getByTestId("create-platform-unsupported")).toHaveTextContent("macos");
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    expect(screen.queryByTestId("create-platform-unsupported")).toBeNull();
    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.getByTestId("create-review-path")).toHaveTextContent(nativeDirectory);
    expect(screen.getByTestId("create-review-first-message")).toHaveTextContent("不发送首句");
    expect(screen.queryByTestId("create-review-default-first")).toBeNull();
    expect(createPosts()).toHaveLength(0);
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(nativeCalls()).toEqual([[nativeCreatePath, "POST"]]);
    expect(createCalls()).toBe(0);
    expect(screen.getByRole("status")).toHaveTextContent("结果待确认");
  });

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
    confirmReviewedCreate();
    await advance(0);

    const createCalls = fetchMock.mock.calls
      .filter(
        ([url]) =>
          url === "/m/api/v1/session-create/guarded" || String(url).startsWith(nativeCreatePath)
      )
      .map(([url, init]) => [String(url), init?.method ?? "GET"]);
    expect(createCalls).toEqual([["/m/api/v1/session-create/guarded", "POST"]]);
    const body = createBody();
    expect(body).toMatchObject({
      tool: "opencode",
      projectPath: nativeDirectory,
      expectedHostId: "host-test",
    });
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
    confirmReviewedCreate();
    await advance(0);

    const createCalls = fetchMock.mock.calls
      .filter(
        ([url]) =>
          url === "/m/api/v1/session-create/guarded" || String(url).startsWith(nativeCreatePath)
      )
      .map(([url, init]) => [String(url), init?.method ?? "GET"]);
    expect(createCalls).toEqual([["/m/api/v1/session-create/guarded", "POST"]]);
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
    confirmReviewedCreate();
    await advance(0);

    // 共享生命周期：Windows OpenCode 也可以带显式首句提交（后端负责发送），
    // 不能再走「只能空白终端」的前端拦截。
    expect(createPosts().map(([url]) => String(url))).toEqual(["/m/api/v1/session-create/guarded"]);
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
    confirmReviewedCreate();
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

  it.each([null, "  "])("OpenCode 未确认主机 %s 时不能进入无效核对页", async (hostId) => {
    routes.openCodePolicy = windowsLegacyPolicy();
    installFetch();
    render(
      <CreateSessionSheet
        hostId={hostId}
        enabledTools={new Set(["opencode"])}
        installedTools={new Set(["opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    expect(screen.getByTestId("create-host-pending")).toBeVisible();
    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.queryByTestId("create-confirm")).toBeNull();
  });

  it("Windows OpenCode 后台完成保留提示，重开后不抢导航", async () => {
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
    const props = {
      enabledTools: new Set(["opencode"]),
      installedTools: new Set(["opencode"]),
      boardSessions: [
        boardSession({
          id: nativeSessionId,
          agentType: "opencode",
          windowIdentity: "window-exact",
        }),
      ],
      onOpenSession: vi.fn(),
      onClose: vi.fn(),
      onActivityChange: vi.fn(),
    };
    const view = render(<CreateSessionSheet {...props} />);
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    confirmReviewedCreate();
    await advance(0);
    view.rerender(<CreateSessionSheet {...props} visible={false} />);
    routes.status = {
      phase: "done",
      detail: "请在主机核对",
      sessionId: nativeSessionId,
      spawnedPid: 4242,
    };
    await advance(2000);
    expect(props.onClose).not.toHaveBeenCalled();
    expect(props.onActivityChange).toHaveBeenLastCalledWith(true);
    view.rerender(<CreateSessionSheet {...props} />);
    await advance(0);
    expect(screen.getByTestId("create-detail")).toHaveTextContent("请在主机核对");
    expect(props.onOpenSession).not.toHaveBeenCalled();
    expect(props.onClose).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("create-check-board"));
    expect(props.onClose).toHaveBeenCalledTimes(1);
    expect(props.onActivityChange).toHaveBeenLastCalledWith(false);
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
    confirmReviewedCreate();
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
    confirmReviewedCreate();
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
      confirmReviewedCreate();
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
        confirmReviewedCreate();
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
    confirmReviewedCreate();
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
    confirmReviewedCreate();
    await advance(0);

    expect(screen.getByTestId("create-error").textContent).toContain("创建请求失败");
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe(
      "先帮我看看"
    );
    // 只发一次旧创建入口，未把显式首句误送原生创建
    expect(createPosts().map(([url]) => String(url))).toEqual(["/m/api/v1/session-create/guarded"]);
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
    confirmReviewedCreate();
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    // 取消跟踪后原请求仍未知，同目录不得再次 POST。
    fireEvent.click(screen.getByTestId("create-cancel"));
    confirmReviewedCreate();
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(screen.getByRole("button", { name: /核对/ })).toBeInTheDocument();

    // 改目录 → 新窗目标，换新 requestId

    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/projects/beta" },
    });
    confirmReviewedCreate();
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
    confirmReviewedCreate();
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
    confirmReviewedCreate();
    await advance(0);
    const idA = createBody(0).requestId as string;
    expect(idA).toMatch(/^[a-f0-9]{32}$/);

    // 结果未知 → 取消跟踪回表单，换 B 目录提交（B 拿到独立新 ID）。
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/projects/beta" },
    });
    confirmReviewedCreate();
    await advance(0);
    const idB = createBody(1).requestId as string;
    expect(idB).toMatch(/^[a-f0-9]{32}$/);
    expect(idB).not.toBe(idA);

    // 回到 A 只能核对原 ID，不能第三次 POST。
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: nativeDirectory },
    });
    confirmReviewedCreate();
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
      confirmReviewedCreate();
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
    confirmReviewedCreate();
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    // 终态失败 → 返回重试 → 同目录再提交：必须生成新 requestId（旧 ID 已清除，
    // 不复用已证明未起窗的请求，避免服务端把新尝试当成旧请求重放）。
    fireEvent.click(screen.getByTestId("create-retry"));
    confirmReviewedCreate();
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
    confirmReviewedCreate();
    await advance(0);
    const first = createBody(0).requestId as string;
    expect(first).toMatch(/^[a-f0-9]{32}$/);

    fireEvent.click(screen.getByTestId("create-retry"));
    confirmReviewedCreate();
    await advance(0);
    expect(createPosts()).toHaveLength(1);
    expect(localStorage.getItem("tuvis.opencode.terminalCreatePending")).toContain(first);
    expect(screen.getByRole("button", { name: /核对/ })).toBeInTheDocument();
  });

  function createPosts() {
    return fetchMock.mock.calls.filter(
      ([url, init]) =>
        init?.method === "POST" &&
        (url === "/m/api/v1/session-create/guarded" || String(url).startsWith(nativeCreatePath))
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
    confirmReviewedCreate();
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
    confirmReviewedCreate();
    await advance(0);

    expect(readPolicy).toHaveBeenCalledTimes(1);
    expect(createPosts()).toEqual([]);
  });

  it.each(["not_sent", "blocked", "pending", "missing"] as const)(
    "T10a F1 %s 刷新后可明确结束本机核对，下一次提交使用新 ID",
    async (state) => {
      let oldId = "";
      let readUrl = "";
      routes.nativeCreate = (url, init) => {
        if (!oldId && init?.method === "POST") {
          oldId = JSON.parse(String(init.body)).requestId;
          readUrl = `${nativeCreatePath}?requestId=${oldId}`;
          if (state !== "not_sent") throw new TypeError("lost reply");
        } else if (url !== readUrl) {
          return receipt(JSON.parse(String(init?.body)).requestId, "opened");
        }
        if (state === "missing") return new Response(null, { status: 404 });
        return Response.json({
          requestId: oldId,
          directory: nativeDirectory,
          sessionId: state === "blocked" ? nativeSessionId : null,
          creation: state === "not_sent" ? state : "unconfirmed",
          window: state === "pending" ? state : "blocked",
          firstSentenceStatus: null,
          reasonCode: "OC_READ_BUSY",
          reason: "busy",
        });
      };
      installFetch();
      const sheet = await prepareSubmit();
      confirmReviewedCreate();
      await advance(0);
      expect(nativeCalls()).toEqual([[nativeCreatePath, "POST"]]);
      expect(localStorage.getItem(nativeRequestKey)).toBe(oldId);
      sheet.unmount();
      fetchMock.mockClear();
      renderNativeSheet();
      await advance(0);
      if (state === "not_sent") {
        fireEvent.click(screen.getByRole("button", { name: "返回编辑" }));
      } else {
        expect(screen.queryByText("创建请求未发出")).toBeNull();
        fireEvent.click(screen.getByRole("button", { name: "结束本机核对" }));
        expect(localStorage.getItem(nativeRequestKey)).toBe(oldId);
        fireEvent.click(screen.getByRole("button", { name: "确认结束核对" }));
      }
      await advance(0);
      expect(localStorage.getItem(nativeRequestKey)).toBeNull();
      expect(nativeCalls()).toEqual([[readUrl, "GET"]]);
      fireEvent.click(screen.getByTestId("create-tool-opencode"));
      fireEvent.click(screen.getByTestId("create-manual-toggle"));
      fireEvent.change(screen.getByTestId("create-manual-input"), {
        target: { value: nativeDirectory },
      });
      confirmReviewedCreate();
      await advance(0);
      expect(nativeCalls().filter(([, method]) => method === "POST")).toEqual([
        [nativeCreatePath, "POST"],
      ]);
      expect(localStorage.getItem(nativeRequestKey)).not.toBe(oldId);
      expect(screen.getByRole("status")).toHaveTextContent("桌面窗口已打开");
    }
  );

  it("T10a F1 已发后断链结束核对保留首句且不再自动投递", async () => {
    routes.nativeCreate = () => {
      throw new TypeError("disconnected");
    };
    installFetch();
    await prepareSubmit();
    fireEvent.change(screen.getByTestId("create-first-message"), { target: { value: "保留首句" } });
    confirmReviewedCreate();
    await advance(0);
    fireEvent.click(screen.getByRole("button", { name: "结束本机核对" }));
    fireEvent.click(screen.getByRole("button", { name: "确认结束核对" }));
    await advance(0);
    expect(screen.getByTestId("create-first-message")).toHaveValue("保留首句");
    expect(nativeCalls()).toEqual([[nativeCreatePath, "POST"]]);
  });

  it("T10a F1 409 无请求号不能证明未发，结束核对不删除另一个请求", async () => {
    routes.nativeCreate = () => Response.json({ reasonCode: "OC_STORE_FAILED" }, { status: 409 });
    installFetch();
    await prepareSubmit();
    confirmReviewedCreate();
    await advance(0);
    expect(localStorage.getItem(nativeRequestKey)).toMatch(/^[0-9a-f]{32}$/);
    expect(screen.queryByText("创建请求未发出")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "结束本机核对" }));
    const newId = "e".repeat(32);
    localStorage.setItem(nativeRequestKey, newId);
    fireEvent.click(screen.getByRole("button", { name: "确认结束核对" }));
    await advance(0);
    expect(localStorage.getItem(nativeRequestKey)).toBe(newId);
    expect(nativeCalls()).toEqual([[nativeCreatePath, "POST"]]);
  });

  it.each([false, true])(
    "T10a F2 异常 ID 刷新后仅可本机清理，其他标签已更换=%s",
    async (replaced) => {
      const invalid = "not-a-request-private-value";
      localStorage.setItem(nativeRequestKey, invalid);
      routes.nativeCreate = (_url, init) =>
        receipt(JSON.parse(String(init?.body)).requestId, "opened");
      installFetch();
      const sheet = renderNativeSheet();
      await advance(0);
      sheet.unmount();
      renderNativeSheet();
      await advance(0);
      expect(screen.getByRole("status")).toHaveTextContent("本机创建记录无效");
      expect(document.body.textContent).not.toContain(invalid);
      expect(screen.queryByRole("button", { name: "核对本次创建" })).toBeNull();
      expect(nativeCalls()).toEqual([]);
      fireEvent.click(screen.getByRole("button", { name: "结束本机核对" }));
      if (replaced) localStorage.setItem(nativeRequestKey, "b".repeat(32));
      fireEvent.click(screen.getByRole("button", { name: "确认结束核对" }));
      await advance(0);
      expect(nativeCalls()).toEqual([]);
      expect(localStorage.getItem(nativeRequestKey)).toBe(replaced ? "b".repeat(32) : null);
      if (replaced) {
        expect(screen.getByRole("alert")).toBeInTheDocument();
        return;
      }
      fireEvent.click(screen.getByTestId("create-tool-opencode"));
      fireEvent.click(screen.getByTestId("create-manual-toggle"));
      fireEvent.change(screen.getByTestId("create-manual-input"), {
        target: { value: nativeDirectory },
      });
      confirmReviewedCreate();
      await advance(0);
      expect(nativeCalls()).toEqual([[nativeCreatePath, "POST"]]);
      expect(localStorage.getItem(nativeRequestKey)).toMatch(/^[a-f0-9]{32}$/);
      expect(JSON.stringify(fetchMock.mock.calls)).not.toContain(invalid);
    }
  );

  it("连续点击提交只发送一次原生创建请求", async () => {
    const pending = Promise.withResolvers<Response>();
    routes.nativeCreate = () => pending.promise;
    installFetch();
    await prepareSubmit();

    fireEvent.click(screen.getByTestId("create-submit"));
    const submit = screen.getByTestId("create-confirm");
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

    confirmReviewedCreate();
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

  it.each([
    ["not_sent", "首句未发送"],
    ["queued", "首句在兔维斯本地排队"],
    ["acknowledged", "OpenCode 已受理首句，等待确认送达"],
    ["unconfirmed", "首句送达结果未知，请核对原请求"],
    [undefined, "首句送达结果未知，请核对原请求"],
  ] as const)("T10c 开窗后的 %s 首句跨刷新只核对原请求", async (state, text) => {
    const requestId = "f".repeat(32);
    localStorage.setItem(nativeRequestKey, requestId);
    routes.nativeCreate = () =>
      Response.json({
        requestId,
        sessionId: nativeSessionId,
        directory: nativeDirectory,
        creation: "created",
        window: "opened",
        firstSentenceStatus: state,
        reasonCode: null,
        reason: null,
      });
    installFetch();
    renderNativeSheet();
    await advance(0);
    expect(screen.getByText(text)).toBeInTheDocument();
    expect(screen.queryByText("开始另一次新建")).toBeNull();
    expect(screen.queryByText("继续窗口与首句")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "核对本次创建" }));
    await advance(0);
    expect(nativeCalls()).toEqual(
      Array(2).fill([nativeCreatePath + "?requestId=" + requestId, "GET"])
    );
    fireEvent.click(screen.getByRole("button", { name: "结束本机核对" }));
    fireEvent.click(screen.getByRole("button", { name: "确认结束核对" }));
    await advance(0);
    expect(localStorage.getItem(nativeRequestKey)).toBeNull();
    expect(nativeCalls()).toHaveLength(2);
  });

  it("T10c 首句确认迟到不能解开另一个请求或导航到同 SID 旁窗", async () => {
    const id = "a".repeat(32);
    const replacement = "b".repeat(32);
    localStorage.setItem(nativeRequestKey, id);
    const delayed = Promise.withResolvers<Response>();
    let reads = 0;
    const opened = (state: string) =>
      Response.json({
        requestId: id,
        sessionId: nativeSessionId,
        directory: nativeDirectory,
        creation: "created",
        window: "opened",
        windowIdentity: "original-physical-window",
        firstSentenceStatus: state,
        reasonCode: null,
        reason: null,
      });
    routes.nativeCreate = () => (++reads === 1 ? opened("unconfirmed") : delayed.promise);
    installFetch();
    renderNativeSheet();
    await advance(0);
    expect(screen.queryByText("查看会话")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "核对本次创建" }));
    localStorage.setItem(nativeRequestKey, replacement);
    delayed.resolve(opened("confirmed"));
    await advance(0);
    expect(screen.queryByText("首句已在 OpenCode 中确认送达")).toBeNull();
    expect(screen.queryByText("开始另一次新建")).toBeNull();
    expect(localStorage.getItem(nativeRequestKey)).toBe(replacement);
    expect(nativeCalls()).toEqual(Array(2).fill([nativeCreatePath + "?requestId=" + id, "GET"]));
  });

  it("已确认会话的窗口待处理时只提供继续窗口操作", async () => {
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
    confirmReviewedCreate();
    await advance(0);

    expect(screen.getByRole("button", { name: "继续核对或打开原窗口" })).toBeEnabled();
  });

  it("重新挂载后按保存的请求 ID 仅读取并查看原会话", async () => {
    routes.nativeCreate = (_url, init) => {
      const { requestId } = JSON.parse(String(init?.body));
      return receipt(requestId, "failed");
    };
    installFetch();
    const sheet = await prepareSubmit();
    confirmReviewedCreate();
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
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath("帮我跑一遍测试");
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      firstMessage: "帮我跑一遍测试",
      expectedHostId: "host-test",
      requestId: expect.any(String),
    });

    // 取消回表单 → 清空首句重提：firstMessage 键省略（undefined 不序列化）
    fireEvent.click(screen.getByTestId("create-cancel"));
    fireEvent.change(screen.getByTestId("create-first-message"), { target: { value: "" } });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      expectedHostId: "host-test",
      requestId: expect.any(String),
    });
  });
});

// ==== 核对页（填写 → 核对 → 进度；核对不发起网络）====
describe("CreateSessionSheet 核对页", () => {
  it("四家工具准入：未启用/未安装均置灰，不可选中也不可提交；仅可用工具能进入核对页", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex"])}
        installedTools={new Set(["claude", "kimi"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.getByTestId("create-tool-claude")).toBeEnabled();
    expect(screen.getByTestId("create-tool-codex")).toBeDisabled();
    expect(screen.getByTestId("create-tool-codex").textContent).toContain("未安装");
    expect(screen.getByTestId("create-tool-kimi")).toBeDisabled();
    expect(screen.getByTestId("create-tool-kimi").textContent).toContain("未启用");
    expect(screen.getByTestId("create-tool-opencode")).toBeDisabled();
    expect(screen.getByTestId("create-tool-opencode").textContent).toContain("未安装");

    // 置灰工具点击无效：无可用工具 → 主按钮禁用，不进入核对页
    fireEvent.click(screen.getByTestId("create-tool-codex"));
    fireEvent.click(screen.getByTestId("create-tool-kimi"));
    fireEvent.click(screen.getByTestId("create-tool-opencode"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    expect(screen.queryByTestId("create-review")).not.toBeInTheDocument();

    // 唯一可用工具 → 可进入核对页
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.getByTestId("create-review")).toBeInTheDocument();
  });

  it("准入名单晚到导致已选工具失效：主按钮禁用，不能进入核对页", async () => {
    installFetch();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-codex"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    expect(screen.getByTestId("create-submit")).toBeEnabled();

    // 主机载荷落地后 codex 不在受管名单：已选工具不可提交
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    expect(screen.queryByTestId("create-review")).not.toBeInTheDocument();
  });

  it("核对期间 host 名单晚到导致工具失效：启动钮立即禁用并给出原因，不发送请求", async () => {
    installFetch();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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
    expect(screen.getByTestId("create-confirm")).toBeEnabled();

    // host 载荷晚到：claude 不在受管名单 → 核对页启动钮必须同步禁用并说明
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["codex"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        onClose={vi.fn()}
      />
    );
    expect(screen.getByTestId("create-review-tool-warning").textContent).toBe("工具未启用或未安装");
    expect(screen.getByTestId("create-confirm")).toBeDisabled();
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createCalls()).toBe(0);

    // 返回编辑仍可用（草稿在，工具选择保留）
    fireEvent.click(screen.getByTestId("create-review-back"));
    expect(screen.getByTestId("create-tool-claude")).toHaveAttribute("aria-pressed", "true");
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\alpha"
    );
  });

  it("核对页集中显示主机、工具、完整目录与实际首句；确认前零网络请求", async () => {
    installFetch();
    const longPath = `E:\\proj\\${"very-long-segment\\".repeat(12)}alpha`;
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        onClose={vi.fn()}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), { target: { value: longPath } });
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "  帮我跑一遍测试  " },
    });
    fireEvent.click(screen.getByTestId("create-submit"));

    expect(screen.getByTestId("create-review")).toBeInTheDocument();
    expect(screen.getByTestId("create-review-host").textContent).toBe("JARVIS-Win");
    expect(screen.getByTestId("create-review-tool").textContent).toBe("Claude");
    // 完整目录：逐字渲染，非截断单行
    expect(screen.getByTestId("create-review-path").textContent).toBe(longPath);
    expect(screen.getByTestId("create-review-path").className).not.toContain("truncate");
    expect(screen.getByTestId("create-review-path").className).toContain("break-all");
    // 实际将发送的首句 = trim 后原文
    expect(screen.getByTestId("create-review-first-message").textContent).toBe("帮我跑一遍测试");
    // 核对页说明只使用这台已配对主机
    expect(screen.getByTestId("create-review-host-note").textContent).toContain(
      "只会在已配对主机「JARVIS-Win」上启动会话"
    );
    expect(createCalls()).toBe(0);
  });

  it("主机名未知 → 核对页显示中性「已配对主机」，不编造名称", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName={null}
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

    expect(screen.getByTestId("create-review-host").textContent).toBe("已配对主机");
    expect(screen.getByTestId("create-review-host-note").textContent).toContain("已配对主机");
  });

  it("留空首句 → 核对页显示默认 hi；创建请求仍省略 firstMessage（后端同缺省值）", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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
    expect(screen.getByTestId("create-review-first-message").textContent).toBe("hi");
    expect(screen.getByTestId("create-review-default-first")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      expectedHostId: "host-test",
      requestId: expect.any(String),
    });
  });

  it("返回编辑：工具/目录/首句原样保留，返回期间零创建请求；再次核对值不变", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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
      target: { value: "保留这句" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));

    fireEvent.click(screen.getByTestId("create-review-back"));
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.getByTestId("create-tool-claude")).toHaveAttribute("aria-pressed", "true");
    expect((screen.getByTestId("create-manual-input") as HTMLInputElement).value).toBe(
      "E:\\proj\\alpha"
    );
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe("保留这句");
    expect(createCalls()).toBe(0);

    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.getByTestId("create-review-path").textContent).toBe("E:\\proj\\alpha");
    expect(screen.getByTestId("create-review-first-message").textContent).toBe("保留这句");
    expect(createCalls()).toBe(0);
  });

  it("服务端 400/409 拒绝回到表单保留草稿并显示可读原因（核对不是终态），修改后可重试", async () => {
    routes.createStatus = 400;
    routes.createBody = { reasonCode: "blacklisted" };
    installFetch();
    await submitWithManualPath("第一句");
    expect(screen.getByTestId("create-error").textContent).toBe("路径命中危险目录黑名单");
    // 回到表单（可改可再审），草稿保留；非受理未知
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-acceptance-unknown")).not.toBeInTheDocument();
    expect((screen.getByTestId("create-first-message") as HTMLInputElement).value).toBe("第一句");

    // 明确拒绝：实际修改路径与首句后可再次提交，第二次请求体必须是修正后的值
    routes.createStatus = undefined;
    routes.createBody = undefined;
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\beta" },
    });
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "第二句" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    expect(screen.getByTestId("create-review-path").textContent).toBe("E:\\proj\\beta");
    expect(screen.getByTestId("create-review-first-message").textContent).toBe("第二句");
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createCalls()).toBe(2);
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\beta",
      firstMessage: "第二句",
      expectedHostId: "host-test",
      requestId: expect.any(String),
    });
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");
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

// ==== 提交错误分診（400 reasonCode / 409 / 403 / 受理未知）====
describe("CreateSessionSheet 提交错误分診", () => {
  it("409 conflict →「已有创建任务进行中」", async () => {
    routes.createStatus = 409;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("已有创建任务进行中");
    // 明确拒绝：仍停留表单态（未进入进度轮询），可改可重试
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-acceptance-unknown")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-check-board")).not.toBeInTheDocument();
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

  it("起窗前目录复核失败时提示零启动零发送", async () => {
    routes.status = {
      phase: "failed",
      detail: "CREATE_DIRECTORY_CHANGED: 目录已改变",
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-detail")).toHaveTextContent("未启动终端，也未发送首句");
  });

  it("目录无法核验时显示本地化提示", async () => {
    routes.createStatus = 400;
    routes.createBody = {
      reasonCode: "directory_unresolved",
      reason: "The canonical project directory is unavailable",
    };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error")).toHaveTextContent("无法核验项目目录");
  });

  it("400 + reasonCode=path_too_long → 码表映射「路径超长」（评审 P1-7：端点三码全集补齐）", async () => {
    routes.createStatus = 400;
    routes.createBody = { reasonCode: "path_too_long" };
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("路径超长（上限 10000 字符）");
  });

  it("R05：启动请求绑定核对页确认的稳定 hostId", async () => {
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        hostId="host-a-stable-id"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createBody()).toMatchObject({ expectedHostId: "host-a-stable-id" });
  });

  it("网络异常（请求已发出、响应丢失，主机可能已受理）→ 受理未知，只引导回看板核对", async () => {
    // 先让 mock 记一次「主机已受理」的完整 POST，再在回执阶段抛网络错
    routes.createAcceptedThenDrop = true;
    installFetch();
    const onClose = vi.fn();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        onClose={onClose}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "第一句" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    // 主机已受理 1 次、HTTP POST 恰 1 次；客户端只丢了 taskId 回执
    expect(acceptedCreatePosts).toBe(1);
    expect(createCalls()).toBe(1);
    expect(statusCalls()).toBe(1); // 无数字 taskId 也按原 requestId 核对，绝不重建
    const unknownText = screen.getByTestId("create-acceptance-unknown").textContent ?? "";
    expect(unknownText).toContain("受理");
    expect(unknownText).toContain("暂未显示不代表主机未受理");
    expect(unknownText).not.toContain("关闭后");
    expect(unknownText).not.toContain("重新发起");
    // 保留本次启动的完整目标信息（工具/目录/首句），供用户回看板核对
    expect(screen.getByTestId("create-review-tool").textContent).toBe("Claude");
    expect(screen.getByTestId("create-review-path").textContent).toBe("E:\\proj\\alpha");
    expect(screen.getByTestId("create-review-first-message").textContent).toBe("第一句");
    // 不得引导再次启动同一次创建：确认/重试/回表单/检查并继续全部不存在
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-review-back")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-submit")).not.toBeInTheDocument();
    // 主入口 = 回看板核对
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();

    // 时间推进不自动重发（无重试定时器）
    await advance(10_000);
    expect(createCalls()).toBe(1);

    fireEvent.click(screen.getByTestId("create-check-board"));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(createCalls()).toBe(1);
    // 未发送首句（session-send 零请求）
    expect(fetchMock.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);

    // 关闭后重开 = 全新表单（开始一次新任务，不续上一次创建）
    cleanup();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude", "codex", "kimi", "opencode"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-acceptance-unknown")).not.toBeInTheDocument();
    expect(createCalls()).toBe(1);
  });

  it.each([
    ["非 JSON 响应体", { createRawBody: "not-json" }],
    ["JSON 但缺 taskId（{}）", { createAcceptedBody: {} }],
    ["JSON 带 kind 但无合法 taskId", { createAcceptedBody: { kind: "bad_request" } }],
    ["JSON 带 kind 且有合法 taskId", { createAcceptedBody: { taskId: 7, kind: "bad_request" } }],
  ])("2xx 回执非法（%s）→ 受理未知：按原 requestId 核对、不提供重试", async (_label, route) => {
    Object.assign(routes, route);
    installFetch();
    await submitWithManualPath("第一句");
    expect(createCalls()).toBe(1);
    expect(statusCalls()).toBe(1); // 回执残缺仍只查原 requestId，不启动新创建
    expect(screen.getByTestId("create-acceptance-unknown")).toBeInTheDocument();
    // 带 kind 的异常 2xx 也不得误判为明确拒绝（无分诊错误、无表单提交入口）
    expect(screen.queryByTestId("create-error")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-submit")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
  });

  it("5xx（服务端异常）→ 同样按受理未知处理（不假定请求未受理）", async () => {
    routes.createStatus = 500;
    routes.createBody = { error: "internal" };
    installFetch();
    await submitWithManualPath();
    expect(createCalls()).toBe(1);
    expect(screen.getByTestId("create-acceptance-unknown")).toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
  });

  it("提交 403（设备失效）→「设备已失效，请重新配对」，留表单可重试（评审修复④）", async () => {
    routes.createStatus = 403;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-error").textContent).toBe("设备已失效，请重新配对");
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-acceptance-unknown")).not.toBeInTheDocument();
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
      fetchMock.mock.calls.filter(([u]) => String(u) === "/m/api/v1/session-create/guarded").length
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

  it("四相进度按真实状态标「完成/当前/待进行」；done 时四相全完成", async () => {
    routes.status = { phase: "injecting_first", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    const stepState = (p: string) =>
      screen.getByTestId(`create-phase-step-${p}`).getAttribute("data-state");
    expect(stepState("opening_terminal")).toBe("done");
    expect(stepState("dialog_handling")).toBe("done");
    expect(stepState("injecting_first")).toBe("current");
    expect(stepState("waiting_materialize")).toBe("pending");
    expect(screen.getByTestId("create-phase-step-injecting_first")).toHaveAttribute(
      "aria-current",
      "step"
    );

    // 相变：等待上板 → 前三相完成，第四相当前
    routes.status = {
      phase: "waiting_materialize",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    await advance(2000);
    expect(stepState("opening_terminal")).toBe("done");
    expect(stepState("dialog_handling")).toBe("done");
    expect(stepState("injecting_first")).toBe("done");
    expect(stepState("waiting_materialize")).toBe("current");

    // done：四相全完成
    routes.status = { phase: "done", detail: null, sessionId: null, spawnedPid: 1 };
    await advance(2000);
    for (const p of [
      "opening_terminal",
      "dialog_handling",
      "injecting_first",
      "waiting_materialize",
    ]) {
      expect(stepState(p)).toBe("done");
    }
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument(); // 不伪造百分比
  });

  it("轮询未回包时不发明进度：四相全为待进行", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    routes.statusReject = true;
    installFetch();
    await submitWithManualPath();
    expect(screen.getByTestId("create-phase").textContent).toBe("正在获取进度…");
    for (const p of [
      "opening_terminal",
      "dialog_handling",
      "injecting_first",
      "waiting_materialize",
    ]) {
      expect(screen.getByTestId(`create-phase-step-${p}`)).toHaveAttribute("data-state", "pending");
    }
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

  it("404 no_task → 不提供重建；保留原请求继续核对，恢复后仍只创建一个任务", async () => {
    routes.statusStatus = 404;
    installFetch();
    await submitWithManualPath("第一句");
    // C-7：404 = 结果未知 → 中性「待核对」，不是失败，也不引导普通重试。
    expect(screen.getByTestId("create-phase").textContent).toBe("待核对");
    expect(screen.getByTestId("create-detail").textContent).toBe(
      "任务已失效（主机可能重启），请返回看板确认结果"
    );
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();

    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBeGreaterThan(calls);
    routes.statusStatus = undefined;
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "sess-original",
      spawnedPid: 42,
      launchAttribution: "launch_marker_env",
    };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(createCalls()).toBe(1);
  });

  it("轮询 403（设备失效）→「设备已失效，请重新配对」，停拍（评审修复④）", async () => {
    routes.statusStatus = 403;
    installFetch();
    await submitWithManualPath("第一句");
    expect(screen.getByTestId("create-error").textContent).toBe("设备已失效，请重新配对");
    // 同未知结果口径：先回看板（主），重试保留为次要
    const check = screen.getByTestId("create-check-board");
    const retry = screen.getByTestId("create-retry");
    expect(check.compareDocumentPosition(retry) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(check.className).toContain("bg-[var(--btnp)]");
    expect(retry.className).toContain("border-[var(--cb)]");
    const calls = statusCalls();
    await advance(6000);
    expect(statusCalls()).toBe(calls); // 停拍：403 空转无意义
  });
});

// ==== 终态分支（failed 重试 / done 跳转 / 取消）====
describe("CreateSessionSheet 终态与跳转", () => {
  it("R08：failed + uncertain 主文案中性「待核对」并保留最后已证阶段；普通重试/再次创建均为零", async () => {
    // 先到真实阶段（开终端），再收口为「可能已写」的失败——进度条必须停在
    // 最后已证阶段，主文案不得用红色「失败」冒充确定结论。
    routes.status = {
      phase: "opening_terminal",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    await submitWithManualPath("original-first-message");
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");
    routes.status = {
      phase: "failed",
      detail: "首句可能已写入，结果待核对",
      sessionId: null,
      spawnedPid: 42,
      uncertain: true,
    };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("待核对");
    expect(screen.getByTestId("create-detail").textContent).toContain("结果待核对");
    // 最后已证阶段保留：开终端标为当前步（不是全未开始）。
    expect(screen.getByTestId("create-phase-step-opening_terminal")).toHaveAttribute(
      "data-state",
      "current"
    );
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
    expect(screen.getByTestId("create-close-secondary")).toBeInTheDocument();
    const creates = createCalls();
    await advance(6000);
    expect(createCalls()).toBe(creates);
    expect(fetchMock.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);
  });

  it("done 缺已证归属：即使 sid 已上板也不自动导航，只给待核对出口", async () => {
    // 后端会按缺归属降级；本用例守前端防线（旧后端/坏回执仍可能回 done）。
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "s9",
      spawnedPid: 1,
      launchAttribution: null,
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(2000);
    // 看板快照出现同身份新卡——缺归属仍不得自动跳转。
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "s9", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
        ]}
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-unproven-done-hint")).toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
  });

  it("非 Windows 主机：提交前如实呈现不支持，零 POST（不走完流程才报错）", async () => {
    routes.hostPlatform = "macos";
    routes.hostId = "mac-host";
    installFetch();
    render(
      <CreateSessionSheet
        hostId="mac-host"
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    const notice = screen.getByTestId("create-platform-unsupported");
    expect(notice.textContent).toContain("macos");
    expect(notice.textContent).toContain("本主机不支持");
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/tmp/proj-mac" },
    });
    expect(screen.getByTestId("create-submit")).toBeDisabled();
    fireEvent.click(screen.getByTestId("create-submit"));
    await advance(0);
    expect(screen.queryByTestId("create-review")).not.toBeInTheDocument();
    expect(createCalls()).toBe(0);
  });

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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("等待上板");

    // 下一拍 done + sessionId：快照尚无新卡 → 不跳转，等待
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "s9",
      spawnedPid: 1,
      launchAttribution: "launch_marker_env",
    };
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

    // 快照继续更新也不重复跳转（一次性闩）
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "s9", agentType: "claude" }),
          boardSession({ id: "s10", agentType: "claude" }),
        ]}
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
  });

  it("完整创建轨迹：真实相序 → done 未上板 → 同名旧项 → 正确身份才跳转一次", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    const onOpenSession = vi.fn();
    const onClose = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");

    // 真实相序推进：注入首句 → 等待上板
    routes.status = { phase: "injecting_first", detail: null, sessionId: null, spawnedPid: null };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("注入首句");
    expect(screen.getByTestId("create-phase-step-dialog_handling")).toHaveAttribute(
      "data-state",
      "done"
    );
    routes.status = {
      phase: "waiting_materialize",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    await advance(2000);

    // done + sessionId，但快照还没有新卡：不跳
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "s9",
      spawnedPid: 1,
      launchAttribution: "launch_marker_env",
    };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(onOpenSession).not.toHaveBeenCalled();

    // 同名旧项（id 不同）：仍不跳
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({
            id: "old",
            agentType: "claude",
            projectName: "alpha",
            title: "alpha",
          }),
        ]}
        hostName="JARVIS-Win"
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();

    // 正确身份（agentType + id）出现 → 只跳一次并关闭
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({
            id: "old",
            agentType: "claude",
            projectName: "alpha",
            title: "alpha",
          }),
          boardSession({ id: "s9", agentType: "claude" }),
        ]}
        hostName="JARVIS-Win"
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
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "s9",
      spawnedPid: 1,
      launchAttribution: "launch_marker_env",
    };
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
    fireEvent.click(screen.getByTestId("create-confirm"));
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

  it("连续两次确认/Enter：只发出一次 /session-create POST", async () => {
    routes.createPending = true;
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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

    // 第一次确认：请求挂起（提交中）；第二次点按钮 + 表单提交（Enter 等价）均被闩住
    fireEvent.click(screen.getByTestId("create-confirm"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    fireEvent.submit(screen.getByTestId("create-review-form"));
    await advance(0);
    expect(createCalls()).toBe(1);

    // 收敛挂起请求 → 正常进入进度态
    await act(async () => {
      resolvePendingCreate?.(
        new Response(JSON.stringify({ taskId: 1, hasActiveSession: false }), { status: 200 })
      );
    });
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("开终端");
  });

  it("R08：受理回执迟到时，抢先 404 不得终止原 requestId 的后续核对", async () => {
    routes.createPending = true;
    routes.statusStatus = 404;
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude"])}
        boardSessions={[]}
        hostId="host-a"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    routes.statusStatus = undefined;
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "sess-original",
      spawnedPid: 42,
      launchAttribution: "launch_marker_env",
    };
    await act(async () => {
      resolvePendingCreate?.(
        new Response(JSON.stringify({ taskId: 1, hasActiveSession: false }), { status: 200 })
      );
    });
    await advance(0);
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(createCalls()).toBe(1);
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
  });

  it("R08：POST 永不结算 → 30s 预算内按同 hostId+requestId GET 核对，绝不重发创建", async () => {
    routes.createPending = true;
    routes.status = {
      phase: "opening_terminal",
      detail: null,
      sessionId: null,
      spawnedPid: null,
    };
    installFetch();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude"])}
        boardSessions={[]}
        hostId="host-a"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    // POST 已发出但回执永不到达：拿住原 requestId 作为核对锚
    expect(createCalls()).toBe(1);
    const originalRequestId = createBody().requestId;
    expect(typeof originalRequestId).toBe("string");

    // 有限预算（与发送前台预算同口径 30s）内必须开始按原请求核对——
    // 不能因「提交中」永久挡住核对，也不能借此再次 POST
    await advance(30_000);
    expect(createCalls()).toBe(1);
    const statusUrls = fetchMock.mock.calls
      .map(([u]) => String(u))
      .filter((u) => u.includes("/session-create/status"));
    expect(statusUrls.length).toBeGreaterThan(0);
    for (const url of statusUrls) {
      const query = new URL(url, "http://localhost").searchParams;
      expect(query.get("requestId")).toBe(originalRequestId);
      expect(query.get("expectedHostId")).toBe("host-a");
    }

    // 继续推进仍不重发，也不出现「重试/再次启动」入口
    await advance(60_000);
    expect(createCalls()).toBe(1);
    expect(fetchMock.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();

    // 收敛挂起的 POST，避免悬挂 promise
    await act(async () => {
      resolvePendingCreate?.(
        new Response(JSON.stringify({ taskId: 1, hasActiveSession: false }), { status: 200 })
      );
    });
  });

  it("R08：受理未知后的暂时 404 保留原请求并继续核对，不重建不重发首句", async () => {
    routes.createAcceptedThenDrop = true;
    routes.statusStatus = 404;
    installFetch();
    await submitWithManualPath("original-first-message");
    expect(createCalls()).toBe(1);
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();

    routes.statusStatus = undefined;
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "sess-original",
      spawnedPid: 42,
      launchAttribution: "launch_marker_env",
    };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(createCalls()).toBe(1);
    expect(fetchMock.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);
  });

  it("停止跟踪：不发任何主机取消请求，如实告知主机继续，且不自动再建", async () => {
    routes.status = { phase: "dialog_handling", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath();
    expect(createCalls()).toBe(1);
    const callsBefore = fetchMock.mock.calls.length;

    fireEvent.click(screen.getByTestId("create-cancel"));
    // 0 个新增请求（无取消端点可调；也不允许重发创建）
    expect(fetchMock.mock.calls.length).toBe(callsBefore);
    expect(createCalls()).toBe(1);
    const urls = fetchMock.mock.calls.map(([u]) => String(u));
    expect(urls.some((u) => /cancel|abort|delete/i.test(u))).toBe(false);
    const methods = fetchMock.mock.calls.map(([, init]) =>
      String((init as RequestInit | undefined)?.method ?? "GET").toUpperCase()
    );
    expect(methods.every((m) => m === "GET" || m === "POST")).toBe(true);

    const notice = screen.getByTestId("create-notice").textContent ?? "";
    expect(notice).toContain("主机侧创建仍将继续");
    expect(notice).not.toContain("已取消主机任务");

    // 停止跟踪后不自动再建：时间推进也不会产生新 POST
    await advance(10_000);
    expect(createCalls()).toBe(1);
  });

  it("done+sessionId 但看板只有同名旧项/同 id 异工具 → 不跳转，提供返回看板查看", async () => {
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "s9",
      spawnedPid: 1,
      launchAttribution: "launch_marker_env",
    };
    installFetch();
    const onOpenSession = vi.fn();
    const onClose = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");

    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({
            id: "old-session-id",
            agentType: "claude",
            projectName: "alpha",
            title: "alpha",
          }),
          boardSession({ id: "s9", agentType: "codex" }),
        ]}
        hostName="JARVIS-Win"
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");

    fireEvent.click(screen.getByTestId("create-check-board"));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onOpenSession).not.toHaveBeenCalled();
  });

  it("R08：done 的 requestId/工具相同但目录不同，不得跳转到看板会话", async () => {
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "shared-id",
      spawnedPid: 42,
      projectPath: "E:\\proj\\other",
      launchAttribution: "launch_marker_env",
    };
    installFetch();
    const onOpenSession = vi.fn();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude"])}
        boardSessions={[boardSession({ id: "shared-id", agentType: "claude" })]}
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();
    // C-7：身份不符（异目录回执）按未知处理 → 中性「待核对」，不提供重试。
    expect(screen.getByTestId("create-phase").textContent).toBe("待核对");
    expect(screen.getByTestId("create-detail")).toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
  });

  it("未知结果（404 no_task）：保留原请求，只提供「返回看板查看」与关闭", async () => {
    routes.statusStatus = 404;
    installFetch();
    const onClose = vi.fn();
    render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Win"
        onClose={onClose}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.change(screen.getByTestId("create-first-message"), {
      target: { value: "第一句" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    // C-7：404 = 结果未知 → 中性「待核对」，不是失败，也不引导普通重试。
    expect(screen.getByTestId("create-phase").textContent).toBe("待核对");
    expect(screen.getByTestId("create-detail").textContent).toBe(
      "任务已失效（主机可能重启），请返回看板确认结果"
    );
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.getByTestId("create-close-secondary")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("create-check-board"));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("创建请求只发往当前站点：全部 /m/api/v1/ 相对路径，拒绝 //，请求体不含主机覆盖字段", async () => {
    routes.status = { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    await submitWithManualPath("核对一致");
    const urls = fetchMock.mock.calls.map(([u]) => String(u));
    // 只允许同源绝对路径：必须带 /m/api/v1/ 前缀，且不得出现协议相对 // 或外部 host
    expect(urls.every((u) => u.startsWith("/m/api/v1/"))).toBe(true);
    expect(urls.every((u) => !u.includes("//"))).toBe(true);
    expect(urls.some((u) => u.includes("/m/api/v1/session-create/guarded"))).toBe(true);
    expect(createBody()).toEqual({
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      firstMessage: "核对一致",
      expectedHostId: "host-test",
      requestId: expect.any(String),
    });
  });

  it("关闭进度面板后重开：不自动再建，重开是全新填写页", async () => {
    routes.status = { phase: "dialog_handling", detail: null, sessionId: null, spawnedPid: null };
    installFetch();
    const props = {
      enabledTools: new Set(["claude", "codex", "kimi", "opencode"]),
      installedTools: new Set(["claude", "codex", "kimi", "opencode"]),
      boardSessions: [] as Session[],
      hostName: "JARVIS-Win",
      onClose: vi.fn(),
    };
    render(<CreateSessionSheet {...props} />);
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(createCalls()).toBe(1);
    expect(screen.getByTestId("create-phase").textContent).toBe("处置弹窗");

    // 关闭面板（卸载）后再打开：挂载本身不得触发创建，而是全新表单
    cleanup();
    await advance(10_000);
    render(<CreateSessionSheet {...props} />);
    await advance(0);
    expect(createCalls()).toBe(1);
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-review")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-phase")).not.toBeInTheDocument();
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
  it("头部新建与 R08 跨 Sheet 跟踪：关闭重开保留原任务且不重复创建", async () => {
    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(
          () =>
            this.emit("snapshot", {
              hostId: "host-r08",
              sessions: [],
              totalCount: 0,
              waitingCount: 0,
            }),
          0
        );
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);
    let trackedRequestId: string | null = null;
    const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        return new Response(
          JSON.stringify({
            requestId: trackedRequestId,
            taskId: 1,
            phase: "dialog_handling",
            detail: null,
            sessionId: null,
            spawnedPid: 42,
          }),
          { status: 200 }
        );
      }
      if (url.includes("/session-create") && init?.method === "POST") {
        const request = JSON.parse(String(init.body)) as { requestId?: string };
        trackedRequestId = request.requestId ?? null;
        return new Response(
          JSON.stringify({ taskId: 1, requestId: trackedRequestId, hasActiveSession: false }),
          { status: 200 }
        );
      }
      if (url === "/m/api/v1/pair/status") {
        return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-r08" }), {
          status: 200,
        });
      }
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: { hostId: "host-r08", name: "JARVIS-Win", platform: "windows", version: "0.5.0" },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response(
        JSON.stringify({ hostId: "host-r08", sessions: [], totalCount: 0, waitingCount: 0 }),
        {
          status: 200,
        }
      );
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

    // 已发出原请求后，关闭只隐藏 Sheet；重开必须恢复同一任务而非空白新表单。
    fireEvent.click(screen.getByTestId("create-open"));
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\r08" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(screen.getByTestId("create-phase")).toHaveTextContent("处置弹窗");
    const creates = f.mock.calls.filter(
      ([url, init]) => String(url).includes("/session-create") && init?.method === "POST"
    );
    expect(creates).toHaveLength(1);

    fireEvent.click(screen.getByTestId("create-close"));
    await advance(4000);
    fireEvent.click(screen.getByTestId("create-open"));
    expect(screen.getByTestId("create-phase")).toHaveTextContent("处置弹窗");
    expect(screen.queryByTestId("create-submit")).not.toBeInTheDocument();
    expect(
      f.mock.calls.filter(
        ([url, init]) => String(url).includes("/session-create") && init?.method === "POST"
      )
    ).toHaveLength(1);
  });

  it("R08：done 正确上板后跟踪结束；再次明确创建是全新 requestId，不复用旧终态", async () => {
    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(
          () =>
            this.emit("snapshot", {
              hostId: "host-r08",
              sessions: [],
              totalCount: 0,
              waitingCount: 0,
            }),
          0
        );
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);

    const creates: Array<{ requestId: string; taskId: number }> = [];
    const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        const query = new URL(url, "http://localhost").searchParams;
        const requestId = query.get("requestId") ?? "";
        // 首个原请求：done + 真实会话身份；后续请求：全新任务从开终端开始
        const first = creates[0]?.requestId;
        if (first !== undefined && requestId === first) {
          return new Response(
            JSON.stringify({
              requestId,
              taskId: 1,
              tool: "claude",
              projectPath: "E:\\proj\\r08",
              phase: "done",
              detail: null,
              sessionId: "s9",
              spawnedPid: 1,
              launchAttribution: "launch_marker_env",
            }),
            { status: 200 }
          );
        }
        return new Response(
          JSON.stringify({
            requestId,
            taskId: 2,
            tool: "claude",
            projectPath: "E:\\proj\\r08",
            phase: "opening_terminal",
            detail: null,
            sessionId: null,
            spawnedPid: null,
          }),
          { status: 200 }
        );
      }
      if (url.includes("/session-create") && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { requestId?: string };
        const taskId = creates.length + 1;
        creates.push({ requestId: body.requestId ?? "", taskId });
        return new Response(
          JSON.stringify({ taskId, requestId: body.requestId, hasActiveSession: false }),
          { status: 200 }
        );
      }
      if (url === "/m/api/v1/pair/status") {
        return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-r08" }), {
          status: 200,
        });
      }
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "host-r08",
              name: "JARVIS-Win",
              platform: "windows",
              version: "0.5.0",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response(
        JSON.stringify({ hostId: "host-r08", sessions: [], totalCount: 0, waitingCount: 0 }),
        {
          status: 200,
        }
      );
    });
    vi.stubGlobal("fetch", f);

    const onOpenSession = vi.fn();
    const onActivityChange = vi.fn();
    render(
      <Board
        onPaired={vi.fn()}
        onUnpaired={vi.fn()}
        onOpenHistory={() => {}}
        onOpenSession={onOpenSession}
        onCreateRequestActiveChange={onActivityChange}
      />
    );
    await advance(0); // 首帧快照 + host 落地
    fireEvent.click(screen.getByTestId("create-open"));
    await advance(0);

    // 第一次明确创建
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\r08" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(creates).toHaveLength(1);
    expect(onActivityChange).toHaveBeenLastCalledWith(true);

    // 终态 done：看板快照出现匹配身份 → 自动跳转并关闭
    act(() => {
      MockEventSource.latest().emit("snapshot", {
        hostId: "host-r08",
        sessions: [boardSession({ id: "s9", agentType: "claude", projectPath: "E:\\proj\\r08" })],
        totalCount: 1,
        waitingCount: 0,
      });
    });
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
    // 正确上板 = 本轮跟踪的正常终点：持有必须释放，不能把终态留在下一次入口
    expect(onActivityChange).toHaveBeenLastCalledWith(false);
    expect(screen.queryByTestId("create-sheet")).not.toBeInTheDocument();

    // 下一次明确创建：全新表单，不复用上一轮 done/requestId
    fireEvent.click(screen.getByTestId("create-open"));
    await advance(0);
    expect(screen.getByTestId("create-submit")).toBeInTheDocument();
    expect(screen.queryByTestId("create-phase")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-check-board")).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\r08" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(creates).toHaveLength(2);
    expect(creates[1].requestId).not.toBe(creates[0].requestId);
    expect(screen.getByTestId("create-phase")).toHaveTextContent("开终端");
    expect(onOpenSession).toHaveBeenCalledTimes(1);
  });

  it("面板层级高于工作区顶栏：360 宽下表单/核对页标题与关闭钮均可见可点", async () => {
    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(
          () =>
            this.emit("snapshot", {
              hostId: "host-r08",
              sessions: [],
              totalCount: 0,
              waitingCount: 0,
            }),
          0
        );
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);
    const f = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === "/m/api/v1/pair/status") {
        return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-r08" }), {
          status: 200,
        });
      }
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "host-r08",
              name: "JARVIS-Win",
              platform: "windows",
              version: "0.5.0",
              bootId: "boot-1",
            },
            enabledTools: ["claude", "codex", "kimi", "opencode"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response(
        JSON.stringify({ hostId: "host-r08", sessions: [], totalCount: 0, waitingCount: 0 }),
        {
          status: 200,
        }
      );
    });
    vi.stubGlobal("fetch", f);

    // 360 CSS px 窄屏（T09 fix round 1 的复查视口）；jsdom 无布局，层级以类名/顺序断言
    const originalWidth = window.innerWidth;
    const originalHeight = window.innerHeight;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 360 });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 800 });

    try {
      // 用真实 App 外壳；360 宽未选会话 → C11 单一顶栏由看板持有（工作区顶栏
      // 不渲染）。层级回归改对看板根节点断言：面板仍必须在最上层且 DOM 在页面内容之后。
      render(<App />);
      await advance(0);
      await advance(0);
      expect(screen.queryByTestId("workspace-bar")).toBeNull();
      expect(screen.getByTestId("board-root")).toBeInTheDocument();
      fireEvent.click(screen.getByTestId("create-open"));
      await advance(0);

      const sheet = screen.getByTestId("create-sheet");
      const board = screen.getByTestId("board-root");
      // 层级回归锁：T09 面板保持 z-[70]（高于既有顶栏 z-60；看板页头不设更高层）
      const zOf = (el: HTMLElement) => Number(/z-\[(\d+)\]/.exec(el.className)?.[1]);
      expect(zOf(sheet)).toBe(70);
      // 面板挂载在页面内容之后（DOM 顺序兜底）
      expect(board.compareDocumentPosition(sheet) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

      // 表单态：标题与关闭钮可见可点
      expect(screen.getByRole("heading", { name: "新建会话" })).toBeVisible();
      expect(screen.getByTestId("create-close")).toBeVisible();
      expect(screen.getByTestId("create-close")).toBeEnabled();

      // 核对态：标题与关闭钮同样在顶栏之上/可点
      fireEvent.click(screen.getByTestId("create-tool-claude"));
      fireEvent.click(screen.getByTestId("create-manual-toggle"));
      fireEvent.change(screen.getByTestId("create-manual-input"), {
        target: { value: "E:\\proj\\alpha" },
      });
      fireEvent.click(screen.getByTestId("create-submit"));
      expect(screen.getByRole("heading", { name: "核对新建会话" })).toBeVisible();
      expect(screen.getByTestId("create-close")).toBeVisible();
      fireEvent.click(screen.getByTestId("create-close"));
      expect(screen.queryByTestId("create-sheet")).not.toBeInTheDocument();
    } finally {
      Object.defineProperty(window, "innerWidth", { configurable: true, value: originalWidth });
      Object.defineProperty(window, "innerHeight", { configurable: true, value: originalHeight });
    }
  });
});

// ==== C05 RED：关闭期间迟到的 done 不得自动导航，关闭后键盘不被面板截获 ====
describe("C05 关闭期间迟到的 done", () => {
  it("关闭跟踪后迟到的 done + 同身份上板：不自动导航、不重发首句，Tab/Escape 不再被截获", async () => {
    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(
          () =>
            this.emit("snapshot", {
              hostId: "host-c05",
              sessions: [],
              totalCount: 0,
              waitingCount: 0,
            }),
          0
        );
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);

    let originalRequestId = "";
    let statusPhase = "dialog_handling";
    const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        return new Response(
          JSON.stringify({
            requestId: originalRequestId,
            taskId: 1,
            tool: "claude",
            projectPath: "E:\\proj\\c05",
            phase: statusPhase,
            detail: null,
            sessionId: statusPhase === "done" ? "s-late" : null,
            spawnedPid: statusPhase === "done" ? 42 : null,
          }),
          { status: 200 }
        );
      }
      if (url.includes("/session-create") && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { requestId?: string };
        originalRequestId = body.requestId ?? "";
        return new Response(
          JSON.stringify({ taskId: 1, requestId: originalRequestId, hasActiveSession: false }),
          { status: 200 }
        );
      }
      if (url === "/m/api/v1/pair/status") {
        return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-r08" }), {
          status: 200,
        });
      }
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "host-c05",
              name: "JARVIS-Win",
              platform: "windows",
              version: "0.5.0",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      if (url.includes("/session-send")) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      return new Response(
        JSON.stringify({ hostId: "host-c05", sessions: [], totalCount: 0, waitingCount: 0 }),
        {
          status: 200,
        }
      );
    });
    vi.stubGlobal("fetch", f);

    const onOpenSession = vi.fn();
    render(
      <Board
        onPaired={vi.fn()}
        onUnpaired={vi.fn()}
        onOpenHistory={() => {}}
        onOpenSession={onOpenSession}
      />
    );
    await advance(0); // SSE 首帧 + /host 落地
    fireEvent.click(screen.getByTestId("create-open"));
    await advance(0);

    // 提交原始创建请求并停在跟踪态
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\c05" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(originalRequestId).not.toBe("");
    expect(screen.getByTestId("create-phase")).toHaveTextContent("处置弹窗");
    const postsBeforeClose = f.mock.calls.filter(
      ([url, opts]) => String(url).includes("/session-create") && opts?.method === "POST"
    ).length;
    expect(postsBeforeClose).toBe(1);

    // 关闭面板（Sheet 隐藏但后台仍跟踪原请求）：用原生 dispatchEvent 观测
    // keydown 是否被面板的捕获阶段 listener 调用 preventDefault。
    fireEvent.click(screen.getByTestId("create-close"));
    await advance(0);
    // R08：跟踪中的关闭只隐藏 Sheet（保留后台轮询），不是卸载
    const hiddenSheet = screen.getByTestId("create-sheet");
    expect(hiddenSheet.closest("[hidden]")).not.toBeNull();
    const dispatchKey = (key: string, init: KeyboardEventInit = {}) => {
      const event = new KeyboardEvent("keydown", {
        key,
        bubbles: true,
        cancelable: true,
        ...init,
      });
      // 返回 false 表示有 listener 调用了 preventDefault（即键盘被截获）
      return document.dispatchEvent(event);
    };

    // 迟到的 done 与同身份上板快照同时出现：关闭后不得自动导航
    statusPhase = "done";
    await advance(2000);
    act(() => {
      MockEventSource.latest().emit("snapshot", {
        hostId: "host-c05",
        sessions: [
          boardSession({ id: "s-late", agentType: "claude", projectPath: "E:\\proj\\c05" }),
        ],
        totalCount: 1,
        waitingCount: 0,
      });
    });
    await advance(0);

    expect(onOpenSession).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-sheet").closest("[hidden]")).not.toBeNull();
    // 关闭只是隐藏面板：原请求仍被跟踪，不得重发首句/另起创建
    expect(
      f.mock.calls.filter(
        ([url, opts]) => String(url).includes("/session-create") && opts?.method === "POST"
      )
    ).toHaveLength(postsBeforeClose);
    expect(f.mock.calls.some(([url]) => String(url).includes("/session-send"))).toBe(false);

    // 面板关闭后 Tab/Escape 不再被模态 listener 吞掉（dispatchEvent 返回 true）
    expect(dispatchKey("Tab")).toBe(true);
    expect(dispatchKey("Tab", { shiftKey: true })).toBe(true);
    expect(dispatchKey("Escape")).toBe(true);
  });
});

// ==== C05：归属不猜的四条保守不变量（前端侧）====
describe("C05 归属不猜", () => {
  /** 直接挂载 Sheet 并把 status 端点做成可变脚本（不改测试主骨架的 routes） */
  function mountSheetWithStatus(status: Record<string, unknown>) {
    const body: Record<string, unknown> = { ...status };
    const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        return new Response(JSON.stringify(body), { status: 200 });
      }
      if (url === "/m/api/v1/session-create/guarded" && init?.method === "POST") {
        const req = JSON.parse(String(init.body)) as { requestId?: string };
        return new Response(
          JSON.stringify({ taskId: 1, requestId: req.requestId, hasActiveSession: false }),
          { status: 200 }
        );
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", f);
    return { f, body };
  }

  /** 提交路径前导：选工具 → 手填目录 → 检查并继续 → 启动会话 */
  async function submitForC05(onOpenSession: (s: Session) => void, boardSessions: Session[] = []) {
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={boardSessions}
        hostId="host-c05"
        hostName="JARVIS-Win"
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
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    return view;
  }

  it("无归属（done 无 sessionId，只有同目录同首句会话上板）：不导航、不重投", async () => {
    const { f } = mountSheetWithStatus({
      requestId: undefined,
      taskId: 1,
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      phase: "done",
      detail: "无法证明由本次启动创建——请返回看板手动核对",
      sessionId: null,
      spawnedPid: 42,
      uncertain: true,
    });
    const onOpenSession = vi.fn();
    // 起板就带着「同目录同首句」的既有会话：它不是本次启动的证据
    const view = await submitForC05(onOpenSession, [
      boardSession({ id: "looks-same", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
    ]);
    await advance(3000);

    expect(onOpenSession).not.toHaveBeenCalled();
    // 待核对语义：主入口是返回看板手动核对，没有普通重试/再次创建入口
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    // 不重投：只有最初那一次 POST，也没有任何首句发送
    expect(
      f.mock.calls.filter(([u, i]) => String(u).includes("/session-create") && i?.method === "POST")
    ).toHaveLength(1);
    expect(f.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);

    // 重开（重新挂载）仍是同一保守行为：不导航
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "looks-same", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
        ]}
        hostId="host-c05"
        hostName="JARVIS-Win"
        onOpenSession={onOpenSession}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();
  });

  it("不同新会话碰到同首句（同目录、不同 sid）不劫持：只有回执 sid 才可上板", async () => {
    const { f } = mountSheetWithStatus({
      taskId: 1,
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      phase: "done",
      detail: null,
      sessionId: "sid-ours",
      spawnedPid: 42,
      uncertain: false,
      launchAttribution: "launch_marker_env",
    });
    const onOpenSession = vi.fn();
    const view = await submitForC05(onOpenSession, [
      // 同目录同首句的另一条新会话（不是我们的 sid）
      boardSession({ id: "sid-theirs", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
    ]);
    await advance(3000);
    expect(onOpenSession).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");

    // 可信绑定的 sid 上板后才导航一次（正例；不因「同目录同首句」提前劫持）
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "sid-theirs", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
          boardSession({ id: "sid-ours", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
        ]}
        hostId="host-c05"
        hostName="JARVIS-Win"
        onOpenSession={onOpenSession}
        onClose={vi.fn()}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
    expect(onOpenSession.mock.calls[0][0]).toMatchObject({ id: "sid-ours", agentType: "claude" });
    expect(
      f.mock.calls.filter(([u, i]) => String(u).includes("/session-create") && i?.method === "POST")
    ).toHaveLength(1);
  });

  it("落账失败（failed+uncertain，后端明确「结果待核对」）：不跳转、不重发首句、不提供重试", async () => {
    const { f } = mountSheetWithStatus({
      taskId: 1,
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      phase: "failed",
      detail:
        "CREATE_PERSIST_FAILED: 新建结果落账失败，结果待核对——请返回看板手动核对（终端窗口保留供查看现场）",
      sessionId: null,
      spawnedPid: 42,
      uncertain: true,
    });
    const onOpenSession = vi.fn();
    await submitForC05(onOpenSession, [
      boardSession({ id: "maybe-session", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
    ]);
    await advance(3000);

    expect(onOpenSession).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-detail").textContent).toContain("落账失败");
    expect(screen.getByTestId("create-check-board")).toBeInTheDocument();
    expect(screen.queryByTestId("create-retry")).not.toBeInTheDocument();
    expect(screen.queryByTestId("create-confirm")).not.toBeInTheDocument();
    // 只核对原请求：无新 POST、无首句发送
    expect(
      f.mock.calls.filter(([u, i]) => String(u).includes("/session-create") && i?.method === "POST")
    ).toHaveLength(1);
    expect(f.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);
    // 轮询必须已停（终态），不会空转
    const callsAtSettle = f.mock.calls.length;
    await advance(6000);
    expect(f.mock.calls.length).toBe(callsAtSettle);
  });

  it("done 但状态回执 uncertain=true（结果待核对）：即使 sid 上板也不自动导航", async () => {
    const { f } = mountSheetWithStatus({
      taskId: 1,
      tool: "claude",
      projectPath: "E:\\proj\\alpha",
      phase: "done",
      detail: null,
      sessionId: "sid-maybe",
      spawnedPid: 42,
      uncertain: true,
      launchAttribution: "launch_marker_env",
    });
    const onOpenSession = vi.fn();
    await submitForC05(onOpenSession, [
      boardSession({ id: "sid-maybe", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
    ]);
    await advance(3000);
    expect(onOpenSession).not.toHaveBeenCalled();
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    // 文案层也不得承诺「等待自动打开」：如实说明需手动核对
    expect(screen.getByTestId("create-uncertain-done-hint").textContent).toContain("仍需核对");
    expect(
      f.mock.calls.filter(([u, i]) => String(u).includes("/session-create") && i?.method === "POST")
    ).toHaveLength(1);
  });
});

// ==== C05：关闭 Sheet 后移到他处，晚到 done 不带走用户 ====
describe("C05 关闭后移到他处", () => {
  it("跟踪中关闭 Sheet（Board 只隐藏不卸载）：迟到的 done + 上板不抢导航；重开按原请求查看", async () => {
    let statusPhase = "dialog_handling";
    let requestId = "";
    const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-create/status")) {
        return new Response(
          JSON.stringify({
            requestId,
            taskId: 1,
            tool: "claude",
            projectPath: "E:\\proj\\alpha",
            phase: statusPhase,
            detail: null,
            sessionId: statusPhase === "done" ? "sid-late" : null,
            spawnedPid: statusPhase === "done" ? 42 : null,
            uncertain: false,
            launchAttribution: statusPhase === "done" ? "launch_marker_env" : null,
          }),
          { status: 200 }
        );
      }
      if (url === "/m/api/v1/session-create/guarded" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { requestId?: string };
        requestId = body.requestId ?? "";
        return new Response(JSON.stringify({ taskId: 1, requestId, hasActiveSession: false }), {
          status: 200,
        });
      }
      if (url.includes("/create-projects")) {
        return new Response(JSON.stringify({ projects: [] }), { status: 200 });
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", f);

    const onOpenSession = vi.fn();
    const onClose = vi.fn();
    // 模拟 Board 行为：close = visible=false（隐藏挂载），重开 = visible=true
    function Harness({ visible }: { visible: boolean }) {
      return (
        <div hidden={!visible}>
          <CreateSessionSheet
            visible={visible}
            enabledTools={new Set(["claude"])}
            installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
            boardSessions={[
              boardSession({ id: "sid-late", agentType: "claude", projectPath: "E:\\proj\\alpha" }),
            ]}
            hostId="host-c05"
            hostName="JARVIS-Win"
            onOpenSession={onOpenSession}
            onClose={onClose}
          />
        </div>
      );
    }
    const view = render(<Harness visible />);
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "E:\\proj\\alpha" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);
    expect(requestId).not.toBe("");
    expect(screen.getByTestId("create-phase").textContent).toBe("处置弹窗");

    // 用户关闭 Sheet（Board 隐藏但不卸载），随后（本来会）去别处
    view.rerender(<Harness visible={false} />);
    await advance(0);
    const postsBefore = f.mock.calls.filter(
      ([u, i]) => String(u).includes("/session-create") && i?.method === "POST"
    ).length;

    // 晚到的 done：只结算原请求，不拿走用户
    statusPhase = "done";
    await advance(3000);
    expect(onOpenSession).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();

    // 重开：按原请求查看，展示为手动「请到看板查看」，不自动跳
    view.rerender(<Harness visible />);
    await advance(0);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(screen.getByTestId("create-dismissed-hint")).toBeInTheDocument();
    expect(screen.queryByTestId("create-waiting-auto-open")).not.toBeInTheDocument();
    expect(onOpenSession).not.toHaveBeenCalled();
    await advance(3000);
    expect(onOpenSession).not.toHaveBeenCalled();
    // 全程只发过最初那一次创建，没有任何首句重发
    expect(
      f.mock.calls.filter(([u, i]) => String(u).includes("/session-create") && i?.method === "POST")
    ).toHaveLength(postsBefore);
    expect(f.mock.calls.some(([u]) => String(u).includes("/session-send"))).toBe(false);
  });
});
