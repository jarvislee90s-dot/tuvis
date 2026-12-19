// M2 · Windows Codex App 文本路由：移动端五态与服务端路由透传（计划 Task 4）。
//
// 覆盖链路 = `send-info.codexWindowsText` → `MessageComposer` / `SessionDetail`：
// - `presentation:"native_ready"`（原生队列服务）：输入区可发送；旧 Desktop IPC
//   灰灯（`codexDisconnected`）**不得**禁发；只发一次 POST，不产生额外端点请求；
// - `presentation:"ipc_compat"`：显示兼容路由文案，POST 原样回传服务端下发的
//   `codexRoute`；服务端签发的 `actionId`/`actionTicket` 透传是**已知缺陷**（见文件
//   末尾 `it.fails` 用例）——产品文件不由本测试改动；
// - `environment:"inactive"`（偏好开启但环境未启用）与
//   `presentation:"thread_ineligible"`：发送按钮禁用、给出对应文案、零 POST；
// - 已登记未决动作（响应带未决锚）：任何新点击都不发起第二次 POST（不跨通道重投）；
// - mock 只让服务端给 route：POST 若带出场景未授权的 `codexRoute`，fetch 替身直接
//   抛错——前端自行拼路由会被本文件的断言捕获。
//
// 文案钉中文（pinZhNavigator 同款）；fetch 全量 stub 按 URL 分路（长路径先判，
// `/session-send-info ⊃ /session-send`）。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import SessionDetail from "@/mobile/SessionDetail";
import type { SendInfo } from "@/mobile/api";
import type { Session } from "@/types/session";
import i18n from "@/i18n";
import { MockEventSource } from "./eventSourceMock";
import { installConfirmedTarget } from "./support/confirmedTarget";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());

const SERVER_ACTION_ID = "srv-action-9f1e";
const SERVER_ACTION_TICKET = "srv-ticket-".padEnd(64, "a");
const PAIRING_SCOPE = "pairing-scope-".padEnd(64, "b");
const HOST_ID = "local";
const HOST_DIGEST = "host-gen-".padEnd(64, "c");
const TEXT = "本轮纯文本";

function makeSession(over: Partial<Session> = {}): Session {
  return {
    id: "A",
    agentType: "codex",
    projectName: "A",
    projectPath: "/tmp/a",
    title: "A 卡",
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-12-09T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...over,
  };
}

const adaptDetails = () => ({
  sessionId: "A",
  systemVersion: "windows 11",
  tuvisVersion: "0.6.8",
  desktopBuild: "26.1201.5006.0",
  autoAdaptEnabled: true,
  hintSeen: true,
  effectiveOperations: undefined,
  lastFailure: null,
});

type PrefView = { effective: boolean; explicit: boolean | null };

/** 两偏好真值（服务端投影形状）；显式标注 PrefView 防形状漂移。 */
const prefsOf = (nativeThread: boolean, ipcTextCompat: boolean) => ({
  nativeThread: { effective: nativeThread, explicit: nativeThread } satisfies PrefView,
  ipcTextCompat: { effective: ipcTextCompat, explicit: ipcTextCompat } satisfies PrefView,
});

/** 原生队列可发送态（服务端签票）。 */
function nativeReadyInfo(over: Partial<SendInfo> = {}): SendInfo {
  return {
    injectable: true,
    route: "desktop_native_queue",
    channels: ["desktop_native_queue"],
    visibility: "after_refresh",
    textOnly: true,
    actionId: SERVER_ACTION_ID,
    actionTicket: SERVER_ACTION_TICKET,
    pairingScope: PAIRING_SCOPE,
    hostId: HOST_ID,
    hostGenerationDigest: HOST_DIGEST,
    ticketExpiresInMs: 120000,
    codexWindowsText: {
      preferences: prefsOf(true, false),
      environment: "scoped_native",
      presentation: "native_ready",
      reasonCode: null,
    },
    ...over,
  };
}

/** IPC 文本兼容态（服务端同发票据；前端只许原样回传）。 */
function ipcCompatInfo(over: Partial<SendInfo> = {}): SendInfo {
  return {
    injectable: true,
    route: "desktop_ipc",
    channels: ["desktop_ipc"],
    visibility: "realtime",
    actionId: SERVER_ACTION_ID,
    actionTicket: SERVER_ACTION_TICKET,
    codexWindowsText: {
      preferences: prefsOf(false, true),
      environment: "scoped_native",
      presentation: "ipc_compat",
      reasonCode: null,
    },
    ...over,
  };
}

// 发送流涉及的全部已知端点（前缀匹配）。任何不在表内的请求都算「额外请求」。
const KNOWN_ENDPOINTS = [
  "/session-send-info",
  "/session-send",
  "/codex/action",
  "/codex/adapt-status",
  "/session-messages",
  "/session-files",
  "/session-subagents",
  "/session-queue",
  "/codex/queue",
  "/session-approve-options",
  "/session-question",
  "/channel",
  "/codex/thread",
];

interface FetchHarness {
  infoCalls: () => number;
  /** `POST /session-send` 的解析后请求体。 */
  posts: () => Array<Record<string, unknown>>;
  /** 全部 fetch 调用的 URL（「不发额外请求」断言用）。 */
  calls: () => string[];
  /** `GET /codex/action`（只读核对/发现）次数。 */
  actionGets: () => number;
  /** POST 场景期望返回的响应体；缺省 `{status:"delivered"}`。 */
  setSendResponse: (response: unknown) => void;
  /** 不在 KNOWN_ENDPOINTS 内的请求 URL。 */
  unknownCalls: () => string[];
}

/**
 * 安装 fetch 替身。
 *
 * `allowedRoutes` 是**服务端下发**的 route 全集：POST 只要带出别的 `codexRoute`
 * 就说明前端自行选路，直接让请求抛错（测试会以失败捕获该实现缺陷）。
 */
function installFetch(info: SendInfo, options: { allowedRoutes?: string[] } = {}): FetchHarness {
  let sendResponse: unknown = { status: "delivered" };
  const posts: Array<Record<string, unknown>> = [];
  const calls: string[] = [];
  let infoCalls = 0;
  let actionGets = 0;
  const allowedRoutes = options.allowedRoutes ?? (info.route ? [info.route] : []);
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push(url);
    const parsed = new URL(url, "http://localhost");
    const method = (init?.method ?? "GET").toUpperCase();
    // 长路径先判：/session-send-info ⊃ /session-send
    if (parsed.pathname.endsWith("/session-send-info")) {
      infoCalls += 1;
      return Response.json(info);
    }
    if (
      (parsed.pathname.endsWith("/session-send") ||
        parsed.pathname.endsWith("/session-send/guarded")) &&
      method === "POST"
    ) {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      const route = body.codexRoute;
      if (route !== undefined && !allowedRoutes.includes(String(route))) {
        throw new Error(
          `前端自行构造了未被服务端下发的 codexRoute: ${String(route)}（允许: ${allowedRoutes.join(",") || "无"}）`
        );
      }
      posts.push(body);
      return Response.json(sendResponse);
    }
    if (parsed.pathname.endsWith("/codex/action")) {
      actionGets += 1;
      if (!parsed.searchParams.has("action_id")) {
        // 线程级只读发现：无未决动作
        return new Response(null, { status: 404 });
      }
      // 手动只读核对：保持「未决」结论（不产生终态、不重发）
      return Response.json({
        status: "desktop_native_queue_unknown",
        route: "desktop_native_queue",
        actionId: parsed.searchParams.get("action_id"),
        phase: "unknown",
        receipt: {
          actionId: parsed.searchParams.get("action_id"),
          route: "desktop_native_queue",
          delivery: "unknown_delivery",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      });
    }
    if (parsed.pathname.endsWith("/codex/adapt-status")) return Response.json(adaptDetails());
    if (parsed.pathname.endsWith("/session-messages"))
      return Response.json({ messages: [], truncated: false });
    if (parsed.pathname.endsWith("/session-files"))
      return Response.json({ files: [], truncated: false });
    if (parsed.pathname.endsWith("/session-subagents")) return Response.json({ subagents: [] });
    if (parsed.pathname.endsWith("/session-queue")) return Response.json({ items: [] });
    if (parsed.pathname.endsWith("/codex/queue"))
      return Response.json({ actions: [], blockedReasonCode: null });
    if (parsed.pathname.endsWith("/session-approve-options"))
      return Response.json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    if (parsed.pathname.endsWith("/session-question"))
      return Response.json({ available: false, questions: [] });
    if (parsed.pathname.endsWith("/channel"))
      return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    if (parsed.pathname.endsWith("/codex/thread"))
      return Response.json({
        threadId: "A",
        revision: 5,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: true,
          state: true,
          command: true,
          permissions: false,
          blockingInput: true,
        },
        runtimeStatus: "idle",
        contentState: "ready",
        messages: [],
        truncated: false,
        pending: [],
      });
    return Response.json({});
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    infoCalls: () => infoCalls,
    posts: () => posts,
    calls: () => calls,
    actionGets: () => actionGets,
    setSendResponse: (response: unknown) => {
      sendResponse = response;
    },
    unknownCalls: () => calls.filter((url) => !KNOWN_ENDPOINTS.some((p) => url.includes(p))),
  };
}

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
  installConfirmedTarget({ sessions: [["A", "codex"]] });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function typeAndWaitSendable(input: HTMLElement, text = TEXT) {
  fireEvent.change(input, { target: { value: text } });
  await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
}

/** 原生队列终态未知回执（已登记未决动作的典型现场）。 */
function nativeUnknownResponse() {
  return {
    status: "desktop_native_queue_unknown",
    route: "desktop_native_queue",
    actionId: SERVER_ACTION_ID,
    phase: "unknown",
    receipt: {
      actionId: SERVER_ACTION_ID,
      route: "desktop_native_queue",
      delivery: "unknown_delivery",
      turnId: null,
      envelopeId: null,
      reasonCode: null,
    },
  };
}

describe("M2 五态 · 可发送（native_ready）", () => {
  it("旧 IPC 灰灯不禁发：codexDisconnected 下仍可发送，只发一次 POST 且无额外端点请求", async () => {
    const api = installFetch(nativeReadyInfo());
    api.setSendResponse(nativeUnknownResponse());
    // codexDisconnected = 旧 Desktop IPC 投影灰灯（stale/unavailable）的等价输入。
    render(<MessageComposer session={makeSession()} codexDisconnected={true} />);
    const input = await screen.findByTestId("composer-input");
    expect(input).not.toBeDisabled();

    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));

    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(api.posts()[0]).toMatchObject({
      sessionId: "A",
      text: TEXT,
      // 服务端签发的路由/动作/票据原样回传
      codexRoute: "desktop_native_queue",
      actionId: SERVER_ACTION_ID,
      actionTicket: SERVER_ACTION_TICKET,
    });
    // 只有用户点击产生的那一发；没有第二发 POST、没有 send-info 重拉
    expect(api.posts()).toHaveLength(1);
    expect(api.infoCalls()).toBe(1);
    // 也不向任何未登记端点发请求（M2 不引入自己的协商/探测端点）
    expect(api.unknownCalls()).toEqual([]);
  });

  it("兼容路由（route=desktop_ipc）同样不受旧 IPC 灰灯禁发——豁免只来自服务端 presentation", async () => {
    const api = installFetch(ipcCompatInfo());
    api.setSendResponse({
      status: "desktop_ipc",
      receipt: {
        actionId: SERVER_ACTION_ID,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-1",
        envelopeId: null,
        reasonCode: null,
      },
    });
    // 该路不是 NQ/AX/UIA 任何直写通道：能通过 codexDisconnected 门只可能是
    // `presentation=ipc_compat` 的 M2 豁免（否则点击会被拦，POST 恒 0）。
    render(<MessageComposer session={makeSession()} codexDisconnected={true} />);
    const input = await screen.findByTestId("composer-input");
    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(api.posts()[0].codexRoute).toBe("desktop_ipc");
  });
});

describe("M2 五态 · 兼容路由（ipc_compat）", () => {
  it("显示兼容路由文案，POST 的 codexRoute 原样取自服务端（不自行选路）", async () => {
    const api = installFetch(ipcCompatInfo());
    api.setSendResponse({
      status: "desktop_ipc",
      receipt: {
        actionId: SERVER_ACTION_ID,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-1",
        envelopeId: null,
        reasonCode: null,
      },
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    const input = await screen.findByTestId("composer-input");

    const copy = await screen.findByTestId("codex-windows-text-presentation");
    expect(copy.textContent).toBe(i18n.t("mobile.codex.windowsText.ipcCompat"));
    expect(copy.textContent).not.toBe(i18n.t("mobile.codex.windowsText.nativeReady"));
    // 兼容路由文案不得混成「环境未启用」
    expect(screen.queryByTestId("codex-windows-text-environment-inactive")).toBeNull();

    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(api.posts()[0].codexRoute).toBe("desktop_ipc");
    expect(api.posts()).toHaveLength(1);
  });

  // D24 正向未装配豁免的兼容路由：服务端在 send-info 里签发的 `actionId`/
  // `actionTicket` 必须原样进入 POST。前端**不得**本地另生成 ID，也不得用
  // 别的通道的票顶替——缺任一字段时视为「未签票」，交由服务端拒绝。
  it("ipc_compat：POST 原样回传服务端 actionId/actionTicket（前端不本地造票）", async () => {
    const api = installFetch(ipcCompatInfo());
    api.setSendResponse({
      status: "desktop_ipc",
      receipt: {
        actionId: SERVER_ACTION_ID,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-1",
        envelopeId: null,
        reasonCode: null,
      },
    });
    // 独立挂载（与上一用例同场景，确保送发路径本身可用；本用例只聚焦票据透传）。
    render(<MessageComposer session={makeSession()} />);
    const input = await screen.findByTestId("composer-input");
    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(api.posts()[0].actionId).toBe(SERVER_ACTION_ID);
    expect(api.posts()[0].actionTicket).toBe(SERVER_ACTION_TICKET);
  });
});

describe("M2 五态 · 环境未启用 / 线程无资格（不可发送）", () => {
  it("environment=inactive：显示「环境未启用」文案，发送禁用且零 POST", async () => {
    const api = installFetch({
      injectable: false,
      codexWindowsText: {
        preferences: prefsOf(true, false),
        environment: "inactive",
      },
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    const input = await screen.findByTestId("composer-input");

    const env = await screen.findByTestId("codex-windows-text-environment-inactive");
    expect(env.textContent).toBe(i18n.t("mobile.codex.windowsText.environmentInactive"));
    // 偏好开启句与环境句分开呈现（不合成一个绿灯）
    expect(screen.getByTestId("codex-windows-text-preference-on")).toBeTruthy();
    // 线程资格未查（缺席）→ 不渲染 presentation 行，不编一个「无资格」冒充环境原因
    expect(screen.queryByTestId("codex-windows-text-presentation")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeDisabled();

    fireEvent.click(screen.getByTestId("composer-send"));
    await act(async () => {});
    expect(api.posts()).toHaveLength(0);
    // 本地草稿仍可编辑（P1-LOCAL-DRAFT：禁发不等于禁写本地稿）
    expect(input).toHaveAttribute("placeholder", i18n.t("mobile.composer.localDraftPlaceholder"));
  });

  it("presentation=thread_ineligible：显示线程无资格与精确原因，发送禁用且零 POST", async () => {
    const api = installFetch({
      injectable: false,
      reasonCode: "nq_thread_busy",
      codexWindowsText: {
        preferences: prefsOf(true, false),
        environment: "scoped_native",
        presentation: "thread_ineligible",
        reasonCode: "nq_thread_busy",
      },
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    await screen.findByTestId("composer-input");

    const presentation = await screen.findByTestId("codex-windows-text-presentation");
    expect(presentation.textContent).toBe(i18n.t("mobile.codex.windowsText.threadIneligible"));
    expect(await screen.findByTestId("codex-windows-text-reason")).toHaveTextContent(
      i18n.t("mobile.codex.windowsText.threadBusy")
    );
    // 环境未启用句不得冒充线程拒绝
    expect(screen.queryByTestId("codex-windows-text-environment-inactive")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeDisabled();

    fireEvent.click(screen.getByTestId("composer-send"));
    await act(async () => {});
    expect(api.posts()).toHaveLength(0);
  });
});

// D24 的核心边界（用户 2026-12-09 裁决）：只有「本构建可正向证明未装配原生
// 发送能力」才允许回落既有通道。读者失败、超时、线程未证、宿主漂移、忙/未决、
// 正式记录不可证、账本失败、CLI 探测失败等**任何未知或故障理由**都不满足豁免，
// 必须按 D23 拒绝——即使兼容偏好已显式打开。
//
// 前端视角的可观测判据：服务端拒绝时 `injectable:false` 且不带
// `presentation:"ipc_compat"`；此时前端必须零 POST，且不得因为「兼容偏好已开」
// 就自己把请求改路到 IPC（那等于前端替服务端做豁免判定）。
describe("M2/D24 · 未知或故障理由不得触发兼容回落", () => {
  const unknownReasonCases: Array<[string, string]> = [
    ["nq_thread_missing", "reader 传输失败/协议中断"],
    ["nq_formal_history_unavailable", "正式记录不可证"],
    ["nq_host_generation_changed", "宿主代际漂移"],
    ["nq_ticket_store_unavailable", "账本不可用"],
    ["nq_package_cli_unverified", "CLI 探测失败"],
    ["nq_thread_idle_unproven", "空闲不可证"],
  ];

  for (const [reasonCode, label] of unknownReasonCases) {
    it(`${label}（${reasonCode}）时零 POST，即使兼容偏好已开`, async () => {
      const api = installFetch({
        injectable: false,
        reasonCode,
        // 关键：兼容偏好**显式开启**，但服务端没有给 `presentation:"ipc_compat"`。
        // 这模拟「用户想要 IPC，但本次拒绝是未知/故障导致，不构成正向未装配」。
        codexWindowsText: {
          preferences: prefsOf(true, true),
          environment: "scoped_native",
          presentation: "thread_ineligible",
          reasonCode,
        },
      });
      render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
      await screen.findByTestId("composer-input");

      expect(screen.getByTestId("composer-send")).toBeDisabled();
      fireEvent.click(screen.getByTestId("composer-send"));
      await act(async () => {});

      // 零 POST：不得因为「兼容已开」就由前端改路发送。
      expect(api.posts()).toHaveLength(0);
      // 也不得伪造兼容路由文案（那会让用户以为 D24 豁免已成立）。
      expect(screen.queryByTestId("codex-windows-text-ipc-compat")).toBeNull();
    });
  }
});

describe("M2 · 已登记未决动作不跨通道重投", () => {
  it("未决锚在场时再点击发送/只读核对都不产生第二次 POST", async () => {
    const api = installFetch(nativeReadyInfo());
    api.setSendResponse(nativeUnknownResponse());
    render(<MessageComposer session={makeSession()} />);
    const input = await screen.findByTestId("composer-input");

    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "unknown"
      )
    );

    // 改稿后主按钮必须保持禁用（未决锚未收敛）
    fireEvent.change(input, { target: { value: "下一条新稿" } });
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("composer-send"));
    await act(async () => {});
    expect(api.posts()).toHaveLength(1);

    // 唯一出口 = 只读核对（GET），仍不得重投
    const getsBefore = api.actionGets();
    fireEvent.click(screen.getByTestId("send-receipt-desktop-native-queue-check"));
    await waitFor(() => expect(api.actionGets()).toBeGreaterThan(getsBefore));
    await act(async () => {});
    expect(api.posts()).toHaveLength(1);
  });
});

describe("M2 · 路由只由服务端下发（前端不自行决定）", () => {
  it("send-info 未下发 route 时，POST 不带 codexRoute/actionTicket（前端不拼接）", async () => {
    const api = installFetch({
      injectable: true,
      channels: ["tmux"],
      visibility: "realtime",
    });
    render(<MessageComposer session={makeSession()} />);
    const input = await screen.findByTestId("composer-input");
    await typeAndWaitSendable(input);
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(api.posts()[0]).not.toHaveProperty("codexRoute");
    expect(api.posts()[0]).not.toHaveProperty("actionTicket");
  });
});

// 防未来回归：本文件所有场景都必须以服务端 DTO 为唯一路由来源；若前端在某处
// 自行拼出别的 wire 名，installFetch 的 allowedRoutes 守卫会在 POST 时直接抛错，
// 让用例以失败暴露（而不是默默通过）。
describe("M2 · 服务端路由来源守卫自检", () => {
  it("守卫本身能捕获未授权 route（防止 mock 形同虚设）", async () => {
    const api = installFetch(nativeReadyInfo(), { allowedRoutes: ["desktop_native_queue"] });
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    await expect(
      fetchMock("/m/api/v1/session-send", {
        method: "POST",
        body: JSON.stringify({ codexRoute: "desktop_ipc" }),
      })
    ).rejects.toThrow(/前端自行构造/);
    expect(api.posts()).toHaveLength(0);
  });
});

// Task 5（计划 `2026-12-14-codex-desktop-native-control-plan.md`）：诊断**细码**
// 投影。服务端 `diagnosticCode` 与 `reasonCode` 是两层：主码给出保守结论（例如
// `nq_package_cli_unverified`），细码才说明到底缺什么（证据待登记 / 证据已撤销 /
// 证据损坏 / argv 契约缺失 / 存储变化 / 正式记录变化 / 探针在飞或不可用 /
// 未决动作 / 数据根未隔离）。前端必须把细码翻成**精确可读文案**，不得只留主码
// 那句泛化结论——否则用户看到「无法验证当前官方 Codex App」却不知道要去登记证据。
describe("Task 5 · 诊断细码映射到精确文案", () => {
  const diagnosticCases: Array<[string, string]> = [
    ["write_evidence_pending", "mobile.codex.windowsText.evidencePending"],
    ["evidence_revoked", "mobile.codex.windowsText.evidenceRevoked"],
    ["evidence_corrupted", "mobile.codex.windowsText.evidenceCorrupted"],
    ["package_family_mismatch", "mobile.codex.windowsText.packageFamilyMismatch"],
    ["cli_outside_package", "mobile.codex.windowsText.cliOutsidePackage"],
    ["argv_contract_missing", "mobile.codex.windowsText.argvContractMissing"],
    ["queue_storage_changed", "mobile.codex.windowsText.queueStorageChanged"],
    ["formal_records_changed", "mobile.codex.windowsText.formalRecordsChanged"],
    ["probe_in_flight", "mobile.codex.windowsText.probeInFlight"],
    ["probe_unavailable", "mobile.codex.windowsText.probeUnavailable"],
  ];

  for (const [diagnosticCode, key] of diagnosticCases) {
    it(`diagnosticCode=${diagnosticCode} 渲染精确文案`, async () => {
      installFetch({
        injectable: false,
        reasonCode: "nq_package_cli_unverified",
        codexWindowsText: {
          preferences: prefsOf(true, false),
          environment: "ordinary_native",
          presentation: "thread_ineligible",
          reasonCode: "nq_package_cli_unverified",
          diagnosticCode,
        },
      });
      render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
      await screen.findByTestId("composer-input");

      const diagnostic = await screen.findByTestId("codex-windows-text-diagnostic");
      expect(diagnostic.textContent).toBe(i18n.t(key));
      // 细码不得被压回主码的泛化文案。
      expect(diagnostic.textContent).not.toBe(i18n.t("mobile.codex.windowsText.hostUnverified"));
    });
  }

  it("未知细码不上屏机器码（保守回落，无 diagnostic 节点）", async () => {
    installFetch({
      injectable: false,
      reasonCode: "nq_package_cli_unverified",
      codexWindowsText: {
        preferences: prefsOf(true, false),
        environment: "ordinary_native",
        presentation: "thread_ineligible",
        reasonCode: "nq_package_cli_unverified",
        diagnosticCode: "some_future_code_not_in_table",
      },
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-windows-text-reason");
    expect(screen.queryByTestId("codex-windows-text-diagnostic")).toBeNull();
    expect(screen.queryByText(/some_future_code_not_in_table/)).toBeNull();
  });

  // 已装配普通态（`preferences` 在场）时不得渲染「无法读取发送设置」：
  // 该句只属于 `settingsUnavailable:true`。细码只是能力/证据层，不改变设置可读性。
  it("已装配普通态带 preferences 时不渲染「无法读取发送设置」", async () => {
    installFetch({
      injectable: false,
      reasonCode: "nq_package_cli_unverified",
      codexWindowsText: {
        preferences: prefsOf(true, false),
        environment: "ordinary_native",
        presentation: "thread_ineligible",
        reasonCode: "nq_package_cli_unverified",
        diagnosticCode: "write_evidence_pending",
      },
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-windows-text-diagnostic");

    expect(screen.queryByText(i18n.t("mobile.codex.windowsText.settingsUnavailable"))).toBeNull();
  });

  it("ordinary_native 就绪态隐藏陈旧 IPC 断连横幅与主卡面冗长调试文案，并在入队后清空草稿", async () => {
    const api = installFetch(
      nativeReadyInfo({
        codexWindowsText: {
          preferences: prefsOf(true, false),
          environment: "ordinary_native",
          presentation: "native_ready",
          reasonCode: null,
        },
      })
    );
    api.setSendResponse({
      status: "desktop_native_queue_queued",
      route: "desktop_native_queue",
      actionId: SERVER_ACTION_ID,
      phase: "queued_waiting",
      draftMayBeKept: true,
    });
    render(<SessionDetail session={makeSession()} onBack={() => undefined} />);
    const input = await screen.findByTestId("composer-input");

    // 主卡面不渲染陈旧 IPC 断连提示与冗长调试说明
    expect(screen.queryByTestId("codex-stale-note")).toBeNull();
    expect(screen.queryByTestId("codex-windows-text-state")).toBeNull();

    fireEvent.change(input, { target: { value: "测试发送" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    await waitFor(() => expect(screen.getByTestId("composer-input")).toHaveValue(""));
  });
});
