// T05 集成验收：工作区状态与展示宿主解耦（App 级路由 A→看板→B→看板→A）。
//
// 覆盖任务书要求的三条现场证据：
// 1. 打开/关闭局部预览不重拉消息（message fetch 计数不变）；
// 2. A→B→A 恢复 A 的草稿 / 滚动锚点 / 预览目标，且 B 看不到 A 的内容；
// 3. B 活跃期间（含 10s 详情轮询拍）不对 A 发任何消息读取请求。
//
// 后续用例用显式 store 挂载 SessionDetail，覆盖预览目标校验边界：
// - 恢复的文件目标不在文件表 → 退回文件列表 + 可见 i18n 原因；
// - 文件表拉取失败（degraded）不冒充权威空表；
// - backToList=false 的直达链接目标不按文件表判死；
// - previewInitialized 语义与「快照+写回」成对 props 守卫。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createElement, useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import SessionDetail from "@/mobile/SessionDetail";
import {
  bindWorkspaceSend,
  createWorkspaceState,
  createWorkspaceStore,
  workspaceKey,
  type SerializablePreview,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
/** F04：/session-send 挂起时的放行器（模拟「发送已提交、回执迟到」） */
let releaseDetailSend: ((response: Response) => void) | null = null;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// ============================================================
// 通用夹具 / fetch 分路
// ============================================================

function sessionFixture(id: string, projectName: string): Session {
  return {
    id,
    agentType: "claude",
    projectName,
    projectPath: `/tmp/${projectName}`,
    title: `${projectName} 任务`,
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
  };
}

const SESSION_A = sessionFixture("sess-a", "proj-a");
const SESSION_B = sessionFixture("sess-b", "proj-b");

function sessionsPayload(): SessionsResponse {
  return {
    hostId: "board-test-host",
    sessions: [SESSION_A, SESSION_B],
    totalCount: 2,
    waitingCount: 0,
  };
}

/** 脚本化 EventSource：连接后送达一次看板快照（App 探测成功 → 看板可点） */
function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** 横屏媒体查询：详情页首次进入即打开文件看板（split-h），便于验证预览开合。
 *  其他 query（prefers-color-scheme 等）返回 false。 */
function installLandscapeMatchMedia() {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("aspect-ratio"),
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  }));
}

interface Counters {
  messagesBySession: Record<string, number>;
  filesBySession: Record<string, number>;
}

/** fetch 分路：按 session_id 分别记账 / 返回各自消息与文件。 */
function installFetch(counters: Counters) {
  const messageList = (sessionId: string) => [
    {
      seq: 0,
      role: "user",
      kind: "user",
      content: sessionId === "sess-a" ? "A 消息" : "B 消息",
      ts: 1,
      collapsed: false,
    },
    {
      seq: 1,
      role: "assistant",
      kind: "assistant",
      content: sessionId === "sess-a" ? "A 回复" : "B 回复",
      ts: 2,
      collapsed: false,
    },
  ];
  const fileList = (sessionId: string) => [
    {
      path: sessionId === "sess-a" ? "/tmp/a.txt" : "/tmp/b.txt",
      lastSeq: 1,
      lastTs: 1000,
      hits: 1,
      modified: true,
      origin: "tool_write",
    },
  ];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const sessionId = url.searchParams.get("session_id") ?? "";
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return new Response(
          JSON.stringify({ paired: true, approved: true, hostId: "board-test-host" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        counters.messagesBySession[sessionId] = (counters.messagesBySession[sessionId] ?? 0) + 1;
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: messageList(sessionId),
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files/guarded")) {
        counters.filesBySession[sessionId] = (counters.filesBySession[sessionId] ?? 0) + 1;
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            files: fileList(sessionId),
            truncated: false,
          }),
          {
            status: 200,
          }
        );
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-subagent-messages")) {
        return new Response(JSON.stringify({ messages: [], truncated: false, supported: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question")) {
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/channel")) {
        return new Response(JSON.stringify({ via: "direct", limited: false }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(sessionsPayload()), { status: 200 });
      }
      if (url.pathname.endsWith("/sessions-archived")) {
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

beforeEach(() => {
  MockEventSource.reset();
  releaseDetailSend = null;
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function openCardByProject(projectName: string) {
  const text = screen.getByText(projectName);
  const card = text.closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

// ============================================================
// 用例 1：App 路由 A → B → A
// ============================================================

describe("T05 工作区状态：A→B→A 恢复，预览开合不重拉消息", () => {
  it("A 的草稿/滚动/预览在返回后恢复；B 独立空状态；B 活跃时无 A 请求", async () => {
    const counters: Counters = { messagesBySession: {}, filesBySession: {} };
    installSse(sessionsPayload());
    installFetch(counters);
    installLandscapeMatchMedia();
    render(createElement(App));

    // 进入 A
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openCardByProject("proj-a");
    expect(await screen.findByText("A 消息")).toBeTruthy();
    expect(screen.getByTestId("detail-back")).toBeTruthy();

    // 横屏默认文件看板已展开；打开文件行 → 单文件预览
    expect(await screen.findByTestId("file-row-0-open")).toBeTruthy();
    fireEvent.click(screen.getByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");

    const messageCountAAfterLoad = counters.messagesBySession["sess-a"] ?? 0;
    expect(messageCountAAfterLoad).toBeGreaterThan(0);
    // 「不重挂详情 / 不重订 Board SSE」的现场锚点：详情页头 DOM 与 EventSource 实例数。
    // （消息区节点会随 split/chat 布局分支切换而重建，这是既有布局结构，不代表组件重挂；
    //  组件重挂会重新拉消息，下面的 fetch 计数断言覆盖这一点。）
    const detailHeaderNode = screen.getByTestId("detail-back");
    const eventSourceCount = MockEventSource.instances.length;

    // 关闭预览：不触发消息重拉（预览是纯本地呈现状态），也不重挂详情
    fireEvent.click(screen.getByTestId("preview-close"));
    await waitFor(() => expect(screen.queryByTestId("file-preview")).toBeNull());
    expect(counters.messagesBySession["sess-a"]).toBe(messageCountAAfterLoad);
    expect(screen.getByTestId("detail-back")).toBe(detailHeaderNode);
    expect(MockEventSource.instances.length).toBe(eventSourceCount);
    // Board 仍常驻挂载（hidden 而非卸载）
    // C11：看板单一顶栏已无「会话看板」标题；以 board-root 与卡片文本作为常驻证据
    expect(screen.getByTestId("board-root")).toBeTruthy();

    // 重新打开文件面板：C11 起工作区外壳不再挂 SessionDetail 页头，
    // 文件看板由布局控件恢复（对话＋详情），而不是页头 file-panel-button。
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    expect(await screen.findByTestId("file-scope-select")).toBeTruthy();
    fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
    await waitFor(() =>
      expect((screen.getByTestId("file-scope-select") as HTMLSelectElement).value).toBe("500")
    );

    // 再打开文件预览，作为「返回 A 时应恢复」的目标
    expect(await screen.findByTestId("file-row-0-open")).toBeTruthy();
    fireEvent.click(screen.getByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    expect(counters.messagesBySession["sess-a"]).toBe(messageCountAAfterLoad);

    // 写草稿（composer 挂载即拉 send-info，等可输入后写）
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 的草稿" } });
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("A 的草稿");

    // 记录阅读位置（注入 jsdom 几何：距底 2500px = 读历史，不贴底）
    const area = screen.getByTestId("message-area");
    Object.defineProperty(area, "scrollHeight", { value: 5000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 1000, configurable: true });
    area.scrollTop = 1500;
    fireEvent.scroll(area);
    expect(area.scrollTop).toBe(1500);

    // 返回看板 → 进入 B
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(await screen.findByText("proj-b")).toBeTruthy();

    // B 的详情轮询需要在 fake setInterval 下创建，才能精确推进 10s
    vi.useFakeTimers({ toFake: ["setInterval"] });
    openCardByProject("proj-b");
    // 等 B 的消息落地（禁用 fake setInterval 后不能用 findBy/waitFor 的轮询）
    for (let i = 0; i < 50 && screen.queryByText("B 消息") === null; i += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 10));
      });
    }
    expect(screen.getByText("B 消息")).toBeTruthy();

    // B 不显示 A 的草稿 / 预览目标
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect(screen.queryByTestId("file-preview")).toBeNull();

    const countAWhileB = counters.messagesBySession["sess-a"] ?? 0;
    const countBWhileB = counters.messagesBySession["sess-b"] ?? 0;

    // 推进 10.5s：B 的详情轮询拍应只读 B；A 已卸载，不得再发任何 A 请求
    await act(async () => {
      vi.advanceTimersByTime(10_500);
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(counters.messagesBySession["sess-b"] ?? 0).toBeGreaterThan(countBWhileB);
    expect(counters.messagesBySession["sess-a"] ?? 0).toBe(countAWhileB);
    vi.useRealTimers();

    // B → 看板 → A：草稿 / 滚动 / 预览目标恢复
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openCardByProject("proj-a");
    expect(await screen.findByText("A 消息")).toBeTruthy();

    const restoredInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    expect(restoredInput.value).toBe("A 的草稿");
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");
    // 文件档位随会话恢复（回到文件列表检查筛选值）
    fireEvent.click(screen.getByTestId("preview-back-list"));
    expect(await screen.findByTestId("file-scope-select")).toHaveValue("500");

    const restoredArea = screen.getByTestId("message-area");
    await waitFor(() => expect(restoredArea.scrollTop).toBe(1500));
  });
});

// ============================================================
// 用例 2+：显式 store 挂载 SessionDetail（预览目标校验 / prop 守卫）
// ============================================================

function WorkspaceBoundDetail({
  store,
  workspaceId,
  session,
}: {
  store: WorkspaceStore;
  workspaceId: string;
  session: Session;
}) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(workspaceId, onChange),
    [store, workspaceId]
  );
  const getSnapshot = useCallback(() => store.get(workspaceId), [store, workspaceId]);
  const workspace = useSyncExternalStore(subscribe, getSnapshot);
  const updateWorkspace = useCallback(
    (patch: Parameters<WorkspaceStore["update"]>[1]) => store.update(workspaceId, patch),
    [store, workspaceId]
  );
  // F04：草稿专用入口（与 App 同口径——按 key 绑定、store 现读现判）
  const setDraft = useCallback(
    (value: string | ((prev: string) => string)) => store.setDraft(workspaceId, value),
    [store, workspaceId]
  );
  const clearSubmittedDraft = useCallback(
    (submittedVersion: number) => store.clearDraftIfVersion(workspaceId, submittedVersion),
    [store, workspaceId]
  );
  // T05：生产形态 = 完整外部绑定（草稿四件套 + 附件写入口 + 未决写回 + 发送绑定）。
  // 只传草稿四件套现在会被判为「外部绑定不完整」→ 只读禁发（Blocker 2），那不再是
  // 本文件要覆盖的 F04 迟回执/清稿路径。
  const binding = useMemo(() => bindWorkspaceSend(store, workspaceId), [store, workspaceId]);
  return createElement(SessionDetail, {
    expectedHostId: "board-test-host",
    session,
    onBack: () => {},
    workspaceKey: workspaceId,
    workspace,
    onWorkspaceChange: updateWorkspace,
    onDraftChange: setDraft,
    onClearSubmittedDraft: clearSubmittedDraft,
    onAttachmentsChange: (value: Parameters<WorkspaceStore["setAttachments"]>[1]) =>
      store.setAttachments(workspaceId, value),
    onClearSubmittedAttachments: (ids: readonly string[]) =>
      store.clearSubmittedAttachments(workspaceId, ids),
    onPendingSendChange: (pending: Parameters<WorkspaceStore["setPendingSend"]>[1]) =>
      store.setPendingSend(workspaceId, pending),
    workspaceSendBinding: binding,
  });
}

interface DetailFetchOptions {
  /** 成功文件表返回的路径（preview 校验的「权威名单」） */
  files?: string[];
  /** 文件表失败形态：http = 非 2xx；network = fetch reject */
  filesFailure?: "http" | "network";
  /** F04：/session-send 挂起不响应（由 releaseDetailSend 手动放行，模拟迟到回执） */
  sendHang?: boolean;
}

/** SessionDetail 独立渲染的确定性 fetch 分路；返回实际请求路径记录。 */
function installDetailFetch(options: DetailFetchOptions = {}): string[] {
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      calls.push(url.pathname);
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return new Response(
          JSON.stringify({ paired: true, approved: true, hostId: "board-test-host" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "n",
              platform: "windows",
              version: "0",
              bootId: "boot-test",
            },
            enabledTools: [],
            installedTools: ["claude"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "工作区消息",
                ts: 1,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files/guarded")) {
        if (options.filesFailure === "http") return new Response("no", { status: 500 });
        if (options.filesFailure === "network") throw new TypeError("network down");
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            files: (options.files ?? []).map((path) => ({
              path,
              lastSeq: 1,
              lastTs: 1000,
              hits: 1,
              modified: true,
            })),
            truncated: false,
          }),
          { status: 200 }
        );
      }
      // F04：发送端点——默认即时 delivered；sendHang 时挂起，由用例手动放行
      if (url.pathname.endsWith("/session-send/guarded")) {
        if (options.sendHang) {
          return new Promise<Response>((resolve) => {
            releaseDetailSend = resolve;
          });
        }
        return new Response(JSON.stringify({ status: "delivered" }), { status: 200 });
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-subagent-messages")) {
        return new Response(JSON.stringify({ messages: [], truncated: false, supported: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question")) {
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/channel")) {
        return new Response(JSON.stringify({ via: "direct", limited: false }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return calls;
}

function storedPreview(overrides: Partial<SerializablePreview> = {}): SerializablePreview {
  return {
    sheet: "files",
    open: { kind: "file", path: "/tmp/missing.txt" },
    mode: "split-h",
    backToList: true,
    openSeq: 2,
    ...overrides,
  };
}

describe("T05 预览目标校验边界", () => {
  it("恢复的文件目标（backToList=true）不在当前文件表 → 回文件列表并显示中文原因", async () => {
    installDetailFetch({ files: ["/tmp/present.txt"] });
    const store = createWorkspaceStore();
    const session = sessionFixture("sess-stale", "proj-stale");
    const workspaceId = workspaceKey("https://test-host", session);
    store.update(workspaceId, {
      preview: storedPreview({ open: { kind: "file", path: "/tmp/missing.txt" } }),
      previewInitialized: true,
    });

    render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));

    expect(await screen.findByText("工作区消息")).toBeTruthy();
    const notice = await screen.findByTestId("preview-stale-notice");
    expect(notice.textContent).toContain("原预览目标已失效");
    // 面板已退回文件列表（当前会话可用的文件仍在）
    expect(screen.getByTestId("file-panel")).toBeTruthy();
    expect(screen.getByTestId("file-row-0-open")).toBeTruthy();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("none");
    // 界面先更新，工作区由后续 effect 写回。
    await waitFor(() => expect(store.get(workspaceId).preview?.open).toEqual({ kind: "none" }));

    // 原因可手动关闭
    fireEvent.click(screen.getByTestId("preview-stale-dismiss"));
    await waitFor(() => expect(screen.queryByTestId("preview-stale-notice")).toBeNull());
  });

  it("文件表网络/HTTP 失败（degraded）不冒充权威空表：恢复的目标保留、无失效提示", async () => {
    const store = createWorkspaceStore();
    const session = sessionFixture("sess-degraded", "proj-degraded");
    const workspaceId = workspaceKey("https://test-host", session);
    const target = storedPreview({ open: { kind: "file", path: "/tmp/kept.txt" } });
    store.update(workspaceId, { preview: target, previewInitialized: true });

    // HTTP 500 与网络异常两种失败形态都走 api 的 degraded=true 分支
    for (const failure of ["http", "network"] as const) {
      const calls = installDetailFetch({ filesFailure: failure });
      const view = render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));
      expect(await screen.findByText("工作区消息")).toBeTruthy();
      // 等文件表请求真正完成（degraded 分支已落地）
      await waitFor(() =>
        expect(
          calls.filter((path) => path.endsWith("/session-files/guarded")).length
        ).toBeGreaterThan(0)
      );
      await act(async () => {});
      expect(screen.queryByTestId("preview-stale-notice")).toBeNull();
      expect(screen.getByTestId("file-preview")).toBeTruthy();
      expect(store.get(workspaceId).preview?.open).toEqual({ kind: "file", path: "/tmp/kept.txt" });
      view.unmount();
      cleanup();
    }
  });

  it("直达链接（backToList=false）文件不在文件表：目标保留、不判失效", async () => {
    installDetailFetch({ files: ["/tmp/present.txt"] });
    const store = createWorkspaceStore();
    const session = sessionFixture("sess-direct", "proj-direct");
    const workspaceId = workspaceKey("https://test-host", session);
    const target = storedPreview({
      open: { kind: "file", path: "/tmp/only-in-message-body.txt" },
      backToList: false,
    });
    store.update(workspaceId, { preview: target, previewInitialized: true });

    render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));

    expect(await screen.findByText("工作区消息")).toBeTruthy();
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    // 文件表已成功落地；直达目标不在表里也不得被清掉
    await act(async () => {});
    expect(screen.queryByTestId("preview-stale-notice")).toBeNull();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");
    expect(store.get(workspaceId).preview?.open).toEqual({
      kind: "file",
      path: "/tmp/only-in-message-body.txt",
    });
  });
});

describe("T05 previewInitialized 语义", () => {
  it("未触碰的横屏默认不算用户选择；用户主动关闭后才固定为关闭", async () => {
    installDetailFetch({ files: ["/tmp/present.txt"] });
    installLandscapeMatchMedia();
    const store = createWorkspaceStore();
    const session = sessionFixture("sess-init", "proj-init");
    const workspaceId = workspaceKey("https://test-host", session);

    const first = render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));
    expect(await screen.findByText("工作区消息")).toBeTruthy();
    expect(await screen.findByTestId("file-panel")).toBeTruthy();
    // 方向默认只是呈现初值：不写 previewInitialized
    expect(store.get(workspaceId).preview?.open).toEqual({ kind: "none" });
    expect(store.get(workspaceId).previewInitialized).toBe(false);

    // 用户主动关掉面板 → 固定为「关闭」
    fireEvent.click(screen.getByTestId("file-panel-button"));
    await waitFor(() => expect(store.get(workspaceId).preview).toBeNull());
    expect(store.get(workspaceId).previewInitialized).toBe(true);
    first.unmount();

    // 返回同一会话：关闭状态保持（不会被方向默认重新撑开）
    render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));
    expect(await screen.findByText("工作区消息")).toBeTruthy();
    expect(screen.queryByTestId("sheet-bar")).toBeNull();
    expect(screen.getByTestId("file-panel-button").getAttribute("aria-pressed")).toBe("false");
  });
});

describe("T05 工作区 props 半套守卫", () => {
  it("只传 workspace（缺写回）→ 两者都忽略，退回内建工作区", async () => {
    installDetailFetch();
    const session = sessionFixture("sess-half", "proj-half");
    const external = { ...createWorkspaceState(), draft: "外部稿（不应被使用）" };
    // 运行时模拟类型系统已拒绝的半套 props（union 之外的调用）
    const misconfigured = { session, onBack: () => {}, workspace: external };
    render(
      createElement(SessionDetail, misconfigured as unknown as Parameters<typeof SessionDetail>[0])
    );
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    expect(input.value).toBe("");
    fireEvent.change(input, { target: { value: "内部草稿" } });
    expect(input.value).toBe("内部草稿");
  });
});

// ============================================================
// F04：发送回执不得清掉后来输入的新草稿
//
// 缺陷形态：发送成功路径无条件 setText("")；旧 composer 卸载后迟到回执仍通过旧
// 闭包清共享工作区里后来输入的新草稿。修复后清稿由 store 按 key 现读版本裁决：
// 回执携带发送时冻结的 draftVersion，只有版本仍相等才清空。
// ============================================================
describe("F04 发送回执与共享草稿版本", () => {
  async function flushAsync() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function waitComposerInput(): Promise<HTMLTextAreaElement> {
    const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    return input;
  }

  async function typeDraft(input: HTMLTextAreaElement, value: string) {
    await act(async () => {
      fireEvent.change(input, { target: { value } });
    });
    await flushAsync();
  }

  async function sendAndCaptureHang(): Promise<void> {
    await act(async () => {
      fireEvent.click(screen.getByTestId("composer-send"));
    });
    await waitFor(() => expect(releaseDetailSend).not.toBeNull());
  }

  /** 放行挂起的 /session-send（迟到回执：成功送达） */
  function releaseDelivered() {
    const resolve = releaseDetailSend;
    releaseDetailSend = null;
    expect(resolve).not.toBeNull();
    resolve!(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
  }

  function setup() {
    installDetailFetch({ sendHang: true });
    const store = createWorkspaceStore();
    const sessionA = sessionFixture("sess-f04-a", "proj-f04-a");
    const sessionB = sessionFixture("sess-f04-b", "proj-f04-b");
    const keyA = workspaceKey("https://test-host", sessionA);
    const keyB = workspaceKey("https://test-host", sessionB);
    return { store, sessionA, sessionB, keyA, keyB };
  }

  it.each(["submitted", "unknown"] as const)(
    "普通终端 %s：A→B→A 恢复未核对保护，编辑后可发送新稿",
    async (status) => {
      const { store, sessionA, sessionB, keyA, keyB } = setup();
      const mount = (workspaceId: string, session: Session) =>
        render(createElement(WorkspaceBoundDetail, { store, workspaceId, session }));
      const posts = () =>
        vi
          .mocked(fetch)
          .mock.calls.filter(([url]) => String(url).includes("/session-send/guarded"));
      store.setDraft(keyA, "原稿");
      store.setAttachments(keyA, [
        { id: "att-A", name: "a.txt", path: "/tmp/a", status: "ready", isImage: false },
      ]);
      const first = mount(keyA, sessionA);
      await waitComposerInput();
      await sendAndCaptureHang();
      await act(async () => {
        releaseDetailSend!(
          Response.json(
            status === "submitted"
              ? { status, confirmFloorTs: 1, confirmBody: '原稿\n<file path="/tmp/a">' }
              : { status, itemId: 7, error: "delivery_unknown" }
          )
        );
        releaseDetailSend = null;
      });
      await waitFor(() => expect(screen.getByTestId("composer-send")).toBeDisabled());
      first.unmount();
      store.setDraft(keyB, "原稿");
      const other = mount(keyB, sessionB);
      await waitComposerInput();
      expect(screen.getByTestId("composer-send")).toBeEnabled();
      other.unmount();
      mount(keyA, sessionA);
      const input = await waitComposerInput();
      expect(input).toHaveValue("原稿");
      expect(screen.getByText("a.txt")).toBeVisible();
      expect(screen.getByTestId("composer-send")).toBeDisabled();
      fireEvent.click(screen.getByTestId("composer-send"));
      await flushAsync();
      expect(posts()).toHaveLength(1);
      await typeDraft(input, "编辑后的新稿");
      await sendAndCaptureHang();
      expect(posts()).toHaveLength(2);
      await act(async () => releaseDelivered());
      expect(input).toHaveValue("");
    }
  );

  it("A 发送挂起 → 切 B → 回 A 输入新稿 → A 旧回执返回：新稿保留、B 不受影响", async () => {
    const { store, sessionA, sessionB, keyA, keyB } = setup();

    // A 首次进入：写稿并发送（响应挂起 = 回执迟到）
    const a1 = render(
      createElement(WorkspaceBoundDetail, { store, workspaceId: keyA, session: sessionA })
    );
    const inputA1 = await waitComposerInput();
    await typeDraft(inputA1, "A 原文");
    await sendAndCaptureHang();
    const submittedVersion = store.get(keyA).draftVersion;
    expect(submittedVersion).toBe(1);
    a1.unmount(); // 切走：A 的详情卸载（回执仍在路上）

    // B：独立草稿（与 A 的版本号从同一起点开始，验证按 key 隔离）
    const b = render(
      createElement(WorkspaceBoundDetail, { store, workspaceId: keyB, session: sessionB })
    );
    const inputB = await waitComposerInput();
    await typeDraft(inputB, "B 草稿");
    expect(store.get(keyB).draftVersion).toBe(1);
    b.unmount();

    // 回到 A：输入新草稿（版本前移）
    render(createElement(WorkspaceBoundDetail, { store, workspaceId: keyA, session: sessionA }));
    const inputA2 = await waitComposerInput();
    expect(inputA2.value).toBe("A 原文");
    await typeDraft(inputA2, "A 新稿");
    expect(store.get(keyA).draftVersion).toBeGreaterThan(submittedVersion);

    // A 的旧回执此时才返回：旧闭包不得清掉新草稿
    releaseDelivered();
    await flushAsync();
    await flushAsync();

    expect(store.get(keyA).draft).toBe("A 新稿");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("A 新稿");
    // B 的草稿完全不受 A 回执影响
    expect(store.get(keyB).draft).toBe("B 草稿");
    expect(store.get(keyB).draftVersion).toBe(1);
  });

  it("A 发送后未再编辑：卸载重挂后旧回执仍按原规则清空旧稿", async () => {
    const { store, sessionA, keyA } = setup();

    const a1 = render(
      createElement(WorkspaceBoundDetail, { store, workspaceId: keyA, session: sessionA })
    );
    const inputA1 = await waitComposerInput();
    await typeDraft(inputA1, "A 旧稿");
    await sendAndCaptureHang();
    const submittedVersion = store.get(keyA).draftVersion;
    a1.unmount();

    // 重挂后没有编辑：草稿版本仍是提交版本
    render(createElement(WorkspaceBoundDetail, { store, workspaceId: keyA, session: sessionA }));
    const inputA2 = await waitComposerInput();
    expect(inputA2.value).toBe("A 旧稿");

    releaseDelivered();
    await flushAsync();
    await waitFor(() =>
      expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("")
    );
    expect(store.get(keyA).draft).toBe("");
    // 清除本身也前移版本：同一提交版本的第二个回执不得再次命中
    expect(store.get(keyA).draftVersion).toBe(submittedVersion + 1);
  });

  it("A 等待回执期间编辑新内容：迟到成功回执不清新稿", async () => {
    const { store, sessionA, keyA } = setup();

    render(createElement(WorkspaceBoundDetail, { store, workspaceId: keyA, session: sessionA }));
    const input = await waitComposerInput();
    await typeDraft(input, "A 原文");
    await sendAndCaptureHang();
    const submittedVersion = store.get(keyA).draftVersion;

    // 发送等待期间继续编辑（textarea 只按 injectable 禁用，sending 期间可编辑）
    await typeDraft(input, "等待期新稿");
    expect(store.get(keyA).draftVersion).toBeGreaterThan(submittedVersion);

    releaseDelivered();
    await flushAsync();
    await flushAsync();

    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("等待期新稿");
    expect(store.get(keyA).draft).toBe("等待期新稿");
  });
});
