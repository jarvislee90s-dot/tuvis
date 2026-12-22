// F05：同一 origin 换绑不同主机（A → B）不得恢复旧操作上下文。
//
// 场景：同一地址先配对主机 A，打开会话、输入草稿、打开预览、改非默认偏好；
// 随后设备失效（403）回到配对页，再以同一 PIN 配对主机 B（B 的 host 载荷
// name/platform 与 A 不同，但工具与会话 ID 相同）。断言 B 停在看板：
// - 不显示 A 的会话详情，不凭旧 selected 发 /session-messages、/session-files；
// - 不恢复 A 的草稿/预览（重新打开同 ID 会话为空）；
// - 不套用 A 的偏好（默认主题、B 槽位无记录）；
// - 主机身份未到达时同样保守，且不允许打开 B 的会话。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { boardPreferencesStorageKey } from "@/mobile/board-preferences";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostMapKey,
  remotePreferencesKey,
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse } from "@/types/session";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const SESSION_ID = "sess-shared";
const HOST_A = "host-host-a";
const HOST_B = "host-host-b";

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: SESSION_ID,
    agentType: "claude",
    projectName: "proj-shared",
    projectPath: "/tmp/proj-shared",
    title: "共享会话",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-11-26T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

/** C04：快照/REST 携带与 `/host` 同源的稳定 hostId（`undefined` = 旧载荷兼容面）。 */
function okSessions(sessions: Session[], hostId?: string | null): SessionsResponse {
  return { sessions, totalCount: sessions.length, waitingCount: 0, hostId };
}

/** 脚本化 EventSource：每次新建连接（含重新配对后的重挂载）都送达当前快照 */
function installSse(getSnapshot: () => SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", getSnapshot()), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

function hostResponse(name: string): Response {
  return new Response(
    JSON.stringify({
      // C04：主机身份由 hostId 决定（与 name 同名同平台也要能区分）
      host: { hostId: `host-${name}`, name, platform: "macos", version: "0.4.1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
}

interface FetchCounters {
  messageReads: number;
  fileReads: number;
  /** F05 修复轮 1：写请求计数（迟到探针/回执不得在 B 配对后新增） */
  sendWrites: number;
  answerWrites: number;
  probeReads: number;
  archiveReads: number;
  /** 详情入口完整读请求集合（消息/文件/预览/子代理/send-info/卡片探针等） */
  detailReads: number;
  /** 看板会话列表读请求数（归档后刷新/SSE 收尾断言） */
  sessionsReads: number;
}

interface FetchHarnessOptions {
  /** 会话列表响应：ok=200 当前快照；forbidden=403 设备失效 */
  getSessionsStatus: () => "ok" | "forbidden";
  /** host 载荷：正常返回或保持挂起（模拟主机身份晚到/不到） */
  getHost: () => Response | Promise<Response>;
  /** 可挂起的卡片在场探针（A 探针挂起 → B 配对 → 释放） */
  getApproveOptions?: () => Response | Promise<Response>;
  /** 可挂起的问答在场探针（自由作答路径） */
  getQuestion?: () => Response | Promise<Response>;
  /** 可挂起的发送回执（A 发送挂起 → B 配对 → 释放） */
  getSend?: () => Response | Promise<Response>;
  /** 可挂起的历史列表请求（A 迟到 403 → B 已配对时释放） */
  getArchived?: () => Response | Promise<Response>;
  /** 会话列表当前服务端快照（归档后刷新应与服务端一致） */
  getSessions?: () => Session[];
  /** REST `/sessions` 响应携带的当前主机 hostId（随换主机变化；默认 A）。 */
  getSessionsHostId?: () => string;
  /** 可挂起的归档写请求（hideSession） */
  getHide?: () => Response | Promise<Response>;
}

function installFetch(options: FetchHarnessOptions, counters: FetchCounters) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      // 详情入口其余读路由（队列/通道/模式等）也计入完整请求集合；未 mock 的保持 404
      if (
        url.pathname.endsWith("/session-queue") ||
        url.pathname.endsWith("/channel") ||
        url.pathname.endsWith("/session-mode")
      ) {
        counters.detailReads += 1;
      }
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return options.getSessionsStatus() === "forbidden"
          ? new Response(JSON.stringify({ error: "pairing_invalid" }), { status: 401 })
          : new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-a" }), {
              status: 200,
            });
      }
      if (url.pathname.endsWith("/m/api/v1/host")) return options.getHost();
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        counters.sessionsReads += 1;
        return options.getSessionsStatus() === "forbidden"
          ? new Response(JSON.stringify({ error: "unpaired" }), { status: 403 })
          : new Response(
              JSON.stringify(
                okSessions(
                  options.getSessions?.() ?? [sessionFixture()],
                  options.getSessionsHostId?.() ?? HOST_A
                )
              ),
              { status: 200 }
            );
      }
      if (url.pathname.endsWith("/m/api/v1/sessions-archived")) {
        counters.archiveReads += 1;
        if (options.getArchived !== undefined) return options.getArchived();
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      if (
        url.pathname.endsWith("/session-messages") ||
        url.pathname.endsWith("/session-messages/guarded")
      ) {
        counters.messageReads += 1;
        counters.detailReads += 1;
        return new Response(
          JSON.stringify({
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "共享会话首条",
                ts: 1,
                collapsed: false,
              },
            ],
            truncated: false,
            hostId: options.getSessionsHostId?.() ?? HOST_A,
          }),
          { status: 200 }
        );
      }
      if (
        url.pathname.endsWith("/session-files") ||
        url.pathname.endsWith("/session-files/guarded")
      ) {
        counters.fileReads += 1;
        counters.detailReads += 1;
        return new Response(
          JSON.stringify({
            files: [
              {
                path: "/tmp/proj-shared/readme.md",
                lastSeq: 1,
                lastTs: 1000,
                hits: 1,
                modified: true,
              },
            ],
            truncated: false,
            hostId: options.getSessionsHostId?.() ?? HOST_A,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/file")) {
        counters.detailReads += 1;
        return new Response(JSON.stringify({ content: "A 文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        counters.detailReads += 1;
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        counters.detailReads += 1;
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question/answer")) {
        counters.answerWrites += 1;
        return new Response(JSON.stringify({ status: "key_sent", done: true, verified: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-question")) {
        counters.probeReads += 1;
        counters.detailReads += 1;
        if (options.getQuestion !== undefined) return options.getQuestion();
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        counters.probeReads += 1;
        counters.detailReads += 1;
        if (options.getApproveOptions !== undefined) return options.getApproveOptions();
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
      if (url.pathname.endsWith("/session-send/guarded")) {
        counters.sendWrites += 1;
        if (options.getSend !== undefined) return options.getSend();
        return new Response(JSON.stringify({ status: "delivered" }), { status: 200 });
      }
      // C04：close/hide 已切受保护子路径；旧路径仅作旧宿主模拟，匹配两种形态。
      const isClose =
        url.pathname.endsWith("/session-close") || url.pathname.endsWith("/session-close/guarded");
      const isHide =
        url.pathname.endsWith("/session-hide") || url.pathname.endsWith("/session-hide/guarded");
      if (isClose || isHide) {
        if (isHide && options.getHide !== undefined) {
          return options.getHide();
        }
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/pair/pin")) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      return new Response(JSON.stringify({ error: "not_found" }), { status: 404 });
    })
  );
}

function installMatchMedia() {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

/** T08：偏好权威在 IndexedDB；用例前清空 protocol 仓，并在断言前冲干净事务。 */
async function clearBoardPreferencesIdb(): Promise<void> {
  const database = await new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open("tuvis-board-prefs", 1);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains("protocol")) {
        request.result.createObjectStore("protocol");
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
  await new Promise<void>((resolve, reject) => {
    const transaction = database.transaction("protocol", "readwrite");
    transaction.objectStore("protocol").clear();
    transaction.oncomplete = () => {
      database.close();
      resolve();
    };
    transaction.onerror = () => reject(transaction.error);
  });
}

async function flushBoardPreferencesIdb(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 20; i += 1) {
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
  });
}

beforeEach(async () => {
  await clearBoardPreferencesIdb();
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  document.documentElement.classList.remove("dark");
  installMatchMedia();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function card(): HTMLLIElement {
  const li = screen.getByText("proj-shared").closest("li");
  expect(li).not.toBeNull();
  return li as HTMLLIElement;
}

async function openCardAndWaitForDetail() {
  fireEvent.click(card());
  expect(await screen.findByTestId("session-detail")).toBeTruthy();
}

/** 设备失效：点卡片归档 → hideSession 后刷新会话列表，返回 403 → 回配对页 */
async function invalidatePairing(sessionsStatus: { value: "ok" | "forbidden" }) {
  sessionsStatus.value = "forbidden";
  fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
  expect(await screen.findByTestId("pin-input")).toBeTruthy();
  expect(screen.queryByTestId("session-detail")).toBeNull();
}

async function repair(hostName: string) {
  // 宿主切换由 getHost 闭包控制；这里只提交 PIN 触发 onPaired → Board 重挂载
  const pin = screen.getByTestId("pin-input");
  fireEvent.change(pin, { target: { value: "1234" } });
  fireEvent.submit(pin.closest("form") as HTMLFormElement);
  expect(await screen.findByText("proj-shared")).toBeTruthy();
  expect(await screen.findByText(hostName)).toBeTruthy();
}

describe("C04：已确认主机的非空快照隔离", () => {
  const foreignIds = [
    ["缺失", undefined],
    ["null", null],
    ["空字符串", ""],
    ["不匹配", HOST_B],
  ] as const;

  it.each(foreignIds)("SSE 的 hostId %s 时不覆盖 A 的会话", async (_label, hostId) => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const a = sessionFixture({ projectName: "A 快照" });
    const b = sessionFixture({ projectName: "B 快照" });
    installSse(() => okSessions([a], HOST_A));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => hostResponse("host-a"),
        getSessions: () => [a],
      },
      counters
    );
    render(<App />);
    await screen.findByText("host-a");
    await screen.findByText("A 快照");

    await act(async () => {
      MockEventSource.latest().emit("snapshot", okSessions([b], hostId));
      await Promise.resolve();
    });
    expect(screen.queryByText("B 快照")).toBeNull();
    expect(screen.getByText("A 快照")).toBeTruthy();
  });

  it.each(foreignIds)("REST 的 hostId %s 时不覆盖 A 的会话", async (_label, hostId) => {
    vi.useFakeTimers();
    const a = sessionFixture({ projectName: "A 快照" });
    const b = sessionFixture({ projectName: "B 快照" });
    let rest = okSessions([a], HOST_A);
    let reads = 0;
    installSse(() => okSessions([a], HOST_A));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const path = new URL(String(input), "http://localhost").pathname;
        if (path.endsWith("/m/api/v1/pair/status")) {
          return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-a" }), {
            status: 200,
          });
        }
        if (path.endsWith("/m/api/v1/host")) return hostResponse("host-a");
        if (path.endsWith("/m/api/v1/sessions")) {
          reads += 1;
          return new Response(JSON.stringify(rest), { status: 200 });
        }
        return new Response("{}", { status: 404 });
      })
    );
    render(<App />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByText("host-a")).toBeTruthy();
    expect(screen.getByText("A 快照")).toBeTruthy();
    rest = okSessions([b], hostId);
    const before = reads;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(reads).toBeGreaterThan(before);
    expect(screen.queryByText("B 快照")).toBeNull();
    expect(screen.getByText("A 快照")).toBeTruthy();
  });
});

describe("设置打开期间主机状态变化的焦点归位", () => {
  it("换机强制关闭设置并回到看板时，焦点落在齿轮按钮", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let currentHost = "host-a";
    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
      },
      counters
    );
    render(<App />);
    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    // UI-3：设置是顶栏直达键；顶栏不再有 ⋯ 二级入口。
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    fireEvent.click(screen.getByTestId("settings-open"));
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );

    currentHost = "host-b";
    await act(async () => {
      MockEventSource.latest().emit("snapshot", okSessions([sessionFixture()], HOST_B));
    });
    await screen.findByText("host-b");
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId("board-settings-menu"));
  });

  it("403 强制关闭设置并退出配对时，焦点落在配对标题而非 PIN 输入框", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let forbidden = false;
    let resolveHide: ((response: Response) => void) | undefined;
    const pendingHide = new Promise<Response>((resolve) => {
      resolveHide = resolve;
    });
    installSse(() => okSessions([sessionFixture()], HOST_A));
    installFetch(
      {
        getSessionsStatus: () => (forbidden ? "forbidden" : "ok"),
        getHost: () => hostResponse("host-a"),
        getHide: () => pendingHide,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);
    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    fireEvent.click(screen.getByTestId("board-settings-menu"));
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );

    forbidden = true;
    await act(async () => {
      resolveHide?.(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    });
    expect(await screen.findByTestId("pin-input")).toBeTruthy();
    expect(screen.queryByTestId("remote-settings-page")).toBeNull();
    const heading = screen.getByRole("heading", { level: 1 });
    expect(document.activeElement).toBe(heading);
    expect(document.activeElement).not.toBe(screen.getByTestId("pin-input"));
  });
});

describe("C04：主机复核交错", () => {
  function counters(): FetchCounters {
    return {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
  }

  it("B 快照先到且身份复核挂起：A 的归档写入口冻结", async () => {
    const counts = counters();
    let hostCalls = 0;
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let hideWrites = 0;
    installSse(() => okSessions([sessionFixture()], HOST_A));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => (++hostCalls === 1 ? hostResponse("host-a") : pendingHost),
        getHide: () => {
          hideWrites += 1;
          return new Response('{"ok":true}', { status: 200 });
        },
      },
      counts
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);
    await screen.findByText("host-a");
    await screen.findByText("proj-shared");

    act(() =>
      MockEventSource.latest().emit(
        "snapshot",
        okSessions([sessionFixture({ projectName: "B 会话" })], HOST_B)
      )
    );
    await waitFor(() => expect(hostCalls).toBeGreaterThanOrEqual(2));
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await act(async () => {
      await Promise.resolve();
    });
    expect(hideWrites).toBe(0);
    expect(screen.queryByText("B 会话")).toBeNull();
    resolveHost(hostResponse("host-b"));
  });

  it("B 身份确认后消费先前暂存的 B 快照，无需第二帧或 REST", async () => {
    const counts = counters();
    let hostCalls = 0;
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let connections = 0;
    class InitialOnlyEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        connections += 1;
        if (connections === 1)
          setTimeout(() => this.emit("snapshot", okSessions([sessionFixture()], HOST_A)), 0);
      }
    }
    vi.stubGlobal("EventSource", InitialOnlyEventSource);
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () =>
          ++hostCalls === 1
            ? hostResponse("host-a")
            : hostCalls === 2
              ? pendingHost
              : hostResponse("host-b"),
      },
      counts
    );
    render(<App />);
    await screen.findByText("host-a");
    await screen.findByText("proj-shared");
    const readsBefore = counts.sessionsReads;
    act(() =>
      MockEventSource.latest().emit(
        "snapshot",
        okSessions([sessionFixture({ projectName: "B 暂存会话" })], HOST_B)
      )
    );
    await waitFor(() => expect(hostCalls).toBeGreaterThanOrEqual(2));
    expect(screen.queryByText("B 暂存会话")).toBeNull();
    await act(async () => {
      resolveHost(hostResponse("host-b"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-b")).toBeTruthy();
    expect(counts.sessionsReads).toBe(readsBefore);
    expect(await screen.findByText("B 暂存会话")).toBeTruthy();
  });

  it("首帧先于 /host：身份确认后同源跃迁更新已暂存的会话", async () => {
    const counts = counters();
    let resolveHost!: (response: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    installSse(() => okSessions([sessionFixture()], HOST_A));
    installFetch({ getSessionsStatus: () => "ok", getHost: () => pendingHost }, counts);
    render(<App />);
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(screen.queryByText("proj-shared")).toBeNull();
    await act(async () => {
      resolveHost(hostResponse("host-a"));
      await Promise.resolve();
    });
    await screen.findByText("host-a");
    await screen.findByText("proj-shared");
    act(() =>
      MockEventSource.latest().emit("transition", {
        hostId: HOST_A,
        sessionId: SESSION_ID,
        agentType: "claude",
        from: "processing",
        to: "waiting",
        projectName: "proj-shared",
        lastMessage: "需要操作",
        ts: 42,
      })
    );
    const cardElement = screen.getByText("proj-shared").closest("li")!;
    expect(cardElement.textContent).toContain("等待操作");
  });
});

describe("F05：同一 origin 换绑不同主机不恢复旧上下文", () => {
  it("A→B：B 停在看板、不发详情请求、不恢复草稿/预览/偏好", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";

    // C04：SSE 快照与 REST 列表都带当前主机的 hostId；403 重配后必须跟上 host-b。
    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a"); // A 的主机身份已上报

    // A：置顶会话（看板偏好按主机槽位隔离）
    fireEvent.click(screen.getByTestId(`pin-claude-${SESSION_ID}`));
    expect(await screen.findByTestId("pinned-section")).toBeTruthy();

    // A：打开会话、输入草稿、打开文件预览
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 的草稿" } });
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();

    // A：改非默认偏好（dark → light）
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    fireEvent.click(screen.getByTestId("theme-toggle"));
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    const origin = window.location.origin;
    const scopeA = `${origin}|${HOST_A}`;
    // S5：A 的主题只在本页内存，任何浏览器外观键都不写。
    expect(localStorage.getItem(remotePreferencesKey(scopeA))).toBeNull();
    expect(localStorage.getItem("tuvis-theme")).toBeNull();

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.detailReads;

    // 同一地址重新配对主机 B（name/platform 与 A 不同，会话 ID 相同）
    currentHost = "host-b";
    await repair("host-b");

    // B 停在看板：无详情、无任何旧 selected 驱动的详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // B 不套用 A 的偏好：默认深色、B 槽位为空，host-map 仍属 A
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_B}`))).toBeNull();
    expect(localStorage.getItem(remotePreferencesHostMapKey(origin))).toBe(HOST_A);
    // 置顶也按主机隔离：B 看板没有 A 置顶的分区
    expect(screen.queryByTestId("pinned-section")).toBeNull();

    // 用户主动打开 B 的同一个会话：草稿为空、预览未恢复到 A 的文件
    await openCardAndWaitForDetail();
    const bInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    expect(bInput.value).toBe("");
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });

  it("B 的主机身份未到达：停在看板、禁止打开会话且不发详情请求", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost: "host-a" | "deferred" = "host-a";
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    // C04：身份未到达期间底层已是 B：快照/REST 都带 host-host-b（B 数据被暂存）。
    const sessionsHostId = () => (currentHost === "deferred" ? HOST_B : HOST_A);

    installSse(() => okSessions([sessionFixture()], sessionsHostId()));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => (currentHost === "deferred" ? pendingHost : hostResponse("host-a")),
        getSessionsHostId: sessionsHostId,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.detailReads;

    currentHost = "deferred";
    const pin = screen.getByTestId("pin-input");
    fireEvent.change(pin, { target: { value: "1234" } });
    fireEvent.submit(pin.closest("form") as HTMLFormElement);

    // 重配后 Board 重挂载：底层已是 B，快照带 host-host-b 先到，但 /host 身份未到
    // → 身份门暂存最近一份，不消费成当前主机视图（看板上没有可打开的 B 卡片）。
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(screen.queryByText("host-b")).toBeNull(); // host 载荷尚未到达
    expect(screen.queryByText("proj-shared")).toBeNull();
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // 历史入口与活会话共用身份门：未确认时不发归档读请求，也不进历史页
    fireEvent.click(screen.getByTestId("history-open"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(counters.archiveReads).toBe(0);
    expect(screen.queryByTestId("archive-workspace")).toBeNull();

    // 身份未确认时看板偏好写入只进内存：不新增/改写任何 localStorage 记录
    const storageBefore = Object.keys(localStorage)
      .map((key) => `${key}=${localStorage.getItem(key)}`)
      .sort();
    fireEvent.click(screen.getByTestId("theme-toggle"));
    fireEvent.click(screen.getByTestId("sound-toggle"));
    const storageAfter = Object.keys(localStorage)
      .map((key) => `${key}=${localStorage.getItem(key)}`)
      .sort();
    expect(storageAfter).toEqual(storageBefore);

    // 身份到达：消费暂存的 B 快照上板，但不自动恢复旧选择（不发详情读）；
    // 用户随后可正常打开 B 的会话。
    await act(async () => {
      resolveHost?.(hostResponse("host-b"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-b")).toBeTruthy();
    expect(await screen.findByText("proj-shared")).toBeTruthy();
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    await openCardAndWaitForDetail();
  });

  it("缺失 hostId 的快照在身份确认前后均不展示，可信快照可打开", async () => {
    // 缺失 hostId 的首帧不能展示；身份未确认时历史入口也不得读取。
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => pendingHost,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    // 缺失身份的快照不得上板，也不能驱动详情读取。
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(screen.queryByText("proj-shared")).toBeNull();
    expect(screen.queryByText("host-a")).toBeNull();
    const detailReadsBefore = counters.detailReads;
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsBefore);

    // 历史入口同门：未确认时不发归档读请求，也不进历史页。
    fireEvent.click(screen.getByTestId("history-open"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(counters.archiveReads).toBe(0);
    expect(screen.queryByTestId("archive-workspace")).toBeNull();

    // 收尾：/host 晚到确认后正例可打开会话（身份门放行）。
    await act(async () => {
      resolveHost?.(hostResponse("host-a"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-a")).toBeTruthy();
    expect(screen.queryByText("proj-shared")).toBeNull();
    act(() => MockEventSource.latest().emit("snapshot", okSessions([sessionFixture()], HOST_A)));
    await screen.findByText("proj-shared");
    await openCardAndWaitForDetail();
  });

  it("同一主机重连：保守回看板、不自动恢复旧选择；旧 store 已替换（重开同会话为空）", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    const currentHost = "host-a";

    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 重连前的草稿" } });
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.detailReads;

    await repair("host-a");

    // 同一主机也不自动恢复旧选择；旧 selected 不驱动详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // 旧 store 实例已作废：同 scope 同会话重新打开也不恢复草稿/预览
    await openCardAndWaitForDetail();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-bc"));
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });

  it("A 探针挂起 → B 配对 → 释放：不再向 B 发任何写请求", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let probePending = false;
    let resolveProbe: ((response: Response) => void) | null = null;
    const pendingProbe = new Promise<Response>((resolve) => {
      resolveProbe = resolve;
    });

    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
        getApproveOptions: () =>
          probePending
            ? pendingProbe
            : new Response(
                JSON.stringify({
                  available: false,
                  options: [],
                  verifiedWith: "test",
                  currentVersion: null,
                  drift: false,
                }),
                { status: 200 }
              ),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 发送中的草稿" } });
    const probeReadsBeforeSend = counters.probeReads;
    probePending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() =>
      expect(counters.probeReads).toBeGreaterThanOrEqual(probeReadsBeforeSend + 1)
    );
    expect(counters.sendWrites).toBe(0);

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");
    expect(counters.sendWrites).toBe(0);
    const detailReadsBeforeProbeRelease = counters.detailReads;

    // 旧 A 的探针迟到返回（none → 无旧 epoch 校验时会转向 sessionSend）：
    // epoch 已变 → 不得转向 sessionSend/sessionQuestionAnswer
    await act(async () => {
      resolveProbe?.(
        new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        )
      );
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(counters.sendWrites).toBe(0);
    expect(counters.answerWrites).toBe(0);
    expect(counters.detailReads).toBe(detailReadsBeforeProbeRelease);
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
    expect(await screen.findByText("host-b")).toBeTruthy();
  });

  it("A 问答探针挂起 → B 配对 → 释放：不向 B 发 sessionQuestionAnswer", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let questionPending = false;
    let resolveQuestion: ((response: Response) => void) | null = null;
    const pendingQuestion = new Promise<Response>((resolve) => {
      resolveQuestion = resolve;
    });

    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
        getQuestion: () =>
          questionPending
            ? pendingQuestion
            : new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "自由作答路径草稿" } });
    const probeReadsBeforeSend = counters.probeReads;
    questionPending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() =>
      expect(counters.probeReads).toBeGreaterThanOrEqual(probeReadsBeforeSend + 1)
    );

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");
    const detailReadsBeforeQuestionRelease = counters.detailReads;

    await act(async () => {
      resolveQuestion?.(
        new Response(
          JSON.stringify({
            available: true,
            answerable: true,
            freeText: true,
            questions: [{ question: "继续吗？", multiSelect: false }],
          }),
          { status: 200 }
        )
      );
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(counters.answerWrites).toBe(0);
    expect(counters.sendWrites).toBe(0);
    expect(counters.detailReads).toBe(detailReadsBeforeQuestionRelease);
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
  });

  it("A 发送回执挂起 → B 配对并输入新草稿 → A 迟到成功回执不写 B", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let sendPending = false;
    let resolveSend: ((response: Response) => void) | null = null;
    const pendingSend = new Promise<Response>((resolve) => {
      resolveSend = resolve;
    });

    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
        getSend: () =>
          sendPending
            ? pendingSend
            : new Response(JSON.stringify({ status: "delivered" }), {
                status: 200,
              }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 发送中的草稿" } });
    sendPending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(counters.sendWrites).toBe(1));

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");

    // B 打开同一会话并输入自己的草稿（旧 store 已被替换，B 的输入只落 B 的槽位）
    await openCardAndWaitForDetail();
    const bInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(bInput.disabled).toBe(false));
    fireEvent.change(bInput, { target: { value: "B 的新草稿" } });
    const detailReadsBeforeReceiptRelease = counters.detailReads;

    await act(async () => {
      resolveSend?.(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });

    expect(counters.sendWrites).toBe(1); // 只有 A 那一次；B 零写
    expect(counters.detailReads).toBe(detailReadsBeforeReceiptRelease);
    expect(bInput.value).toBe("B 的新草稿");
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
  });

  it("A 的历史 403 迟到 → B 已配对时不得清 B / 回配对页", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let archivedPending = false;
    let resolveArchived: ((response: Response) => void) | null = null;
    const pendingArchived = new Promise<Response>((resolve) => {
      resolveArchived = resolve;
    });

    installSse(() => okSessions([sessionFixture()], `host-${currentHost}`));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSessionsHostId: () => `host-${currentHost}`,
        getArchived: () =>
          archivedPending
            ? pendingArchived
            : new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    archivedPending = true;
    fireEvent.click(screen.getByTestId("history-open"));
    expect(await screen.findByTestId("archive-workspace")).toBeTruthy();

    // A 的历史请求仍挂起时设备失效 → 回配对页 → B 配对
    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");

    // A 的迟到 403 返回：不得把 B 踢回配对页
    await act(async () => {
      resolveArchived?.(new Response(JSON.stringify({ error: "unpaired" }), { status: 403 }));
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(screen.queryByTestId("pin-input")).toBeNull();
    expect(screen.queryByTestId("archive-workspace")).toBeNull();
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(await screen.findByText("host-b")).toBeTruthy();
  });

  it("首次 /host 确认后归档成功：卡片与服务端一致、SSE 恢复", async () => {
    resetFirstSeenHostCacheForTests();
    resetPairingEpochForTests();
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let resolveHide: ((response: Response) => void) | null = null;
    const pendingHide = new Promise<Response>((resolve) => {
      resolveHide = resolve;
    });
    let serverSessions = [sessionFixture()];

    // 带可信身份的首帧暂存，直到 /host 确认后才能上板并发起归档。
    installSse(() => okSessions(serverSessions, HOST_A));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => pendingHost,
        getSessions: () => serverSessions,
        getSessionsHostId: () => HOST_A,
        getHide: () => pendingHide,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await act(async () => {
      resolveHost?.(hostResponse("host-a"));
      await Promise.resolve();
    });
    await screen.findByText("proj-shared");
    expect(MockEventSource.instances).toHaveLength(1);
    // 确认身份后发起归档。
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await waitFor(() => expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull());

    expect(await screen.findByText("host-a")).toBeTruthy();

    // 归档成功：服务端已无该卡 → 刷新后卡片保持移除，SSE 重新建立
    serverSessions = [];
    const sessionsReadsBefore = counters.sessionsReads;
    await act(async () => {
      resolveHide?.(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      await Promise.resolve();
    });
    await waitFor(() => expect(counters.sessionsReads).toBeGreaterThan(sessionsReadsBefore));
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2));
    expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull();
    expect(screen.queryByTestId(`session-claude-${SESSION_ID}`)).toBeNull();
  });

  it("首次 /host 确认后归档失败：回执能回滚卡片并恢复 SSE", async () => {
    resetFirstSeenHostCacheForTests();
    resetPairingEpochForTests();
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let rejectHide: ((error: Error) => void) | null = null;
    const pendingHide = new Promise<Response>((_resolve, reject) => {
      rejectHide = reject;
    });
    const serverSessions = [sessionFixture()];

    // 带可信身份的首帧暂存，直到 /host 确认后才能上板并发起归档。
    installSse(() => okSessions(serverSessions, HOST_A));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => pendingHost,
        getSessions: () => serverSessions,
        getSessionsHostId: () => HOST_A,
        getHide: () => pendingHide,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await act(async () => {
      resolveHost?.(hostResponse("host-a"));
      await Promise.resolve();
    });
    await screen.findByText("proj-shared");
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await waitFor(() => expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull());

    expect(await screen.findByText("host-a")).toBeTruthy();

    const sessionsReadsBefore = counters.sessionsReads;
    await act(async () => {
      rejectHide?.(new Error("network down"));
      await Promise.resolve();
    });
    await waitFor(() => expect(screen.getByTestId(`card-close-${SESSION_ID}`)).toBeTruthy());
    await waitFor(() => expect(counters.sessionsReads).toBeGreaterThan(sessionsReadsBefore));
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2));
  });

  it("普通同地址换主机：B 的非空会话快照先于 /host 到达时不得渲染成 A 或写 A 偏好", async () => {
    // C04 / R05 普通（非 403）同地址换主机：凭据不变、底层换机。
    // B 的 SSE 快照与 REST 列表先于 /host 身份到达；必须等身份对齐后才消费。
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const origin = window.location.origin;
    // B 的快照与 A 会话不同（id/项目名/标题都不同），才能判断被当成谁。
    const sessionA = sessionFixture({ id: "sess-A", projectName: "proj-A", title: "A 专属会话" });
    const sessionB = sessionFixture({ id: "sess-B", projectName: "proj-B", title: "B 专属会话" });
    let hostCalls = 0;
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let resolveSessions: ((response: Response) => void) | null = null;
    const pendingSessions = new Promise<Response>((resolve) => {
      resolveSessions = resolve;
    });
    // A 阶段 SSE/REST 都给 A（host-host-a）；换机后 SSE 立即给 B（host-host-b），
    // REST 挂起（A 的迟到对账响应仍带 host-host-a）。
    let sseSnapshot = [sessionA];
    let sseHostId = HOST_A;
    let restResponse: Response | Promise<Response> = new Response(
      JSON.stringify(okSessions([sessionA], HOST_A)),
      { status: 200 }
    );

    class ScriptedEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(() => this.emit("snapshot", okSessions(sseSnapshot, sseHostId)), 0);
      }
    }
    vi.stubGlobal("EventSource", ScriptedEventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = new URL(String(input), "http://localhost");
        if (url.pathname.endsWith("/m/api/v1/pair/status")) {
          return new Response(JSON.stringify({ paired: true, approved: true, hostId: "host-a" }), {
            status: 200,
          });
        }
        if (url.pathname.endsWith("/m/api/v1/host")) {
          hostCalls += 1;
          // 第 1 次给 A；第 2 次（身份门触发的复核）挂起，模拟 B 的 host 身份晚到；
          // 复核确认 B 后 Board 重新装载身份，第 3 次起给 B。
          if (hostCalls === 1) return hostResponse("host-a");
          if (hostCalls === 2) return pendingHost;
          return hostResponse("host-b");
        }
        if (url.pathname.endsWith("/m/api/v1/sessions")) return restResponse;
        return new Response(JSON.stringify({ error: "not_found" }), { status: 404 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);

    try {
      render(<App />);
      await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
      });
      await act(async () => {
        for (let i = 0; i < 20; i += 1) {
          await new Promise<void>((resolve) => setImmediate(resolve));
        }
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
        await Promise.resolve();
      });

      // A 已确认、已上板：A 的置顶与主题偏好都落在 A 的槽位。
      expect(screen.getByText("proj-A")).toBeTruthy();
      expect(screen.getByText("host-a")).toBeTruthy();
      fireEvent.click(screen.getByTestId(`pin-claude-${sessionA.id}`));
      expect(screen.getByTestId("pinned-section")).toBeTruthy();
      fireEvent.click(screen.getByTestId("theme-toggle"));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });
      await flushBoardPreferencesIdb();
      const aPrefsKey = `${boardPreferencesStorageKey(HOST_A)}:idb-cache`;
      const aPrefsBefore = localStorage.getItem(aPrefsKey);
      expect(aPrefsBefore).not.toBeNull();
      expect(JSON.parse(aPrefsBefore!).pinned["claude:sess-A"]).toBeTypeOf("number");
      // S5：主题只在本页内存生效，不写可跨刷新恢复的浏览器外观草稿。
      expect(document.documentElement.classList.contains("dark")).toBe(false);
      expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_A}`))).toBeNull();

      // 底层已换机：B 的 SSE 快照（host-host-b）先抵达，A 的 REST 对账挂起，
      // /host 身份尚未到达。
      sseSnapshot = [sessionB];
      sseHostId = HOST_B;
      restResponse = pendingSessions;
      await act(async () => {
        MockEventSource.latest().emit("snapshot", okSessions(sseSnapshot, sseHostId));
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });

      // 身份未确认：B 的会话不得被消费/渲染成 A（只认同一份已确认身份）。
      expect(screen.queryByText("proj-B")).toBeNull();
      expect(screen.getByText("proj-A")).toBeTruthy();
      // A 的偏好槽位零写入：置顶记录、远程偏好 key 与 host-map 都保持原样。
      expect(localStorage.getItem(aPrefsKey)).toBe(aPrefsBefore);
      expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_B}`))).toBeNull();
      expect(localStorage.getItem(remotePreferencesHostMapKey(origin))).toBe(HOST_A);

      // 30s 对账 tick 取到挂起的 REST（B 阶段列表先挂起，迟到响应是 A 的数据）。
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
        await Promise.resolve();
      });
      expect(screen.queryByText("proj-B")).toBeNull();

      // A 的 REST 对账此时迟到返回 A 的会话（host-host-a）：与已确认 A 同源可消费，
      // 但绝不能把 B 的暂存快照当作当前视图。
      await act(async () => {
        resolveSessions?.(
          new Response(JSON.stringify(okSessions([sessionA], HOST_A)), { status: 200 })
        );
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });
      expect(screen.queryByText("proj-B")).toBeNull();
      expect(screen.getByText("proj-A")).toBeTruthy();

      // /host 复核挂起返回 B：身份对齐后消费暂存的 B 快照（REST 仍在途/迟到也不影响），
      // 且始终自带已确认 hostId。
      await act(async () => {
        resolveHost?.(hostResponse("host-b"));
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });
      // 本用例全程 fake timers：RTL waitFor 无法自行推进假时钟，用同步查询断言已渲染状态。
      expect(screen.getByText("host-b")).toBeTruthy();
      expect(screen.queryByText("proj-A")).toBeNull();
      // B 不继承 A 的置顶/主题：B 槽位依旧为空，host-map 仍属 A。
      expect(screen.queryByTestId("pinned-section")).toBeNull();
      expect(localStorage.getItem(boardPreferencesStorageKey(HOST_B))).toBeNull();
      expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_B}`))).toBeNull();
      expect(localStorage.getItem(remotePreferencesHostMapKey(origin))).toBe(HOST_A);

      // 正常重新确认后 B 的卡片可点开（身份门放行正例），A 的偏好槽位全程零新增写入。
      fireEvent.click(
        screen.getByText("proj-B").closest("li")!.querySelector("button") as HTMLButtonElement
      );
      expect(screen.getByTestId("session-detail")).toBeTruthy();
      expect(localStorage.getItem(aPrefsKey)).toBe(aPrefsBefore);
    } finally {
      resolveSessions?.(
        new Response(JSON.stringify(okSessions([sessionB], HOST_B)), { status: 200 })
      );
      resolveHost?.(hostResponse("host-b"));
      vi.useRealTimers();
    }
  });
});
