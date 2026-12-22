// C04 / R05：异主机或缺 hostId 的 SSE transition 到达时必须**同步**冻结归档/偏好
// 写入口；复核请求在途时先到的 B 事件不能被旧 A 回执解除，旧回执还须补发一次复核；
// 复核确认 B 后消费暂存的 B 快照并恢复写；复核确认仍是同一主机后同样恢复写。
//
// 独立文件：不改 pairHostSwitch.test.tsx / C04SessionHideHostRecheck.test.tsx /
// C04FirstSyncRace.test.tsx 等既有用例，避免与其它 C04 代理测试互相耦合。
// 使用真实 App/Board 渲染，只替身 fetch 与 EventSource；REST/SSE 载荷按后端协议
// 携带 hostId（快照 / transition），写请求断言 expectedHostId。
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { boardPreferencesStorageKey } from "@/mobile/board-preferences";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse, TransitionEvent } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";

const SESSION_ID = "sess-c04-transition-freeze";
const HOST_A = "c04-transition-host-a";
const HOST_B = "c04-transition-host-b";

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: SESSION_ID,
    agentType: "claude",
    projectName: "proj-c04-freeze",
    projectPath: "/tmp/proj-c04-freeze",
    title: "C04 冻结会话",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-12-01T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

const sessionA = sessionFixture({ projectName: "proj-c04-a" });
const sessionB = sessionFixture({ projectName: "proj-c04-b", status: "waiting" });

function okSessions(sessions: Session[], hostId?: string): SessionsResponse {
  return { sessions, totalCount: sessions.length, waitingCount: 0, hostId };
}

/** GET /m/api/v1/host 的协议载荷（hostId 为写请求的唯一身份依据）。 */
function hostResponse(hostId: string, name: string): Response {
  return new Response(
    JSON.stringify({
      host: { hostId, name, platform: "macos", version: "0.4.1", bootId: `boot-${name}` },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
}

/** SSE transition 帧：hostId 缺省 = 宿主未提供身份（不得猜）。 */
function transition(hostId: string | undefined): TransitionEvent {
  return {
    ...(hostId === undefined ? {} : { hostId }),
    sessionId: SESSION_ID,
    agentType: "claude",
    from: "processing",
    to: "waiting",
    projectName: "proj-c04-a",
    lastMessage: null,
    flapFromSubagentActivity: false,
    ts: 42,
  };
}

interface FetchHarness {
  readonly hostCalls: number;
  readonly hideRequests: Array<{ sessionId: string; expectedHostId: string }>;
}

/** 只替身网络层：/host 按调用序脚本化；/sessions 默认返回 A 快照；
 *  /session-hide/guarded 记录真实写法请求体（sessionId + expectedHostId）。 */
function installFetch(options: {
  getHost: (call: number) => Response | Promise<Response>;
  getSessions?: () => Response | Promise<Response>;
}): FetchHarness {
  let hostCalls = 0;
  const hideRequests: Array<{ sessionId: string; expectedHostId: string }> = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return new Response(JSON.stringify({ paired: true, approved: true, hostId: HOST_A }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/m/api/v1/host")) {
        hostCalls += 1;
        return options.getHost(hostCalls);
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return (
          options.getSessions?.() ??
          new Response(JSON.stringify(okSessions([sessionA], HOST_A)), { status: 200 })
        );
      }
      if (url.pathname.endsWith("/session-hide/guarded")) {
        hideRequests.push(
          JSON.parse(String(init?.body ?? "{}")) as {
            sessionId: string;
            expectedHostId: string;
          }
        );
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      if (url.pathname.endsWith("/pair/pin")) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      return new Response(JSON.stringify({ error: "not_found" }), { status: 404 });
    })
  );
  return {
    get hostCalls() {
      return hostCalls;
    },
    hideRequests,
  };
}

/** 真实 Board 消费的 SSE 替身：按连接序号决定是否送首帧快照（null = 本连接不送）。 */
function installSse(snapshotForConnection: (connection: number) => SessionsResponse | null) {
  let connections = 0;
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      const snapshot = snapshotForConnection(++connections);
      if (snapshot !== null) setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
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

/** 推进假时钟并冲干净 fetch/React 微任务（RTL waitFor 不会自行推进假时钟）。 */
async function settle(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();
    await Promise.resolve();
    await vi.advanceTimersByTimeAsync(0);
  });
  // IDB 事务走真实 setImmediate（未 fake）：让保存回执/派生缓存落地。
  await act(async () => {
    for (let i = 0; i < 20; i += 1) {
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
  });
}

/** 分步推进直到条件成立；用于等待补发复核等由生产逻辑决定时序的请求。 */
async function advanceUntil(predicate: () => boolean, maxMs: number, stepMs = 100) {
  for (let elapsed = 0; elapsed < maxMs; elapsed += stepMs) {
    if (predicate()) return;
    await settle(stepMs);
  }
  expect(predicate()).toBe(true);
}

/** T08：偏好权威在 IndexedDB；每个用例前清空 protocol 仓。 */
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

beforeEach(async () => {
  await clearBoardPreferencesIdb();
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  MockEventSource.reset();
  MockEventSource.setFixtureHostId(null);
  installMatchMedia();
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("C04 transition 的主机冻结门", () => {
  it("异主机 transition 到达时同步冻结归档与偏好写入口", async () => {
    installSse(() => okSessions([sessionA], HOST_A));
    const harness = installFetch({ getHost: () => hostResponse(HOST_A, "host-a") });
    render(<App />);
    await settle();
    expect(screen.getByText("proj-c04-a")).toBeTruthy();

    act(() => {
      MockEventSource.latest().emit("transition", transition(HOST_B));
    });

    // 同步冻结：不等待 /host 复核回执，归档与偏好动作都必须零写。
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(harness.hideRequests).toHaveLength(0);
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();

    // 复核回执到达后也不得补写冻结期间的用户动作。
    await settle();
    expect(harness.hideRequests).toHaveLength(0);
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();
  });

  it("缺 hostId 的 transition 立即冻结，复核确认同主机后恢复写入口", async () => {
    const sameHostRecheck = deferred<Response>();
    installSse(() => okSessions([sessionA], HOST_A));
    const harness = installFetch({
      getHost: (call) => (call === 1 ? hostResponse(HOST_A, "host-a") : sameHostRecheck.promise),
    });
    render(<App />);
    await settle();
    expect(screen.getByText("proj-c04-a")).toBeTruthy();

    act(() => {
      MockEventSource.latest().emit("transition", transition(undefined));
    });
    // 缺身份必须触发复核（请求挂起，由用例显式放行）；冻结无需等复核发起。
    await advanceUntil(() => harness.hostCalls >= 2, 1_000);

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(harness.hideRequests).toHaveLength(0);
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();

    // 复核确认仍是已确认的 A：解冻，写入口恢复。
    await act(async () => {
      sameHostRecheck.resolve(hostResponse(HOST_A, "host-a"));
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });

    fireEvent.click(screen.getByTestId("board-sort-project"));
    await settle();
    expect(localStorage.getItem(`${boardPreferencesStorageKey(HOST_A)}:idb-cache`)).not.toBeNull();

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await settle();
    expect(harness.hideRequests).toHaveLength(1);
    expect(harness.hideRequests[0]).toEqual({
      agentType: "claude",
      sessionId: SESSION_ID,
      expectedHostId: HOST_A,
    });
  });

  it("复核在途时先收到 B 事件：旧 A 回执不得解冻并须补发复核，确认 B 后消费暂存", async () => {
    const staleA = deferred<Response>();
    const recheckB = deferred<Response>();
    // 只有首个 SSE 连接送 A 快照；B 视图只能来自被暂存的那份 B 快照。
    installSse((connection) => (connection === 1 ? okSessions([sessionA], HOST_A) : null));
    const harness = installFetch({
      getHost: (call) => {
        if (call === 1) return hostResponse(HOST_A, "host-a");
        if (call === 2) return staleA.promise; // 30s 复核：先发出、对应身份仍是 A
        if (call === 3) return recheckB.promise; // 旧 A 回执后必须补发的复核
        return hostResponse(HOST_B, "host-b");
      },
      getSessions: () =>
        new Response(JSON.stringify(okSessions([sessionA], HOST_A)), { status: 200 }),
    });
    render(<App />);
    await settle();
    expect(screen.getByText("proj-c04-a")).toBeTruthy();

    // 身份仍是 A 时发出一次 /host 复核，并保持挂起。
    await advanceUntil(() => harness.hostCalls >= 2, 31_000);
    expect(harness.hostCalls).toBe(2);

    // 复核在途时 B 的 transition + 快照先到：冻结写入口、暂存 B、不先上板。
    act(() => {
      MockEventSource.latest().emit("transition", transition(HOST_B));
      MockEventSource.latest().emit("snapshot", okSessions([sessionB], HOST_B));
    });
    expect(screen.queryByText("proj-c04-b")).toBeNull();
    expect(screen.getByText("proj-c04-a")).toBeTruthy();

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(harness.hideRequests).toHaveLength(0);
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();

    // 旧 A 回执（请求先于 B 事件发出）到达：不得解除冻结，且必须补发复核。
    await act(async () => {
      staleA.resolve(hostResponse(HOST_A, "host-a"));
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });
    await advanceUntil(() => harness.hostCalls >= 3, 2_000);

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(harness.hideRequests).toHaveLength(0);
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();

    // 补发的复核确认 B：消费暂存的 B 快照（该连接不再送新快照）。
    await act(async () => {
      recheckB.resolve(hostResponse(HOST_B, "host-b"));
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("proj-c04-b")).toBeTruthy();
    expect(screen.queryByText("proj-c04-a")).toBeNull();

    // 确认 B 后恢复写：偏好落 B 槽位，归档请求带 B 的 expectedHostId。
    fireEvent.click(screen.getByTestId("board-sort-project"));
    await settle();
    expect(localStorage.getItem(`${boardPreferencesStorageKey(HOST_B)}:idb-cache`)).not.toBeNull();
    expect(localStorage.getItem(boardPreferencesStorageKey(HOST_A))).toBeNull();

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await settle();
    expect(harness.hideRequests).toHaveLength(1);
    expect(harness.hideRequests[0]).toEqual({
      agentType: "claude",
      sessionId: SESSION_ID,
      expectedHostId: HOST_B,
    });
  });
});
