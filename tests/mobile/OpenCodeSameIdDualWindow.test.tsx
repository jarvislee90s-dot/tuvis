// G1 · Windows 原生只读：同 OpenCode id 双窗身份隔离（前端 RED 契约 / 证据）。
//
// 场景：同一 raw OpenCode session id 出现在两个窗口（不同 TUI 进程 / 服务代际）。
// 后端会为两张卡下发不同的 opaque `windowIdentity`；前端消费面必须把它纳入会话
// 身份，否则：
// - 看板卡片 key 只用 (agentType, id)，两张卡同键；
// - App.handleSessionsChanged 只按 (agentType, id) 回找 selected，停留第二窗时
//   下一轮 sessions 快照会命中第一张卡并把详情覆盖回第一窗；
// - SessionDetail 的原生快照也只按 sessionId 认当前视图。
//
// 本文件除「选择第二窗后不被第一窗的看板快照覆盖」外，还钉住三条**实际请求面**：
// - `GET /opencode/view` 必须携带当前窗口的 `windowIdentity`，返回的正文/工具/审批/
//   题卡只能是该窗口的；
// - `GET /opencode/events`（SSE）必须按当前窗口建流，旧窗流关闭后迟到事件不得触发
//   当前窗重读；
// - `GET /opencode/forms/{id}` 必须携带当前窗口的 `windowIdentity`，答案不得串窗。
// 另从「打开详情之前」开始记录请求：双窗共享 raw SID 时不得出现裸 SID 历史请求，
// 也不得出现缺 `windowIdentity` 的原生读。
//
// 本文件只依赖既有测试替身：不构造真实会话、不启动 Cargo、不依赖网络或产品进程。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { fetchFile, fetchSessionFiles } from "@/mobile/api";
import { linkifySegments } from "@/mobile/message-render";
import App from "@/mobile/App";
import SessionDetail from "@/mobile/SessionDetail";
import i18n from "@/i18n";
import type { NativeFormResult, PublicNativeView } from "@/mobile/opencodeNativeApi";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const SESSION_ID = "oc-shared-raw-id";
const WINDOW_A = "opaque-window-a" as const;
const WINDOW_B = "opaque-window-b" as const;
type WindowIdentity = typeof WINDOW_A | typeof WINDOW_B;
const TITLE_A = "第一窗会话";
const TITLE_B = "第二窗会话";
/** 最后一扇鲜窗退出、扫描尚未更新时旧扫描回流的裸 SID 代表卡标题。 */
const STALE_SCAN_TITLE = "旧扫描裸 SID 会话";
/** 缺 `windowIdentity` 时替身返回的哨兵正文：任何时刻上屏都说明串到了裸 SID 视图。 */
const BARE_HISTORY_TEXT = "裸 SID 历史正文";

interface WindowFixture {
  identity: WindowIdentity;
  /** 正文/工具/审批/题卡/答案的窗口专属词根。 */
  label: string;
  bindingToken: string;
  pendingFormId: string;
  /** 已答表单 id：不在 pending 中，面板靠 sessionStorage 锚按 id 回读结果。 */
  answeredFormId: string;
  questionMessageId: string;
  questionCallId: string;
}

const WINDOW_FIXTURES: Record<WindowIdentity, WindowFixture> = {
  [WINDOW_A]: {
    identity: WINDOW_A,
    label: "甲窗",
    bindingToken: "bind-window-a",
    pendingFormId: "frm-pending-a",
    answeredFormId: "frm-answered-a",
    questionMessageId: "msg-question-a",
    questionCallId: "call-question-a",
  },
  [WINDOW_B]: {
    identity: WINDOW_B,
    label: "乙窗",
    bindingToken: "bind-window-b",
    pendingFormId: "frm-pending-b",
    answeredFormId: "frm-answered-b",
    questionMessageId: "msg-question-b",
    questionCallId: "call-question-b",
  },
};

/** 每个窗口被 `GET /opencode/view` 读到的次数：首读 revision=1，SSE 后逐次 +1。 */
let viewReadCounts: Record<WindowIdentity, number> = { [WINDOW_A]: 0, [WINDOW_B]: 0 };

function resetViewReadCounts(): void {
  viewReadCounts = { [WINDOW_A]: 0, [WINDOW_B]: 0 };
}

function isWindowIdentity(value: string | null): value is WindowIdentity {
  return value === WINDOW_A || value === WINDOW_B;
}

/**
 * 双窗共享 raw session id，仅 opaque windowIdentity（与展示标题/TUI pid）不同。
 * 除 windowIdentity、windowCreation 与展示标题外其余身份字段刻意保持同形，确保区分只能来自
 * 窗口身份本身，而不是 pid/title 等字段偶然命中。
 */
function windowSession(windowIdentity: string, pid: number, title: string): Session {
  return {
    id: SESSION_ID,
    agentType: "opencode",
    projectName: "同 ID 双窗项目",
    projectPath: "/tmp/opencode-same-id",
    title,
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-11-25T00:00:00Z",
    pid,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    flapFromSubagentActivity: false,
    // 同 SID 同 PID 的两扇窗由不同 FILETIME 代际 + opaque identity 共同区分。
    windowCreation: pid * 10_000_000 + (windowIdentity === WINDOW_A ? 1 : 2),
    // 同 id 双窗的唯一前端身份判别面（opaque，不解析内容）。
    windowIdentity,
  } as Session;
}

function dualWindowSessions(): SessionsResponse {
  // 除 opaque windowIdentity、FILETIME 代际与展示标题外，其余身份字段刻意为同形：本用例要证明
  // 前端按 windowIdentity 区分两窗，而不是靠 pid/title 等其它字段偶然命中。
  const sessions = [windowSession(WINDOW_A, 101, TITLE_A), windowSession(WINDOW_B, 101, TITLE_B)];
  return { hostId: "fixture-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

/** 原生只读投影载荷：正文、工具结果、审批、题卡、题组结果全部按窗口身份分化。 */
function windowNativeView(identity: WindowIdentity, revision: number): PublicNativeView {
  const fixture = WINDOW_FIXTURES[identity];
  const revisionSuffix = revision > 1 ? `·修订${revision}` : "";
  return {
    sessionId: SESSION_ID,
    serviceId: `svc-${identity}`,
    servicePid: 101,
    bindingToken: fixture.bindingToken,
    routeVersion: 1,
    revision,
    complete: true,
    capabilities: {
      send: { allowed: true, evidence: "contract", reasonCode: null },
      answer_group: { allowed: true, evidence: "contract", reasonCode: null },
      permission_once: { allowed: true, evidence: "contract", reasonCode: null },
      permission_reject: { allowed: true, evidence: "contract", reasonCode: null },
    },
    messages: [
      {
        seq: 0,
        role: "assistant",
        kind: "assistant",
        content: `${fixture.label}正文${revisionSuffix}`,
        collapsed: false,
        ts: 1,
      },
      {
        seq: 1,
        role: "assistant",
        kind: "tool-result",
        content: `${fixture.label}工具输出`,
        toolName: "bash",
        collapsed: true,
        ts: 2,
      },
      {
        seq: 2,
        role: "assistant",
        kind: "tool-call",
        content: "",
        toolName: "question",
        collapsed: true,
        ts: 3,
      },
    ],
    messageIds: { "2": fixture.questionMessageId },
    toolCallIds: { "2": fixture.questionCallId },
    pending: [
      {
        kind: "permission",
        id: `perm-${identity}`,
        title: `${fixture.label}审批`,
        decisions: ["once", "reject"],
        context_token: `ctx-perm-${identity}`,
      },
      {
        kind: "form",
        id: fixture.pendingFormId,
        title: `${fixture.label}题卡`,
        context_token: `ctx-form-${identity}`,
        state: "unknown",
        fields: [
          {
            key: "q0",
            title: `${fixture.label}题目`,
            required: true,
            kind: {
              kind: "text",
              custom: false,
              options: [
                { value: "opt-a", label: "选项甲" },
                { value: "opt-b", label: "选项乙" },
              ],
            },
          },
        ],
      },
    ],
    inbox: [],
    runtimeState: "ready",
    files: {},
    route: "opencode_native",
    routeReasonCode: null,
  };
}

/** 缺 `windowIdentity` 的裸 SID 视图：一旦被请求并上屏，即证明请求面丢了窗口身份。 */
function bareNativeView(): PublicNativeView {
  return {
    sessionId: SESSION_ID,
    bindingToken: "bind-window-bare",
    routeVersion: 1,
    revision: 1,
    complete: true,
    capabilities: {},
    messages: [
      {
        seq: 0,
        role: "assistant",
        kind: "assistant",
        content: BARE_HISTORY_TEXT,
        collapsed: false,
        ts: 1,
      },
    ],
    pending: [],
    inbox: [],
    runtimeState: "ready",
    files: {},
    route: "opencode_native",
    routeReasonCode: null,
  };
}

/** 官方表单结果：toolMessageId/toolCallId 只匹配本窗 question 调用，答案不得串窗。 */
function windowFormResult(identity: WindowIdentity, formId: string): NativeFormResult {
  const fixture = WINDOW_FIXTURES[identity];
  return {
    formId,
    sessionId: SESSION_ID,
    status: "answered",
    answers: {},
    readableAnswers: [{ title: `${fixture.label}题目`, answer: `${fixture.label}答案` }],
    toolMessageId: fixture.questionMessageId,
    toolCallId: fixture.questionCallId,
  };
}

/** 缺 `windowIdentity` 时的哨兵结果：不匹配任何 question 锚，同时保留可断言的答案文本。 */
function bareFormResult(formId: string): NativeFormResult {
  return {
    formId,
    sessionId: SESSION_ID,
    status: "answered",
    answers: {},
    readableAnswers: [{ title: "裸 SID 题目", answer: "裸 SID 答案" }],
    toolMessageId: "msg-question-bare",
    toolCallId: "call-question-bare",
  };
}

function singleWindowSessions(
  windowIdentity: string,
  pid: number,
  title: string
): SessionsResponse {
  const sessions = [windowSession(windowIdentity, pid, title)];
  return { hostId: "fixture-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

/**
 * 后端按进程代际过滤后的快照形态：失效原生窗口的旧扫描代表卡已由后端剔除，
 * 只剩其它工具的卡。前端不按 SID 记「见过窗口」，因此不得再靠自己的记忆补这一步。
 */
function staleScanSessions(): SessionsResponse {
  // 后端已按进程代际剔除失效窗口的旧扫描卡；这里保留一张其它工具的卡，
  // 证明空快照之外的真实形态也不会把裸 SID 重新上板。
  const sessions = [
    {
      id: "ses-other-tool",
      agentType: "claude" as const,
      projectName: "其它工具项目",
      projectPath: "/tmp/other-tool",
      title: "其它工具会话",
      gitBranch: null,
      githubUrl: null,
      status: "idle" as const,
      lastMessage: null,
      lastMessageRole: null,
      lastActivityAt: "2026-11-25T00:00:00Z",
      pid: 909,
      cpuUsage: 0,
      activeSubagentCount: 0,
      form: "cli" as const,
      jumpSupported: false,
      unread: false,
      flapFromSubagentActivity: false,
    },
  ];
  return { hostId: "fixture-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

function urlParam(raw: string, name: string): string | null {
  return new URL(raw, "http://localhost").searchParams.get(name);
}

function isBareHistoryUrl(raw: string): boolean {
  const url = new URL(raw, "http://localhost");
  return url.pathname.includes("/session-messages") && urlParam(raw, "session_id") === SESSION_ID;
}

/** 带共享 raw SID、却没有 windowIdentity 的原生读：view / form-result / events。 */
function isUnscopedNativeRead(raw: string): boolean {
  const path = new URL(raw, "http://localhost").pathname;
  const nativeRead =
    path.includes("/opencode/view") ||
    path.includes("/opencode/forms/") ||
    path.includes("/opencode/events");
  return (
    nativeRead &&
    urlParam(raw, "session_id") === SESSION_ID &&
    urlParam(raw, "windowIdentity") === null
  );
}

/** `/opencode/view` 的可选应答覆盖，可延迟以模拟已发出但还未返回的读取。
 *
 *  返回 Response = 由用例按 `X-OpenCode-Expected-Binding` 决定换代/stale；
 *  返回 null = 沿用默认的按窗口固定绑定视图。既有用例不传，行为不变。
 */
type ViewResponder = (
  identity: WindowIdentity,
  expectedBinding: string | null
) => Response | Promise<Response> | null;

/** 按 URL 分路的确定性 fetch 桩：覆盖 App/Board/SessionDetail 挂载所需最小端点。
 *
 *  view / form-result 都**真正按 windowIdentity 分源**：缺 windowIdentity 时返回
 *  裸 SID 哨兵（`BARE_HISTORY_TEXT` / `裸 SID 答案`），让「请求面丢身份」同时表现为
 *  请求 URL 断言失败与页面内容断言失败，而不是静默通过。
 */
function installShellFetch(
  platform: "darwin" | "windows" = "darwin",
  sessionSource: () => SessionsResponse = dualWindowSessions,
  viewResponder?: ViewResponder,
  extra?: (url: string, init?: RequestInit) => Response | Promise<Response> | undefined
) {
  const sessionIdOf = (url: string) =>
    new URLSearchParams(new URL(url, "http://localhost").search).get("session_id");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const override = extra?.(url, init);
      if (override) return override;
      if (url.includes("/m/api/v1/pair/status"))
        return Response.json({ paired: true, approved: true, hostId: "fixture-host" });
      if (url.includes("/session-messages"))
        return Response.json({ hostId: "fixture-host", messages: [], truncated: false });
      if (url.includes("/session-files"))
        return Response.json({ hostId: "fixture-host", files: [], truncated: false });
      if (url.includes("/session-subagents")) return Response.json({ subagents: [] });
      if (url.includes("/session-send-info"))
        return Response.json({
          injectable: false,
          reasonCode: "opencode_native",
          interactionRoute: "opencode_native",
          interactionRouteReason: "已归原生",
        });
      if (url.includes("/opencode/forms/")) {
        const identity = urlParam(url, "windowIdentity");
        const formId = decodeURIComponent(
          new URL(url, "http://localhost").pathname.split("/").pop() ?? ""
        );
        if (!isWindowIdentity(identity)) return Response.json(bareFormResult(formId));
        return Response.json(windowFormResult(identity, formId));
      }
      if (url.includes("/opencode/view")) {
        const identity = urlParam(url, "windowIdentity");
        if (!isWindowIdentity(identity)) return Response.json(bareNativeView());
        const overridden = viewResponder?.(
          identity,
          new Headers(init?.headers).get("X-OpenCode-Expected-Binding")
        );
        if (overridden) return overridden;
        viewReadCounts[identity] += 1;
        return Response.json(windowNativeView(identity, viewReadCounts[identity]));
      }
      if (url.includes("/opencode/agents")) return Response.json({ current: null, options: [] });
      if (url.includes("/opencode/outbox"))
        return Response.json({
          sessionId: sessionIdOf(url),
          revision: 1,
          paused: false,
          items: [],
        });
      if (url.includes("/host"))
        return Response.json({
          host: {
            hostId: "fixture-host",
            name: "fixture-host",
            platform,
            version: "0",
            bootId: "b",
          },
          enabledTools: ["opencode"],
          installedTools: ["opencode"],
        });
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/sessions")) return Response.json(sessionSource());
      return Response.json({});
    })
  );
}

/** 脚本化 EventSource：看板事件流首帧投指定快照；原生事件流只记录 URL、不投帧
 *  （测试用 emit 精确控制当前窗口的修订事件）。 */
function installScriptedSse(initial: SessionsResponse = dualWindowSessions()) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      if (url.includes("/opencode/events") || url.includes("/opencode/policy/events")) return;
      setTimeout(() => this.emit("snapshot", initial), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** 看板事件流（精确匹配 GET /m/api/v1/events，排除详情页的原生 /opencode/events 流）。 */
function boardEvents(): MockEventSource {
  const stream = MockEventSource.instances.find(
    (instance) => !instance.closed && instance.url.includes("/m/api/v1/events")
  );
  if (!stream) throw new Error("Board SSE 尚未建立");
  return stream;
}

/** 已建立过的原生事件流（含已关闭的旧窗流，用于断言切窗后旧流被关）。 */
function nativeEventSources(): MockEventSource[] {
  return MockEventSource.instances.filter((instance) => instance.url.includes("/opencode/events"));
}

function openNativeEventSources(): MockEventSource[] {
  return nativeEventSources().filter((instance) => !instance.closed);
}

function streamIdentity(stream: MockEventSource): string | null {
  return urlParam(stream.url, "windowIdentity");
}

function detailHeader(): HTMLElement {
  const header = screen.getByTestId("detail-back").closest("header");
  if (!(header instanceof HTMLElement)) throw new Error("详情页头未挂载");
  return header;
}

/** 从看板打开指定窗口（已在详情时先返回看板，模拟真实切窗）。 */
async function openWindow(title: string): Promise<void> {
  if (screen.queryByTestId("detail-back")) {
    fireEvent.click(screen.getByTestId("detail-back"));
    await waitFor(() => expect(screen.queryByTestId("detail-back")).not.toBeInTheDocument());
  }
  fireEvent.click((await screen.findByText(title)).closest("li") as HTMLLIElement);
  await screen.findByTestId("detail-back");
  await waitFor(() => expect(detailHeader()).toHaveTextContent(title));
}

async function openSecondWindow(): Promise<void> {
  await openWindow(TITLE_B);
}

/** 打开窗口前把「已答表单 id」按窗口绑定写入 sessionStorage（只存 id，不存答案）。 */
function seedAnsweredFormIds(): void {
  for (const fixture of Object.values(WINDOW_FIXTURES)) {
    sessionStorage.setItem(
      `tuvis.opencodeNative.formIds.${SESSION_ID}.${encodeURIComponent(fixture.bindingToken)}`,
      JSON.stringify([fixture.answeredFormId])
    );
  }
}

function currentViewUrls(): string[] {
  return vi
    .mocked(fetch)
    .mock.calls.map(([input]) => String(input))
    .filter((url) => url.includes("/opencode/view"));
}

function currentFormUrls(): string[] {
  return vi
    .mocked(fetch)
    .mock.calls.map(([input]) => String(input))
    .filter((url) => url.includes("/opencode/forms/"));
}

/** 断言当前详情完整呈现该窗专属正文/工具/审批/题卡/已答结果，且裸 SID 哨兵不在场。 */
async function expectWindowContent(identity: WindowIdentity): Promise<void> {
  const fixture = WINDOW_FIXTURES[identity];
  expect(await screen.findByText(new RegExp(`${fixture.label}正文`))).toBeVisible();

  // 工具结果默认折叠（SessionDetail 的过程折叠），展开后必须读到本窗内容。
  fireEvent.click(screen.getByTestId("native-msg-1-toggle"));
  expect(await screen.findByText(`${fixture.label}工具输出`)).toBeVisible();

  expect(await screen.findByText(`${fixture.label}审批`)).toBeVisible();
  expect(await screen.findByText(`${fixture.label}题卡`)).toBeVisible();

  // 已答结果按 formId 回读并挂回本窗 question 调用；答案只在展开后上屏。
  const resultBlock = await screen.findByTestId("native-question-results-2");
  fireEvent.click(within(resultBlock).getByTestId("native-form-result-toggle"));
  expect(await screen.findByText(`${fixture.label}答案`)).toBeVisible();
  expect(screen.queryByText(BARE_HISTORY_TEXT)).not.toBeInTheDocument();
}

/** 断言当前只有一条打开的原生事件流，且它属于指定窗口（session/binding 也一致）。
 *  `token` 缺省取该窗口的固定夹具令牌；换代用例显式传入当前轮的新令牌。 */
async function expectOpenNativeStream(
  identity: WindowIdentity,
  token: string = WINDOW_FIXTURES[identity].bindingToken
): Promise<MockEventSource> {
  let stream: MockEventSource | undefined;
  await waitFor(() => {
    const open = openNativeEventSources();
    expect(open).toHaveLength(1);
    stream = open[0];
    expect(streamIdentity(open[0])).toBe(identity);
    expect(urlParam(open[0].url, "expected_binding_token")).toBe(token);
  });
  if (!stream) throw new Error("原生事件流未建立");
  expect(urlParam(stream.url, "session_id")).toBe(SESSION_ID);
  return stream;
}

function expectNoWindowContent(identity: WindowIdentity): void {
  const other = identity === WINDOW_A ? WINDOW_B : WINDOW_A;
  const fixture = WINDOW_FIXTURES[other];
  for (const text of [
    `${fixture.label}正文`,
    `${fixture.label}工具输出`,
    `${fixture.label}审批`,
    `${fixture.label}题卡`,
    `${fixture.label}答案`,
  ]) {
    expect(screen.queryByText(text)).not.toBeInTheDocument();
  }
}

beforeEach(() => {
  sessionStorage.clear();
  MockEventSource.reset();
  resetViewReadCounts();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("原窗手动刷新", () => {
  function expectReads(...reads: [WindowIdentity, string | null][]) {
    const calls = vi.mocked(fetch).mock.calls;
    expect(calls.filter(([url]) => String(url).includes("/session-messages"))).toEqual([]);
    expect(calls.filter(([, init]) => (init?.method ?? "GET") !== "GET")).toEqual([]);
    expect(
      calls
        .filter(([url]) => String(url).includes("/opencode/view"))
        .map(([url, init]) => [
          urlParam(String(url), "session_id"),
          urlParam(String(url), "windowIdentity"),
          new Headers(init?.headers).get("X-OpenCode-Expected-Binding"),
        ])
    ).toEqual(reads.map(([identity, token]) => [SESSION_ID, identity, token]));
  }

  const firstB: [WindowIdentity, null] = [WINDOW_B, null];
  const boundB: [WindowIdentity, string] = [WINDOW_B, WINDOW_FIXTURES[WINDOW_B].bindingToken];

  function delayedView() {
    let finish!: (r: Response) => void;
    const response = new Promise<Response>((resolve) => {
      finish = resolve;
    });
    return { response, finish };
  }

  it.each(["下卡", "断开"])(
    "失联代次：同批%s再复现，旧详情与迟到响应不能授权，邻窗和拒绝帧无影响",
    async (kind) => {
      const frame = (version: number, lost?: WindowIdentity, bootId = "current") => {
        const source = dualWindowSessions();
        return {
          ...source,
          version,
          bootId,
          totalCount: lost ? 1 : 2,
          sessions: source.sessions.flatMap((row) =>
            row.windowIdentity !== lost
              ? [row]
              : kind === "下卡"
                ? []
                : [{ ...row, windowDisconnected: true }]
          ),
        };
      };
      const initial = frame(1, undefined, "old");
      const slow = delayedView();
      const response = (identity: WindowIdentity, revision: number) =>
        Response.json({
          ...windowNativeView(identity, revision),
          operationDecisions: { send: { compatibility: "supported", allowed: true } },
        });
      let reads = 0;
      installShellFetch(
        "darwin",
        () => initial,
        (identity) => (++reads === 2 ? slow.response : response(identity, reads))
      );
      installScriptedSse(initial);
      render(<App />);
      await openSecondWindow();
      const input = await screen.findByTestId("native-input");
      fireEvent.change(input, { target: { value: "保留乙窗草稿" } });
      await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
      const board = boardEvents();
      act(() => {
        board.emit("snapshot", frame(3));
        board.emit("snapshot", frame(4, WINDOW_A));
        board.emit("snapshot", frame(5));
        board.emit("snapshot", frame(5));
        board.emit("snapshot", frame(4, WINDOW_B));
        board.emit("snapshot", frame(99, WINDOW_B, "old"));
        board.emit("snapshot", frame(6));
      });
      expect(screen.getByTestId("native-send")).toBeEnabled();
      expectReads(firstB);
      fireEvent.click(screen.getByTestId("detail-refresh"));
      await waitFor(() => expect(reads).toBe(2));
      for (const version of [7, 9]) {
        act(() => {
          board.emit("snapshot", frame(version, WINDOW_B));
          board.emit("snapshot", frame(version + 1));
        });
        expect(screen.queryByTestId("native-window-detached")).toBeNull();
        expect(screen.getByTestId("native-send")).toBeDisabled();
        expect(screen.getByTestId("native-window-stale")).toBeVisible();
        if (version === 7) await act(async () => slow.finish(response(WINDOW_B, 2)));
        expect(screen.getByTestId("native-send")).toBeDisabled();
        expect(reads).toBe(version === 7 ? 2 : 3);
        fireEvent.click(screen.getByTestId("native-msg-1-toggle"));
        fireEvent.click(screen.getByTestId("native-msg-1-toggle"));
        expect(screen.getByTestId("native-input")).toBe(input);
        expect(input).toHaveValue("保留乙窗草稿");
        fireEvent.click(screen.getByTestId("native-messages-retry"));
        await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
      }
      expectReads(firstB, boundB, boundB, boundB);
    }
  );

  it("首次读取还没有绑定时只按原窗重读，首包迟到不覆盖已采纳的正文和绑定", async () => {
    const first = delayedView();
    let pending = true;
    installShellFetch("darwin", dualWindowSessions, (identity) =>
      pending ? first.response : Response.json(windowNativeView(identity, 2))
    );
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    expectReads(firstB);
    pending = false;
    fireEvent.click(screen.getByTestId("detail-refresh"));
    expectReads(firstB, firstB);
    expect(await screen.findByText("乙窗正文·修订2")).toBeVisible();
    await act(async () =>
      first.finish(Response.json({ ...windowNativeView(WINDOW_B, 1), bindingToken: "superseded" }))
    );
    await expectOpenNativeStream(WINDOW_B);
    expect(screen.getByText("乙窗正文·修订2")).toBeVisible();
    expectReads(firstB, firstB);
  });

  it("已知绑定失效仅按原窗核对，异目标持续拒绝并保留显式重选和草稿", async () => {
    let changed = false;
    installShellFetch("darwin", dualWindowSessions, (identity, binding) => {
      if (changed && binding) return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
      return Response.json({
        ...windowNativeView(changed ? WINDOW_A : identity, 1),
        directory: "/tmp/opencode-same-id",
        readCapabilities: { reselect: true },
      });
    });
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    expect(await screen.findByText("乙窗正文")).toBeVisible();
    const input = screen.getByTestId("native-input");
    fireEvent.change(input, { target: { value: "原稿" } });
    changed = true;
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    expectReads(firstB, boundB, firstB);
    expect(screen.getByTestId("native-reselect")).toBeEnabled();
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    expectReads(firstB, boundB, firstB, firstB);
    expect(screen.getByText("乙窗正文")).toBeVisible();
    expect(screen.queryByText("甲窗正文")).toBeNull();
    expect(screen.getByTestId("native-reselect")).toBeEnabled();
    expect(screen.getByTestId("native-input")).toBe(input);
    expect(input).toHaveValue("原稿");
  });

  it("旧版无窗详情仍只刷新已保存历史，不额外读取原生正文", async () => {
    installShellFetch();
    vi.stubGlobal("EventSource", MockEventSource);
    const session = { ...windowSession(WINDOW_B, 101, TITLE_B), windowIdentity: undefined };
    render(<SessionDetail expectedHostId="fixture-host" session={session} onBack={() => {}} />);
    await screen.findByTestId("native-history-switch");
    fireEvent.click(screen.getByTestId("native-history-switch"));
    const history = () =>
      vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes("/session-messages"));
    expect(history()).toHaveLength(1);
    expect(currentViewUrls()).toHaveLength(1);
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    expect(history()).toHaveLength(2);
    expect(currentViewUrls()).toHaveLength(1);
  });

  it("逐窗详情也刷新打开的文件面板，正文读取失败后可用同一按钮重试", async () => {
    let fail = false;
    installShellFetch("darwin", dualWindowSessions, () =>
      fail ? Response.json({ error: "internal" }, { status: 500 }) : null
    );
    vi.stubGlobal("EventSource", MockEventSource);
    render(
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
      />
    );
    expect(await screen.findByText("乙窗正文")).toBeVisible();
    fireEvent.click(screen.getByTestId("file-panel-button"));
    await screen.findByTestId("file-panel");
    const files = () =>
      vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes("/session-files"));
    const before = files().length;
    fail = true;
    fireEvent.click(screen.getByTestId("detail-refresh"));
    await screen.findByTestId("native-load-error");
    expect(screen.getByText("乙窗正文")).toBeInTheDocument();
    expect(files()).toHaveLength(before + 1);
    fail = false;
    fireEvent.click(screen.getByTestId("detail-refresh"));
    await screen.findByText("乙窗正文·修订2");
    expect(screen.queryByTestId("native-load-error")).toBeNull();
    expect(files()).toHaveLength(before + 2);
    for (const [url] of files()) {
      expect(urlParam(String(url), "session_id")).toBe(SESSION_ID);
      expect(urlParam(String(url), "windowIdentity")).toBe(WINDOW_B);
    }
    expectReads(firstB, boundB, boundB);
  });

  it("工作区顶栏在原窗复联后无修订通知也可重读，保留草稿且不读取兄弟窗", async () => {
    let rows = dualWindowSessions();
    installShellFetch("darwin", () => rows);
    installScriptedSse(rows);
    render(<App />);
    await openSecondWindow();
    expect(await screen.findByText("乙窗正文")).toBeVisible();
    const input = screen.getByTestId("native-input");
    fireEvent.change(input, { target: { value: "保留草稿" } });
    const button = within(screen.getByTestId("workspace-bar")).getByRole("button", {
      name: "刷新消息",
    });
    expectReads(firstB);
    rows = singleWindowSessions(WINDOW_A, 101, TITLE_A);
    act(() => boardEvents().emit("snapshot", rows));
    expect(await screen.findByTestId("native-window-detached")).toBeVisible();
    fireEvent.click(button);
    rows = dualWindowSessions();
    act(() => boardEvents().emit("snapshot", rows));
    await waitFor(() => expect(screen.queryByTestId("native-window-detached")).toBeNull());
    expectReads(firstB);
    fireEvent.click(button);
    expectReads(firstB, boundB);
    expect(await screen.findByText("乙窗正文·修订2")).toBeVisible();
    expect(screen.getByTestId("native-input")).toBe(input);
    expect(input).toHaveValue("保留草稿");
    expect(input).toBeEnabled();
    expectReads(firstB, boundB);
  });

  it("独立详情英文页连点后只采纳最新正文，十秒轮询不重读原窗", async () => {
    const slow = delayedView();
    let count = 0;
    installShellFetch("windows", dualWindowSessions, (identity) => {
      count++;
      return count === 2 ? slow.response : Response.json(windowNativeView(identity, count));
    });
    vi.stubGlobal("EventSource", MockEventSource);
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const detail = () => (
        <SessionDetail
          expectedHostId="fixture-host"
          session={windowSession(WINDOW_B, 101, TITLE_B)}
          onBack={() => {}}
        />
      );
      const mounted = render(detail());
      expect(await screen.findByText("乙窗正文")).toBeVisible();
      await act(async () => {
        await i18n.changeLanguage("en");
      });
      mounted.rerender(detail());
      const button = screen.getByRole("button", { name: "Refresh messages" });
      const input = screen.getByTestId("native-input");
      fireEvent.change(input, { target: { value: "draft" } });
      const sendInfo = () =>
        vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes("/session-send-info"));
      const beforePoll = sendInfo().length;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(20_000);
      });
      expect(sendInfo().length).toBeGreaterThan(beforePoll);
      expectReads(firstB);
      fireEvent.click(button);
      expectReads(firstB, boundB);
      fireEvent.change(input, { target: { value: "still editing" } });
      fireEvent.click(button);
      expect(await screen.findByText("乙窗正文·修订3")).toBeVisible();
      await act(async () => slow.finish(Response.json(windowNativeView(WINDOW_B, 2))));
      expect(screen.getByText("乙窗正文·修订3")).toBeVisible();
      expect(screen.getByTestId("native-input")).toBe(input);
      expect(input).toHaveValue("still editing");
      expectReads(firstB, boundB, boundB);
    } finally {
      cleanup();
      vi.useRealTimers();
      await i18n.changeLanguage("zh");
    }
  });

  it("旧窗在途刷新不污染同 SID 新窗，重挂后不补发旧命令", async () => {
    const slow = delayedView();
    installShellFetch("darwin", dualWindowSessions, (identity, binding) =>
      identity === WINDOW_B && binding ? slow.response : null
    );
    installScriptedSse();
    const app = render(<App />);
    await openSecondWindow();
    expect(await screen.findByText("乙窗正文")).toBeVisible();
    fireEvent.click(screen.getByTestId("detail-refresh"));
    expectReads(firstB, boundB);
    await openWindow(TITLE_A);
    expect(await screen.findByText("甲窗正文")).toBeVisible();
    await act(async () => slow.finish(Response.json(windowNativeView(WINDOW_B, 2))));
    expect(screen.getByText("甲窗正文")).toBeVisible();
    expect(screen.queryByText(/乙窗正文/)).toBeNull();
    expectReads(firstB, boundB, [WINDOW_A, null]);
    fireEvent.click(screen.getByTestId("detail-refresh"));
    expect(await screen.findByText("甲窗正文·修订2")).toBeVisible();
    app.unmount();
    render(<App />);
    await openSecondWindow();
    expect(await screen.findByText("乙窗正文·修订2")).toBeVisible();
    expectReads(
      firstB,
      boundB,
      [WINDOW_A, null],
      [WINDOW_A, WINDOW_FIXTURES[WINDOW_A].bindingToken],
      firstB
    );
  });
});

describe("同 OpenCode id 双窗的前端身份隔离", () => {
  it("失联写门：已选原窗失联时保持原作用域只读，恢复仅接受原身份", async () => {
    let current = dualWindowSessions();
    installShellFetch(
      "windows",
      () => current,
      (identity) =>
        Response.json({
          ...windowNativeView(identity, ++viewReadCounts[identity]),
          operationDecisions: { send: { compatibility: "supported", allowed: true } },
        })
    );
    installScriptedSse(current);
    render(<App />);
    await openSecondWindow();
    const input = await screen.findByTestId("native-input");
    fireEvent.change(input, { target: { value: "乙窗草稿" } });
    expect(screen.getByTestId("native-send")).toBeEnabled();
    current = {
      ...current,
      totalCount: 1,
      sessions: current.sessions.map((s) =>
        s.windowIdentity === WINDOW_B
          ? { ...s, windowDisconnected: true, runtimeStateKnown: false }
          : s
      ),
    };
    act(() => boardEvents().emit("snapshot", current));
    expect(await screen.findByTestId("native-window-detached")).toBeVisible();
    expect(screen.getByTestId("native-send")).toBeDisabled();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expect(detailHeader()).not.toHaveTextContent(TITLE_A);
    current = dualWindowSessions();
    act(() => boardEvents().emit("snapshot", current));
    await waitFor(() =>
      expect(screen.queryByTestId("native-window-detached")).not.toBeInTheDocument()
    );
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expect(screen.getByTestId("native-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("native-messages-retry"));
    await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
    expect(input).toHaveValue("乙窗草稿");
    expect(currentViewUrls().every((url) => urlParam(url, "windowIdentity") === WINDOW_B)).toBe(
      true
    );
  });

  it("原窗离线时保留只读卡，标题和运行态按版本恢复，旧帧不回滚", async () => {
    const frame = (version: number, bootId: string, title: string, disconnected = false) => ({
      ...dualWindowSessions(),
      version,
      bootId,
      sessions: [
        {
          ...windowSession(WINDOW_A, 101, TITLE_A),
          runtimeStateKnown: false,
          windowRevision: version,
        },
        {
          ...windowSession(WINDOW_B, 202, title),
          runtimeStateKnown: true,
          windowRevision: version,
          windowDisconnected: disconnected,
        },
      ],
      totalCount: disconnected ? 1 : 2,
    });
    const initial = frame(1, "old", TITLE_B);
    installShellFetch("darwin", () => initial);
    installScriptedSse(initial);
    render(<App />);
    expect(await screen.findByText(TITLE_B)).toBeVisible();
    act(() => boardEvents().emit("snapshot", frame(2, "old", "标题更新", true)));
    expect(await screen.findByText("标题更新")).toBeVisible();
    expect(screen.getByText("已失联")).toBeVisible();
    expect(screen.getByText("回合状态未知")).toBeVisible();
    act(() => boardEvents().emit("snapshot", frame(1, "new", "已恢复")));
    act(() => boardEvents().emit("snapshot", frame(99, "old", "旧帧")));
    expect(await screen.findByText("已恢复")).toBeVisible();
    expect(screen.queryByText("旧帧")).not.toBeInTheDocument();
    expect(screen.queryByText("已失联")).not.toBeInTheDocument();
    expect(currentViewUrls()).toEqual([]);
  });

  it("两张窗卡各占一张，点第二张进入第二窗详情", async () => {
    const [first, second] = dualWindowSessions().sessions as Array<
      Session & { windowIdentity: string }
    >;
    expect(first.id).toBe(second.id);
    expect(first.pid).toBe(second.pid);
    expect(first.windowIdentity).not.toBe(second.windowIdentity);

    installShellFetch();
    installScriptedSse();
    render(<App />);

    expect(await screen.findByText(TITLE_A)).toBeVisible();
    expect(await screen.findByText(TITLE_B)).toBeVisible();

    await openSecondWindow();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
  });

  it("已选鲜窗退出后回看板且不自动选兄弟；最后鲜窗退出时裸 SID 卡不得回板", async () => {
    // Windows 原生看板：同 SID 双窗都在场时打开第二窗；随后第二窗退出、第一窗仍在
    // ——B1 语义：详情保留为只读恢复态，不得自动改选同 SID 兄弟。最后第一窗也退出
    // 而扫描未更新时，后端快照仍回上一轮裸代表卡（无 windowIdentity），前端也不得
    // 重新上板或把恢复态换成裸 SID 视图。
    // （用例名沿用 B1 前的旧口径「回看板」；断言已按 B1 改为「保留 + 恢复态」。）
    let currentSessions = dualWindowSessions();
    installShellFetch("windows", () => currentSessions);
    installScriptedSse(dualWindowSessions());
    render(<App />);

    expect(await screen.findByText(TITLE_B)).toBeVisible();
    // 品牌行出现 = /host 已到，平台门（windows）已在客户端可见。
    expect(await screen.findByText("fixture-host")).toBeVisible();
    await openSecondWindow();
    expect(detailHeader()).toHaveTextContent(TITLE_B);

    // B1：第二窗退出、同 SID 兄弟（第一窗）仍在 ⇒ 详情保留为只读恢复态，
    // 不自动改选兄弟；恢复入口出现且详情身份仍是旧窗口。
    currentSessions = singleWindowSessions(WINDOW_A, 101, TITLE_A);
    act(() => {
      boardEvents().emit("snapshot", currentSessions);
    });
    expect(await screen.findByTestId("outbox-reselect-window")).toBeVisible();
    expect(screen.getByTestId("native-window-detached")).toBeVisible();
    expect(screen.getByTestId("detail-back")).toBeInTheDocument();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expect(detailHeader()).not.toHaveTextContent(TITLE_A);
    // 兄弟窗卡只在看板（隐藏容器）里出现，没有被自动选中成详情；原生事件流
    // 也仍按旧窗口身份建流，不按兄弟窗或裸 SID 改流。
    expect(screen.getByText(TITLE_A)).toBeInTheDocument();
    await expectOpenNativeStream(WINDOW_B);

    // 最后一扇鲜窗也退出：后端按进程代际剔除失效窗口的旧扫描代表卡（见后端
    // `retain_b2_board_rows` 回归），快照只剩其它工具。前端不得再自行记忆 SID。
    currentSessions = staleScanSessions();
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockClear();
    act(() => {
      boardEvents().emit("snapshot", currentSessions);
    });

    await waitFor(() => expect(screen.queryByText(STALE_SCAN_TITLE)).not.toBeInTheDocument());
    // 裸 SID 卡不得回板，也不得把恢复态偷换成裸 SID 视图：详情仍保留并停在旧窗口身份。
    expect(screen.getByTestId("detail-back")).toBeInTheDocument();
    expect(screen.getByTestId("outbox-reselect-window")).toBeVisible();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expect(screen.queryByText(STALE_SCAN_TITLE)).not.toBeInTheDocument();

    // 详情关闭后不得改用裸 SID 去读旧终端消息或缺 windowIdentity 的原生视图。
    const requested = fetchMock.mock.calls.map(([input]) => String(input));
    expect(
      requested.filter(
        (url) => url.includes("/session-messages") && url.includes(`session_id=${SESSION_ID}`)
      )
    ).toEqual([]);
    expect(
      requested.filter(
        (url) =>
          url.includes("/opencode/view") &&
          url.includes(`session_id=${SESSION_ID}`) &&
          !url.includes("windowIdentity=")
      )
    ).toEqual([]);
  });

  it("已选有代际裸卡被同 SID 不同代际替换时退出详情，不继续按 SID 读取", async () => {
    const bare = {
      ...windowSession(WINDOW_A, 101, "旧代际裸卡"),
      windowIdentity: undefined,
      windowCreationKey: "10000000000000001",
    };
    let currentSessions: SessionsResponse = {
      hostId: "fixture-host",
      sessions: [bare],
      totalCount: 1,
      waitingCount: 0,
    };
    installShellFetch("windows", () => currentSessions);
    installScriptedSse(currentSessions);
    render(<App />);
    await openWindow("旧代际裸卡");

    const updated = { ...bare, title: "旧代际更新" };
    currentSessions = {
      hostId: "fixture-host",
      sessions: [updated],
      totalCount: 1,
      waitingCount: 0,
    };
    act(() => boardEvents().emit("snapshot", currentSessions));
    await waitFor(() => expect(detailHeader()).toHaveTextContent("旧代际更新"));

    const replacement = { ...bare, title: "新代际裸卡", windowCreationKey: "10000000000000002" };
    currentSessions = {
      hostId: "fixture-host",
      sessions: [replacement],
      totalCount: 1,
      waitingCount: 0,
    };
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockClear();
    act(() => boardEvents().emit("snapshot", currentSessions));
    // B1：旧代际详情保留为只读恢复态（旧裸卡身份未绑 windowIdentity，占位身份
    // 来自 windowCreationKey），不自动跳到新代际裸卡，也不按裸 SID 继续读取。
    expect(await screen.findByTestId("outbox-reselect-window")).toBeVisible();
    expect(screen.getByTestId("native-window-detached")).toBeVisible();
    expect(screen.getByTestId("detail-back")).toBeInTheDocument();
    expect(detailHeader()).toHaveTextContent("旧代际更新");
    expect(detailHeader()).not.toHaveTextContent("新代际裸卡");
    expect(screen.getByText("新代际裸卡")).toBeInTheDocument();
    expect(fetchMock.mock.calls.map(([input]) => String(input)).filter(isBareHistoryUrl)).toEqual(
      []
    );
    expect(
      fetchMock.mock.calls.map(([input]) => String(input)).filter(isUnscopedNativeRead)
    ).toEqual([]);
  });

  it("旧版无代际唯一裸卡更新快照时保留详情", async () => {
    const bare = {
      ...windowSession(WINDOW_A, 101, "旧版裸卡"),
      windowIdentity: undefined,
      windowCreation: undefined,
    };
    let currentSessions: SessionsResponse = {
      hostId: "fixture-host",
      sessions: [bare],
      totalCount: 1,
      waitingCount: 0,
    };
    installShellFetch("windows", () => currentSessions);
    installScriptedSse(currentSessions);
    render(<App />);
    await openWindow("旧版裸卡");

    currentSessions = {
      hostId: "fixture-host",
      sessions: [{ ...bare, title: "旧版裸卡更新" }],
      totalCount: 1,
      waitingCount: 0,
    };
    act(() => boardEvents().emit("snapshot", currentSessions));
    await waitFor(() => expect(detailHeader()).toHaveTextContent("旧版裸卡更新"));
  });

  it("停留第二窗时收到新一轮同 ID 双窗快照，详情仍属第二窗（不被第一窗覆盖）", async () => {
    installShellFetch();
    installScriptedSse();
    render(<App />);
    await openSecondWindow();

    // 基线：看板每拍/SSE 最新快照都会上报给 App；此处模拟同内容的新一轮快照。
    act(() => {
      boardEvents().emit("snapshot", dualWindowSessions());
    });

    // 当前实现按 (agentType, id) 回找，会命中第一张同 id 卡并把 selected 换成第一窗。
    await waitFor(() => expect(detailHeader()).toHaveTextContent(TITLE_B));
    expect(detailHeader()).not.toHaveTextContent(TITLE_A);
  });

  it("同 SID 同 PID 的新代际窗口卡出现时，旧窗详情退出且不自动选新窗或裸 SID", async () => {
    const replacementIdentity = "opaque-window-pid-reused";
    let currentSessions = dualWindowSessions();
    installShellFetch("windows", () => currentSessions);
    installScriptedSse(dualWindowSessions());
    render(<App />);

    expect(await screen.findByText(TITLE_A)).toBeVisible();
    expect(await screen.findByText(TITLE_B)).toBeVisible();
    await openSecondWindow();
    expect(detailHeader()).toHaveTextContent(TITLE_B);

    // 同一 raw SID、同一 pid，但创建时刻不同 ⇒ 新 windowIdentity。旧详情不得
    // 因 pid 相同而改选新代际；新卡只在看板出现，不能自动跳进详情。
    const reused = windowSession(replacementIdentity, 101, "PID 复用新窗");
    reused.windowCreation = 999_999_999;
    currentSessions = {
      hostId: "fixture-host",
      sessions: [reused],
      totalCount: 1,
      waitingCount: 0,
    };
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockClear();
    act(() => {
      boardEvents().emit("snapshot", currentSessions);
    });

    // B1：旧窗详情保留为只读恢复态，不得因 pid 相同而自动改选新代际窗口；
    // 新卡只在看板出现，不能自动跳进详情。
    expect(await screen.findByTestId("outbox-reselect-window")).toBeVisible();
    expect(screen.getByTestId("native-window-detached")).toBeVisible();
    expect(screen.getByTestId("detail-back")).toBeInTheDocument();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expect(detailHeader()).not.toHaveTextContent("PID 复用新窗");
    expect(screen.getByText("PID 复用新窗")).toBeInTheDocument();
    expect(screen.queryByText(TITLE_A)).not.toBeInTheDocument();
    expect(screen.queryByText(TITLE_B)).not.toBeInTheDocument();
    // 恢复态不得借机按裸 SID 读取或缺 windowIdentity 的原生读，也不得换绑到新窗。
    const replacedRequests = fetchMock.mock.calls.map(([input]) => String(input));
    expect(replacedRequests.filter(isBareHistoryUrl)).toEqual([]);
    expect(replacedRequests.filter(isUnscopedNativeRead)).toEqual([]);

    // 最后鲜窗退出：后端已按冻结的 (SID, PID, FILETIME) 剔除同代际裸扫描行。
    // 前端不靠历史 SID/pid 补救，裸 SID 不得回板。
    currentSessions = staleScanSessions();
    act(() => {
      boardEvents().emit("snapshot", currentSessions);
    });
    await waitFor(() => expect(screen.queryByText("PID 复用新窗")).not.toBeInTheDocument());
    expect(screen.queryByText(STALE_SCAN_TITLE)).not.toBeInTheDocument();
  });

  it("切窗后 view REST、原生 SSE、form-result GET 都按当前 windowIdentity 选源，正文/工具/审批/题卡不串", async () => {
    seedAnsweredFormIds();
    installShellFetch("windows");
    installScriptedSse();
    render(<App />);

    expect(await screen.findByText(TITLE_A)).toBeVisible();
    expect(await screen.findByText(TITLE_B)).toBeVisible();

    const fetchMock = vi.mocked(fetch);
    const urlsSinceMount = () => fetchMock.mock.calls.map(([input]) => String(input));

    // 「从打开前记录」：看板挂载完成、尚未进入任何详情时，不得已有原生读，
    // 更不得用共享 raw SID 去读裸历史。
    const beforeOpen = fetchMock.mock.calls.length;
    expect(currentViewUrls()).toEqual([]);
    expect(currentFormUrls()).toEqual([]);
    expect(nativeEventSources()).toEqual([]);
    expect(urlsSinceMount().filter(isBareHistoryUrl)).toEqual([]);

    // 第一窗：view 与 SSE 都只能选甲窗；内容全部是甲窗专属。
    await openWindow(TITLE_A);
    await expectWindowContent(WINDOW_A);
    const streamA = await expectOpenNativeStream(WINDOW_A);
    expectNoWindowContent(WINDOW_A);

    // 甲窗 SSE 推进修订：只允许重读甲窗，内容仍带甲窗标记。
    act(() => streamA.emit("revision", "2"));
    expect(await screen.findByText("甲窗正文·修订2")).toBeVisible();
    expect(screen.queryByText(/乙窗正文/)).not.toBeInTheDocument();
    const viewUrlsAfterARefresh = currentViewUrls();
    expect(viewUrlsAfterARefresh.length).toBeGreaterThanOrEqual(2);
    expect(viewUrlsAfterARefresh.every((url) => urlParam(url, "windowIdentity") === WINDOW_A)).toBe(
      true
    );

    // 切到第二窗：旧 SSE 必须关闭，新 view/SSE/form-result 全部改选乙窗。
    await openWindow(TITLE_B);
    await expectWindowContent(WINDOW_B);
    const streamB = await expectOpenNativeStream(WINDOW_B);
    expect(streamA.closed).toBe(true);
    expectNoWindowContent(WINDOW_B);

    // 旧甲窗流迟到修订不得触发乙窗重读（关闭后的 EventSource 不再分发）。
    const viewCountBeforeStaleEvent = currentViewUrls().length;
    act(() => streamA.emit("revision", "3"));
    await new Promise((resolve) => setTimeout(resolve, 60));
    expect(currentViewUrls()).toHaveLength(viewCountBeforeStaleEvent);

    // 乙窗 SSE 推进修订：只重读乙窗，甲窗正文不得回流。
    act(() => streamB.emit("revision", "2"));
    expect(await screen.findByText("乙窗正文·修订2")).toBeVisible();
    expect(screen.queryByText(/甲窗正文/)).not.toBeInTheDocument();

    // 同 ID 双窗的新一轮看板快照不得把详情覆盖回甲窗。
    act(() => boardEvents().emit("snapshot", dualWindowSessions()));
    await waitFor(() => expect(detailHeader()).toHaveTextContent(TITLE_B));
    expect(screen.getByText("乙窗正文·修订2")).toBeVisible();
    expect(screen.queryByText(/甲窗正文/)).not.toBeInTheDocument();

    // 切回甲窗：view/SSE/form-result 再次选甲窗，乙窗内容不得残留。
    await openWindow(TITLE_A);
    await expectWindowContent(WINDOW_A);
    await expectOpenNativeStream(WINDOW_A);
    expect(screen.queryByText(/乙窗正文/)).not.toBeInTheDocument();

    // 请求面总账（从打开前开始记录）：
    // ① 不得出现共享 raw SID 的旧终端历史；
    // ② view/form/events 一律带 windowIdentity，且 form-result 的 formId 必须属于该窗；
    // ③ 两窗各自至少被实际选过一次，证明不是只靠单窗内容碰巧通过。
    const allUrls = urlsSinceMount();
    expect(allUrls.slice(beforeOpen).filter(isBareHistoryUrl)).toEqual([]);
    expect(allUrls.slice(beforeOpen).filter(isUnscopedNativeRead)).toEqual([]);

    const viewUrls = currentViewUrls();
    expect(new Set(viewUrls.map((url) => urlParam(url, "windowIdentity")))).toEqual(
      new Set([WINDOW_A, WINDOW_B])
    );
    for (const url of viewUrls) {
      expect(urlParam(url, "session_id")).toBe(SESSION_ID);
      expect(isWindowIdentity(urlParam(url, "windowIdentity"))).toBe(true);
    }

    const formUrls = currentFormUrls();
    expect(formUrls.length).toBeGreaterThanOrEqual(2);
    for (const url of formUrls) {
      const identity = urlParam(url, "windowIdentity");
      expect(isWindowIdentity(identity)).toBe(true);
      expect(urlParam(url, "session_id")).toBe(SESSION_ID);
      const formId = decodeURIComponent(
        new URL(url, "http://localhost").pathname.split("/").pop() ?? ""
      );
      expect(formId).toBe(WINDOW_FIXTURES[identity as WindowIdentity].answeredFormId);
    }
    expect(new Set(formUrls.map((url) => urlParam(url, "windowIdentity")))).toEqual(
      new Set([WINDOW_A, WINDOW_B])
    );

    const sseUrls = nativeEventSources().map((source) => source.url);
    expect(sseUrls.length).toBeGreaterThanOrEqual(2);
    for (const url of sseUrls) {
      expect(urlParam(url, "session_id")).toBe(SESSION_ID);
      expect(isWindowIdentity(urlParam(url, "windowIdentity"))).toBe(true);
    }
    expect(new Set(sseUrls.map((url) => urlParam(url, "windowIdentity")))).toEqual(
      new Set([WINDOW_A, WINDOW_B])
    );
    expect(screen.queryByText(BARE_HISTORY_TEXT)).not.toBeInTheDocument();
    expect(screen.queryByText("裸 SID 答案")).not.toBeInTheDocument();
  }, 20_000);

  it("同一窗口连续两轮绑定换代都自动只读恢复：第二次 stale 不卡死、保窗且零写零跨窗", async () => {
    // G1 review 红灯（真实链路 App → SessionDetail → MessageComposer → OpenCodeNativePanel
    // → useOpenCodeNative）：`staleRecoveredRef` 是页面级「单次自动恢复」闸，第一轮
    // stale 成功采纳新 token 后必须复位。否则同一 windowIdentity 的第二次换代会被
    // 误判成「本页已恢复过」，页面停在旧正文 + OC_BINDING_STALE 横幅，无法回到当前窗。
    const binding = { token: "bind-b-1", revision: 1 };
    const viewReads: Array<{ identity: string | null; expectedBinding: string | null }> = [];
    installShellFetch("windows", dualWindowSessions, (identity, expectedBinding) => {
      viewReads.push({ identity, expectedBinding });
      // 带旧 token 的读取一律 409（真实后端换代语义）；只有无绑定读取能发现当前代际。
      if (expectedBinding !== null && expectedBinding !== binding.token) {
        return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
      }
      return Response.json({
        ...windowNativeView(identity, binding.revision),
        bindingToken: binding.token,
        // 同目录同服务：自动恢复只换代际，目标不漂移，更不换窗。
        directory: "/tmp/opencode-same-id",
      });
    });
    installScriptedSse();
    render(<App />);

    expect(await screen.findByText(TITLE_B)).toBeVisible();
    await openSecondWindow();
    expect(detailHeader()).toHaveTextContent(TITLE_B);

    // 第一轮换代：旧绑定读取 → 409 → 无绑定只读恢复 → token2。
    binding.token = "bind-b-2";
    binding.revision = 2;
    const firstStream = await expectOpenNativeStream(WINDOW_B, "bind-b-1");
    act(() => firstStream.emit("revision", "2"));
    expect(await screen.findByText("乙窗正文·修订2")).toBeVisible();
    expect(screen.queryByTestId("native-load-error")).not.toBeInTheDocument();
    const secondStream = await expectOpenNativeStream(WINDOW_B, "bind-b-2");

    // 第二轮换代（同一 windowIdentity）：token2 → 409 → 必须再次无绑定只读恢复 → token3。
    // 当前实现成功后不复位 staleRecoveredRef，这里不会发出第三次无绑定读取（红灯）。
    binding.token = "bind-b-3";
    binding.revision = 3;
    act(() => secondStream.emit("revision", "3"));
    // 前置钉约：第二次 stale 读取本身必须发生，且仍限定第二窗、携带第二轮旧 token。
    // 否则下面的红灯可能来自「事件没到」而不是「恢复闸没复位」。
    expect(viewReads.at(-1)).toEqual({
      identity: WINDOW_B,
      expectedBinding: "bind-b-2",
    });

    await waitFor(
      () => {
        expect(viewReads.filter((read) => read.expectedBinding === null)).toHaveLength(3);
      },
      { timeout: 3_000 }
    );

    // 第二轮恢复落地后：界面与请求面都必须仍是第二窗，且不得借恢复重入写或换窗。
    expect(await screen.findByText("乙窗正文·修订3")).toBeVisible();
    expect(screen.queryByTestId("native-load-error")).not.toBeInTheDocument();
    expect(screen.queryByTestId("native-reselect")).not.toBeInTheDocument();
    expect(detailHeader()).toHaveTextContent(TITLE_B);
    expectNoWindowContent(WINDOW_B);

    expect(viewReads).toEqual([
      { identity: WINDOW_B, expectedBinding: null }, // 首读
      { identity: WINDOW_B, expectedBinding: "bind-b-1" }, // 第一轮 stale
      { identity: WINDOW_B, expectedBinding: null }, // 第一轮无绑定恢复
      { identity: WINDOW_B, expectedBinding: "bind-b-2" }, // 第二轮 stale
      { identity: WINDOW_B, expectedBinding: null }, // 第二轮无绑定恢复（当前实现缺此项）
    ]);

    // 自动恢复是纯只读：无原生路由/动作/旧发送写（不重入写），也无甲窗读取或流。
    const nativeWriteCalls = vi.mocked(fetch).mock.calls.filter(([input, init]) => {
      const method = ((init?.method ?? "GET") as string).toUpperCase();
      const url = String(input);
      return method !== "GET" && (url.includes("/opencode/") || url.includes("/session-send"));
    });
    expect(nativeWriteCalls.map(([input]) => String(input))).toEqual([]);
    expect(nativeEventSources().every((source) => streamIdentity(source) === WINDOW_B)).toBe(true);
    await expectOpenNativeStream(WINDOW_B, "bind-b-3");
  }, 20_000);
});

describe("逐窗文件", () => {
  const path = "notes.txt ";
  function list() {
    return Response.json({
      hostId: "fixture-host",
      files: [{ path, lastSeq: 1, lastTs: null, hits: 1, modified: false }],
      truncated: false,
    });
  }
  function calls(type: string) {
    return vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes(type));
  }
  function expectBound(type: string) {
    const call = calls(type).at(-1)!;
    expect(urlParam(String(call[0]), "windowIdentity")).toBe(WINDOW_B);
    expect(urlParam(String(call[0]), "session_id")).toBe(SESSION_ID);
    expect(urlParam(String(call[0]), "expected_host_id")).toBe("fixture-host");
    const binding = WINDOW_FIXTURES[WINDOW_B].bindingToken;
    expect(new Headers(call[1]?.headers).get("x-opencode-expected-binding") === binding).toBe(true);
    expect(String(call[0]).includes(binding)).toBe(false);
  }
  it("外壳仅详情从已绑定清单打开文件，保留末尾空格", async () => {
    installShellFetch("darwin", dualWindowSessions, undefined, (url) =>
      url.includes("/session-files")
        ? list()
        : url.includes("/file?")
          ? Response.json({ content: "取到原文件", mime: "text/plain" })
          : undefined
    );
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    await screen.findByText("乙窗正文");
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    fireEvent.click(await screen.findByTestId("sheet-tab-files"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByText("取到原文件");
    expectBound("/session-files");
    expectBound("/file?");
    expect(urlParam(String(calls("/file?")[0][0]), "path")).toBe(path);
  });

  it.each(["", "  ", undefined])("非法窗或只有绑定不退裸 SID (%s)", async (windowIdentity) => {
    installShellFetch();
    const identity = { agentType: "opencode", expectedHostId: "fixture-host" };
    const opts = { windowIdentity, expectedBinding: "known" };
    await expect(
      fetchSessionFiles("opencode", SESSION_ID, 200, { ...identity, ...opts })
    ).rejects.toMatchObject({ status: 409 });
    await expect(fetchFile(SESSION_ID, path, { identity, ...opts })).rejects.toMatchObject({
      status: 409,
    });
    expect(fetch).not.toHaveBeenCalled();
  });

  it("逐窗冲突与换机分诊，旧历史仍可读", async () => {
    let error = "OC_BINDING_STALE";
    installShellFetch("darwin", dualWindowSessions, undefined, (url) =>
      url.includes("/session-files")
        ? error
          ? Response.json({ error }, { status: 409 })
          : list()
        : undefined
    );
    const opts = { windowIdentity: WINDOW_B, expectedHostId: "fixture-host" };
    await expect(fetchSessionFiles("opencode", SESSION_ID, 200, opts)).rejects.toMatchObject({
      status: 409,
      message: "window_changed",
    });
    error = "host_changed";
    await expect(fetchSessionFiles("opencode", SESSION_ID, 200, opts)).rejects.toMatchObject({
      status: 409,
      message: "host_changed",
    });
    error = "";
    expect(
      (await fetchSessionFiles("opencode", SESSION_ID, 200, { expectedHostId: "fixture-host" }))
        .files
    ).toHaveLength(1);
  });

  it("原生附件按原窗绑定读取，失联立即关闭，复联不能重投", async () => {
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) =>
        Response.json({
          ...windowNativeView(id, 1),
          files: { "0": [{ name: path, mime: "text/plain", size: 1, previewPath: path }] },
        }),
      (url) =>
        url.includes("/file?")
          ? Response.json({ content: "已读附件", mime: "text/plain" })
          : undefined
    );
    vi.stubGlobal("EventSource", MockEventSource);
    const detail = (windowDetached: boolean) => (
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
        windowDetached={windowDetached}
      />
    );
    const ui = render(detail(false));
    fireEvent.click(await screen.findByTestId("native-file-preview"));
    await screen.findByText("已读附件");
    ui.rerender(detail(true));
    expect(screen.queryByTestId("native-file-preview-overlay")).toBeNull();
    ui.rerender(detail(false));
    expect(screen.queryByTestId("native-file-preview")).toBeNull();
    expect(calls("/file?")).toHaveLength(1);
    expectBound("/file?");
  });

  it("同窗换绑不复用原点击或迟到的预览", async () => {
    let changed = false;
    let finish!: (response: Response) => void;
    const delayed = new Promise<Response>((resolve) => {
      finish = resolve;
    });
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id, binding) => {
        if (changed && binding === WINDOW_FIXTURES[id].bindingToken)
          return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
        return Response.json({
          ...windowNativeView(id, changed ? 2 : 1),
          directory: "/project",
          ...(changed ? { bindingToken: "next" } : {}),
        });
      },
      (url) =>
        url.includes("/session-files")
          ? list()
          : url.includes("/file?")
            ? calls("/file?").length === 1
              ? delayed
              : Response.json({ content: "已明确重选", mime: "text/plain" })
            : undefined
    );
    vi.stubGlobal("EventSource", MockEventSource);
    render(
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
      />
    );
    await screen.findByText("乙窗正文");
    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByTestId("file-preview");
    changed = true;
    fireEvent.click(screen.getByTestId("detail-refresh"));
    await screen.findByText("乙窗正文·修订2");
    await act(async () => finish(Response.json({ content: "旧内容", mime: "text/plain" })));
    expect(screen.queryByTestId("file-preview")).toBeNull();
    expect(screen.queryByText("旧内容")).toBeNull();
    expect(calls("/file?")).toHaveLength(1);
    expectBound("/file?");
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByText("已明确重选");
    expect(
      new Headers(calls("/file?").at(-1)?.[1]?.headers).get("x-opencode-expected-binding") ===
        "next"
    ).toBe(true);
  });

  it("原生同一路径两条正式消息，点第二条后只定位第二条，清单外链接不可打开", async () => {
    const file = "/project/notes.txt";
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) =>
        Response.json({
          ...windowNativeView(id, 1),
          directory: "/project",
          messages: [0, 1].map((seq) => ({
            seq,
            role: "assistant",
            kind: "assistant",
            content: `[原文${seq}](${file}) [未知](/project/other.txt)`,
            collapsed: false,
            ts: 1,
          })),
          messageIds: { "0": "original", "1": "second" },
        }),
      (url) =>
        url.includes("/session-files")
          ? Response.json({
              hostId: "fixture-host",
              files: [{ path: file, lastSeq: 1, lastTs: null, hits: 2, modified: false }],
            })
          : url.includes("/file?")
            ? Response.json({ content: "消息文件", mime: "text/plain" })
            : undefined
    );
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    await waitFor(() => expect(screen.getAllByTestId("doc-link")).toHaveLength(2));
    fireEvent.click(screen.getAllByTestId("doc-link")[1]);
    await screen.findByText("消息文件");
    expectBound("/file?");
    expect(screen.getByTestId("file-preview")).toHaveAttribute(
      "data-artifact-message-id",
      "second"
    );
    fireEvent.click(screen.getByTestId("preview-locate"));
    await waitFor(() =>
      expect(screen.getByTestId("native-msg-1")).toHaveAttribute("data-jump-hit", "true")
    );
    expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
  });

  it("重选预览和提交后回执核对期间点顶栏刷新，结束也不补读旧目标", async () => {
    let changed = false;
    let finishPreview!: (r: Response) => void;
    let finishReceipt!: (r: Response) => void;
    const preview = new Promise<Response>((resolve) => {
      finishPreview = resolve;
    });
    const receipt = new Promise<Response>((resolve) => {
      finishReceipt = resolve;
    });
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id, binding) => {
        if (changed && binding)
          return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
        return Response.json({
          ...windowNativeView(changed ? WINDOW_A : id, 1),
          directory: "/project",
          readCapabilities: { reselect: true },
        });
      },
      (url) =>
        url.includes("/route/preview?")
          ? preview
          : url.includes("/route/native/status?")
            ? receipt
            : url.endsWith("/route/native")
              ? Response.json({}, { status: 503 })
              : undefined
    );
    vi.stubGlobal("confirm", () => true);
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    await screen.findByText("乙窗正文");
    changed = true;
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    fireEvent.click(await screen.findByTestId("native-reselect"));
    expect(calls("/route/preview?")).toHaveLength(1);
    const before = currentViewUrls().length;
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    expect(currentViewUrls()).toHaveLength(before);
    await act(async () =>
      finishPreview(
        Response.json({
          sessionId: SESSION_ID,
          candidate: {
            sessionId: SESSION_ID,
            directory: "/project",
            serviceId: "new",
            pid: 2,
            startedAtMs: 1,
            bindingToken: "candidate",
          },
          expiresAtMs: 100,
          previewToken: "mock",
        })
      )
    );
    const status = calls("/route/native/status?");
    expect(status).toHaveLength(1);
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    expect(currentViewUrls()).toHaveLength(before);
    await act(async () =>
      finishReceipt(
        Response.json({
          sessionId: SESSION_ID,
          requestId: urlParam(String(status[0][0]), "requestId"),
          state: "not_applied",
        })
      )
    );
    expect(currentViewUrls()).toHaveLength(before);
    expect(calls("/route/native").filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });

  it("绑定陈旧的清单不能保留已显示的预览，暂时失败后仍能手动恢复", async () => {
    let status = 200;
    installShellFetch("darwin", dualWindowSessions, undefined, (url) =>
      url.includes("/session-files")
        ? status === 200
          ? list()
          : Response.json(
              { error: status === 409 ? "OC_BINDING_STALE" : "OC_READ_BUSY" },
              { status }
            )
        : url.includes("/file?")
          ? Response.json({ content: "窗口内容", mime: "text/plain" })
          : undefined
    );
    vi.stubGlobal("EventSource", MockEventSource);
    render(
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
      />
    );
    await screen.findByText("乙窗正文");
    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByText("窗口内容");
    for (const next of [409, 503, 200]) {
      status = next;
      await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
      expect(screen.queryByText("窗口内容")).toBeNull();
      expect(calls("/file?")).toHaveLength(1);
      if (next === 409)
        expect(screen.getByText(i18n.t("mobile.preview.errWindowChanged"))).toBeInTheDocument();
    }
    await screen.findByTestId("file-row-0-open");
    expectBound("/session-files");
  });

  it.each([true, false])(
    "工作区切窗重挂须先核实绑定，邻窗失联不影响原窗，原窗换绑=%s",
    async (changeBinding) => {
      let changed = false;
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) =>
          Response.json({
            ...windowNativeView(id, 1),
            ...(changed ? { bindingToken: "new-binding" } : {}),
          }),
        (url) =>
          url.includes("/session-files")
            ? list()
            : url.includes("/file?")
              ? Response.json({ content: "重挂前", mime: "text/plain" })
              : undefined
      );
      installScriptedSse();
      render(<App />);
      await openSecondWindow();
      await screen.findByText("乙窗正文");
      fireEvent.click(screen.getByTestId("layout-control"));
      fireEvent.click(screen.getByTestId("layout-option-c"));
      fireEvent.click(await screen.findByTestId("file-row-0-open"));
      await screen.findByText("重挂前");
      fireEvent.click(screen.getByTestId("detail-back"));
      await openWindow(TITLE_A);
      await screen.findByText("甲窗正文");
      const board = boardEvents();
      act(() => {
        board.emit("snapshot", singleWindowSessions(WINDOW_B, 101, TITLE_B));
        board.emit("snapshot", dualWindowSessions());
      });
      expect(screen.getByTestId("native-window-stale")).toBeInTheDocument();
      changed = changeBinding;
      await openSecondWindow();
      await screen.findByText("乙窗正文");
      if (changeBinding) {
        expect(calls("/file?")).toHaveLength(1);
        expect(screen.queryByTestId("file-preview")).toBeNull();
      } else {
        await screen.findByText("重挂前");
        expect(calls("/file?")).toHaveLength(2);
        expectBound("/file?");
      }
    }
  );

  it("快速失联复联清除列表、旧弹层和图片 URL，只在原窗重读后恢复清单", async () => {
    const revoke = vi.fn();
    vi.stubGlobal(
      "URL",
      Object.assign(class extends URL {}, {
        createObjectURL: () => "blob:owned",
        revokeObjectURL: revoke,
      })
    );
    const bytes = Uint8Array.from(
      atob(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
      ),
      (c) => c.charCodeAt(0)
    );
    installShellFetch("darwin", dualWindowSessions, undefined, (url) =>
      url.includes("/session-files")
        ? list()
        : url.includes("/file?")
          ? new Response(bytes, { headers: { "content-type": "image/png" } })
          : undefined
    );
    vi.stubGlobal("EventSource", MockEventSource);
    const detail = (epoch: number) => (
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
        windowReadEpoch={epoch}
      />
    );
    const ui = render(detail(0));
    await screen.findByText("乙窗正文");
    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByTestId("preview-image");
    const before = calls("/session-files").length;
    ui.rerender(detail(1));
    expect(screen.queryByTestId("preview-image")).toBeNull();
    expect(screen.queryByTestId("file-row-0-open")).toBeNull();
    expect(revoke).toHaveBeenCalledWith("blob:owned");
    expect(calls("/session-files")).toHaveLength(before);
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
    await screen.findByTestId("file-row-0-open");
    expect(calls("/file?")).toHaveLength(1);
    expectBound("/session-files");
  });

  it.each([1, 2])("外壳树打开只定位唯一正式原文，当前同路径出现 %i 次", async (count) => {
    const file = "/project/unique.txt";
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) =>
        Response.json({
          ...windowNativeView(id, 1),
          directory: "/project",
          messages: Array.from({ length: count }, (_, seq) => ({
            seq,
            role: "assistant",
            kind: "assistant",
            content: `正文路径 ${file}`,
            collapsed: false,
            ts: 1,
          })),
          messageIds: { "0": "original", "1": "second" },
        }),
      (url) =>
        url.includes("/session-files")
          ? Response.json({
              hostId: "fixture-host",
              files: [{ path: file, lastSeq: 1, lastTs: null, hits: count, modified: false }],
            })
          : url.includes("/file?")
            ? Response.json({ content: "树文件", mime: "text/plain" })
            : undefined
    );
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    await screen.findByTestId("native-msg-0");
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByText("树文件");
    expect(screen.getByTestId("file-preview")).not.toHaveAttribute("data-artifact-message-id");
    fireEvent.click(screen.getByTestId("preview-locate"));
    if (count === 2) {
      expect(await screen.findByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
      expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
      return;
    }
    await waitFor(() =>
      expect(screen.getByTestId("native-msg-0")).toHaveAttribute("data-jump-hit", "true")
    );
    fireEvent.click(screen.getByTestId("file-link"));
    await screen.findByText("树文件");
    expect(calls("/file?")).toHaveLength(2);
    expectBound("/file?");
    expect(screen.getByTestId("file-preview")).toHaveAttribute(
      "data-artifact-message-id",
      "original"
    );
  });

  function fileView(id: WindowIdentity, revision = 1) {
    return Response.json({
      ...windowNativeView(id, revision),
      directory: "/project",
      files: { "0": [{ name: path, mime: "text/plain", size: 1, previewPath: path }] },
    });
  }
  function renderFileDetail() {
    vi.stubGlobal("EventSource", MockEventSource);
    return render(
      <SessionDetail
        expectedHostId="fixture-host"
        session={windowSession(WINDOW_B, 101, TITLE_B)}
        onBack={() => {}}
      />
    );
  }
  async function openTree() {
    fireEvent.click(screen.getByTestId("file-panel-button"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
  }
  function textFile() {
    return Response.json({ content: "原窗文件正文", mime: "text/plain" });
  }
  async function refreshDetail() {
    await act(async () => fireEvent.click(screen.getByTestId("detail-refresh")));
  }

  it("原窗确认 stale 后恢复失败，保留正文但禁用旧清单及附件，手动读成功恢复", async () => {
    let stale = false;
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id, binding) =>
        stale
          ? Response.json(
              { error: binding ? "OC_BINDING_STALE" : "internal" },
              { status: binding ? 409 : 500 }
            )
          : fileView(id),
      (url) =>
        url.includes("/session-files") ? list() : url.includes("/file?") ? textFile() : undefined
    );
    renderFileDetail();
    await screen.findByText("乙窗正文");
    await openTree();
    await screen.findByText("原窗文件正文");
    stale = true;
    await refreshDetail();
    await screen.findByTestId("native-load-error");
    expect(screen.getByText("乙窗正文")).toBeInTheDocument();
    const count = calls("/session-files").length;
    await refreshDetail();
    expect(calls("/session-files")).toHaveLength(count);
    expect(screen.queryByTestId("native-file-preview")).toBeNull();
    expect(screen.queryByTestId("file-row-0-open")).toBeNull();
    expect(screen.queryByTestId("file-preview")).toBeNull();
    stale = false;
    await refreshDetail();
    await screen.findByTestId("native-file-preview");
    await screen.findByTestId("file-row-0-open");
    expect(calls("/file?")).toHaveLength(1);
    expectBound("/session-files");
  });

  it("清单明确撤权时同窗已打开的单文件与附件一并退出", async () => {
    let revoked = false;
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) => fileView(id),
      (url) =>
        url.includes("/session-files")
          ? revoked
            ? Response.json({ error: "forbidden" }, { status: 403 })
            : list()
          : url.includes("/file?")
            ? textFile()
            : undefined
    );
    renderFileDetail();
    await screen.findByText("乙窗正文");
    await openTree();
    await screen.findByTestId("preview-code");
    fireEvent.click(screen.getByTestId("native-file-preview"));
    await screen.findByTestId("native-file-preview-text");
    revoked = true;
    await refreshDetail();
    expect(screen.queryByTestId("native-file-preview-overlay")).toBeNull();
    expect(screen.queryByTestId("file-preview")).toBeNull();
    expect(screen.queryByTestId("file-row-0-open")).toBeNull();
    expect(screen.getByText(i18n.t("mobile.preview.errDeviceRevoked"))).toBeVisible();
  });

  it.each([
    [409, "OC_BINDING_STALE", "errWindowChanged"],
    [409, "host_changed", "errHostChanged"],
    [403, "forbidden", "errDeviceRevoked"],
  ] as const)("单文件失效 %s %s 清除当前预览及原生附件读取入口", async (status, error, key) => {
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) => fileView(id),
      (url) =>
        url.includes("/session-files")
          ? list()
          : url.includes("/file?")
            ? Response.json({ error }, { status })
            : undefined
    );
    renderFileDetail();
    await screen.findByText("乙窗正文");
    await openTree();
    await waitFor(() => expect(screen.queryByTestId("file-preview")).toBeNull());
    expect(screen.queryByTestId("preview-retry")).toBeNull();
    expect(screen.queryByTestId("preview-locate")).toBeNull();
    expect(screen.queryByTestId("native-file-preview")).toBeNull();
    expect(screen.getByText(i18n.t(`mobile.preview.${key}`))).toBeVisible();
    expect(calls("/file?")).toHaveLength(1);
  });
  it.each([
    "not_found",
    "permission_denied",
    "not_file",
    "sensitive",
    "io",
    "too_large",
    "image_dimensions_unknown",
    "image_pixel_budget",
  ])("文件自身 403 %s 不误报设备失权", async (error) => {
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) => fileView(id),
      (url) =>
        url.includes("/session-files")
          ? list()
          : url.includes("/file?")
            ? Response.json({ error }, { status: 403 })
            : undefined
    );
    renderFileDetail();
    await screen.findByText("乙窗正文");
    await openTree();
    await screen.findByTestId("preview-error");
    expect(screen.getByTestId("native-file-preview")).toBeInTheDocument();
    await act(async () => fireEvent.click(screen.getByTestId("preview-back-list")));
    expect(screen.getByTestId("file-row-0-open")).toBeInTheDocument();
  });

  it.each(["host_unverified", "OC_READ_BUSY"])(
    "附件暂错 %s 可原目标重读，随后换机关闭同窗预览",
    async (error) => {
      let response = () => Response.json({ error }, { status: 503 });
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) => fileView(id),
        (url) =>
          url.includes("/session-files") ? list() : url.includes("/file?") ? response() : undefined
      );
      renderFileDetail();
      await screen.findByText("乙窗正文");
      fireEvent.click(screen.getByTestId("native-file-preview"));
      const failure = await screen.findByTestId("native-file-preview-error");
      expect(failure).toHaveTextContent(
        i18n.t(
          error === "host_unverified"
            ? "mobile.preview.errHostUnverified"
            : "mobile.preview.errReadBusy"
        )
      );
      response = textFile;
      fireEvent.click(screen.getByTestId("native-file-preview-retry"));
      await screen.findByTestId("native-file-preview-text");
      expectBound("/file?");
      fireEvent.click(screen.getByTestId("native-file-preview-close"));
      await openTree();
      await screen.findByTestId("preview-code");
      response = () => Response.json({ error: "host_changed" }, { status: 409 });
      fireEvent.click(screen.getByTestId("native-file-preview"));
      await waitFor(() => expect(screen.queryByTestId("file-preview")).toBeNull());
      expect(screen.queryByTestId("native-file-preview-overlay")).toBeNull();
      expect(screen.getByText(i18n.t("mobile.preview.errHostChanged"))).toBeVisible();
    }
  );

  it.each(["离线", "视图失败"])(
    "返回看板后原窗口 %s 不自动打开旧路径，可从清单显式打开",
    async (kind) => {
      let failed = false;
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) => (failed ? Response.json({ error: "internal" }, { status: 500 }) : fileView(id)),
        (url) =>
          url.includes("/session-files") ? list() : url.includes("/file?") ? textFile() : undefined
      );
      installScriptedSse();
      render(<App />);
      await openSecondWindow();
      await screen.findByText("乙窗正文");
      fireEvent.click(screen.getByTestId("layout-control"));
      fireEvent.click(screen.getByTestId("layout-option-c"));
      fireEvent.click(await screen.findByTestId("file-row-0-open"));
      await screen.findByTestId("preview-code");
      fireEvent.click(screen.getByTestId("detail-back"));
      fireEvent.click(screen.getByTestId("detail-back"));
      if (kind === "离线") {
        const board = boardEvents();
        act(() => {
          board.emit("snapshot", singleWindowSessions(WINDOW_A, 101, TITLE_A));
          board.emit("snapshot", dualWindowSessions());
        });
      } else failed = true;
      await openSecondWindow();
      await screen.findByTestId(failed ? "native-load-error" : "native-msg-0");
      fireEvent.click(screen.getByTestId("layout-control"));
      fireEvent.click(screen.getByTestId("layout-option-c"));
      expect(calls("/file?")).toHaveLength(1);
      if (failed) {
        expect(screen.getByText(i18n.t("mobile.preview.verifyOriginal"))).toBeVisible();
        fireEvent.click(screen.getByTestId("sheet-tab-files"));
      }
      fireEvent.click(await screen.findByTestId("file-row-0-open"));
      await screen.findByTestId("preview-code");
      expect(calls("/file?")).toHaveLength(2);
    }
  );

  async function openMessages(
    contents: () => string[],
    ids: Record<string, string>,
    files: { path: string; fileKey?: string }[],
    directory = "/project",
    firstThinking = false,
    kinds?: string[]
  ) {
    vi.stubGlobal("innerWidth", 390);
    installShellFetch(
      "darwin",
      dualWindowSessions,
      (id) =>
        Response.json({
          ...windowNativeView(id, 1),
          directory,
          messages: contents().map((content, seq) => ({
            seq,
            role: "assistant",
            kind: kinds?.[seq] ?? (firstThinking && seq === 0 ? "thinking" : "assistant"),
            content,
            ts: 1,
            collapsed: false,
          })),
          messageIds: ids,
        }),
      (url) =>
        url.includes("/session-files")
          ? Response.json({
              hostId: "fixture-host",
              files: files.map((item) => ({
                ...item,
                lastTs: null,
                lastSeq: 1,
                hits: 1,
                modified: false,
              })),
            })
          : url.includes("/file?")
            ? textFile()
            : undefined
    );
    installScriptedSse();
    render(<App />);
    await openSecondWindow();
    await screen.findByTestId("native-msg-0");
  }
  async function showTree() {
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    await screen.findByTestId("preview-code");
  }

  it("显式点缺少原生消息 ID 的相同链接，不继承上一次的正式消息地址", async () => {
    await openMessages(() => ["notes.txt", "notes.txt"], { "0": "first" }, [{ path: "notes.txt" }]);
    const links = await screen.findAllByTestId("file-link");
    fireEvent.click(links[0]);
    await screen.findByTestId("preview-code");
    expect(screen.getByTestId("file-preview")).toHaveAttribute("data-artifact-message-id", "first");
    fireEvent.click(screen.getByTestId("detail-back"));
    fireEvent.click(screen.getAllByTestId("file-link")[1]);
    await screen.findByTestId("preview-code");
    expect(screen.getByTestId("file-preview")).not.toHaveAttribute("data-artifact-message-id");
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(screen.getByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
    expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
  });

  it("一个原生 ID 同时投影思考与正文时按唯一链接定位正文行", async () => {
    await openMessages(
      () => ["思考", "读 notes.txt"],
      { "0": "shared", "1": "shared" },
      [{ path: "notes.txt" }],
      "/project",
      true
    );
    await showTree();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(screen.getByTestId("native-msg-1")).toHaveAttribute("data-jump-hit", "true");
    expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
  });

  it.each(["消失", "同 ID 重复"])("单栏定位时原链接%s，保留可见提示和返回入口", async (reason) => {
    let changed = false;
    await openMessages(
      () => (changed ? (reason === "消失" ? ["更新"] : ["notes.txt", "notes.txt"]) : ["notes.txt"]),
      { "0": "same", "1": "same" },
      [{ path: "notes.txt" }]
    );
    fireEvent.click(await screen.findByTestId("file-link"));
    await screen.findByTestId("preview-code");
    changed = true;
    await refreshDetail();
    await screen.findByTestId(reason === "消失" ? "native-msg-0" : "native-msg-1");
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(await screen.findByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
    expect(screen.getByTestId("file-preview")).toBeVisible();
    expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
  });

  it("逐窗正文和思考只链接独立完整路径，不截别的目录、扩展名和前后字符", async () => {
    const content =
      "xnotes.txt /other/notes.txt notes.txt.bak C:\\other\\notes.txt notes.txt2 notes.txt";
    await openMessages(
      () => [content, content],
      { "0": "thinking", "1": "assistant" },
      [{ path: "notes.txt" }],
      "/project",
      true
    );
    if (!within(screen.getByTestId("native-msg-0")).queryByText(/xnotes/))
      fireEvent.click(screen.getByTestId("native-msg-0-toggle"));
    for (const seq of [1, 0]) {
      expect(
        within(screen.getByTestId(`native-msg-${seq}`)).getAllByTestId("file-link")
      ).toHaveLength(1);
    }
  });

  it.each([
    ["/project", "/project/notes.txt", "/project/notes.txt", "notes.txt"],
    ["/project ", "/project /a b.txt ", "/project /a b.txt ", "a%20b.txt%20"],
    ["C:\\Project", "C:\\Project\\notes.txt", "c:/project/notes.txt", "./notes.txt"],
    ["/project", "notes.txt", "/project/notes.txt", "/project/notes.txt"],
  ])(
    "原生目录与清单键印证 Markdown 路径 %s %s，树反查与正文同源",
    async (directory, original, fileKey, href) => {
      await openMessages(
        () => [`[报告](${href}#line)`],
        { "0": "source" },
        [{ path: original, fileKey }],
        directory
      );
      await showTree();
      fireEvent.click(screen.getByTestId("preview-locate"));
      expect(screen.getByTestId("native-msg-0")).toHaveAttribute("data-jump-hit", "true");
      fireEvent.click(screen.getByTestId("doc-link"));
      await screen.findByTestId("preview-code");
      expect(calls("/file?").map(([url]) => urlParam(String(url), "path"))).toEqual([
        original,
        original,
      ]);
      expectBound("/file?");
    }
  );

  it.each([
    [{ path: "/project/notes.txt", fileKey: "/other/notes.txt" }],
    [{ path: "/other/notes.txt", fileKey: "/project/notes.txt" }],
    [{ path: "/project/notes.txt" }],
    [
      { path: "/project/notes.txt", fileKey: "/project/notes.txt" },
      { path: "/project/./notes.txt", fileKey: "/project/notes.txt" },
    ],
  ])("列表键、目录或路径互相冲突不代入相对链接 %j", async (...items) => {
    await openMessages(() => ["[报告](notes.txt)"], { "0": "source" }, items);
    await screen.findByTestId("doc-link-readonly");
    expect(screen.queryByTestId("doc-link")).toBeNull();
    expect(calls("/file?")).toHaveLength(0);
  });

  it.each([403, 404, 409])(
    "视图 %i 后再 500 不能使旧原窗文件恢复，明确成功才恢复",
    async (initial) => {
      let status = 200;
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) =>
          status === 200
            ? fileView(id)
            : Response.json(
                {
                  error:
                    status === 409
                      ? "OC_GENERATION_MISMATCH"
                      : status === 403
                        ? "forbidden"
                        : "failed",
                },
                { status }
              ),
        (url) =>
          url.includes("/session-files") ? list() : url.includes("/file?") ? textFile() : undefined
      );
      renderFileDetail();
      await screen.findByTestId("native-file-preview");
      fireEvent.click(screen.getByTestId("file-panel-button"));
      await screen.findByTestId("file-row-0-open");
      status = initial;
      await refreshDetail();
      expect(screen.queryByTestId("native-file-preview")).toBeNull();
      const before = calls("/session-files").length;
      status = 500;
      await refreshDetail();
      expect(screen.queryByTestId("native-file-preview")).toBeNull();
      expect(calls("/session-files")).toHaveLength(before);
      status = 200;
      await refreshDetail();
      await screen.findByTestId("native-file-preview");
      await screen.findByTestId("file-row-0-open");
      expectBound("/session-files");
    }
  );
  it.each(["清单", "单文件"])(
    "%s 已拒绝后读忙、主机暂不可核或断链不解除附件禁用",
    async (source) => {
      let phase = "normal";
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) => fileView(id),
        (url) => {
          if (url.includes("/file?"))
            return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
          if (!url.includes("/session-files")) return;
          if (phase === "normal") return list();
          if (phase === "offline") return Promise.reject(new Error("offline"));
          return Response.json({ error: phase }, { status: phase === "forbidden" ? 403 : 503 });
        }
      );
      renderFileDetail();
      await screen.findByTestId("native-file-preview");
      fireEvent.click(screen.getByTestId("file-panel-button"));
      const row = await screen.findByTestId("file-row-0-open");
      if (source === "清单") {
        phase = "forbidden";
        await refreshDetail();
      } else await act(async () => fireEvent.click(row));
      expect(screen.queryByTestId("native-file-preview")).toBeNull();
      for (phase of ["OC_READ_BUSY", "host_unverified", "offline"]) {
        await refreshDetail();
        expect(screen.queryByTestId("native-file-preview")).toBeNull();
        expect(screen.queryByTestId("file-row-0-open")).toBeNull();
      }
      phase = "normal";
      await refreshDetail();
      await screen.findByTestId("native-file-preview");
      await screen.findByTestId("file-row-0-open");
      expect(calls("/file?")).toHaveLength(source === "清单" ? 0 : 1);
    }
  );

  it.each([
    ["文件", null],
    ["附件", null],
    ["清单", null],
    ["文件", '{"error":'],
    ["附件", '{"error":"unknown"}'],
    ["附件", '{"error":"forbidden","reasonCode":"not_file"}'],
  ] as const)(
    "逐窗%s收到无法核实的 403（%s），清除同窗图片与旧操作，不冒充全局撤权",
    async (source, body) => {
      const revoke = vi.fn();
      vi.stubGlobal(
        "URL",
        Object.assign(class extends URL {}, {
          createObjectURL: () => "blob:owned",
          revokeObjectURL: revoke,
        })
      );
      const bytes = Uint8Array.from(
        atob(
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
        ),
        (c) => c.charCodeAt(0)
      );
      let deny = false;
      installShellFetch(
        "darwin",
        dualWindowSessions,
        (id) => fileView(id),
        (url) => {
          if (url.includes("/session-files"))
            return deny && source === "清单" ? new Response(body, { status: 403 }) : list();
          if (url.includes("/file?"))
            return deny
              ? new Response(body, { status: 403 })
              : new Response(bytes, { headers: { "content-type": "image/png" } });
        }
      );
      renderFileDetail();
      await screen.findByText("乙窗正文");
      if (source === "文件") {
        fireEvent.click(screen.getByTestId("native-file-preview"));
        await screen.findByTestId("native-file-preview-image");
      } else {
        await openTree();
        await screen.findByTestId("preview-image");
      }
      deny = true;
      if (source === "清单") await refreshDetail();
      else if (source === "文件") {
        fireEvent.click(screen.getByTestId("file-panel-button"));
        const row = await screen.findByTestId("file-row-0-open");
        await act(async () => fireEvent.click(row));
      } else await act(async () => fireEvent.click(screen.getByTestId("native-file-preview")));
      expect(revoke).toHaveBeenCalledWith("blob:owned");
      for (const id of [
        "file-preview",
        "native-file-preview-overlay",
        "preview-locate",
        "preview-retry",
        "native-file-preview-retry",
        "file-row-0-open",
      ])
        expect(screen.queryByTestId(id)).toBeNull();
      expect(screen.getByText(i18n.t("mobile.preview.errAccessUnverified"))).toBeVisible();
      expect(screen.queryByText(i18n.t("mobile.preview.errDeviceRevoked"))).toBeNull();
      const count = calls("/file?").length;
      deny = false;
      await refreshDetail();
      expect(calls("/file?")).toHaveLength(count);
      await screen.findByTestId("file-row-0-open");
      expectBound("/session-files");
    }
  );

  it.each(["assistant", "thinking", "tool-result"])(
    "原窗 %s 只匹配成对引号里的完整路径，不能从其它带空格名称借用后缀",
    async (kind) => {
      const line =
        "\"/other/release notes.txt\" ‘前缀 notes.txt’ “C:\\other\\release notes.txt” 「报告 notes.txt」 『文件 notes.txt』 'a notes.txt' notes.txt";
      await openMessages(
        () => [line],
        { "0": "source" },
        [{ path: "notes.txt" }],
        "/project",
        false,
        [kind]
      );
      const row = screen.getByTestId("native-msg-0");
      if (!within(row).queryByText(/release/))
        fireEvent.click(screen.getByTestId("native-msg-0-toggle"));
      expect(within(row).getAllByTestId("file-link")).toHaveLength(1);
      expect(row).toHaveTextContent("release notes.txt");
    }
  );

  it("仅有其它目录的带引号路径时，树开同名末段不得定位该行", async () => {
    await openMessages(() => ['"/other/release notes.txt"'], { "0": "source" }, [
      { path: "notes.txt" },
    ]);
    await showTree();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(screen.getByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
    expect(screen.getByTestId("native-msg-0")).not.toHaveAttribute("data-jump-hit");
  });

  it.each([
    ['"', '"', "release notes.txt"],
    ["“", "”", "/project/release notes.txt"],
    ["「", "」", "C:\\project\\release notes.txt"],
    ["‘", "’", "release notes.txt "],
  ])("完整引号路径 %s%s 仍可由原文打开，保留路径原样", async (left, right, original) => {
    await openMessages(() => [`${left}${original}${right} [报告](notes.txt)`], { "0": "source" }, [
      { path: "notes.txt" },
      { path: original },
    ]);
    const row = screen.getByTestId("native-msg-0");
    expect(within(row).getByTestId("doc-link")).toHaveAttribute("data-file-path", "notes.txt");
    const link = within(row).getByTestId("file-link");
    expect(link).toHaveAttribute("data-file-path", original);
    fireEvent.click(link);
    await screen.findByTestId("preview-code");
    expect(urlParam(String(calls("/file?")[0][0]), "path")).toBe(original);
    expectBound("/file?");
  });

  it("英文缩写的撇号不占用后续路径引号，带目录或扩展名的引号片段不作完整文件", async () => {
    const line = `Don't open '/other/release notes.txt' or /other/"notes.txt" or "notes.txt".bak. Open "notes.txt" instead.`;
    await openMessages(() => [line], { "0": "source" }, [{ path: "notes.txt" }]);
    expect(within(screen.getByTestId("native-msg-0")).getAllByTestId("file-link")).toHaveLength(1);
  });

  it.each([
    ["assistant", `查看 “/other/release notes.txt，“a.txt”`],
    ["assistant", `查看 "/other/release notes.txt`],
    ["assistant", `查看 "a.txt" 和 "/other/release notes.txt`],
    ["assistant", `查看 'a.txt' 和 "/other/users' notes.txt"`],
    ["assistant", `查看 "a.txt" 和 "/other/release notes.txt" 和 "`],
    ["assistant", `The users' file is "/other/release notes.txt"`],
    ["thinking", `The editors' report is 'C:\\other\\release notes.txt'`],
    ["tool-result", `Unclosed “ then "/other/release notes.txt"`],
    ["assistant", '查看 "/p/a.txt "和"/other/release notes.txt"'],
    ["assistant", `Unclosed " then ‘/other/release notes.txt’`],
    ["assistant", `Unclosed " then "/other/release notes.txt"`],
    ["assistant", `See 'first' then ' other notes.txt'`],
    ["assistant", `See 'first' then '@other notes.txt'`],
    ["assistant", `See "/other/users' notes.txt ". Then "x"`],
    ["thinking", `See "/other/release notes.txt " then "x" and "y"`],
    ["tool-result", `See '/other/release notes.txt ' then 'x'`],
    ["assistant", `Review '/other/users' notes.txt'`],
    ["thinking", `Review ‘/other/James’ notes.txt’`],
    ["thinking", `Don't use teams' drafts: "/other/O'Brien notes.txt"`],
  ])("孤立引号或所有格不能让 %s 中的其它完整路径被截成同名末段：%s", async (kind, line) => {
    await openMessages(
      () => [line],
      { "0": "source" },
      [{ path: "notes.txt" }],
      "/project",
      false,
      [kind]
    );
    const row = screen.getByTestId("native-msg-0");
    if (!within(row).queryByText(/notes/))
      fireEvent.click(screen.getByTestId("native-msg-0-toggle"));
    expect(row.textContent).toContain(line);
    expect(within(row).queryByTestId("file-link")).toBeNull();
    await showTree();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(screen.getByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
    expect(row).not.toHaveAttribute("data-jump-hit");
  });

  it.each([
    ['"', '"', "和"],
    ["'", "'", "、"],
    ["“", "”", " and "],
    ["‘", "’", ". Then "],
    ["「", "」", "，"],
    ["『", "』", ""],
  ])("同一行多组 %s%s 原文和文件段一一对应", (left, right, separator) => {
    const paths = ["/p/a.txt ", "/other/release notes.txt", " 第三份.txt "];
    const line = "查看 " + paths.map((path) => left + path + right).join(separator);
    for (const expected of [[], paths.slice(0, 1), paths]) {
      const segments = linkifySegments(line, [...expected, "notes.txt"], true);
      expect(segments.map((segment) => segment.value).join("")).toBe(line);
      expect(
        segments.filter((segment) => segment.type === "file").map((segment) => segment.value)
      ).toEqual(expected);
    }
  });

  it.each([
    [`查看 “/other/release notes.txt，“a.txt”`, "a.txt"],
    [`Unclosed " then "/other/release notes.txt"`, "/other/release notes.txt"],
    [`查看 '/other/release notes.txt，'a.txt'`, "a.txt"],
  ])("残片后的清晰完整文件仍可打开：%s", async (line, path) => {
    await openMessages(() => [line], { "0": "source" }, [{ path: "notes.txt" }, { path }]);
    const row = screen.getByTestId("native-msg-0");
    expect(row.textContent).toContain(line);
    expect(within(row).getByTestId("file-link")).toHaveAttribute("data-file-path", path);
  });

  it.each(["查看 “说明” ", "查看 "])("同起点引号保护不能被短区间截断：%s", async (prefix) => {
    const line = prefix + `'a.txt'“/other/users' notes.txt”`;
    await openMessages(() => [line], { "0": "source" }, [{ path: "notes.txt" }, { path: "a.txt" }]);
    const row = screen.getByTestId("native-msg-0");
    expect(row.textContent).toContain(line);
    expect(within(row).getByTestId("file-link")).toHaveAttribute("data-file-path", "a.txt");
    await showTree();
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(screen.getByText(i18n.t("mobile.preview.errNativeLocate"))).toBeVisible();
    expect(row).not.toHaveAttribute("data-jump-hit");
  });

  it("连续单引号中的所有格属于第二个原名，独立普通文件仍可点击", () => {
    const paths = ["first.txt", "users' notes.txt", "report.txt"];
    const line = "See 'first.txt' and 'users' notes.txt' then report.txt";
    const segments = linkifySegments(line, [...paths, "notes.txt"], true);
    expect(segments.map((segment) => segment.value).join("")).toBe(line);
    expect(
      segments.filter((segment) => segment.type === "file").map((segment) => segment.value)
    ).toEqual(paths);
  });

  it("中文连接的第二个路径不能抢走第一个原名的点击和定位", async () => {
    const path = "/p/a.txt ";
    await openMessages(() => ['查看 "/p/a.txt "和"/other/release notes.txt"'], { "0": "source" }, [
      { path: "notes.txt" },
      { path },
    ]);
    const row = screen.getByTestId("native-msg-0");
    const link = within(row).getByTestId("file-link");
    expect(link).toHaveAttribute("data-file-path", path);
    fireEvent.click(link);
    await screen.findByTestId("preview-code");
    expect(urlParam(String(calls("/file?")[0][0]), "path")).toBe(path);
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(row).toHaveAttribute("data-jump-hit", "true");
  });

  it.each(['"', "'"])("连续 %s 引用保留原名尾空格和独立的普通文件", async (quote) => {
    const path = "/other/users' notes.txt ";
    const line = `See ${quote}${path}${quote}. Then ${quote}x${quote} and report.txt`;
    await openMessages(() => [line], { "0": "source" }, [
      { path: "notes.txt" },
      { path },
      { path: "report.txt" },
    ]);
    const row = screen.getByTestId("native-msg-0");
    const links = within(row).getAllByTestId("file-link");
    expect(links.map((link) => link.getAttribute("data-file-path"))).toEqual([path, "report.txt"]);
    fireEvent.click(links[0]);
    await screen.findByTestId("preview-code");
    expect(urlParam(String(calls("/file?")[0][0]), "path")).toBe(path);
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(row).toHaveAttribute("data-jump-hit", "true");
  });

  it.each([
    [`The writers' file: `, '"', '"', "O'Brien notes.txt"],
    [`See `, "'", "'", "users' notes.txt"],
    [`The teams' file: `, "'", "'", "O'Brien notes.txt"],
    [`Unclosed ‘ then `, "「", "」", "authors' notes.txt"],
    [`It's the users' report: `, "“", "”", "C:\\project\\users' notes.txt"],
  ])("所有格和其它未配对标点旁保留完整的带撇号路径：%s%s%s", async (prefix, left, right, path) => {
    await openMessages(
      () => [`${prefix}${left}${path}${right} [原文](notes.txt)`],
      { "0": "source" },
      [{ path: "notes.txt" }, { path }]
    );
    const row = screen.getByTestId("native-msg-0");
    expect(within(row).getByTestId("doc-link")).toHaveAttribute("data-file-path", "notes.txt");
    const link = within(row).getByTestId("file-link");
    expect(link).toHaveAttribute("data-file-path", path);
    fireEvent.click(link);
    await screen.findByTestId("preview-code");
    expect(urlParam(String(calls("/file?")[0][0]), "path")).toBe(path);
    fireEvent.click(screen.getByTestId("preview-locate"));
    expect(row).toHaveAttribute("data-jump-hit", "true");
  });
});
