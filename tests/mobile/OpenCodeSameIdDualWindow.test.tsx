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
import App from "@/mobile/App";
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

/** `/opencode/view` 的可选应答覆盖（只在「连续 stale→新 token」用例启用）。
 *
 *  返回 Response = 由用例按 `X-OpenCode-Expected-Binding` 决定换代/stale；
 *  返回 null = 沿用默认的按窗口固定绑定视图。既有用例不传，行为不变。
 */
type ViewResponder = (identity: WindowIdentity, expectedBinding: string | null) => Response | null;

/** 按 URL 分路的确定性 fetch 桩：覆盖 App/Board/SessionDetail 挂载所需最小端点。
 *
 *  view / form-result 都**真正按 windowIdentity 分源**：缺 windowIdentity 时返回
 *  裸 SID 哨兵（`BARE_HISTORY_TEXT` / `裸 SID 答案`），让「请求面丢身份」同时表现为
 *  请求 URL 断言失败与页面内容断言失败，而不是静默通过。
 */
function installShellFetch(
  platform: "darwin" | "windows" = "darwin",
  sessionSource: () => SessionsResponse = dualWindowSessions,
  viewResponder?: ViewResponder
) {
  const sessionIdOf = (url: string) =>
    new URLSearchParams(new URL(url, "http://localhost").search).get("session_id");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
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

describe("同 OpenCode id 双窗的前端身份隔离", () => {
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
