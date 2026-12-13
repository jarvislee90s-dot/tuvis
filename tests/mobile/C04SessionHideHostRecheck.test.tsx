// C04 / R05：`/session-hide/guarded` 在「主机冲突复核」期间必须零归档；复核确认
// 仍是同一主机后，归档写入口恢复，且请求体携带确认时的 expectedHostId。使用真实
// Board/App 渲染（只 mock fetch/EventSource）。
//
// 独立文件：既有 tests/mobile/pairHostSwitch.test.tsx 保持不动，避免与其它 C04
// 用例互相耦合；本文件只锁这两个行为。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";

const SESSION_ID = "sess-c04-hide-recheck";
const HOST_A = "host-host-a";
const HOST_B = "host-host-b";

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: SESSION_ID,
    agentType: "claude",
    projectName: "proj-hide-recheck",
    projectPath: "/tmp/proj-hide-recheck",
    title: "复核归档会话",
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

function okSessions(sessions: Session[], hostId?: string): SessionsResponse {
  return { sessions, totalCount: sessions.length, waitingCount: 0, hostId };
}

function hostResponse(name: string): Response {
  return new Response(
    JSON.stringify({
      host: { hostId: `host-${name}`, name, platform: "macos", version: "0.4.1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
}

interface GuardedHideRequest {
  sessionId?: string;
  expectedHostId?: string;
}

interface Harness {
  readonly hostCalls: number;
  readonly hideWrites: number;
  readonly lastHideBody: GuardedHideRequest | null;
  resolveRecheck: (response: Response) => void;
}

/** 初始 /host = A；收到外来快照触发的复核请求保持挂起，由用例显式放行。 */
function installHarness(): Harness {
  let hostCalls = 0;
  let hideWrites = 0;
  let lastHideBody: GuardedHideRequest | null = null;
  let resolveRecheck!: (response: Response) => void;
  const pendingRecheck = new Promise<Response>((resolve) => {
    resolveRecheck = resolve;
  });

  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", okSessions([sessionFixture()], HOST_A)), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/m/api/v1/host")) {
        hostCalls += 1;
        return hostCalls === 1 ? hostResponse("host-a") : pendingRecheck;
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(okSessions([sessionFixture()], HOST_A)), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-hide/guarded")) {
        hideWrites += 1;
        lastHideBody = JSON.parse(String(init?.body ?? "{}")) as GuardedHideRequest;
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
    get hideWrites() {
      return hideWrites;
    },
    get lastHideBody() {
      return lastHideBody;
    },
    resolveRecheck,
  };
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

/** 发一份外来主机的 SSE 快照：Board 应暂存并立即触发 /host 复核。 */
async function emitForeignSnapshotAndWaitForRecheck(harness: Harness, projectName: string) {
  act(() => {
    MockEventSource.latest().emit(
      "snapshot",
      okSessions([sessionFixture({ projectName })], HOST_B)
    );
  });
  await waitFor(() => expect(harness.hostCalls).toBeGreaterThanOrEqual(2));
}

beforeEach(() => {
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  installMatchMedia();
  MockEventSource.reset();
  MockEventSource.setFixtureHostId(null);
  vi.spyOn(window, "confirm").mockReturnValue(true);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("C04 /session-hide 的主机复核门", () => {
  it("主机冲突复核挂起时，点击归档不发起 hideSession", async () => {
    const harness = installHarness();
    render(<App />);
    await screen.findByText("host-a");
    await screen.findByText("proj-hide-recheck");

    await emitForeignSnapshotAndWaitForRecheck(harness, "B 冲突快照");

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await act(async () => {
      await Promise.resolve();
    });

    expect(harness.hideWrites).toBe(0);
    expect(harness.lastHideBody).toBeNull();
    expect(screen.queryByText("B 冲突快照")).toBeNull();
    expect(screen.getByText("proj-hide-recheck")).toBeTruthy();
  });

  it("复核确认仍是同一主机后，归档恢复可写且冲突快照不上板", async () => {
    const harness = installHarness();
    render(<App />);
    await screen.findByText("host-a");
    await screen.findByText("proj-hide-recheck");

    await emitForeignSnapshotAndWaitForRecheck(harness, "B 冲突快照");

    // 复核挂起期间先点一次：不得产生写请求（与上一用例同一门）。
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await act(async () => {
      await Promise.resolve();
    });
    expect(harness.hideWrites).toBe(0);
    expect(harness.lastHideBody).toBeNull();

    // /host 复核回执 = 当前已确认的 A：同一主机，解除冲突并丢弃 B 快照。
    await act(async () => {
      harness.resolveRecheck(hostResponse("host-a"));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(screen.queryByText("B 冲突快照")).toBeNull();
    expect(screen.getByText("proj-hide-recheck")).toBeTruthy();

    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await waitFor(() => expect(harness.hideWrites).toBe(1));
    expect(harness.lastHideBody).toMatchObject({
      sessionId: SESSION_ID,
      expectedHostId: HOST_A,
    });
  });
});
