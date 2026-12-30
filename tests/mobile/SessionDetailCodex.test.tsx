// Codex 详情页接线的组件级测试（2026-10-20 复审 P2）：
// - 旧 session.status=idle/finished 不得隐藏 Codex 能力、pending、屏障与队列；
// - 队列刷新由**本地信号**驱动（投影 revision 变化 / 发送回执），不要求 Desktop 出新帧；
// - revision=null 的兼容模式同样成立；换会话不串台。
import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useLayoutEffect } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import { fetchHost } from "@/mobile/api";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { updateRemotePreferences } from "@/mobile/remote-preferences";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import {
  DEFAULT_TEST_HOST_ID,
  installConfirmedTarget,
  resetConfirmedTarget,
} from "./support/confirmedTarget";

function makeSession(over: Partial<Session> = {}): Session {
  return {
    id: "sess-codex",
    agentType: "codex",
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: "codex 会话",
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-10-20T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...over,
  };
}

function projection(over: Record<string, unknown> = {}) {
  return {
    threadId: "thread-1",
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
    ...over,
  };
}

let queueResponse: unknown;
let queueEditResponse: unknown;
let messagesResponse: unknown;
let filesResponse: unknown;
let subagentsResponse: unknown;
let queueCalls: string[];
let fetchMock: ReturnType<typeof vi.fn> | null = null;
let retractBodies: string[];
let sendCalls: string[];
let nextSend: unknown;
let afterSendQueue: unknown;
let compatSent = false;
/** F8：send-info 响应（可变——打断受理/设置翻转后服务端状态变化的注入点） */
let sendInfoResponse: unknown;
let interruptResponse: unknown;
let stopSnapshot: unknown;
let stopReadRefs: (string | null)[];
let platform: "windows" | "macos" | null;
/** T05：POST /codex/turn/interrupt 请求体捕获（共享控制器的冻结目标断言用） */
let interruptBodies: string[];
/** T05：interrupt 挂起放行器（stopping 窗断言用） */
let releaseInterrupt: ((r: Response) => void) | null = null;
/** 最近一次 /session-send 请求携带的 actionId（真实后端队列回执/队列视图回显它）。 */
let lastSendActionId = "";
/** 队列视图夹具占位符：按最近一次发送请求的实际 actionId 回显。 */
const ECHO_SENT_ACTION_ID = "__echo_sent_action_id__";

function json(body: unknown, status = 200) {
  // D008：受保护的通用消息、文件和队列快照回显当前主机，显式异主机值保留。
  const payload =
    body && typeof body === "object" && ("messages" in body || "files" in body || "items" in body)
      ? { hostId: DEFAULT_TEST_HOST_ID, ...body }
      : body;
  return new Response(JSON.stringify(payload), { status });
}

function installFetch(onInterruptSuccess?: () => void) {
  queueResponse = { actions: [], blockedReasonCode: null };
  queueEditResponse = null;
  messagesResponse = { messages: [], truncated: false };
  filesResponse = { files: [], truncated: false };
  subagentsResponse = null;
  queueCalls = [];
  retractBodies = [];
  sendCalls = [];
  nextSend = null;
  afterSendQueue = null;
  compatSent = false;
  sendInfoResponse = {
    injectable: true,
    channels: ["headless_codex_queue"],
    visibility: "realtime",
  };
  interruptResponse = null;
  stopSnapshot = null;
  stopReadRefs = [];
  platform = null;
  interruptBodies = [];
  releaseInterrupt = null;
  lastSendActionId = "";
  const fn = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/m/api/v1/host" && platform)
      return json({ host: { hostId: DEFAULT_TEST_HOST_ID, platform } });
    if (url.includes("/codex/stop-escape")) {
      stopReadRefs.push(new Headers(init?.headers).get("X-Tuvis-Previous-Stop-Target"));
      return json(stopSnapshot);
    }
    if (url.includes("/codex/queue/retract")) {
      retractBodies.push(String(init?.body ?? ""));
      const body = JSON.parse(String(init?.body ?? "{}")) as { actionId?: string };
      // 真实后端回执回显请求 actionId。
      return json({
        actionId: body.actionId,
        state: "cancelled",
        position: null,
        receipt: null,
      });
    }
    if (url.includes("/codex/queue/edit")) {
      return queueEditResponse instanceof Promise ? queueEditResponse : json(queueEditResponse);
    }
    if (url.includes("/codex/queue")) {
      queueCalls.push(url);
      const view = compatSent && afterSendQueue ? afterSendQueue : queueResponse;
      // 队列视图中的占位身份按本端刚发送的动作回显（真实后端同源账本）。
      if (view && typeof view === "object" && "actions" in view) {
        const typed = view as { actions?: Array<Record<string, unknown>> };
        const actions = (typed.actions ?? []).map((action) =>
          action.actionId === ECHO_SENT_ACTION_ID
            ? { ...action, actionId: lastSendActionId }
            : action
        );
        return json({ ...typed, actions });
      }
      return json(view);
    }
    if (url.includes("/codex/turn/interrupt")) {
      interruptBodies.push(String(init?.body ?? ""));
      if (interruptResponse === "offline") throw new TypeError("Synthetic disconnection");
      if (interruptResponse === "hang") {
        return new Promise<Response>((resolve) => {
          releaseInterrupt = resolve;
        });
      }
      if (interruptResponse != null) return json(interruptResponse);
      onInterruptSuccess?.();
      return json({
        ok: true,
        uncertain: false,
        interruptedTurnId: "t-9",
        expectedTurnId: "t-9",
      });
    }
    if (url.includes("/session-attachment/preview")) {
      return new Response(new Uint8Array([1, 2, 3]), {
        status: 200,
        headers: { "Content-Type": "image/png" },
      });
    }
    if (url.includes("/codex/thread/events")) return new Response("", { status: 200 });
    if (url.includes("/codex/thread")) return json(projection());
    // 长路径先判：/session-send-info ⊃ /session-send
    if (url.includes("/session-send-info")) {
      return json(sendInfoResponse);
    }
    if (url.includes("/session-send")) {
      sendCalls.push(String(init?.body ?? ""));
      const body = JSON.parse(String(init?.body ?? "{}")) as { actionId?: string };
      lastSendActionId = String(body.actionId ?? "");
      if (nextSend) {
        compatSent = true;
        return nextSend instanceof Promise ? nextSend : json(nextSend);
      }
      // 真实后端 codex_queued 回执回显请求 actionId（不写死夹具身份）。
      return json({ status: "codex_queued", actionId: body.actionId, position: 1 });
    }
    if (url.includes("/session-messages")) {
      return messagesResponse instanceof Promise ? messagesResponse : json(messagesResponse);
    }
    if (url.includes("/session-files")) {
      return filesResponse instanceof Promise ? filesResponse : json(filesResponse);
    }
    if (url.includes("/session-queue")) return json({ items: [] });
    if (url.includes("/session-approve-options")) {
      return json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.includes("/session-question")) return json({ available: false, questions: [] });
    if (url.includes("/session-subagents")) return json(subagentsResponse ?? { subagents: [] });
    if (url.includes("/session-open/guarded")) return json({ status: "opening" });
    return json({});
  });
  fetchMock = fn;
  vi.stubGlobal("fetch", fn);
  return fn;
}

function emit(es: MockEventSource, type: string, body: unknown) {
  act(() => es.emit(type, body));
}

beforeEach(() => {
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  // C04 / C-1：Codex 线程读面需完整目标身份（主机 + 工具）；未确认时按契约
  // fail-closed（不建流、不拉取），本套件据此统一确认一台测试主机。
  installConfirmedTarget({ sessions: [["sess-codex", "codex"]] });
  // T07：字号偏好记录用例间清理（同 SessionDetail.test，防 125% 泄漏到后续挂载）
  for (let i = window.localStorage.length - 1; i >= 0; i -= 1) {
    const key = window.localStorage.key(i);
    if (key?.startsWith("tuvis.mobile.remote-prefs.v1")) window.localStorage.removeItem(key);
  }
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

describe("UI-3：顶栏刷新按可见正文分派", () => {
  it("原生线程：刷新只走 thread GET，不重读被投影取代的通用消息，零 POST", async () => {
    const fn = installFetch();
    const session = makeSession();
    const view = render(<SessionDetail session={session} onBack={() => {}} refreshSignal={0} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        messages: [
          {
            id: "m-1",
            role: "assistant",
            kind: "agentMessage",
            text: "旧正文",
            ts: 1,
          },
        ],
      })
    );
    expect(await screen.findByTestId("codex-projection")).toBeTruthy();
    const count = (fragment: string) =>
      fn.mock.calls.filter(([url]) => String(url).includes(fragment)).length;
    const threadBefore = count("/codex/thread?");
    const messagesBefore = count("/session-messages");
    const postsBefore = fn.mock.calls.filter(
      ([, init]) => (init as RequestInit | undefined)?.method === "POST"
    ).length;

    view.rerender(<SessionDetail session={session} onBack={() => {}} refreshSignal={1} />);

    // 原生可见正文 = thread 投影：刷新必须增加线程 GET，通用消息 GET 不增加。
    await waitFor(() => expect(count("/codex/thread?")).toBe(threadBefore + 1));
    expect(count("/session-messages")).toBe(messagesBefore);
    expect(
      fn.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === "POST")
    ).toHaveLength(postsBefore);
  });
});

describe("SessionDetail × Codex IPC：W6 原生助手整条复制", () => {
  it("每条原生助手消息各复制自己的原始 Markdown，用户消息不增加整条复制", async () => {
    const fn = installFetch();
    const first = "原生第一段 **加粗**\n\n原生第二段";
    const writeText = vi.fn().mockResolvedValue(undefined);
    const originalClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      render(<SessionDetail session={makeSession()} onBack={() => {}} />);
      const es = await waitFor(() => MockEventSource.latest());
      emit(
        es,
        "snapshot",
        projection({
          messages: [
            { id: "u-1", role: "user", kind: "userMessage", text: "用户 **原文**", ts: 0 },
            { id: "m-1", role: "assistant", kind: "agentMessage", text: first, ts: 1 },
            { id: "m-2", role: "assistant", kind: "agentMessage", text: "另一条原生回复", ts: 2 },
            { id: "p-1", role: "assistant", kind: "thinking", text: "过程正文", ts: 3 },
          ],
        })
      );
      const firstCopy = await screen.findByTestId("codex-assistant-copy-m-1");
      expect(firstCopy.className).toContain("justify-start");
      expect(within(firstCopy).getByTestId("copy-button").className).not.toContain("ui-button");
      expect(await screen.findByTestId("codex-assistant-copy-m-2")).toBeTruthy();
      expect(screen.getAllByTestId(/codex-assistant-copy-/)).toHaveLength(2);
      expect(within(firstCopy).getAllByTestId("copy-button")).toHaveLength(1);
      const userCopy = await screen.findByTestId("codex-user-copy-u-1");
      expect(userCopy.className).toContain("justify-end");
      expect(within(userCopy).getByTestId("copy-button").className).not.toContain("ui-button");
      expect(userCopy.closest('[class*="--user-bubble-bg"]')).toBeNull();
      expect(
        within(screen.getByTestId("codex-msg-u-1")).queryByTestId(/codex-assistant-copy-/)
      ).toBeNull();
      expect(screen.queryByTestId("codex-assistant-copy-p-1")).toBeNull();
      const postsBefore = fn.mock.calls.filter(
        ([, init]) => (init as RequestInit | undefined)?.method === "POST"
      ).length;

      fireEvent.click(within(firstCopy).getByTestId("copy-button"));
      await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith(first));
      expect(within(firstCopy).getByTestId("copy-check")).toBeTruthy();
      expect(
        fn.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === "POST")
      ).toHaveLength(postsBefore);
    } finally {
      cleanup();
      if (originalClipboard) Object.defineProperty(navigator, "clipboard", originalClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });
});

describe("SessionDetail × Codex IPC：原生投影阅读字号", () => {
  it("非默认 R 下原生 thinking 用次级阅读字号，普通助手正文用主阅读字号", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => updateRemotePreferences({ textSize: "large" }));
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");
    try {
      emit(
        es,
        "snapshot",
        projection({
          messages: [
            { id: "m-1", role: "assistant", kind: "agentMessage", text: "最终答复正文", ts: 1 },
            { id: "p-1", role: "assistant", kind: "thinking", text: "过程正文", ts: 2 },
          ],
        })
      );

      // 过程文本默认折叠：展开逐工具行后断言完整字号类（13×R 而非 14×R）。
      fireEvent.click(await screen.findByTestId("turn-activity-message-toggle-p-1"));
      const processMsg = await screen.findByTestId("codex-msg-p-1");
      const processBox = processMsg.firstElementChild as HTMLElement;
      expect(processBox.className).toContain("text-[length:var(--read-secondary,13px)]");
      expect(processBox.className).not.toContain("text-[length:var(--read-body");
      expect(processBox.closest("[data-font-scale]")?.getAttribute("data-font-scale")).toBe("1.25");

      // 普通助手正文仍用主阅读字号。
      const assistantMsg = await screen.findByTestId("codex-msg-m-1");
      const assistantBox = assistantMsg.firstElementChild as HTMLElement;
      expect(assistantBox.className).toContain("text-[length:var(--read-body,14px)]");
      expect(assistantBox.className).not.toContain("text-[length:var(--read-secondary");
      expect(assistantBox.closest("[data-font-scale]")?.getAttribute("data-font-scale")).toBe(
        "1.25"
      );
    } finally {
      act(() => updateRemotePreferences({ textSize: "standard" }));
    }
  });
});

describe("SessionDetail × Codex IPC：恢复入口与队列刷新", () => {
  it("A：legacy idle + Unknown 屏障 → 队列与「核对后继续」可见可操作", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "a1", state: "unknown", position: null, receipt: null }],
      blockedReasonCode: "native_delivery_unknown",
      blockedActionIds: ["a1"],
    };
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection());
    expect(await screen.findByTestId("codex-queue-panel")).toBeTruthy();
    const btn = await screen.findByTestId("codex-queue-force-continue");
    expect(btn).toBeTruthy();
    // R16：App 会话不再挂"总能力徽标"（逐操作工具栏承担解释）；队列入口仍在。
    expect(screen.queryByTestId("codex-availability-banner")).toBeNull();
    expect(screen.getByTestId("codex-ops-row")).toBeTruthy();
  });

  it("B：idle 状态仍显示能力说明；有原生 pending 时不被旧状态隐藏", async () => {
    installFetch();
    render(<SessionDetail session={makeSession({ status: "finished" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        pending: [
          {
            requestKey: "req-1",
            contextToken: "tok-1",
            kind: "command_approval",
            actionable: true,
            disabledReasonCode: null,
            command: "npm test",
            cwd: "/tmp/proj",
            reason: null,
            permissionSummary: null,
            questions: [],
          },
        ],
      })
    );
    // R16：App 会话无旧总徽标；原生 pending 卡照常出现。
    expect(screen.queryByTestId("codex-availability-banner")).toBeNull();
    expect(await screen.findByTestId("codex-pending-command-text")).toHaveTextContent("npm test");
  });

  it("C：revision 固定 + 首发队列为空 → 发送 queued 后条目出现，撤回打对 actionId", async () => {
    installFetch();
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    // 首拉为空（面板自隐）
    await waitFor(() => expect(queueCalls.length).toBeGreaterThan(0));
    expect(screen.queryByTestId("codex-queue-panel")).toBeNull();

    // 发送回执 queued：本地信号刷新队列（Desktop revision 未变）
    queueResponse = {
      actions: [{ actionId: ECHO_SENT_ACTION_ID, state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "排队一条" } });
    const sendBtn = screen.getByTestId("composer-send") as HTMLButtonElement;
    expect(sendBtn.disabled).toBe(false);
    fireEvent.click(sendBtn);
    await waitFor(() => expect(sendCalls.length).toBe(1), { timeout: 3000 });
    // 队列真值与回执身份 = 本次请求的实际 actionId（后端同源账本）。
    const actionId = (JSON.parse(sendCalls[0]) as { actionId: string }).actionId;
    expect(actionId).toBeTruthy();
    expect(
      await screen.findByTestId("send-receipt-codex-queued", undefined, { timeout: 3000 })
    ).toBeTruthy();
    // 默认展开，按真实回执中的 actionId 直接定位行。
    const row = await screen.findByTestId(`codex-queue-row-${actionId}`);
    expect(row).toBeTruthy();

    fireEvent.click(await screen.findByTestId(`codex-queue-retract-${actionId}`));
    await waitFor(() => expect(retractBodies.length).toBe(1));
    expect(JSON.parse(retractBodies[0])).toEqual({ actionId });
  });

  it("R02：空暂停下发送入队后立即重拉 send-info，暂停展示收敛到队列区摘要", async () => {
    installFetch();
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    const input = await screen.findByTestId("composer-input");
    // 发送前：线程没有旧队列，composer 与队列区都不出暂停件。
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    // 发送回执 queued 后，服务端仍有持久暂停；暂停解释只由队列区摘要承担。
    queueResponse = {
      actions: [{ actionId: ECHO_SENT_ACTION_ID, state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
      queuePaused: true,
    };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    fireEvent.change(input, { target: { value: "排队一条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-codex-queued", undefined, { timeout: 3000 });
    // C04：composer 不再渲染暂停二选一（解释/恢复归队列区）
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    // 队列区摘要如实显示「已暂停」
    await waitFor(() =>
      expect(screen.getByTestId("codex-queue-summary").getAttribute("data-paused")).toBe("true")
    );
  });

  it("D：revision=null 的兼容模式同样能显示队列与撤回入口", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "compat-a", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: "compat_outstanding",
      blockedActionIds: [],
    };
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: null, stale: true, availability: "compat_only" }));
    expect(await screen.findByTestId("codex-queue-row-compat-a")).toBeTruthy();
    expect(screen.getByTestId("codex-queue-retract-compat-a")).toBeTruthy();
    expect(screen.getByTestId("codex-stale-note")).toBeTruthy();
    expect(await screen.findByTestId("codex-history-source")).toBeVisible();
  });

  it("F：revision=null 兼容超时 → 不离开页面也能看到屏障与恢复入口", async () => {
    installFetch();
    nextSend = {
      status: "headless",
      receipt: { status: "timeout", reason: "compat 回合超时（结果未知）" },
    };
    afterSendQueue = {
      actions: [{ actionId: "act-to", state: "unknown", position: null, receipt: null }],
      blockedReasonCode: "native_delivery_unknown",
      blockedActionIds: ["act-to"],
    };
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: null, stale: false, availability: "compat_only" }));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "兼容超时消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-headless")).toBeTruthy();
    // 没有任何新投影帧：队列刷新由 headless 回执独立触发
    expect(await screen.findByTestId("codex-queue-panel")).toBeTruthy();
    expect(await screen.findByTestId("codex-queue-force-continue")).toBeTruthy();
  });

  it("E：切会话后旧队列/旧投影不串入新会话", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "old-a", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    const { rerender } = render(
      <SessionDetail session={makeSession({ id: "sess-a" })} onBack={() => {}} />
    );
    const esA = await waitFor(() => MockEventSource.latest());
    emit(esA, "snapshot", projection());
    expect(await screen.findByTestId("codex-queue-row-old-a")).toBeVisible();
    fireEvent.click(screen.getByTestId("codex-queue-toggle"));
    expect(screen.queryByTestId("codex-queue-row-old-a")).toBeNull();

    queueResponse = {
      actions: [{ actionId: "new-b", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    rerender(<SessionDetail session={makeSession({ id: "sess-b" })} onBack={() => {}} />);
    expect(screen.queryByTestId("codex-queue-row-old-a")).toBeNull();
    const esB = MockEventSource.latest();
    expect(esB).not.toBe(esA);
    emit(esB, "snapshot", projection({ threadId: "thread-b" }));
    expect(await screen.findByTestId("codex-queue-row-new-b")).toBeVisible();
    expect(queueCalls.some((u) => u.includes("sess-b"))).toBe(true);
    expect(screen.queryByTestId("codex-queue-row-old-a")).toBeNull();
  });
});

// ============================================================
// 复审 R6（F8 前端半边）：后端真实状态变化驱动手机刷新权威 send-info。
// 纪律（复审明文）：先以 queuePaused=false 挂载，再通过真实操作转 true——
// 不可渲染前预置；availability 帧用后端 r6_toggle 生产 republish 的真实形状
//（SSE snapshot/state 帧 = ThreadProjection 全量，availability 随 caps 翻转），
// 不得手工构造生产不存在的帧。同页与其他设备起源均覆盖：
// - 同页：队列面板打断受理（现有 onQueueStateChanged 链）；
// - 跨设备（本测重点）：设备 B 打断暂停同线程 → 设备 A 经 SSE 收到终态 revision
//   的投影帧（生产下游帧）→ composer 重拉 send-info → 「本条先发送」出现。
// ============================================================
describe("SessionDetail × Codex IPC：R6 后端真实状态变化驱动 send-info 刷新", () => {
  it("R6-1 同页：先 queuePaused=false 挂载 → composer 停止受理（真实操作）→ 暂停展示收敛到队列区摘要", async () => {
    const queue = {
      actions: [{ actionId: "a1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: "native_turn_pending",
      canInterrupt: true,
      queuePaused: false,
    };
    let queueCallsAtSuccess = 0;
    let sendInfoCallsAtSuccess = 0;
    installFetch(() => {
      queueCallsAtSuccess = queueCalls.length;
      sendInfoCallsAtSuccess = sendInfoCalls();
      queueResponse = { ...queue, queuePaused: true };
      sendInfoResponse = {
        injectable: true,
        channels: ["headless_codex_queue"],
        visibility: "realtime",
        queuePaused: true,
      };
    });
    queueResponse = queue;
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        runtimeStatus: "active",
        activeTurnId: "turn-A",
        effectiveOperations: interruptAllowedOps(),
      })
    );
    const stop = await screen.findByTestId("composer-stop");
    const summary = await screen.findByTestId("codex-queue-summary");
    expect(summary).not.toHaveAttribute("data-paused");
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    expect(screen.queryByTestId("codex-queue-interrupt")).toBeNull();
    fireEvent.click(stop);
    await waitFor(() => expect(interruptBodies).toHaveLength(1));
    await waitFor(() => {
      expect(queueCalls.length).toBeGreaterThan(queueCallsAtSuccess);
      expect(sendInfoCalls()).toBeGreaterThan(sendInfoCallsAtSuccess);
      expect(screen.getByTestId("codex-queue-summary")).toHaveAttribute("data-paused", "true");
    });
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    expect(screen.queryByTestId("queue-bypass-arm")).toBeNull();
  });

  it("R6-2 跨设备：设备 B 打断暂停同线程 → 设备 A 经 SSE 收到终态 revision 投影帧（生产下游帧）→ 暂停展示收敛到队列区摘要", async () => {
    installFetch();
    queueResponse = { actions: [], blockedReasonCode: null };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    // 挂载时（B 打断前）：无暂停件（queuePaused=false 初值）
    await screen.findByTestId("composer-input");
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    // 设备 B 打断并暂停同线程：服务端状态两处变化——①队列视图 queuePaused=true
    // ②send-info queuePaused=true（同一持久暂停的两个消费面）
    queueResponse = {
      actions: [{ actionId: "a1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: "native_turn_pending",
      canInterrupt: false,
      queuePaused: true,
    };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    // 设备 A 收到生产 SSE 帧（终态 revision 推进——队列刷新与 send-info 重拉的
    // 既有触发源；ThreadProjection 全量帧 = r6_toggle 同一形状，无手工字段）
    emit(es, "state", projection({ revision: 6 }));
    // C04：暂停展示收敛到队列区摘要（composer 无先发出口）
    await waitFor(() =>
      expect(screen.getByTestId("codex-queue-summary").getAttribute("data-paused")).toBe("true")
    );
    expect(screen.queryByTestId("queue-bypass-arm")).toBeNull();
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
  });

  it("R6-3 关闭/重开：重发布帧只翻 availability（revision 不变——r6_toggle 同款帧）→ composer 触发 send-info 重拉", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    // 初帧：controllable（打开态；生产首快照形状）
    emit(es, "snapshot", projection({ revision: 5, availability: "controllable" }));
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    expect(input.disabled).toBe(false);
    // 设置页关闭自动适配 → 后端 48b371d8 effective_projection_caps 生产 republish：
    // **只翻 availability**（controllable → read_only；revision/pending/runtime 与
    // 前帧逐字相同——重发布不推进 revision），send-info 只能靠此帧驱动重拉
    sendInfoResponse = {
      injectable: false,
      reasonCode: "capability_unverified",
      reason: "该版本暂不能远程发送",
    };
    emit(es, "state", projection({ revision: 5, availability: "read_only" }));
    // composer 重拉 send-info（静态门拒绝）→ 保留本地草稿编辑，但发送禁用并给出原因码
    await waitFor(() => {
      expect(screen.getByTestId("send-disabled-reason").getAttribute("data-reason-code")).toBe(
        "capability_unverified"
      );
    });
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).disabled).toBe(false);
    expect(screen.getByTestId("composer-local-draft-note")).toBeTruthy();
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    // UI-3：首行只给可理解原因；冻结码留在数据面（详情按需展开）。
    const disabledReason = screen.getByTestId("send-disabled-reason");
    expect(disabledReason.textContent).toContain("该版本暂不能远程发送");
    expect(disabledReason.getAttribute("data-reason-code")).toBe("capability_unverified");
    // 重开 → availability 翻回（生产 republish 第二帧，revision 仍不变）→ 解禁
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
    };
    emit(es, "state", projection({ revision: 5, availability: "controllable" }));
    await waitFor(() => {
      expect(screen.queryByTestId("send-disabled-reason")).toBeNull();
    });
  });

  it("R6-3 对照：同帧形状但 availability 不翻（纯 revision 推进之外的重复帧）→ 不触发 send-info 重拉（签名不误触发）", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5, availability: "controllable" }));
    await screen.findByTestId("composer-input");
    // 置一个「若被重拉就会置灰」的响应，但本帧 availability 原样（controllable）
    // ——签名无变化，重拉不得发生（否则同 availability 的重复帧/乱序帧会抖动输入区）
    sendInfoResponse = {
      injectable: false,
      reasonCode: "capability_unverified",
      reason: "该版本暂不能远程发送",
    };
    const infoCallsBefore = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/session-send-info")
    ).length;
    emit(es, "state", projection({ revision: 5, availability: "controllable" }));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 450)); // 越过去抖窗（250ms）+ 余量
    });
    const infoCallsAfter = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/session-send-info")
    ).length;
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).disabled).toBe(false);
    expect(screen.queryByTestId("send-disabled-reason")).toBeNull();
    // send-info 调用数不变——签名未变化就不得重拉（挂载 1 次）
    expect(infoCallsAfter).toBe(infoCallsBefore);
  });
});

// ============================================================
// 复审 R-T4 前端半边：队列暂停有自己的可靠传播——T4 后端把 queuePaused 纳入
// ThreadProjection，并在每个暂停变化点（前置落行/撤回/resume/settle）重发布该
// 线程投影（local_seq 决胜穿透，Desktop 零新帧也必达 SSE 下游）。
// 前端义务：帧签名纳入 queuePaused。真实 republish 帧 = **只翻 queuePaused**，
// revision/availability/runtimeStatus/pending 与前帧逐字不变（重发布不推进
// revision）——旧签名（availability|runtimeStatus|pending|revision）检测不到任何
// 变化 → 不重拉 send-info → 设备 A 永远看不到暂停（复审原文的缺陷场景：
// B 打断 RPC 超时 UnknownDelivery、连接健康、Desktop 无新状态帧）。
// 纪律同 R6：先以 queuePaused=false 挂载（不可预置 true）；帧 = 生产 ThreadProjection
// 全量形状；零轮询零 Tauri channel。
// ============================================================
describe("SessionDetail × Codex IPC：R-T4 投影 queuePaused 驱动 send-info 刷新", () => {
  it("T4-1 跨设备暂停：queuePaused=false 挂载 → SSE 帧只翻 queuePaused=true（其余字段不变）→ composer 重拉 send-info → 恢复/先发入口出现", async () => {
    installFetch();
    queueResponse = { actions: [], blockedReasonCode: null };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    // 生产首快照形状：T4 后端恒序列化 queuePaused，首快照如实 false
    emit(es, "snapshot", projection({ revision: 5, queuePaused: false }));
    await screen.findByTestId("composer-input");
    // 挂载时（B 打断前）：无暂停条
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    const infoCallsBefore = fetchMock!.mock.calls.filter(([u]) =>
      String(u).includes("/session-send-info")
    ).length;
    // 设备 B 打断暂停同线程（RPC 超时 UnknownDelivery、连接健康、Desktop 零新帧）
    // → T4 republish 帧：**只翻 queuePaused**，revision/availability/runtime/pending
    // 与前帧逐字不变——这正是复审明文所禁的手工双变化帧的反面（生产真实形状）
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    emit(es, "state", projection({ revision: 5, queuePaused: true }));
    // C04：composer 不再渲染暂停件；**空队列**面板自隐（验收明文）——暂停事实的
    // 可观察面 = composer send-info 重拉（暂停下有新入队时的摘要展示见 R02）。
    queueResponse = { actions: [], blockedReasonCode: null, queuePaused: true };
    expect(screen.queryByTestId("queue-resume")).toBeNull();
    expect(screen.queryByTestId("queue-bypass-arm")).toBeNull();
    // 重拉确实发生（composer send-info 调用数前进，而非别的机制碰巧出条；去抖
    // 有界等待）
    await waitFor(
      () => {
        const infoCallsAfter = fetchMock!.mock.calls.filter(([u]) =>
          String(u).includes("/session-send-info")
        ).length;
        expect(infoCallsAfter).toBeGreaterThan(infoCallsBefore);
      },
      { timeout: 2000 }
    );
  });

  it("T4-2 resume 反向帧：queuePaused=true 挂载（空队列保留手动恢复入口）→ SSE 帧只翻 queuePaused=false → composer 重拉 send-info", async () => {
    installFetch();
    queueResponse = { actions: [], blockedReasonCode: null, queuePaused: true };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5, queuePaused: true }));
    // 线程级暂停（stopPauseAutoResumes 缺省 = 无自动恢复路径）：空队列不得自隐，
    // 手动恢复入口是唯一解除出口，挂载即应可见；composer 侧无暂停件（C04 收敛）。
    const resume = await screen.findByTestId("codex-queue-resume");
    expect(resume).toBeVisible();
    expect(screen.getByTestId("codex-queue-summary")).toHaveAttribute("data-paused", "true");
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    const infoCallsBefore = sendInfoCalls();
    // 设备 B 显式恢复（跨设备起源）→ T4 resume republish 反向帧：只翻 queuePaused
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
    };
    queueResponse = { actions: [], blockedReasonCode: null, queuePaused: false };
    emit(es, "state", projection({ revision: 5, queuePaused: false }));
    // 关注点仍是 SSE 帧驱动的 send-info 重拉（去抖有界等待）——不断言队列 GET
    // 是否被该帧驱动，也不强断面板消失（那是手动点击出口用例的职责）。
    await waitFor(() => expect(sendInfoCalls()).toBeGreaterThan(infoCallsBefore), {
      timeout: 2000,
    });
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    // 恢复后输入区不被误置灰
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).disabled).toBe(false);
  });

  it("T4-2b manual resume：空队列手动暂停 → 点击恢复入口打 POST /codex/queue/resume → 重拉后面板消失", async () => {
    installFetch();
    queueResponse = {
      actions: [],
      blockedReasonCode: null,
      queuePaused: true,
      queuePauseToken: "pause-1",
    };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5, queuePaused: true }));
    const resume = await screen.findByTestId("codex-queue-resume");
    // 恢复落地后权威快照翻为未暂停（操作后重拉即得此形状）
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
    };
    queueResponse = { actions: [], blockedReasonCode: null, queuePaused: false };
    const queueCallsBefore = queueCalls.length;
    fireEvent.click(resume);
    // 队列 GET 前进：恢复后的操作后重拉（暂停态以服务端为唯一权威）
    await waitFor(() => expect(queueCalls.length).toBeGreaterThan(queueCallsBefore));
    await waitFor(() => expect(screen.queryByTestId("codex-queue-panel")).toBeNull());
    expect(screen.queryByTestId("codex-queue-resume")).toBeNull();
  });
});

// ============================================================
// H12：来源随形态 + 待处理收纳（去重后一行入口）
// ============================================================

describe("H12 来源与收纳", () => {
  beforeEach(() => {
    installFetch();
    MockEventSource.reset?.();
  });
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it("h12_cli_form_never_subscribes_desktop_projection", async () => {
    const calls: string[] = [];
    const base = fetchMock!;
    vi.stubGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push(String(input));
      return base(input, init);
    });
    render(<SessionDetail session={makeSession({ form: "cli" })} onBack={() => {}} />);
    await act(async () => {
      await Promise.resolve();
    });
    expect(calls.some((url) => url.includes("/codex/thread"))).toBe(false);
    expect(screen.queryByTestId("codex-ops-row")).toBeNull();
  });

  it("b6_live_pending_state_mounts_card_without_refresh", async () => {
    const fetch = installFetch();
    // 与 Rust 观测用例使用同形事件，浏览器世系和临时令牌为独立夹具值。
    const threadId = "0f1e2d3c-1111-4222-8333-444455556666";
    const version = {
      instanceId: "t3a-synthetic-boot",
      ownerEpoch: 1,
      ownerGeneration: 1,
      revision: 7,
      localSeq: 1,
    };
    const requestKey = "n:19619";
    const contextToken = "t3a-synthetic-context";
    const question = "Synthetic live pending question";
    const stateVersion = { ...version, revision: 8, localSeq: 2 };
    render(<SessionDetail session={makeSession({ id: threadId })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    es.readyState = 1;
    emit(es, "snapshot", projection({ threadId, revision: 7, projectionVersion: version }));
    expect(screen.queryByTestId("codex-pending-card")).toBeNull();
    const threadReads = () =>
      fetch.mock.calls.filter(([input]) => /\/codex\/thread(?:\?|$)/.test(String(input))).length;
    const readsBeforeState = threadReads();

    const receivedAt = performance.now();
    emit(
      es,
      "state",
      projection({
        threadId,
        revision: 8,
        projectionVersion: stateVersion,
        pending: [
          {
            requestKey,
            contextToken,
            kind: "user_input",
            actionable: true,
            allowedDecisions: [],
            questions: [
              {
                id: "b6-observation",
                header: "Synthetic observation",
                question,
                isOther: false,
                isSecret: false,
                options: [{ label: "A", description: "" }],
                answerPolicy: { allowMultiple: true, maxAnswers: 32, allowFreeText: false },
              },
            ],
          },
        ],
      })
    );
    try {
      const card = await screen.findByTestId("codex-pending-card");
      expect(card).toBeVisible();
      expect(card).toHaveAttribute("data-mode", "user_input");
      expect(within(card).getByTestId("codex-pending-request-key")).toHaveTextContent(requestKey);
      expect(MockEventSource.instances).toEqual([es]);
      expect(es.closed).toBe(false);
      expect(threadReads()).toBe(readsBeforeState);
      console.info("T3a T3", {
        requestKey,
        contextToken,
        version: stateVersion,
        transport: "MockEventSource/state",
        connection: "open",
        outcome: "accepted_and_first_card_mounted",
        elapsedMs: performance.now() - receivedAt,
        extraThreadGets: threadReads() - readsBeforeState,
      });
    } catch (error) {
      console.error("T3a T3", {
        requestKey,
        contextToken,
        version: stateVersion,
        transport: "MockEventSource/state",
        connection: es.closed ? "closed" : "open",
        elapsedMs: performance.now() - receivedAt,
        reason: error instanceof Error ? error.message.split("\n")[0] : String(error),
      });
      throw error;
    }
  });

  it("h12_multiple_pending_collapse_into_one_row_and_expand", async () => {
    installFetch();
    const pendingFixture = [
      {
        requestKey: "n:1",
        contextToken: "tok-a",
        kind: "command_approval",
        actionable: true,
        allowedDecisions: ["accept", "decline"],
        command: "pnpm test",
        cwd: "/w",
      },
      {
        requestKey: "n:2",
        contextToken: "tok-b",
        kind: "file_change_approval",
        actionable: false,
        disabledReasonCode: "operation_contract_unmatched",
        allowedDecisions: [],
      },
      // 同一 requestKey 重复（投影重复帧）→ 去重只算一条
      {
        requestKey: "n:1",
        contextToken: "tok-a",
        kind: "command_approval",
        actionable: true,
        allowedDecisions: ["accept", "decline"],
        command: "pnpm test",
        cwd: "/w",
      },
    ];
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ pending: pendingFixture }));
    // 新裁决：不再收纳折叠，去重后的两张有效 pending 卡直接停在底部。
    const dock = await screen.findByTestId("codex-dock-cards");
    expect(screen.queryByTestId("codex-inbox-row")).toBeNull();
    expect(within(dock).getAllByTestId("codex-pending-card")).toHaveLength(2);
    expect(dock.querySelector("[hidden]")).toBeNull();
  });
});

// ============================================================
// H12（第三轮）：收纳只隐藏不卸载——草稿与动作锚保留
// ============================================================

describe("H12 收纳保留状态", () => {
  beforeEach(() => {
    installFetch();
  });
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  function asyncQuestion(key: string) {
    return {
      questionKey: key,
      contextToken: `${key}-ctx`,
      sourceTurnId: "t1",
      sourceItemId: key,
      questionIndex: 0,
      title: "选一个",
      options: ["甲"],
      state: "pending",
      actionable: true,
      disabledReasonCode: null,
    };
  }

  it("h12_second_question_arrival_keeps_first_draft", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [asyncQuestion("q1")] }));
    const dock = await screen.findByTestId("codex-dock-cards");
    // T04：自由填写默认收起——先点「其他答案」展开再写稿
    fireEvent.click(within(dock).getByTestId("codex-async-free-toggle"));
    const area = (await within(dock).findByTestId("codex-async-free")) as HTMLTextAreaElement;
    fireEvent.change(area, { target: { value: "草稿保留" } });
    // 第二组到来：只展开一张卡，其余组收进唯一入口；第一组仍挂载，草稿不丢。
    emit(
      es,
      "snapshot",
      projection({
        revision: 6,
        asyncQuestions: [asyncQuestion("q1"), asyncQuestion("q2")],
      })
    );
    await waitFor(() => expect(screen.getAllByTestId("codex-async-question")).toHaveLength(2));
    expect(screen.getByTestId("codex-other-groups")).toBeTruthy();
    const areas = within(screen.getByTestId("codex-dock-cards")).getAllByRole(
      "textbox"
    ) as HTMLTextAreaElement[];
    expect(areas.some((el) => el.value === "草稿保留")).toBe(true);
    expect(screen.queryByTestId("codex-inbox-row")).toBeNull();
  });
});

// ============================================================
// B04/B03：同组多题单卡 + 历史待核对收纳
// ============================================================

describe("B04/B03 分组与历史", () => {
  beforeEach(() => {
    installFetch();
  });
  afterEach(() => {
    cleanup();
    window.localStorage.clear();
    vi.unstubAllGlobals();
  });

  function q(
    key: string,
    index: number,
    state = "pending",
    item = "call-g"
  ): Record<string, unknown> {
    return {
      questionKey: `["request_user_input_async","${item}",${index}]`,
      contextToken: `${key}-ctx`,
      sourceTurnId: "t1",
      sourceItemId: item,
      questionIndex: index,
      title: `问题${index + 1}`,
      options: ["甲"],
      state,
      actionable: state === "pending",
      disabledReasonCode: null,
    };
  }

  it("b04_five_questions_show_one_card_with_progress", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [0, 1, 2, 3, 4].map((i) => q(`q${i}`, i)) }));
    const dock = screen.getByTestId("codex-dock-cards");
    const cards = within(dock).getAllByTestId("codex-async-question");
    expect(cards).toHaveLength(1);
    expect(cards[0].getAttribute("data-progress")).toBe("1/5");
    expect(screen.queryByText("问题2")).toBeNull();
  });

  it("b03_answered_and_unknown_are_not_rendered_without_local_action", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        asyncQuestions: [
          q("q0", 0, "answered"),
          q("q1", 1, "unknown", "call-old"),
          q("q2", 2, "pending", "call-cur"),
        ],
      })
    );
    const cards = await screen.findAllByTestId("codex-async-question");
    // 只有 pending 组；已答组与无本地动作的 unknown 组都不出现。
    expect(cards).toHaveLength(1);
    expect(cards[0].getAttribute("data-progress")).toBe("1/1");
    expect(screen.queryByTestId("codex-async-history")).toBeNull();
    expect(screen.queryByTestId("codex-history-toggle")).toBeNull();
    expect(screen.queryByTestId("codex-inbox-row")).toBeNull();
  });
});

describe("G02 有效组直接堆叠", () => {
  beforeEach(() => installFetch());
  afterEach(() => {
    cleanup();
    window.localStorage.clear();
    vi.unstubAllGlobals();
  });

  function gq(item: string, index: number, state: string) {
    return {
      questionKey: `["request_user_input_async","${item}",${index}]`,
      contextToken: `${item}-${index}-ctx`,
      sourceTurnId: "t1",
      sourceItemId: item,
      questionIndex: index,
      title: `${item}-${index}`,
      options: ["甲"],
      state,
      actionable: state === "pending",
      disabledReasonCode: null,
    };
  }

  it("g02_all_live_groups_show_without_tabs_or_history", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        asyncQuestions: [
          gq("old", 0, "pending"),
          gq("old", 1, "pending"),
          gq("new", 0, "pending"),
          gq("new", 1, "pending"),
        ],
      })
    );
    // T04：一张展开 + 其余组收进唯一「另有 N 组」入口；组卡片仍挂载但 hidden，草稿不丢。
    await waitFor(() => expect(screen.getAllByTestId("codex-other-groups")).toHaveLength(1));
    expect(screen.getByTestId("codex-other-groups")).toHaveTextContent("1");
    const oldPanel = screen.getByTestId("codex-group-panel-t1|old");
    const newPanel = screen.getByTestId("codex-group-panel-t1|new");
    expect(oldPanel.hidden).toBe(false);
    expect(newPanel.hidden).toBe(true);
    expect(within(oldPanel).getByText("old-0")).toBeTruthy();
    expect(screen.queryByTestId("codex-group-tab-0")).toBeNull();
    expect(screen.queryByTestId("codex-async-history")).toBeNull();
    // 展开入口 → 点组条目切换
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    fireEvent.click(screen.getByTestId("codex-group-item"));
    await waitFor(() => expect(newPanel.hidden).toBe(false));
    expect(oldPanel.hidden).toBe(true);
    expect(within(newPanel).getByText("new-0")).toBeTruthy();
  });

  it("g02_unknown_without_local_action_is_not_rendered", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        asyncQuestions: [
          gq("old", 0, "unknown"),
          gq("old", 1, "unknown"),
          gq("new", 0, "pending"),
          gq("new", 1, "pending"),
        ],
      })
    );
    await waitFor(() => expect(screen.getByText("new-0")).toBeTruthy());
    expect(screen.queryByText("old-0")).toBeNull();
    expect(screen.queryByTestId("codex-async-history")).toBeNull();
  });
});

describe("未知题目的停靠口径（2026-10-28 裁决）", () => {
  beforeEach(() => installFetch());
  afterEach(() => {
    cleanup();
    window.localStorage.clear();
    window.sessionStorage.clear();
    vi.unstubAllGlobals();
  });

  function aq(index: number, state: string, token = "t1") {
    return {
      questionKey: `["request_user_input_async","call-x",${index}]`,
      contextToken: `${token}-${index}`,
      sourceTurnId: "t1",
      sourceItemId: "call-x",
      questionIndex: index,
      title: `题目${index + 1}`,
      options: ["甲", "乙"],
      state,
      actionable: state === "pending",
      disabledReasonCode: null,
    };
  }

  it("unknown_without_local_action_is_hidden_not_history", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [aq(0, "unknown"), aq(1, "unknown")] }));
    await waitFor(() => expect(screen.getByTestId("codex-dock-cards")).toBeTruthy());
    expect(screen.queryByTestId("codex-async-question")).toBeNull();
    expect(screen.queryByTestId("codex-async-history")).toBeNull();
    expect(screen.queryByTestId("codex-history-toggle")).toBeNull();
  });

  it("answered_with_local_anchor_is_auto_closed_and_anchor_cleared", async () => {
    window.sessionStorage.setItem(`codex:group:${makeSession().id}:t1:call-x`, "act-anchor");
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [aq(0, "answered"), aq(1, "answered")] }));
    await waitFor(() => expect(screen.queryByTestId("codex-async-question")).toBeNull());
    expect(window.sessionStorage.getItem(`codex:group:${makeSession().id}:t1:call-x`)).toBeNull();
    expect(screen.queryByTestId("codex-async-history")).toBeNull();
  });

  it("unknown_with_local_action_stays_for_readonly_verify", async () => {
    window.sessionStorage.setItem(`codex:group:${makeSession().id}:t1:call-x`, "act-anchor");
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [aq(0, "unknown")] }));
    const card = await screen.findByTestId("codex-async-question");
    expect(card.getAttribute("data-phase")).toBe("unknown");
    expect(screen.getByTestId("codex-async-verify")).toBeTruthy();
    expect(screen.queryByTestId("codex-async-fallback")).toBeNull();
  });

  it("pending_to_unknown_without_action_removes_card", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [aq(0, "pending")] }));
    expect(await screen.findByTestId("codex-async-question")).toBeTruthy();
    emit(es, "snapshot", projection({ revision: 7, asyncQuestions: [aq(0, "unknown")] }));
    await waitFor(() => expect(screen.queryByTestId("codex-async-question")).toBeNull());
  });
});

// ============================================================
// T04：紧凑题卡与唯一「另有 N 组」入口（spec §3）
// - 多个有效组只展开一张卡，其余收进唯一 codex-other-groups 入口；
//   已答组不计数；展开列表可切任意组；
// - 切组／收起／展开全程零提交 POST；隐藏组保持挂载（草稿与在途不丢）；
// - 停靠区不截断内容；字号档位经 SessionDetail 状态到达题卡内容。
// ============================================================
describe("T04 唯一其他组入口", () => {
  beforeEach(() => installFetch());
  afterEach(() => {
    cleanup();
    window.localStorage.clear();
    window.sessionStorage.clear();
    vi.unstubAllGlobals();
  });

  function gq(item: string, index: number, state = "pending") {
    return {
      questionKey: `["request_user_input_async","${item}",${index}]`,
      contextToken: `${item}-${index}-ctx`,
      sourceTurnId: "t1",
      sourceItemId: item,
      questionIndex: index,
      title: `${item}-${index}`,
      options: ["甲"],
      state,
      actionable: state === "pending",
      disabledReasonCode: null,
    };
  }

  it("t04_seven_pending_groups_yield_exactly_one_other_groups_entry_counting_six", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    const questions = [1, 2, 3, 4, 5, 6, 7].map((n) => gq(`g${n}`, 0));
    emit(es, "snapshot", projection({ asyncQuestions: questions }));
    await waitFor(() => expect(screen.getAllByTestId("codex-async-question")).toHaveLength(7));
    // 唯一入口 + 另有 6 组
    expect(screen.getAllByTestId("codex-other-groups")).toHaveLength(1);
    expect(screen.getByTestId("codex-other-groups")).toHaveTextContent("6");
    // 卡片完整展开，滚动由外层会话负责
    expect(screen.getByTestId("card-dock").className).not.toMatch(/max-h-|overflow-y-auto/);
    // 一组整体已答 → 不计数（6 → 5）
    const withAnswered = questions.map((q, i) =>
      i === 6 ? { ...q, state: "answered", actionable: false } : q
    );
    emit(es, "snapshot", projection({ revision: 7, asyncQuestions: withAnswered }));
    await waitFor(() => expect(screen.getByTestId("codex-other-groups")).toHaveTextContent("5"));
    // 展开列表可切任意组；切组／展开／收起全程零提交 POST
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    const items = screen.getAllByTestId("codex-group-item");
    expect(items).toHaveLength(5);
    fireEvent.click(items.find((el) => el.getAttribute("data-group-key") === "t1|g4")!);
    await waitFor(() => expect(screen.getByTestId("codex-group-panel-t1|g4").hidden).toBe(false));
    expect(screen.getByTestId("codex-group-panel-t1|g1").hidden).toBe(true);
    const answerPosts = fetchMock!.mock.calls.filter(([u]) =>
      String(u).includes("/async-answer-group")
    );
    expect(answerPosts).toHaveLength(0);
  });

  it("t04_switch_collapse_expand_keeps_draft_and_inflight_with_zero_new_posts", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [gq("g1", 0), gq("g2", 0), gq("g3", 0)] }));
    await waitFor(() => expect(screen.getAllByTestId("codex-async-question")).toHaveLength(3));
    const panelOf = (key: string) => screen.getByTestId(`codex-group-panel-t1|${key}`);
    // g1 展开自由填写并写稿
    const panel1 = panelOf("g1");
    fireEvent.click(within(panel1).getByTestId("codex-async-free-toggle"));
    fireEvent.change(within(panel1).getByTestId("codex-async-free"), {
      target: { value: "草稿壹" },
    });
    // 切到 g3
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    fireEvent.click(
      screen
        .getAllByTestId("codex-group-item")
        .find((el) => el.getAttribute("data-group-key") === "t1|g3")!
    );
    await waitFor(() => expect(panelOf("g3").hidden).toBe(false));
    expect(panelOf("g1").hidden).toBe(true);
    // g3 作答并提交：fetch 挂起（在途）
    const submitCalls: string[] = [];
    let resolveSubmit: ((r: Response) => void) | null = null;
    const base = fetchMock!;
    vi.stubGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/async-answer-group")) {
        submitCalls.push(String(input));
        return new Promise<Response>((resolve) => {
          resolveSubmit = resolve;
        });
      }
      return base(input, init);
    });
    const panel3 = panelOf("g3");
    fireEvent.click(within(panel3).getByRole("button", { name: "甲" }));
    fireEvent.click(within(panel3).getByTestId("codex-async-submit"));
    await waitFor(() => expect(submitCalls).toHaveLength(1));
    // 在途期间切走再切回（收起/展开入口各一次）
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    fireEvent.click(
      screen
        .getAllByTestId("codex-group-item")
        .find((el) => el.getAttribute("data-group-key") === "t1|g1")!
    );
    await waitFor(() => expect(panelOf("g1").hidden).toBe(false));
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    fireEvent.click(
      screen
        .getAllByTestId("codex-group-item")
        .find((el) => el.getAttribute("data-group-key") === "t1|g3")!
    );
    await waitFor(() => expect(panelOf("g3").hidden).toBe(false));
    // 在途回执落地：epoch/token 守卫未因切组丢失 → submitted
    await act(async () => {
      resolveSubmit?.(
        new Response(
          JSON.stringify({
            actionId: "act-x",
            delivery: "accepted",
            route: "desktop_ipc",
            turnId: "turn-x",
            envelopeId: "env-x",
            reasonCode: null,
          }),
          { status: 200 }
        )
      );
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(
        within(panelOf("g3")).getByTestId("codex-async-question").getAttribute("data-phase")
      ).toBe("submitted")
    );
    expect(submitCalls).toHaveLength(1);
    // 回到 g1：草稿仍在
    fireEvent.click(screen.getByTestId("codex-other-groups"));
    fireEvent.click(
      screen
        .getAllByTestId("codex-group-item")
        .find((el) => el.getAttribute("data-group-key") === "t1|g1")!
    );
    await waitFor(() => expect(panelOf("g1").hidden).toBe(false));
    expect((within(panelOf("g1")).getByTestId("codex-async-free") as HTMLInputElement).value).toBe(
      "草稿壹"
    );
  });

  it("t04_font_scale_reaches_async_question_content_via_session_state", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ asyncQuestions: [gq("g1", 0)] }));
    const card = await screen.findByTestId("codex-async-question");
    // 题干/选项内容在字号档位作用域内（默认 100%）
    expect(card.querySelector("[data-font-scale]")).not.toBeNull();
    // 字号只归远程设置：详情页头不再有第二套入口。
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
    act(() => updateRemotePreferences({ textSize: "large" }));
    expect(card.querySelector("[data-font-scale]")?.getAttribute("data-font-scale")).toBe("1.25");
  });
});

// ============================================================
// T05：composer 主按钮停止 + 页面共享停止控制器（SessionDetail 单例接线）
// ============================================================

/** interrupt.allowed 的有效操作集合（T02/T03 真实载荷形状） */
function interruptAllowedOps() {
  return {
    policyRevision: 1,
    operations: {
      interrupt: {
        implemented: true,
        allowed: true,
        requiresAutoAdapt: false,
        evidence: "observed_success",
        support: "supported",
        reasonCode: null,
      },
    },
  };
}

/** send-info 拉取次数（刷新通知断言用） */
function sendInfoCalls(): number {
  return (
    fetchMock?.mock.calls.filter(([u]) => String(u).includes("/session-send-info")).length ?? 0
  );
}

describe("SessionDetail × Codex IPC：T05 composer 停止与共享控制器", () => {
  it("T05-A：运行中+空稿+明确目标 → 主按钮=停止；载荷带点击时刻冻结 turnId；停止只由 composer 提供；落地后队列/send-info 刷新", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "a1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: "native_turn_pending",
      canInterrupt: true,
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        runtimeStatus: "active",
        activeTurnId: "turn-A",
        effectiveOperations: interruptAllowedOps(),
      })
    );
    // 主按钮 = 停止（enabled）；仅渲染绝不发停止
    const stop = await screen.findByTestId("composer-stop", undefined, { timeout: 3000 });
    expect(stop).toBeEnabled();
    expect(interruptBodies).toEqual([]);
    await screen.findByTestId("codex-queue-row-a1");
    // 打断挂起：stopping 期间面板打断臂同闸禁用（同一共享单例）
    interruptResponse = "hang";
    const queueCallsBefore = queueCalls.length;
    const sendInfoBefore = sendInfoCalls();
    fireEvent.click(stop);
    await waitFor(() =>
      expect(interruptBodies).toEqual(['{"sessionId":"sess-codex","turnId":"turn-A"}'])
    );
    // 共享闸：队列面板的打断入口此刻不可再点（多按钮不各发一次）
    expect(screen.queryByTestId("codex-queue-interrupt")).toBeNull();
    // 双击不发第二次（按钮禁用 + 控制器闸双防线）
    fireEvent.click(screen.getByTestId("composer-stop"));
    await act(async () => {});
    expect(interruptBodies).toHaveLength(1);
    // 放行：interrupted → 刷新通知（队列重拉 + send-info 重拉——停止落地后
    // 屏障释放/持久暂停都可能已变化）
    await act(async () => {
      releaseInterrupt?.(
        json({ ok: true, uncertain: false, interruptedTurnId: "turn-A", expectedTurnId: "turn-A" })
      );
      await Promise.resolve();
    });
    await waitFor(() => expect(queueCalls.length).toBeGreaterThan(queueCallsBefore), {
      timeout: 3000,
    });
    await waitFor(() => expect(sendInfoCalls()).toBeGreaterThan(sendInfoBefore), { timeout: 3000 });
    // 回合被打断的事实以投影为准：镜像转 idle → composer 主按钮回到发送
    emit(
      es,
      "state",
      projection({
        runtimeStatus: "idle",
        activeTurnId: null,
        effectiveOperations: interruptAllowedOps(),
      })
    );
    expect(await screen.findByTestId("composer-send", undefined, { timeout: 3000 })).toBeTruthy();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
  });

  it("T05-B：空队列+仅运行中 → 不出现长队列说明（面板自隐）；停止入口在 composer 主按钮可达", async () => {
    installFetch();
    queueResponse = { actions: [], blockedReasonCode: "native_turn_active", canInterrupt: true };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        runtimeStatus: "active",
        activeTurnId: "turn-A",
        effectiveOperations: interruptAllowedOps(),
      })
    );
    // 没有排队消息、没有真实未知投递屏障：不因正在运行就展开整段队列提醒
    await screen.findByTestId("composer-stop", undefined, { timeout: 3000 });
    expect(screen.queryByTestId("codex-queue-panel")).toBeNull();
    expect(screen.queryByTestId("codex-queue-blocked")).toBeNull();
    expect(screen.queryByTestId("codex-queue-interrupt")).toBeNull();
    // 停止入口在 composer（可执行）
    expect(screen.getByTestId("composer-stop")).toBeEnabled();
  });

  it("T05-C：运行中+能力不足 → 主按钮保持发送、就近短状态（不提供可执行的停止）", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        runtimeStatus: "active",
        activeTurnId: null, // 目标不明
      })
    );
    await screen.findByTestId("composer-stop-unavailable", undefined, { timeout: 3000 });
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    // 空稿 + 空闲发送规则：发送禁用（不可执行停止 ≠ 可发送）
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(interruptBodies).toEqual([]);
  });

  it("T05-D：入队反馈——发送 codex_queued → 「排队第1位」chip + 队列行（展开撤回入口）；未暂停不常驻插队提示", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    const input = await screen.findByTestId("composer-input");
    // 尚无排队消息：无暂停条、无「本条先发送」（插队）提示
    expect(screen.queryByTestId("send-queue-paused")).toBeNull();
    expect(screen.queryByTestId("queue-bypass-arm")).toBeNull();
    queueResponse = {
      actions: [{ actionId: ECHO_SENT_ACTION_ID, state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    fireEvent.change(input, { target: { value: "排队一条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // 真实 codex_queued 回执 → 紧凑「排队第 N 位」chip
    const chip = await screen.findByTestId("send-receipt-codex-queued", undefined, {
      timeout: 3000,
    });
    // 紧凑「排队第 N 位」（zh/en 各有措辞，断言位次数字）
    expect(chip.textContent).toMatch(/第1位|position 1/);
    // 队列真值 = 本次请求的实际 actionId（后端同源账本）
    const actionId = (JSON.parse(sendCalls[0]) as { actionId: string }).actionId;
    expect(actionId).toBeTruthy();
    // 默认展开的队列面板直接显示新入队条目及撤回入口。
    expect(
      await screen.findByTestId(`codex-queue-row-${actionId}`, undefined, { timeout: 3000 })
    ).toBeTruthy();
    expect(screen.getByTestId(`codex-queue-retract-${actionId}`)).toBeTruthy();
    // 未暂停：插队提示不常驻
    expect(screen.queryByTestId("queue-bypass-arm")).toBeNull();
  });

  it("T05-E：旧队列暂停时恢复入口及时出现（沿用 queuePaused 语义，不改后端）", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "act-q", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
      queuePaused: true,
    };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      queuePaused: true,
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    // C04：composer 无暂停件；恢复入口在队列区——摘要及时显示已暂停，展开后
    // 唯一恢复按钮在场
    expect(
      await screen.findByTestId("codex-queue-summary", undefined, { timeout: 3000 })
    ).toBeTruthy();
    expect(screen.getByTestId("codex-queue-summary").getAttribute("data-paused")).toBe("true");
    expect(
      await screen.findByTestId("codex-queue-resume", undefined, { timeout: 3000 })
    ).toBeTruthy();
  });
});

describe("R07：详情同源 + 真实重连展示", () => {
  function displayOps(allowed: boolean, support: "supported" | "identifying") {
    return {
      policyRevision: allowed ? 11 : 12,
      capabilityIdentity: "cap-1",
      operations: {
        async_answer_idle: {
          implemented: true,
          allowed,
          requiresAutoAdapt: true,
          evidence: support === "supported" ? "contract_matched" : "none",
          support,
          reasonCode: support === "supported" ? null : "operation_no_evidence",
        },
      },
    };
  }

  it("R07-1：详情能力表消费页面同版事实，随投影变化（不读独立 GET 旧快照）", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        revision: 5,
        stale: false,
        effectiveOperations: displayOps(true, "supported"),
      })
    );
    // 工具栏已按页面同版渲染。
    expect(await screen.findByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();
    // 打开详情：能力表与页面同版一致（allowed=true）。
    fireEvent.click(await screen.findByTestId("codex-ops-details"));
    expect(await screen.findByTestId("codex-adapt-op-async_answer_idle")).toHaveAttribute(
      "data-allowed",
      "true"
    );
    // 页面换一版（allowed 翻转 + 原因变化）→ 详情跟着变（独立 GET 不会重拉，
    // 只能来自页面事实）。
    emit(
      es,
      "state",
      projection({
        revision: 6,
        stale: false,
        effectiveOperations: {
          policyRevision: 12,
          capabilityIdentity: "cap-1",
          operations: {
            async_answer_idle: {
              implemented: true,
              allowed: false,
              requiresAutoAdapt: true,
              evidence: "contract_matched",
              support: "supported",
              reasonCode: "operation_runtime_active",
            },
          },
        },
      })
    );
    await waitFor(() =>
      expect(screen.getByTestId("codex-adapt-op-async_answer_idle")).toHaveAttribute(
        "data-allowed",
        "false"
      )
    );
    // 原因也随之更新（同一份页面事实的另一个字段）。
    expect(screen.getByTestId("codex-adapt-op-async_answer_idle")).toHaveTextContent(
      /Turn is running|回合运行中/
    );
  });

  it("R07-2：同身份真实重连（stale）沿用上次支持展示并标「连接恢复中」", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        revision: 5,
        stale: false,
        effectiveOperations: displayOps(true, "supported"),
      })
    );
    expect(await screen.findByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();
    expect(screen.queryByTestId("codex-ops-reconnecting")).toBeNull();

    // 真实重连：stale + 证据槽换代失配 → 投影 support 回 identifying、identity 不变。
    emit(
      es,
      "state",
      projection({
        revision: 6,
        stale: true,
        effectiveOperations: displayOps(false, "identifying"),
      })
    );
    // 芯片仍在（沿用上次支持），并如实标「连接恢复中」。
    await waitFor(() => expect(screen.getByTestId("codex-ops-reconnecting")).toBeTruthy());
    expect(screen.getByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();
    expect(screen.queryByTestId("codex-ops-unsupported-async_answer_idle")).toBeNull();

    // 证据装回（stale 解除、实时 supported）→ 恢复实时展示，标记消失。
    emit(
      es,
      "state",
      projection({
        revision: 7,
        stale: false,
        effectiveOperations: displayOps(true, "supported"),
      })
    );
    await waitFor(() => expect(screen.queryByTestId("codex-ops-reconnecting")).toBeNull());
    expect(screen.getByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();
  });

  it("R07-4：后端 supportInherited（生产真实路径）→ 显示「连接恢复中」", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    // 后端已把 support 替换成上次结论并置 supportInherited（不依赖前端缓存）。
    emit(
      es,
      "snapshot",
      projection({
        revision: 5,
        stale: true,
        effectiveOperations: {
          policyRevision: 21,
          capabilityIdentity: "cap-1",
          operations: {
            async_answer_idle: {
              implemented: true,
              allowed: false,
              requiresAutoAdapt: true,
              evidence: "none",
              support: "supported",
              supportInherited: true,
              reasonCode: "operation_no_evidence",
            },
          },
        },
      })
    );
    await waitFor(() => expect(screen.getByTestId("codex-ops-reconnecting")).toBeTruthy());
    expect(screen.getByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();

    // 证据装回：标记清除 → 提示消失。
    emit(
      es,
      "state",
      projection({
        revision: 6,
        stale: false,
        effectiveOperations: {
          policyRevision: 22,
          capabilityIdentity: "cap-1",
          operations: {
            async_answer_idle: {
              implemented: true,
              allowed: true,
              requiresAutoAdapt: true,
              evidence: "contract_matched",
              support: "supported",
              reasonCode: null,
            },
          },
        },
      })
    );
    await waitFor(() => expect(screen.queryByTestId("codex-ops-reconnecting")).toBeNull());
  });

  it("R07-3：identity 变化（A→B）不沿用旧目标展示", async () => {
    installFetch();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(
      es,
      "snapshot",
      projection({
        revision: 5,
        stale: false,
        effectiveOperations: displayOps(true, "supported"),
      })
    );
    expect(await screen.findByTestId("codex-ops-chip-async_answer_idle")).toBeTruthy();
    // A→B：identity 变 + 识别中 → 不继承旧目标的已支持。
    emit(
      es,
      "state",
      projection({
        revision: 6,
        stale: true,
        effectiveOperations: {
          policyRevision: 13,
          capabilityIdentity: "cap-2",
          operations: {
            async_answer_idle: {
              implemented: true,
              allowed: false,
              requiresAutoAdapt: true,
              evidence: "none",
              support: "identifying",
              reasonCode: "operation_no_evidence",
            },
          },
        },
      })
    );
    // 不继承旧目标：芯片消失，识别中状态只在详情展示，且不谎报
    // 「连接恢复中」（身份变了，没有可沿用的展示）。
    await waitFor(() =>
      expect(screen.queryByTestId("codex-ops-chip-async_answer_idle")).toBeNull()
    );
    expect(screen.queryByTestId("codex-ops-chip-async_answer_idle")).toBeNull();
    expect(screen.queryByTestId("codex-ops-reconnecting")).toBeNull();
    // 详情也如实显示"识别中"（不是旧目标的已支持）。
    fireEvent.click(screen.getByTestId("codex-ops-details"));
    expect(await screen.findByTestId("codex-adapt-op-async_answer_idle")).toHaveAttribute(
      "data-support",
      "identifying"
    );
  });
});

describe("PR202 手动收纳与恢复", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
    installFetch();
  });
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    window.sessionStorage.clear();
  });

  it("pr202_archive_restore_preserves_draft", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    const question = {
      questionKey: "q-pr202",
      contextToken: "ctx-pr202",
      sourceTurnId: "turn-pr202",
      sourceItemId: "item-pr202",
      questionIndex: 0,
      title: "选一个",
      options: ["甲"],
      state: "pending",
      actionable: true,
      disabledReasonCode: null,
    };
    emit(es, "snapshot", projection({ asyncQuestions: [question] }));
    const dock = await screen.findByTestId("codex-dock-cards");
    fireEvent.click(within(dock).getByTestId("codex-async-free-toggle"));
    fireEvent.change(within(dock).getByTestId("codex-async-free"), {
      target: { value: "收纳前的草稿" },
    });
    fireEvent.click(within(dock).getByTestId("codex-async-archive"));
    fireEvent.click(await screen.findByTestId("codex-archived-groups"));
    if (!within(dock).queryByTestId("codex-async-free")) {
      fireEvent.click(within(dock).getByTestId("codex-async-free-toggle"));
    }
    expect((within(dock).getByTestId("codex-async-free") as HTMLInputElement).value).toBe(
      "收纳前的草稿"
    );
  });
  it("pr202_archived_answered_group_retires", async () => {
    window.sessionStorage.setItem("codex:group:sess-codex:turn-pr202:item-pr202", "act-old");
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    const question = {
      questionKey: "q-pr202",
      contextToken: "ctx-pr202",
      sourceTurnId: "turn-pr202",
      sourceItemId: "item-pr202",
      questionIndex: 0,
      title: "选一个",
      options: ["甲"],
      state: "pending",
      actionable: true,
      disabledReasonCode: null,
    };
    emit(es, "snapshot", projection({ asyncQuestions: [question] }));
    fireEvent.click(await screen.findByTestId("codex-async-archive"));
    expect(await screen.findByTestId("codex-archived-groups")).toBeTruthy();
    expect(window.sessionStorage.getItem("codex:group:sess-codex:turn-pr202:item-pr202")).toBe(
      "act-old"
    );
    fireEvent.click(screen.getByTestId("codex-archived-groups"));
    expect(window.sessionStorage.getItem("codex:group:sess-codex:turn-pr202:item-pr202")).toBe(
      "act-old"
    );
    fireEvent.click(screen.getByTestId("codex-async-archive"));
    emit(
      es,
      "snapshot",
      projection({
        revision: 6,
        asyncQuestions: [{ ...question, state: "answered", actionable: false }],
      })
    );
    await waitFor(() => expect(screen.queryByTestId("codex-archived-groups")).toBeNull());
    expect(
      window.sessionStorage.getItem("codex:group:sess-codex:turn-pr202:item-pr202")
    ).toBeNull();
  });
  it("pr202_choice_archive_is_display_only_and_new_group_visible", async () => {
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    const question = {
      questionKey: "q-old",
      contextToken: "ctx-old",
      sourceTurnId: "turn-old",
      sourceItemId: "item-old",
      questionIndex: 0,
      title: "旧题",
      options: ["甲"],
      state: "pending",
      actionable: true,
      disabledReasonCode: null,
    };
    emit(es, "snapshot", projection({ asyncQuestions: [question] }));
    fireEvent.click(await screen.findByRole("button", { name: "甲" }));
    const writes = () =>
      fetchMock!.mock.calls.filter(([, init]) => {
        const method = (init as RequestInit | undefined)?.method?.toUpperCase();
        return method && method !== "GET";
      }).length;
    const before = writes();
    fireEvent.click(screen.getByTestId("codex-async-archive"));
    const archived = await screen.findByTestId("codex-archived-groups");
    expect(screen.queryByRole("button", { name: "甲" })).toBeNull();
    fireEvent.click(archived);
    expect(screen.getByRole("button", { name: "甲" }).getAttribute("aria-pressed")).toBe("true");
    expect(writes()).toBe(before);
    fireEvent.click(screen.getByTestId("codex-async-archive"));
    emit(
      es,
      "snapshot",
      projection({
        revision: 6,
        asyncQuestions: [
          question,
          {
            ...question,
            questionKey: "q-new",
            contextToken: "ctx-new",
            sourceTurnId: "turn-new",
            sourceItemId: "item-new",
            title: "新题",
            options: ["乙"],
          },
        ],
      })
    );
    expect(await screen.findByRole("button", { name: "乙" })).toBeTruthy();
    expect(writes()).toBe(before);
  });
  it("pr202_group_does_not_leak_between_sessions", async () => {
    const { rerender } = render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    const question = {
      questionKey: "q-same",
      contextToken: "ctx-same",
      sourceTurnId: "turn-same",
      sourceItemId: "item-same",
      questionIndex: 0,
      title: "题目",
      options: ["甲"],
      state: "pending",
      actionable: true,
      disabledReasonCode: null,
    };
    emit(es, "snapshot", projection({ asyncQuestions: [question] }));
    fireEvent.click(await screen.findByRole("button", { name: "甲" }));
    fireEvent.click(screen.getByTestId("codex-async-archive"));
    expect(await screen.findByTestId("codex-archived-groups")).toBeTruthy();
    rerender(<SessionDetail session={makeSession({ id: "sess-other" })} onBack={() => {}} />);
    const next = await waitFor(() => {
      const latest = MockEventSource.latest();
      expect(latest).not.toBe(es);
      return latest;
    });
    emit(next, "snapshot", projection({ asyncQuestions: [question] }));
    const choice = await screen.findByRole("button", { name: "甲" });
    expect(choice.getAttribute("aria-pressed")).toBe("false");
    expect(screen.queryByTestId("codex-archived-groups")).toBeNull();
  });
});

// ============================================================
// A5.3（F9）：真实详情页切换 Codex 与通用消息源。
// ============================================================
describe("SessionDetail × Codex IPC：A5.3 Codex/通用消息源切换", () => {
  const codexQuestions = [
    {
      questionKey: '["request_user_input_async","call-1",0]',
      contextToken: "tok-codex",
      title: "问题1",
      options: ["甲", "乙"],
      actionable: true,
      disabledReasonCode: null,
    },
  ];

  function cacheGenericHistory() {
    messagesResponse = {
      messages: Array.from({ length: 220 }, (_, i) => ({
        seq: i,
        kind: i % 10 === 5 ? "thinking" : "user",
        content: `通用消息 ${i}`,
      })),
      truncated: true,
    };
  }

  it.each([
    { layout: "普通", split: false },
    { layout: "分屏", split: true },
  ])("A5.3-a：$layout 布局通用消息控件随可见消息源切换", { timeout: 15_000 }, async ({ split }) => {
    installFetch();
    cacheGenericHistory();
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    if (split) {
      fireEvent.click(screen.getByTestId("file-panel-button"));
      fireEvent.click(screen.getByTestId("preview-toggle-split"));
    }
    const layout = split ? within(screen.getByTestId("split-container")) : screen;
    const processText = "通用消息 215";
    const processMessage = () => within(layout.getByTestId("msg-215"));
    const es = await waitFor(() => MockEventSource.latest());

    expect(await layout.findByTestId("load-more")).toBeVisible();
    expect(layout.getByTestId("summary-banner")).toBeVisible();
    const toggle = await screen.findByTestId("process-collapse-toggle");
    expect(toggle).toBeVisible();
    expect(processMessage().queryByText(processText)).toBeNull();
    fireEvent.click(toggle);
    expect(processMessage().getByText(processText)).toBeVisible();
    fireEvent.click(toggle);
    expect(processMessage().queryByText(processText)).toBeNull();

    emit(es, "snapshot", projection({ asyncQuestions: codexQuestions }));
    await waitFor(() => expect(layout.queryByTestId("load-more")).toBeNull());
    expect(layout.getByTestId("codex-projection")).toBeVisible();
    expect(layout.queryByTestId("summary-banner")).toBeNull();
    expect(screen.queryByTestId("process-collapse-toggle")).toBeNull();
    expect(layout.getByTestId("bookmark-add")).toBeVisible();

    emit(es, "snapshot", projection({ availability: "compat_only" }));
    expect(await layout.findByTestId("load-more")).toBeVisible();
    expect(layout.getByTestId("summary-banner")).toBeVisible();
    const restoredToggle = screen.getByTestId("process-collapse-toggle");
    expect(restoredToggle).toBeVisible();
    fireEvent.click(restoredToggle);
    expect(processMessage().getByText(processText)).toBeVisible();
  });

  function projectedMessage(id: string, text: string) {
    return { id, text, role: "assistant", kind: "message", ts: null, turnId: "turn-1" };
  }

  it.each(["codex", "zcode"] as const)(
    "A5.3：App 投影切到 %s 通用会话后，过程开关展开当前会话正文",
    async (agentType) => {
      installFetch();
      const oldText = "仅存在于旧 App 投影中的正文";
      const processText = "仅存在于新会话中的过程正文";
      messagesResponse = {
        messages: [{ seq: 1, kind: "thinking", content: processText }],
        truncated: false,
      };
      const { rerender } = render(<SessionDetail session={makeSession()} onBack={() => {}} />);
      await screen.findByTestId("process-collapse-toggle");
      const es = await waitFor(() => MockEventSource.latest());
      emit(es, "snapshot", projection({ messages: [projectedMessage("old", oldText)] }));
      expect(await screen.findByText(oldText)).toBeVisible();

      rerender(
        <SessionDetail session={makeSession({ agentType, form: "cli" })} onBack={() => {}} />
      );
      expect(screen.queryByText(oldText)).toBeNull();
      expect(screen.queryByTestId("codex-projection")).toBeNull();
      const toggle = await screen.findByTestId("process-collapse-toggle");
      expect(toggle).toBeVisible();
      expect(screen.queryByText(processText)).toBeNull();
      fireEvent.click(toggle);
      expect(screen.getByText(processText)).toBeVisible();
    }
  );

  it("A5.3：同 ID App → CLI 保留未发送正文，切换工具或 ID 后输入框为空", async () => {
    installFetch();
    const session = makeSession();
    const { rerender } = render(<SessionDetail session={session} onBack={() => {}} />);
    const draft = "这段正文还没有发送";
    fireEvent.change(await screen.findByTestId("composer-input"), { target: { value: draft } });
    expect(screen.getByTestId("composer-input")).toHaveValue(draft);

    const cli = { ...session, form: "cli" } as const;
    rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toHaveValue(draft);

    rerender(<SessionDetail session={{ ...cli, agentType: "claude" }} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toHaveValue("");
    rerender(<SessionDetail session={{ ...cli, id: "other-draft-session" }} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toHaveValue("");
    expect(sendCalls).toEqual([]);
  });

  it("A5.3：同 ID App → CLI 保留待回填的队列编辑草稿", async () => {
    const fetcher = installFetch();
    queueResponse = {
      actions: [{ actionId: "edit-a", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    let releaseEdit!: (response: Response) => void;
    queueEditResponse = new Promise<Response>((resolve) => {
      releaseEdit = resolve;
    });
    const session = makeSession();
    const { rerender } = render(<SessionDetail session={session} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection());
    fireEvent.change(await screen.findByTestId("composer-input"), {
      target: { value: "输入框原有正文" },
    });
    fireEvent.click(await screen.findByTestId("codex-queue-edit-edit-a"));
    fireEvent.click(await screen.findByTestId("codex-queue-edit-confirm-yes-edit-a"));
    await waitFor(() =>
      expect(
        fetcher.mock.calls.filter(([url]) => String(url).includes("/codex/queue/edit"))
      ).toHaveLength(1)
    );
    expect(screen.queryByTestId("composer-edit-choice")).toBeNull();

    const cli = { ...session, form: "cli" } as const;
    rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(screen.queryByTestId("codex-queue-toggle")).toBeNull();
    await act(async () => {
      releaseEdit(json({ actionId: "edit-a", text: "刚从队列取出的正文" }));
    });
    expect(await screen.findByTestId("composer-edit-choice")).toBeVisible();
    rerender(<SessionDetail session={{ ...cli, id: "other-draft-session" }} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toHaveValue("");
    expect(screen.queryByTestId("composer-edit-choice")).toBeNull();

    rerender(<SessionDetail session={cli} onBack={() => {}} />);
    const choice = await screen.findByTestId("composer-edit-choice");
    fireEvent.click(within(choice).getAllByRole("button")[0]);
    expect(screen.getByTestId("composer-input")).toHaveValue("刚从队列取出的正文");
    expect(screen.queryByTestId("composer-edit-choice")).toBeNull();
    rerender(<SessionDetail session={session} onBack={() => {}} />);
    const next = MockEventSource.latest();
    expect(next).not.toBe(es);
    emit(next, "snapshot", projection());
    rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toHaveValue("刚从队列取出的正文");
    expect(screen.queryByTestId("composer-edit-choice")).toBeNull();
    expect(
      fetcher.mock.calls.filter(([url]) => String(url).includes("/codex/queue/edit"))
    ).toHaveLength(1);
    expect(sendCalls).toEqual([]);
  });

  it("A5.3：同线程换形态时，在途发送仍由同一个 Composer 接收回执", async () => {
    installFetch();
    let releaseSend!: (response: Response) => void;
    nextSend = new Promise<Response>((resolve) => {
      releaseSend = resolve;
    });
    const session = makeSession();
    const { rerender } = render(<SessionDetail session={session} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正在发送的正文" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls).toHaveLength(1));

    rerender(<SessionDetail session={{ ...session, form: "cli" }} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toBe(input);
    await act(async () => {
      releaseSend(json({ status: "codex_queued", actionId: lastSendActionId, position: 1 }));
    });
    expect(screen.getByTestId("composer-input")).toHaveValue("");
    expect(sendCalls).toHaveLength(1);
  });

  it.each([
    {
      response: { status: "codex_queued", actionId: "in-flight", position: 1 },
      receipt: "codex-queued",
    },
    { response: { status: "submitted" }, receipt: "submitted" },
    { response: { status: "delivered" }, receipt: "delivered" },
  ])("A5.3：在途切形态后，$response.status 回执保留下一稿", async ({ response, receipt }) => {
    installFetch();
    let releaseSend!: (response: Response) => void;
    nextSend = new Promise<Response>((resolve) => {
      releaseSend = resolve;
    });
    const session = makeSession();
    const { rerender } = render(<SessionDetail session={session} onBack={() => {}} />);
    fireEvent.change(await screen.findByTestId("composer-input"), {
      target: { value: "正在发送的正文" },
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls).toHaveLength(1));

    rerender(<SessionDetail session={{ ...session, form: "cli" }} onBack={() => {}} />);
    const nextDraft = "等待回执时输入的下一稿";
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: nextDraft } });
    expect(screen.getByTestId("composer-input")).toHaveValue(nextDraft);
    await act(async () => {
      releaseSend(
        json(
          response.status === "codex_queued"
            ? { ...response, actionId: lastSendActionId }
            : response
        )
      );
    });
    if (response.status === "submitted") {
      // 未确认提交按草稿版本归属，用户已经输入下一稿，不展示旧稿的横幅。
      expect(screen.queryByTestId("send-receipt-submitted")).toBeNull();
      expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
    } else expect(await screen.findByTestId(`send-receipt-${receipt}`)).toBeVisible();
    expect(screen.getByTestId("composer-input")).toHaveValue(nextDraft);
    expect(sendCalls).toHaveLength(1);
  });

  it.each([
    { transition: "分屏", edit: true },
    { transition: "会话往返", edit: true },
    { transition: "分屏", edit: false },
    { transition: "会话往返", edit: false },
  ])("A5.3：$transition 重挂后按草稿归属处理旧回执（编辑=$edit）", async ({ transition, edit }) => {
    installFetch();
    let releaseSend!: (response: Response) => void;
    nextSend = new Promise<Response>((resolve) => {
      releaseSend = resolve;
    });
    const session = makeSession();
    const { rerender } = render(<SessionDetail session={session} onBack={() => {}} />);
    const original = await screen.findByTestId("composer-input");
    fireEvent.change(original, { target: { value: "已提交的正文 A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls).toHaveLength(1));

    if (transition === "分屏") {
      fireEvent.click(screen.getByTestId("file-panel-button"));
      fireEvent.click(await screen.findByTestId("preview-toggle-split"));
    } else {
      rerender(<SessionDetail session={makeSession({ id: "other-session" })} onBack={() => {}} />);
      expect(await screen.findByTestId("composer-input")).toHaveValue("");
      rerender(<SessionDetail session={session} onBack={() => {}} />);
    }
    const current = await screen.findByTestId("composer-input");
    expect(current).not.toBe(original);
    expect(original).not.toBeInTheDocument();
    expect(current).toHaveValue("已提交的正文 A");
    if (edit) fireEvent.change(current, { target: { value: "新实例输入的正文 B" } });

    const acknowledgement = json({ status: "delivered" });
    const readAcknowledgement = vi.spyOn(acknowledgement, "json");
    await act(async () => {
      releaseSend(acknowledgement);
    });
    expect(readAcknowledgement).toHaveBeenCalledTimes(1);
    expect(current).toHaveValue(edit ? "新实例输入的正文 B" : "");
    expect(sendCalls).toHaveLength(1);
  });

  // 独立复审 Major：本地哈希修补按「同文」清理会误清新版本。A5.3 原断言（编辑 B
  // 不清、未编辑清）保持不变；本用例只补「编辑 A→B→A 回到同文」和「新稿恰与旧文
  // 同字但属于新版本」两条精确反例——旧回执只清它提交的那一版，同字新版本不得被清。
  it.each([
    { name: "编辑 A→B→A 回到同文", edits: ["新实例输入的正文 B", "已提交的正文 A"] },
    { name: "清空再重输同文", edits: ["", "已提交的正文 A"] },
  ])("A5.3：重挂后$name——同字新版本不被旧回执清理", async ({ edits }) => {
    installFetch();
    let releaseSend!: (response: Response) => void;
    nextSend = new Promise<Response>((resolve) => {
      releaseSend = resolve;
    });
    const session = makeSession();
    render(<SessionDetail session={session} onBack={() => {}} />);
    const original = await screen.findByTestId("composer-input");
    fireEvent.change(original, { target: { value: "已提交的正文 A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls).toHaveLength(1));

    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("preview-toggle-split"));
    const current = await screen.findByTestId("composer-input");
    expect(current).not.toBe(original);
    expect(current).toHaveValue("已提交的正文 A");
    for (const value of edits) {
      fireEvent.change(current, { target: { value } });
    }
    // 前置：确实回到了与提交文同字（否则本用例什么也没验证）。
    expect(current).toHaveValue("已提交的正文 A");

    await act(async () => {
      releaseSend(json({ status: "delivered" }));
    });
    // 旧回执只清它提交的那一版；同字新版本必须保留。
    expect(current).toHaveValue("已提交的正文 A");
    expect(sendCalls).toHaveLength(1);
  });

  // 复审留出：计时器被重挂注销后，冻结的绝对截止仍是权威。POST 已发、30 秒内
  // 重挂（原计时器随之注销）、原稿未改；跨过绝对截止后旧 delivered 迟到回包
  // 不许清稿，且不得触发第二次 POST（无重投语义）。
  it("A5.3：重挂注销原 30s 计时器后，跨绝对截止的旧 delivered 不清稿且零第二次 POST", async () => {
    // 持久发送槽通过 IndexedDB 在真实事件循环中认领。只推进单调时钟，
    // 避免 fake timers 一并冻结存储事务。
    const clock = vi.spyOn(performance, "now");
    try {
      installFetch();
      let releaseSend!: (response: Response) => void;
      nextSend = new Promise<Response>((resolve) => {
        releaseSend = resolve;
      });
      const session = makeSession();
      render(<SessionDetail session={session} onBack={() => {}} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: "已提交的正文 A" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(sendCalls).toHaveLength(1));
      fireEvent.click(screen.getByTestId("file-panel-button"));
      fireEvent.click(await screen.findByTestId("preview-toggle-split"));
      const current = await screen.findByTestId("composer-input");
      expect(current).not.toBe(input);
      expect(current).toHaveValue("已提交的正文 A");
      clock.mockReturnValue(performance.now() + 30_001);
      // 已经跨过截止的旧实例不能靠无 actionId 的通用回执核销 Codex 动作。
      await act(async () => {
        releaseSend(json({ status: "delivered" }));
      });
      expect(current).toHaveValue("已提交的正文 A");
      expect(sendCalls).toHaveLength(1);
    } finally {
      clock.mockRestore();
    }
  });

  function DetailWithCommitProbe({
    session,
    onCommit,
  }: {
    session: Session;
    onCommit: (sessionId: string) => void;
  }) {
    useLayoutEffect(() => {
      onCommit(session.id);
    }, [session.id, session.form, onCommit]);
    return <SessionDetail session={session} onBack={() => {}} />;
  }

  it("A5.3：同线程回到 App 时，首个提交不复用上次订阅的投影", async () => {
    installFetch();
    const oldText = "上次订阅的正文";
    const newText = "新订阅的正文";
    const session = makeSession();
    const firstCommit = vi.fn(() => screen.queryByText(oldText));
    const { rerender } = render(<DetailWithCommitProbe session={session} onCommit={firstCommit} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ messages: [projectedMessage("old", oldText)] }));
    expect(await screen.findByText(oldText)).toBeVisible();

    rerender(
      <DetailWithCommitProbe session={{ ...session, form: "cli" }} onCommit={firstCommit} />
    );
    expect(screen.queryByTestId("codex-queue-panel")).toBeNull();
    rerender(<DetailWithCommitProbe session={session} onCommit={firstCommit} />);
    expect(firstCommit).toHaveLastReturnedWith(null);
    const next = MockEventSource.latest();
    expect(next).not.toBe(es);
    emit(next, "snapshot", projection({ messages: [projectedMessage("new", newText)] }));
    expect(await screen.findByText(newText)).toBeVisible();
  });

  it("A5.3：原地切换 App 会话时，首个提交不显示上个会话的投影", async () => {
    installFetch();
    const oldText = "App A 的投影正文";
    const nextText = "App B 的投影正文";
    const firstCommit = vi.fn((sessionId: string) => ({
      sessionId,
      oldText: screen.queryByText(oldText),
    }));
    const { rerender } = render(
      <DetailWithCommitProbe session={makeSession()} onCommit={firstCommit} />
    );
    const esA = await waitFor(() => MockEventSource.latest());
    emit(esA, "snapshot", projection({ messages: [projectedMessage("app-a", oldText)] }));
    expect(await screen.findByText(oldText)).toBeVisible();

    rerender(
      <DetailWithCommitProbe session={makeSession({ id: "sess-app-b" })} onCommit={firstCommit} />
    );
    expect(firstCommit).toHaveLastReturnedWith({ sessionId: "sess-app-b", oldText: null });
    const esB = MockEventSource.latest();
    expect(esB).not.toBe(esA);
    emit(
      esB,
      "snapshot",
      projection({ threadId: "thread-2", messages: [projectedMessage("app-b", nextText)] })
    );
    expect(await screen.findByText(nextText)).toBeVisible();
    expect(screen.queryByText(oldText)).toBeNull();
  });

  it("A5.3：新会话首帧不沿用旧通用历史、滚动位置或文件清单", async () => {
    const fetcher = installFetch();
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("aspect-ratio"),
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    const oldText = "App A 的通用正文";
    const oldFile = "only-a.md";
    const nextText = "App B 的通用正文";
    const nextFile = "only-b.md";
    const filesPage = (name: string, truncated: boolean) => ({
      files: [{ path: `/tmp/proj/${name}`, lastSeq: 1, lastTs: null, hits: 1, modified: true }],
      truncated,
    });
    messagesResponse = {
      messages: [
        { seq: 1, kind: "user", content: oldText },
        { seq: 2, kind: "thinking", content: "App A 的过程" },
      ],
      truncated: true,
    };
    filesResponse = filesPage(oldFile, true);
    const requestLimits = (endpoint: string, sessionId: string) =>
      fetcher.mock.calls.flatMap(([url]) => {
        const request = new URL(String(url), "http://localhost");
        return request.pathname.endsWith(endpoint + "/guarded") &&
          request.searchParams.get("session_id") === sessionId
          ? [request.searchParams.get("limit")]
          : [];
      });
    const firstCommit = vi.fn((sessionId: string) => ({
      sessionId,
      oldText: screen.queryByText(oldText),
      oldFile: screen.queryByText(oldFile),
      loadMore: screen.queryByTestId("load-more"),
      summary: screen.queryByTestId("summary-banner"),
      processToggle: screen.queryByTestId("process-collapse-toggle"),
      filesTruncated: screen.queryByTestId("panel-truncated-hint"),
      scrollTop: screen.getByTestId("message-area").scrollTop,
    }));
    const sessionA = makeSession();
    const sessionB = makeSession({ id: "sess-app-b" });
    const { rerender } = render(
      <DetailWithCommitProbe session={sessionA} onCommit={firstCommit} />
    );
    expect(await screen.findByText(oldText)).toBeVisible();
    expect(await screen.findByText(oldFile)).toBeVisible();
    expect(screen.getByTestId("process-collapse-toggle")).toBeVisible();
    expect(screen.getByTestId("panel-truncated-hint")).toBeVisible();
    fireEvent.click(screen.getByTestId("load-more"));
    expect(requestLimits("/session-messages", sessionA.id)).toEqual(["200", "400"]);
    const area = screen.getByTestId("message-area");
    area.scrollTop = 150;
    act(() => updateRemotePreferences({ textSize: "large" }));
    const esA = MockEventSource.latest();
    rerender(
      <DetailWithCommitProbe session={{ ...sessionA, status: "finished" }} onCommit={firstCommit} />
    );
    expect(screen.getByTestId("message-area")).toBe(area);
    expect(MockEventSource.latest()).toBe(esA);
    expect(requestLimits("/session-messages", sessionA.id)).toEqual(["200", "400"]);
    let releaseResponses!: () => void;
    const responseGate = new Promise<void>((resolve) => {
      releaseResponses = resolve;
    });
    messagesResponse = responseGate.then(() =>
      json({ messages: [{ seq: 1, kind: "user", content: nextText }] })
    );
    filesResponse = responseGate.then(() => json(filesPage(nextFile, false)));
    rerender(<DetailWithCommitProbe session={sessionB} onCommit={firstCommit} />);
    expect(firstCommit).toHaveLastReturnedWith({
      sessionId: sessionB.id,
      oldText: null,
      oldFile: null,
      loadMore: null,
      summary: null,
      processToggle: null,
      filesTruncated: null,
      scrollTop: 0,
    });
    expect(requestLimits("/session-messages", sessionB.id)).toEqual(["200"]);
    expect(requestLimits("/session-files", sessionB.id)).toEqual(["200"]);
    expect(screen.getByTestId("message-area")).toHaveAttribute("data-font-scale", "1.25");
    act(() => updateRemotePreferences({ textSize: "standard" }));
    expect(screen.queryByText(oldText)).toBeNull();
    expect(screen.queryByText(oldFile)).toBeNull();
    await act(async () => {
      releaseResponses();
    });
    expect(screen.getByText(nextText)).toBeVisible();
    expect(screen.getByText(nextFile)).toBeVisible();
  });

  it("过期镜像回退到独立已落盘页，重复刷新不拼接旧投影", async () => {
    installFetch();
    const disk = "A 的已落盘新回复";
    messagesResponse = {
      messages: [{ seq: 1, kind: "assistant", content: disk }],
      truncated: true,
      codexSavedSource: "thread_history",
    };
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    await screen.findByText(disk);
    const es = await waitFor(() => MockEventSource.latest());
    const old = "A 的旧 IPC 消息";
    emit(es, "snapshot", projection({ messages: [projectedMessage("old", old)] }));
    expect(await screen.findByText(old)).toBeVisible();
    expect(screen.queryByText(disk)).toBeNull();
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "ipc");
    emit(
      es,
      "snapshot",
      projection({ revision: 6, stale: true, messages: [projectedMessage("old", old)] })
    );
    expect(await screen.findByText(old)).toBeVisible();
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "snapshot");
    fireEvent.click(await screen.findByTestId("codex-history-source-choice"));
    expect(await screen.findByText(disk)).toBeVisible();
    expect(screen.queryByText(old)).toBeNull();
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "sqlite");
    expect(screen.getByTestId("load-more")).toBeVisible();
    fireEvent.click(screen.getByTestId("detail-refresh"));
    await waitFor(() => expect(screen.getAllByText(disk)).toHaveLength(1));
    expect(sendCalls).toHaveLength(0);
  });

  it("A5.3-b：Codex 投影激活期间零通用历史请求（加载更早不触发 session-messages）", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "a1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    cacheGenericHistory();
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    // 通用相：尚未收到 Codex 快照 → 通用源激活（横幅阳性前置）。
    expect(await screen.findByTestId("load-more")).toBeTruthy();
    expect(await screen.findByTestId("summary-banner")).toBeTruthy();
    const messageCallsBefore = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/session-messages")
    ).length;
    // Codex 投影激活：加载更早隐藏 → 零通用历史请求。
    emit(es, "snapshot", projection({ asyncQuestions: codexQuestions }));
    // Codex 投影激活的源切换直接信号：load-more 消失（F9 隐藏面）。
    await waitFor(() => expect(screen.queryByTestId("load-more")).toBeNull());
    const messageCallsAfter = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/session-messages")
    ).length;
    expect(messageCallsAfter).toBe(messageCallsBefore);
  });

  it("ax_route_keeps_text_send_available_when_ipc_projection_is_stale", async () => {
    installFetch();
    sendInfoResponse = {
      injectable: true,
      channels: ["desktop_ax"],
      visibility: "realtime",
      route: "desktop_ax",
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 9, stale: true }));

    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "AX stale text" } });
    expect(await screen.findByTestId("codex-ax-send-note")).toBeVisible();
    expect(input.disabled).toBe(false);
    expect(input.value).toBe("AX stale text");
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false);
    expect(screen.queryByTestId("send-disabled-reason")).toBeNull();
    expect(screen.queryByTestId("composer-local-draft-note")).toBeNull();
    expect(screen.queryByTestId("codex-stale-note")).toBeNull();
    expect(sendCalls).toHaveLength(0);
  });

  it("ax_route_keeps_text_send_available_before_ipc_projection_connects", async () => {
    installFetch();
    sendInfoResponse = {
      injectable: true,
      channels: ["desktop_ax"],
      visibility: "realtime",
      route: "desktop_ax",
    };
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);

    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "AX before IPC" } });
    expect(await screen.findByTestId("codex-ax-send-note")).toBeVisible();
    expect(input.disabled).toBe(false);
    expect(input.value).toBe("AX before IPC");
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false);
    expect(screen.queryByTestId("send-disabled-reason")).toBeNull();
    expect(screen.queryByTestId("composer-local-draft-note")).toBeNull();
    expect(screen.queryByTestId("codex-stale-note")).toBeNull();
    expect(sendCalls).toHaveLength(0);
  });

  it("Task2：同 revision 变 stale 触发 send-info 刷新并立即禁发，零 session-send POST", async () => {
    installFetch();
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 9, stale: false }));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "同 revision 断联" } });
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false);

    const sendInfoBefore = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/session-send-info")
    ).length;
    emit(es, "state", projection({ revision: 9, stale: true }));

    await waitFor(() => {
      const sendInfoAfter = fetchMock.mock.calls.filter(([u]) =>
        String(u).includes("/session-send-info")
      ).length;
      expect(sendInfoAfter).toBeGreaterThan(sendInfoBefore);
    });
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(sendCalls).toHaveLength(0);
  });

  it("Task2：stale + compat_only 首帧禁发、禁恢复/插队/强行继续，仅保留本地撤回与转草稿", async () => {
    installFetch();
    queueResponse = {
      actions: [{ actionId: "q-compat-1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: "compat_outstanding",
      blockedActionIds: ["q-compat-1"],
      queuePaused: true,
    };
    render(<SessionDetail session={makeSession({ status: "idle" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: null, stale: true, availability: "compat_only" }));

    expect(await screen.findByTestId("codex-queue-row-q-compat-1")).toBeTruthy();
    expect(screen.queryByTestId("codex-queue-force-continue")).toBeNull();
    expect(screen.queryByTestId("codex-queue-resume")).toBeNull();
    expect(screen.queryByTestId("codex-queue-prioritize-q-compat-1")).toBeNull();
    expect(screen.getByTestId("codex-queue-retract-q-compat-1")).toBeTruthy();
    expect(screen.getByTestId("codex-queue-edit-q-compat-1")).toBeTruthy();

    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "断联草稿" } });
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(sendCalls).toHaveLength(0);
  });

  it("Task3：A 发起取稿→回看板→重进 A 写新稿→旧请求迟到成功，新稿与取回原文均保留且零自动发送", async () => {
    installFetch();
    let resolveEdit!: (res: Response) => void;
    queueResponse = {
      actions: [{ actionId: "edit-a1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    const baseFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/m/api/v1/codex/queue/edit") {
        return new Promise<Response>((resolve) => {
          resolveEdit = resolve;
        });
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    const draftsState = {
      composer: {} as Record<string, { text: string; revision: number }>,
      edit: {} as Record<
        string,
        Array<{ sessionId: string; actionId: string; text: string; sessionKey?: string }>
      >,
    };
    const Harness = ({ session }: { session: ReturnType<typeof makeSession> | null }) => {
      const [composerDrafts, setComposerDrafts] = useState(draftsState.composer);
      const [editDrafts, setEditDrafts] = useState(draftsState.edit);
      if (!session) return <div data-testid="board-view" />;
      return (
        <SessionDetail
          session={session}
          onBack={() => {}}
          composerDrafts={composerDrafts}
          onComposerDraftsChange={setComposerDrafts}
          editDrafts={editDrafts}
          onEditDraftsChange={setEditDrafts}
        />
      );
    };

    const sessA = makeSession({ id: "sess-a", status: "idle" });
    const { rerender } = render(<Harness session={sessA} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 1, stale: true }));
    fireEvent.click(await screen.findByTestId("codex-queue-edit-edit-a1"));

    // 返回看板（SessionDetail 卸载）
    rerender(<Harness session={null} />);
    expect(screen.getByTestId("board-view")).toBeTruthy();

    // 重进 A 并写新稿
    rerender(<Harness session={sessA} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "新写手机草稿" } });
    expect(input.value).toBe("新写手机草稿");

    // 迟到的取稿响应到达
    await act(async () => {
      resolveEdit(
        new Response(JSON.stringify({ actionId: "edit-a1", text: "旧待发原文" }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        })
      );
    });

    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "新写手机草稿"
    );
    expect(await screen.findByTestId("composer-edit-choice")).toBeTruthy();
    expect(screen.getByTestId("composer-edit-preview").textContent).toContain("旧待发原文");
    expect(sendCalls).toHaveLength(0);

    // 切到同 ID 不同工具（claude）或不同会话 B，零串写
    rerender(
      <Harness session={makeSession({ id: "sess-a", agentType: "claude", form: undefined })} />
    );
    expect(((await screen.findByTestId("composer-input")) as HTMLTextAreaElement).value).toBe("");
    expect(screen.queryByTestId("composer-edit-choice")).toBeNull();
  });

  it("Task4：同 ID App 选 SQLite → 切 CLI 立即走默认读链且丢弃迟到 App 回包，切回 App 不带旧选源", async () => {
    installFetch();
    let resolveAppSqlite!: (res: Response) => void;
    const messageUrls: string[] = [];
    const baseFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/m/api/v1/session-messages")) {
        messageUrls.push(url);
        if (url.includes("codex_saved_source=thread_history")) {
          return new Promise<Response>((resolve) => {
            resolveAppSqlite = resolve;
          });
        }
        return Promise.resolve(
          json({
            messages: [{ seq: 1, role: "assistant", kind: "message", content: "CLI默认历史" }],
            truncated: false,
            codexSavedSource: "rollout",
          })
        );
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    const appSession = makeSession({ id: "same-thread", agentType: "codex", form: "app" });
    const cliSession = makeSession({ id: "same-thread", agentType: "codex", form: undefined });
    const { rerender } = render(<SessionDetail session={appSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 3, stale: true }));

    const sqliteBtn = await screen.findByTestId("codex-sqlite-history-choice");
    fireEvent.click(sqliteBtn);
    await waitFor(() =>
      expect(messageUrls.some((u) => u.includes("codex_saved_source=thread_history"))).toBe(true)
    );

    // 切到同 ID CLI：立即走 CLI 默认读链，不带 codex_saved_source=thread_history
    const countBeforeCli = messageUrls.length;
    rerender(<SessionDetail session={cliSession} onBack={() => {}} />);
    await waitFor(() => expect(messageUrls.length).toBeGreaterThan(countBeforeCli));
    const cliUrls = messageUrls.slice(countBeforeCli);
    expect(cliUrls.every((u) => !u.includes("codex_saved_source=thread_history"))).toBe(true);
    expect(await screen.findByText("CLI默认历史")).toBeTruthy();

    // 迟到的旧 App SQLite 回包到达 → 丢弃，不覆盖 CLI 历史
    await act(async () => {
      resolveAppSqlite(
        json({
          messages: [{ seq: 1, role: "assistant", kind: "message", content: "迟到AppSQLite" }],
          truncated: false,
          codexSavedSource: "thread_history",
        })
      );
    });
    expect(screen.queryByText("迟到AppSQLite")).toBeNull();
    expect(screen.getByText("CLI默认历史")).toBeTruthy();

    // 切回 App：不携带上次 SQLite 选源
    const countBeforeReApp = messageUrls.length;
    rerender(<SessionDetail session={appSession} onBack={() => {}} />);
    await waitFor(() => expect(messageUrls.length).toBeGreaterThan(countBeforeReApp));
    const reAppUrls = messageUrls.slice(countBeforeReApp);
    expect(reAppUrls.every((u) => !u.includes("codex_saved_source=thread_history"))).toBe(true);
  });

  it("Task2：同 ID CLI → App 空首帧立即作废旧 CLI 发送资格并保留草稿", async () => {
    installFetch();
    let resolveAppSendInfo!: (res: Response) => void;
    const baseFetch = globalThis.fetch;
    let sendInfoCount = 0;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/m/api/v1/session-send-info")) {
        sendInfoCount += 1;
        if (sendInfoCount >= 2) {
          return new Promise<Response>((resolve) => {
            resolveAppSendInfo = resolve;
          });
        }
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    const cliSession = makeSession({ id: "same-thread-2", agentType: "codex", form: undefined });
    const appSession = makeSession({ id: "same-thread-2", agentType: "codex", form: "app" });
    const { rerender } = render(<SessionDetail session={cliSession} onBack={() => {}} />);
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "保留的本地草稿" } });
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(false);

    // 切入受限 App（空首帧，App send-info 尚未返回）：旧 CLI injectable 立即失效，草稿不丢
    rerender(<SessionDetail session={appSession} onBack={() => {}} />);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "保留的本地草稿"
    );
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(sendCalls).toHaveLength(0);

    await act(async () => {
      resolveAppSendInfo(
        new Response(JSON.stringify({ injectable: false, reasonCode: "capability_unverified" }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        })
      );
    });
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
    expect(sendCalls).toHaveLength(0);
  });

  it("Task3：用户中途主动清空草稿也算改稿，迟到取稿留作候选不自动填回；消费后重挂收重复回执不覆盖", async () => {
    installFetch();
    let resolveEdit!: (res: Response) => void;
    queueResponse = {
      actions: [{ actionId: "edit-clear-1", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    const baseFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/m/api/v1/codex/queue/edit") {
        return new Promise<Response>((resolve) => {
          resolveEdit = resolve;
        });
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    const consumed = new Map<string, Set<string>>();
    const isEditDraftConsumed = (key: string, actionId: string) =>
      consumed.get(key)?.has(actionId) === true;
    const onEditDraftConsumed = (key: string, actionId: string) => {
      const s = consumed.get(key) ?? new Set<string>();
      s.add(actionId);
      consumed.set(key, s);
    };

    const Harness = ({ session }: { session: ReturnType<typeof makeSession> | null }) => {
      const [composerDrafts, setComposerDrafts] = useState<
        Record<string, { text: string; revision: number }>
      >({});
      const [editDrafts, setEditDrafts] = useState<
        Record<
          string,
          Array<{
            sessionId: string;
            actionId: string;
            text: string;
            sessionKey?: string;
            sourceDraftRevision?: number;
          }>
        >
      >({});
      if (!session) return <div data-testid="board-view" />;
      return (
        <SessionDetail
          session={session}
          onBack={() => {}}
          composerDrafts={composerDrafts}
          onComposerDraftsChange={setComposerDrafts}
          editDrafts={editDrafts}
          onEditDraftsChange={setEditDrafts}
          isEditDraftConsumed={isEditDraftConsumed}
          onEditDraftConsumed={onEditDraftConsumed}
        />
      );
    };

    const sessA = makeSession({ id: "sess-clear", status: "idle" });
    const { rerender } = render(<Harness session={sessA} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 1, stale: true }));

    // 写草稿后点取稿，随后主动清空草稿（revision 已前进）
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "临时文本" } });
    fireEvent.click(await screen.findByTestId("codex-queue-edit-edit-clear-1"));
    fireEvent.click(await screen.findByTestId("codex-queue-edit-confirm-yes-edit-clear-1"));
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "" } });
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");

    await act(async () => {
      resolveEdit(
        new Response(JSON.stringify({ actionId: "edit-clear-1", text: "撤回的原文" }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        })
      );
    });

    // 用户中途清空也算改稿：原文不自动填回，而是留作候选确认
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect(await screen.findByTestId("composer-edit-choice")).toBeTruthy();
    expect(screen.getByTestId("composer-edit-preview").textContent).toContain("撤回的原文");

    // 确认替换并消费后，返回看板再进入（卸载重挂），同 actionId 已被标记消费
    fireEvent.click(screen.getByText("Replace draft"));
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("撤回的原文");
    rerender(<Harness session={null} />);
    rerender(<Harness session={sessA} />);
    expect(
      isEditDraftConsumed(JSON.stringify(["codex", undefined, "sess-clear"]), "edit-clear-1")
    ).toBe(true);
    expect(sendCalls).toHaveLength(0);
  });

  it("Task4：App SQLite 已显示后切同 ID CLI，加载期与默认读取失败期均不显示旧 App 内容", async () => {
    installFetch();
    let resolveCli!: (res: Response) => void;
    let rejectNextCli = false;
    const baseFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.includes("/m/api/v1/session-messages")) {
        if (url.includes("codex_saved_source=thread_history")) {
          return Promise.resolve(
            json({
              messages: [
                { seq: 1, role: "assistant", kind: "message", content: "AppSQLite已落地正文" },
              ],
              truncated: false,
              codexSavedSource: "thread_history",
            })
          );
        }
        if (rejectNextCli) {
          return Promise.resolve(new Response("err", { status: 500 }));
        }
        if (url.includes("same-thread-4")) {
          return new Promise<Response>((resolve) => {
            resolveCli = resolve;
          });
        }
      }
      return baseFetch(input, init);
    }) as typeof fetch;

    const appSession = makeSession({ id: "same-thread-4", agentType: "codex", form: "app" });
    const cliSession = makeSession({ id: "same-thread-4", agentType: "codex", form: undefined });
    const { rerender } = render(<SessionDetail session={appSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 3, stale: true }));

    // 先在 App 切到 SQLite 并看到正文落地
    fireEvent.click(await screen.findByTestId("codex-sqlite-history-choice"));
    expect(await screen.findByText("AppSQLite已落地正文")).toBeTruthy();

    // 切同 ID CLI（先模拟失败）：不等下一个请求，旧 App 内容立即消失，失败期也不显示旧 App 内容
    rejectNextCli = true;
    rerender(<SessionDetail session={cliSession} onBack={() => {}} />);
    expect(screen.queryByText("AppSQLite已落地正文")).toBeNull();
    expect(screen.queryByTestId("codex-history-source")).toBeNull();
    await waitFor(() => expect(screen.getByTestId("detail-retry")).toBeTruthy());
    expect(screen.queryByText("AppSQLite已落地正文")).toBeNull();

    // 点重试进入加载期：同样不显示旧 App 内容，随后正常展示 CLI 默认历史
    rejectNextCli = false;
    fireEvent.click(screen.getByTestId("detail-retry"));
    expect(screen.queryByText("AppSQLite已落地正文")).toBeNull();
    await act(async () => {
      resolveCli(
        json({
          messages: [{ seq: 1, role: "assistant", kind: "message", content: "CLI正常历史" }],
          truncated: false,
          codexSavedSource: "rollout",
        })
      );
    });
    expect(await screen.findByText("CLI正常历史")).toBeTruthy();
  });

  it("Task6：上传 PNG → 预览 → 切分屏 → 关闭，同一条目仍保留且可再次预览（零 Codex 派发）", async () => {
    installFetch();
    sendInfoResponse = {
      injectable: false,
      reasonCode: "capability_unverified",
      attachmentUploadOnly: true,
    };
    const MockUploadXhr = class {
      upload: { onprogress: ((e: ProgressEvent) => void) | null } = { onprogress: null };
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      onabort: (() => void) | null = null;
      status = 200;
      responseText = JSON.stringify({
        attachmentId: "0123456789abcdef0123456789abcdef",
        fileName: "sample.png",
        size: 16,
      });
      open() {}
      setRequestHeader() {}
      abort() {
        this.onabort?.();
      }
      send() {
        queueMicrotask(() => this.onload?.());
      }
    };
    vi.stubGlobal("XMLHttpRequest", MockUploadXhr);
    try {
      render(
        <SessionDetail session={makeSession({ id: "sess-preview-layout" })} onBack={() => {}} />
      );
      const es = await waitFor(() => MockEventSource.latest());
      emit(es, "snapshot", projection({ revision: 2, stale: true }));

      await waitFor(() =>
        expect((screen.getByTestId("attach-add") as HTMLButtonElement).disabled).toBe(false)
      );
      const fileInput = screen.getByTestId("attach-file-input");
      fireEvent.change(fileInput, {
        target: { files: [new File(["pngbytes"], "sample.png", { type: "image/png" })] },
      });

      const previewBtn = await screen.findByRole("button", { name: "sample.png" });
      fireEvent.click(previewBtn);
      expect(await screen.findByTestId("preview-shell")).toBeTruthy();

      // 切分屏（MessageComposer 跨布局分支重挂）→ 关闭预览 → 同一条目仍在且可再次预览
      fireEvent.click(screen.getByTestId("preview-toggle-split"));
      expect(screen.getByRole("button", { name: "sample.png" })).toBeTruthy();
      fireEvent.click(screen.getByTestId("preview-close"));
      expect(screen.queryByTestId("preview-shell")).toBeNull();
      const previewAgain = screen.getByRole("button", { name: "sample.png" });
      fireEvent.click(previewAgain);
      expect(await screen.findByTestId("preview-shell")).toBeTruthy();
      expect(sendCalls).toHaveLength(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("T2 重配期间队列取稿", () => {
  it("P1 取稿响应迟到时不写入同线程的新配对 P2", async () => {
    const fetcher = installFetch();
    queueResponse = {
      actions: [{ actionId: "p1-queue-action", state: "queued", position: 1, receipt: null }],
      blockedReasonCode: null,
    };
    sendInfoResponse = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: "pair-P1",
      hostId: "host-H1",
    };
    let releaseEdit!: (response: Response) => void;
    queueEditResponse = new Promise<Response>((resolve) => {
      releaseEdit = resolve;
    });
    render(<SessionDetail session={makeSession()} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 5 }));
    fireEvent.click(await screen.findByTestId("codex-queue-edit-p1-queue-action"));
    await waitFor(() =>
      expect(fetcher.mock.calls.some(([url]) => String(url).includes("/codex/queue/edit"))).toBe(
        true
      )
    );
    const before = sendInfoCalls();
    sendInfoResponse = {
      injectable: false,
      reasonCode: "capability_unavailable",
      reason: "P2 暂不能发送",
      route: "desktop_ipc",
      pairingScope: "pair-P2",
      hostId: "host-H1",
    };
    emit(es, "state", projection({ revision: 6 }));
    await waitFor(() => expect(sendInfoCalls()).toBeGreaterThan(before));
    await waitFor(() =>
      expect(screen.getByTestId("send-disabled-reason").getAttribute("data-reason-code")).toBe(
        "capability_unavailable"
      )
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "P2 自己的草稿" } });
    await act(async () => {
      releaseEdit(json({ actionId: "p1-queue-action", text: "仅属于 P1 的取稿正文" }));
    });
    expect(input).toHaveValue("P2 自己的草稿");
    expect(screen.queryByText("仅属于 P1 的取稿正文")).toBeNull();
    expect(screen.queryByTestId("composer-edit-preview")).toBeNull();
    expect(sendCalls).toHaveLength(0);
  });

  it("hides subagent-chips for codex sessions even when running subagents exist", async () => {
    const fetcher = installFetch();
    subagentsResponse = {
      subagents: [
        {
          id: "01a286ec",
          name: "01a286ec",
          description: null,
          spawnTs: "2026-12-18T02:00:00Z",
          tokens: { input: 0, cacheRead: 0, cacheCreation: 0, output: 0 },
          status: "running",
          endTs: null,
        },
      ],
    };

    render(<SessionDetail session={makeSession({ status: "processing" })} onBack={() => {}} />);
    await waitFor(() =>
      expect(fetcher.mock.calls.some(([url]) => String(url).includes("/session-subagents"))).toBe(
        true
      )
    );
    await act(async () => {});
    expect(screen.queryByTestId("subagent-chips")).toBeNull();
  });

  it("macOS ordinary_native paused state surfaces Continue button and hides busy note", async () => {
    installFetch();
    platform = "macos";
    await fetchHost();
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      textOnly: false,
      attachmentUploadOnly: false,
      attachmentReferenceMode: "local_path",
      actionId: "act-paused-1",
      actionTicket: "tok-paused-1",
      ticketExpiresInMs: 60000,
      pairingScope: "scope-1",
      hostId: "host-a",
      hostGenerationDigest: "digest-1",
      queueLocalOnly: true,
      reasonCode: "codex_desktop_paused",
      codexWindowsText: {
        presentation: "native_queue_busy_local",
        reasonCode: "codex_desktop_paused",
        environment: "ordinary_native",
      },
      stopEscape: {
        available: false,
        channel: "none",
        requiresAxPermission: false,
        continueAvailable: true,
        continueChannel: "narrow_ui_continue",
        composerState: "paused_continue",
      },
    };

    render(<SessionDetail session={makeSession({ id: "sess-paused-1" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 2, runtimeStatus: "idle", stale: true }));

    expect(await screen.findByTestId("composer-continue")).toBeTruthy();
    expect(screen.getByTestId("composer-paused-continue-note")).toBeTruthy();
    expect(screen.queryByTestId("composer-nq-busy-local-note")).toBeNull();

    // 有草稿时紧凑位仍保留「继续」入口
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "后续消息" } });
    expect(await screen.findByTestId("composer-continue-compact")).toBeTruthy();
    expect(screen.queryByTestId("composer-continue")).toBeNull();
  });

  it("macOS ordinary_native running state renders narrow_ui_stop button when empty", async () => {
    installFetch();
    platform = "macos";
    await fetchHost();
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      textOnly: false,
      attachmentUploadOnly: false,
      attachmentReferenceMode: "local_path",
      actionId: "act-run-1",
      actionTicket: "tok-run-1",
      ticketExpiresInMs: 60000,
      pairingScope: "scope-1",
      hostId: "host-a",
      hostGenerationDigest: "digest-1",
      queueLocalOnly: true,
      reasonCode: "nq_thread_busy",
      codexWindowsText: {
        presentation: "native_queue_busy_local",
        reasonCode: "nq_thread_busy",
        environment: "ordinary_native",
      },
      stopEscape: {
        available: true,
        channel: "narrow_ui_stop",
        requiresAxPermission: false,
        composerState: "running_stop",
      },
    };

    render(<SessionDetail session={makeSession({ id: "sess-run-1" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 2, runtimeStatus: "idle", stale: true }));

    expect(await screen.findByTestId("composer-stop")).toBeTruthy();
    expect(screen.queryByTestId("composer-continue")).toBeNull();
  });

  it("window_mismatch falls back to normal send without stop or continue", async () => {
    installFetch();
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      textOnly: false,
      attachmentUploadOnly: false,
      attachmentReferenceMode: "local_path",
      actionId: "act-mismatch-1",
      actionTicket: "tok-mismatch-1",
      ticketExpiresInMs: 60000,
      pairingScope: "scope-1",
      hostId: "host-a",
      hostGenerationDigest: "digest-1",
      codexWindowsText: {
        presentation: "native_ready",
        reasonCode: null,
        environment: "ordinary_native",
      },
      stopEscape: {
        available: false,
        channel: "none",
        reasonCode: "stop_window_mismatch",
        requiresAxPermission: false,
        composerState: "window_mismatch",
      },
    };

    render(<SessionDetail session={makeSession({ id: "sess-mismatch-1" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 2, runtimeStatus: "idle", stale: true }));

    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeTruthy());
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(screen.queryByTestId("composer-continue")).toBeNull();
    expect(screen.queryByTestId("composer-paused-continue-note")).toBeNull();
  });

  it("ordinary_native nq_action_unresolved keeps attach-add enabled for local_path pre-upload", async () => {
    installFetch();
    sendInfoResponse = {
      injectable: false,
      route: "desktop_native_queue",
      reasonCode: "nq_action_unresolved",
      textOnly: false,
      attachmentUploadOnly: false,
      attachmentReferenceMode: "local_path",
      pairingScope: "scope-1",
      hostId: "host-a",
      codexWindowsText: {
        presentation: "thread_ineligible",
        reasonCode: "nq_action_unresolved",
        environment: "ordinary_native",
      },
    };

    render(<SessionDetail session={makeSession({ id: "sess-unresolved-1" })} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 2, runtimeStatus: "idle", stale: true }));

    const attachBtn = await screen.findByTestId("attach-add");
    expect((attachBtn as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("composer-send") as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("stop239 ordinary Windows user workflow", () => {
  // An independent scenario starts on a different phone. Changing pairing
  // epoch alone deliberately does NOT clear a real tab's unresolved Stop.
  beforeEach(() => {
    window.sessionStorage.clear();
    advancePairingEpoch();
  });
  it.each(["desktop_ipc", "narrow_ui_stop"] as const)(
    "%s opens one confirmation from either input or readonly card; Cancel sends nothing; confirm uses the caller GET, not the SSE or send-info ticket",
    async (channel) => {
      installFetch();
      platform = "windows";
      await fetchHost();
      const sessionId = "sess-codex";
      const target = {
        hostId: DEFAULT_TEST_HOST_ID,
        sessionId,
        turnId: "turn-original",
        generationDigest: "generation",
        token: "from-current-get",
        readReference: "a".repeat(64),
        channel,
        expiresAtMs: Date.now() + 15000,
      };
      const info = {
        available: true,
        channel,
        requiresAxPermission: false,
        composerState: "running_stop",
        target,
      };
      stopSnapshot = { stopEscape: info, queuePaused: false };
      sendInfoResponse = {
        injectable: true,
        route: "desktop_native_queue",
        channels: ["desktop_native_queue"],
        visibility: "after_refresh",
        queueLocalOnly: true,
        actionId: "queue-token-id",
        actionTicket: "queue-token",
        ticketExpiresInMs: 60000,
        hostId: DEFAULT_TEST_HOST_ID,
        hostGenerationDigest: "text-generation",
        pairingScope: "dev-1",
        codexWindowsText: {
          environment: "ordinary_native",
          presentation: "native_queue_busy_local",
        },
        stopEscape: { ...info, target: { ...target, token: "not-from-get" } },
      };
      messagesResponse = {
        messages: [],
        truncated: false,
        pendingCards: [
          { id: "q1", source: "fixture", kind: "question", prompt: "Continue?", options: [] },
        ],
      };
      interruptResponse = {
        ok: true,
        uncertain: false,
        queuePaused: true,
        stopAttempt: {
          hostId: DEFAULT_TEST_HOST_ID,
          sessionId,
          turnId: "turn-original",
          attemptId: "a1",
          revision: 2,
          channel,
          phase: "accepted",
          dispatchDone: true,
          canReconcile: true,
          canResume: false,
          reasonCode: "stop_accepted",
        },
      };
      render(
        <SessionDetail
          session={makeSession()}
          expectedHostId={DEFAULT_TEST_HOST_ID}
          onBack={() => {}}
        />
      );
      const es = await waitFor(() => MockEventSource.latest());
      emit(
        es,
        "snapshot",
        projection({
          revision: 8,
          runtimeStatus: "active",
          activeTurnId: "turn-original",
          stopEscape: { ...info, target: { ...target, token: "not-from-broadcast" } },
        })
      );
      const first = await screen.findByTestId("composer-stop");
      fireEvent.click(first);
      fireEvent.click(await screen.findByTestId("codex-readonly-stop-escape-btn"));
      expect(await screen.findByRole("alertdialog")).toHaveTextContent("turn-original");
      expect(interruptBodies).toHaveLength(0);
      fireEvent.click(screen.getByTestId("windows-stop-cancel"));
      expect(screen.queryByRole("alertdialog")).toBeNull();
      expect(interruptBodies).toHaveLength(0);
      fireEvent.click(await screen.findByTestId("codex-readonly-stop-escape-btn"));
      expect(await screen.findByRole("alertdialog")).toBeTruthy();
      fireEvent.click(screen.getByTestId("windows-stop-confirm"));
      await waitFor(() =>
        expect(interruptBodies.map((b) => JSON.parse(b))).toEqual([
          {
            sessionId,
            turnId: "turn-original",
            expectedHostId: DEFAULT_TEST_HOST_ID,
            stopTargetToken: "from-current-get",
          },
        ])
      );
      expect(await screen.findByTestId("windows-stop-attempt")).toBeTruthy();
      expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
      fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "next message" } });
      expect(screen.getByTestId("composer-send")).toBeTruthy();
      expect(sendCalls).toHaveLength(0);
      const send = screen.getByTestId("composer-send");
      await waitFor(() => expect(send).toBeEnabled());
      fireEvent.click(send);
      await waitFor(() => expect(sendCalls).toHaveLength(1));
      expect(JSON.parse(sendCalls[0])).toMatchObject({ sessionId, text: "next message" });
      expect(interruptBodies).toHaveLength(1);
    }
  );

  it("shows a truthful unsupported Windows reason even if another projection advertises narrow Stop or Mac Continue", async () => {
    installFetch();
    platform = "windows";
    await fetchHost();
    sendInfoResponse = {
      injectable: false,
      route: "desktop_native_queue",
      hostId: DEFAULT_TEST_HOST_ID,
      pairingScope: "paired-device-example",
      codexWindowsText: { environment: "ordinary_native", presentation: "thread_ineligible" },
      stopEscape: {
        available: true,
        channel: "narrow_ui_stop",
        requiresAxPermission: false,
        continueAvailable: true,
        continueChannel: "narrow_ui_continue",
      },
    };
    messagesResponse = {
      messages: [],
      truncated: false,
      pendingCards: [{ id: "p", source: "fixture", kind: "plan", prompt: "Review the plan" }],
    };
    stopSnapshot = {
      stopEscape: {
        available: false,
        channel: "none",
        requiresAxPermission: false,
        reasonCode: "stop_windows_profile_unverified",
      },
    };
    render(
      <SessionDetail
        session={makeSession()}
        expectedHostId={DEFAULT_TEST_HOST_ID}
        onBack={() => {}}
      />
    );
    await waitFor(() =>
      expect(screen.getByTestId("windows-stop-status").textContent).toMatch(/Windows/)
    );
    const stop = await screen.findByTestId("codex-readonly-stop-escape-btn");
    expect(stop).toBeDisabled();
    fireEvent.click(stop);
    expect(screen.queryByTestId("composer-continue")).toBeNull();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(interruptBodies).toHaveLength(0);
  });
  it("re-pairing to the same host cannot reuse a prior device's send-info to approve a fresh Stop target", async () => {
    installFetch();
    platform = "windows";
    await fetchHost();
    const sessionId = "sess-codex";
    const target = {
      hostId: DEFAULT_TEST_HOST_ID,
      sessionId,
      turnId: "active-turn",
      generationDigest: "generation",
      token: "confirmed-current-device",
      readReference: "a".repeat(64),
      channel: "desktop_ipc",
      expiresAtMs: Date.now() + 15000,
    };
    stopSnapshot = {
      stopEscape: { available: true, channel: "desktop_ipc", requiresAxPermission: false, target },
      queuePaused: false,
    };
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      hostId: DEFAULT_TEST_HOST_ID,
      pairingScope: "original-device",
      codexWindowsText: { environment: "ordinary_native", presentation: "native_queue_busy_local" },
    };
    render(
      <SessionDetail
        session={makeSession()}
        expectedHostId={DEFAULT_TEST_HOST_ID}
        onBack={() => {}}
      />
    );
    fireEvent.click(await screen.findByTestId("composer-stop"));
    expect(await screen.findByRole("alertdialog")).toHaveTextContent("active-turn");
    // The host stays identical. A new pairing has not supplied its send-info
    // yet: a dedicated Stop target alone must NOT reuse the old storage scope.
    const fetchBeforePair = globalThis.fetch;
    vi.stubGlobal("fetch", (input: RequestInfo | URL, options?: RequestInit) =>
      String(input).includes("/session-send-info")
        ? new Promise<Response>(() => {})
        : fetchBeforePair(input, options)
    );
    await act(async () => {
      advancePairingEpoch();
    });
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(interruptBodies).toHaveLength(0);
  });

  async function verifyOtherPhoneRecovery(phase: "accepted" | "claimed", nextTurn: string) {
    installFetch();
    platform = "windows";
    await fetchHost();
    const sessionId = "sess-codex";
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      queueLocalOnly: true,
      hostId: DEFAULT_TEST_HOST_ID,
      pairingScope: "pair-a",
      codexWindowsText: {
        environment: "ordinary_native",
        presentation: "native_queue_busy_local",
      },
    };
    const prior = {
      hostId: DEFAULT_TEST_HOST_ID,
      sessionId,
      turnId: "old-turn",
      attemptId: "attempt1",
      revision: 2,
      channel: "desktop_ipc",
      phase,
      dispatchDone: phase === "accepted",
      reasonCode: phase === "accepted" ? "stop_accepted_unverified" : "stop_claimed_unverified",
      canReconcile: true,
      canResume: false,
    };
    const noTarget = {
      available: false,
      channel: "none",
      requiresAxPermission: false,
      reasonCode: "stop_state_busy",
    };
    stopSnapshot = { stopEscape: noTarget, stopAttempt: prior, queuePaused: true };
    render(
      <SessionDetail
        session={makeSession()}
        expectedHostId={DEFAULT_TEST_HOST_ID}
        onBack={() => {}}
      />
    );
    expect(await screen.findByTestId("windows-stop-attempt")).toHaveTextContent("old-turn");
    stopSnapshot = { stopEscape: noTarget, queuePaused: true };
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    await waitFor(() => expect(screen.queryByTestId("windows-stop-reconcile")).toBeNull());
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("old-turn");
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    // B either finished a scoped resume before the next turn, or proved no
    // write followed its transient claim in this same turn.
    // The phone sees neither B's POST nor a fake GET for the old tombstone.
    const next = {
      hostId: DEFAULT_TEST_HOST_ID,
      sessionId,
      turnId: nextTurn,
      generationDigest: "next-generation",
      token: "issued-for-next-turn",
      readReference: "c".repeat(64),
      channel: "desktop_ipc",
      expiresAtMs: Date.now() + 15000,
    };
    stopSnapshot = {
      stopEscape: {
        available: true,
        channel: "desktop_ipc",
        requiresAxPermission: false,
        target: next,
      },
      queuePaused: true,
    };
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    fireEvent.click(await screen.findByTestId("composer-stop"));
    expect(await screen.findByRole("alertdialog")).toHaveTextContent(nextTurn);
    expect(interruptBodies).toHaveLength(0);
    fireEvent.click(screen.getByTestId("windows-stop-confirm"));
    await waitFor(() =>
      expect(interruptBodies.map((v) => JSON.parse(v))).toEqual([
        {
          sessionId,
          turnId: nextTurn,
          expectedHostId: DEFAULT_TEST_HOST_ID,
          stopTargetToken: "issued-for-next-turn",
        },
      ])
    );
  }
  it("after phone B's accepted hold is recovered, only a signed next turn returns A to confirmation", () =>
    verifyOtherPhoneRecovery("accepted", "next-turn"));
  it("after phone B's temporary claim is withdrawn, only a signed same turn returns A to confirmation", () =>
    verifyOtherPhoneRecovery("claimed", "old-turn"));

  async function verifySameTurnLostReceiptRecovery(
    newGeneration: string,
    newChannel: "desktop_ipc" | "narrow_ui_stop"
  ) {
    installFetch();
    platform = "windows";
    await fetchHost();
    const sessionId = "sess-codex";
    const old = "d".repeat(64);
    const target = {
      hostId: DEFAULT_TEST_HOST_ID,
      sessionId,
      turnId: "original-turn",
      generationDigest: "same-generation",
      token: "first-write-token",
      readReference: old,
      channel: "desktop_ipc",
      expiresAtMs: Date.now() + 15000,
    };
    const escape = { available: true, channel: "desktop_ipc", requiresAxPermission: false, target };
    stopSnapshot = { stopEscape: escape, queuePaused: false };
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      hostId: DEFAULT_TEST_HOST_ID,
      pairingScope: "lost-hit",
      queueLocalOnly: true,
      codexWindowsText: { environment: "ordinary_native", presentation: "native_queue_busy_local" },
    };
    interruptResponse = "offline";
    render(
      <SessionDetail
        session={makeSession()}
        expectedHostId={DEFAULT_TEST_HOST_ID}
        onBack={() => {}}
      />
    );
    fireEvent.click(await screen.findByTestId("composer-stop"));
    fireEvent.click(await screen.findByTestId("windows-stop-confirm"));
    expect(await screen.findByTestId("windows-stop-attempt")).toHaveAttribute(
      "data-phase",
      "uncertain"
    );
    const newTarget = {
      ...target,
      channel: newChannel,
      generationDigest: newGeneration,
      token: "second-write-token",
      readReference: "e".repeat(64),
      expiresAtMs: Date.now() + 15000,
    };
    stopSnapshot = {
      stopEscape: { ...escape, channel: newChannel, target: newTarget },
      queuePaused: false,
    };
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    await waitFor(() => expect(stopReadRefs).toContain(old));
    expect(screen.queryByTestId("composer-stop")).toBeNull();
    expect(interruptBodies).toHaveLength(1);
    stopSnapshot = {
      stopEscape: { ...escape, channel: newChannel, target: newTarget },
      queuePaused: false,
      previousStopTargetNoLongerAdmissible: old,
    };
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    fireEvent.click(await screen.findByTestId("composer-stop"));
    expect(interruptBodies).toHaveLength(1);
    expect(await screen.findByRole("alertdialog")).toHaveTextContent("original-turn");
    fireEvent.click(screen.getByTestId("windows-stop-confirm"));
    await waitFor(() =>
      expect(interruptBodies.map((v) => JSON.parse(v).stopTargetToken)).toEqual([
        "first-write-token",
        "second-write-token",
      ])
    );
  }
  it("lost before desktop receipt: only a verified same-turn read reference enables another manual confirmation", () =>
    verifySameTurnLostReceiptRecovery("same-generation", "desktop_ipc"));
  it("lost before desktop receipt: the same-turn verified new connection generation can be confirmed, not replayed", () =>
    verifySameTurnLostReceiptRecovery("reconnected-generation", "desktop_ipc"));
  it("lost before desktop receipt: a newly verified alternate channel can be confirmed on the same turn, not replayed", () =>
    verifySameTurnLostReceiptRecovery("alternate-generation", "narrow_ui_stop"));

  it.each([true, false])(
    "a temporary Resume refusal needs exact zero-mutation receipt (%s) and a fresh status before another manual click",
    async (proof) => {
      installFetch();
      platform = "windows";
      await fetchHost();
      const sessionId = "sess-codex";
      sendInfoResponse = {
        injectable: true,
        route: "desktop_native_queue",
        hostId: DEFAULT_TEST_HOST_ID,
        pairingScope: "resume-scope",
        codexWindowsText: {
          environment: "ordinary_native",
          presentation: "native_queue_busy_local",
        },
      };
      const original = {
        hostId: DEFAULT_TEST_HOST_ID,
        sessionId,
        turnId: "t1",
        attemptId: "a",
        revision: 4,
        channel: "desktop_ipc",
        phase: "interrupted",
        dispatchDone: true,
        canReconcile: false,
        canResume: true,
        reasonCode: "stop_interrupt_verified",
      };
      const noTarget = {
        available: false,
        channel: "none",
        requiresAxPermission: false,
        reasonCode: "stop_attempt_exists",
      };
      stopSnapshot = { stopEscape: noTarget, stopAttempt: original, queuePaused: true };
      const request = globalThis.fetch;
      const resumeBodies: unknown[] = [];
      vi.stubGlobal("fetch", (input: RequestInfo | URL, options?: RequestInit) => {
        if (String(input).includes("/codex/stop-attempt/resume")) {
          resumeBodies.push(JSON.parse(String(options?.body)));
          return Promise.resolve(
            json(
              resumeBodies.length === 1
                ? {
                    ok: false,
                    error: "stop_target_unverified",
                    ...(proof
                      ? {
                          resumeDelivery: "not_applied",
                          hostId: original.hostId,
                          sessionId,
                          turnId: original.turnId,
                          attemptId: original.attemptId,
                          revision: original.revision,
                        }
                      : {}),
                  }
                : {
                    ok: true,
                    uncertain: false,
                    stopAttempt: {
                      ...original,
                      phase: "resumed",
                      revision: 5,
                      canResume: false,
                      reasonCode: "stop_queue_resumed",
                    },
                    queuePaused: false,
                  },
              resumeBodies.length === 1 ? 409 : 200
            )
          );
        }
        return request(input, options);
      });
      render(
        <SessionDetail
          session={makeSession()}
          expectedHostId={DEFAULT_TEST_HOST_ID}
          onBack={() => {}}
        />
      );
      fireEvent.click(await screen.findByTestId("windows-stop-resume"));
      await waitFor(() => expect(screen.queryByTestId("windows-stop-resume")).toBeNull());
      expect(resumeBodies).toHaveLength(1);
      if (proof)
        expect(await screen.findByTestId("windows-stop-resume-not-applied")).toBeInTheDocument();
      else expect(screen.queryByTestId("windows-stop-resume-not-applied")).toBeNull();
      expect(screen.getByTestId("windows-stop-attempt")).not.toHaveAttribute(
        "data-phase",
        "resumed"
      );
      fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
      if (proof) {
        const resume = await screen.findByTestId("windows-stop-resume");
        expect(resumeBodies).toHaveLength(1);
        expect(screen.getByTestId("windows-stop-resume-not-applied")).toBeInTheDocument();
        fireEvent.click(resume);
        await waitFor(() =>
          expect(screen.getByTestId("windows-stop-attempt")).toHaveAttribute(
            "data-phase",
            "resumed"
          )
        );
        expect(resumeBodies).toEqual(
          Array(2).fill({
            expectedHostId: original.hostId,
            sessionId,
            turnId: "t1",
            attemptId: "a",
            revision: 4,
          })
        );
      } else {
        await waitFor(() =>
          expect(screen.getByTestId("windows-stop-attempt")).toHaveAttribute("data-fresh", "true")
        );
        expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
        expect(resumeBodies).toHaveLength(1);
      }
    }
  );

  it("a newer same-pairing send-info refusal withdraws the shared confirmation without waiting for the next Stop poll", async () => {
    const requests = installFetch();
    platform = "windows";
    await fetchHost();
    const sessionId = "sess-codex";
    const target = {
      hostId: DEFAULT_TEST_HOST_ID,
      sessionId,
      turnId: "t1",
      generationDigest: "g1",
      channel: "desktop_ipc",
      token: "only-get",
      readReference: "f".repeat(64),
      expiresAtMs: Date.now() + 15000,
    };
    const escape = { available: true, channel: "desktop_ipc", requiresAxPermission: false, target };
    stopSnapshot = { stopEscape: escape, queuePaused: false };
    sendInfoResponse = {
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      hostId: DEFAULT_TEST_HOST_ID,
      pairingScope: "device-1",
      queueLocalOnly: true,
      codexWindowsText: { environment: "ordinary_native", presentation: "native_queue_busy_local" },
      stopEscape: escape,
    };
    render(
      <SessionDetail
        session={makeSession()}
        expectedHostId={DEFAULT_TEST_HOST_ID}
        onBack={() => {}}
      />
    );
    const es = await waitFor(() => MockEventSource.latest());
    emit(es, "snapshot", projection({ revision: 8, runtimeStatus: "active", activeTurnId: "t1" }));
    fireEvent.click(await screen.findByTestId("composer-stop"));
    expect(await screen.findByRole("alertdialog")).toBeTruthy();
    const count = () =>
      requests.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length;
    const before = count();
    sendInfoResponse = {
      ...(sendInfoResponse as object),
      stopEscape: {
        available: false,
        channel: "none",
        requiresAxPermission: false,
        reasonCode: "stop_attempt_exists",
      },
      stopAttempt: {
        hostId: DEFAULT_TEST_HOST_ID,
        sessionId,
        turnId: "t1",
        attemptId: "phone-b-claimed",
        revision: 1,
        channel: "desktop_ipc",
        phase: "claimed",
        reasonCode: "stop_claimed_unverified",
        dispatchDone: false,
        canReconcile: true,
        canResume: false,
      },
    };
    emit(
      es,
      "state",
      projection({ revision: 9, queuePaused: true, runtimeStatus: "active", activeTurnId: "t1" })
    );
    await waitFor(() => expect(count()).toBeGreaterThan(before));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull(), { timeout: 800 });
    expect(interruptBodies).toHaveLength(0);
  });
});
