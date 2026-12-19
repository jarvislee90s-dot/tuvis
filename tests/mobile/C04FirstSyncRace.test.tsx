import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import Board from "@/mobile/Board";
import SessionDetail from "@/mobile/SessionDetail";
import MessageComposer from "@/mobile/MessageComposer";
import {
  currentConfirmedHostId,
  fetchQueue,
  fetchSessionFiles,
  resetConfirmedHostIdForTests,
} from "@/mobile/api";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import {
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => {
  unpinZh();
});

const HOST_A = "first-sync-host-a";
const session: Session = {
  id: "shared",
  agentType: "claude",
  projectName: "A 会话",
  projectPath: "/tmp/a",
  title: "任务",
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
};
const snapshot = () => ({ hostId: HOST_A, sessions: [session], totalCount: 1, waitingCount: 0 });
const host = (hostId: string | null = HOST_A) =>
  new Response(
    JSON.stringify({
      host: { hostId, name: "A host", platform: "macos", version: "1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}
function installSse() {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot()), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}
beforeEach(() => {
  localStorage.clear();
  resetFirstSeenHostCacheForTests();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
  setRemotePreferencesScope(null);
  MockEventSource.reset();
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      addListener() {},
      removeListener() {},
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent: () => false,
    }),
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("C04 身份退化与换主机", () => {
  const hostB = "first-sync-host-b";

  async function startDegradation(archivePending: boolean) {
    vi.useFakeTimers();
    const recovery = deferred<Response>();
    const archive = deferred<Response>();
    let hostCalls = 0;
    let archiveWrites = 0;
    let connections = 0;
    class ControlledEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        if (++connections === 1) setTimeout(() => this.emit("snapshot", snapshot()), 0);
      }
    }
    vi.stubGlobal("EventSource", ControlledEventSource);
    vi.spyOn(window, "confirm").mockReturnValue(true);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/m/api/v1/pair/status")) return new Response("{}", { status: 404 });
        if (url.endsWith("/host")) {
          hostCalls += 1;
          if (hostCalls === 1) return host();
          if (hostCalls === 2) return host(null);
          return recovery.promise;
        }
        if (url.endsWith("/session-hide/guarded")) {
          archiveWrites += 1;
          return archive.promise;
        }
        if (url.endsWith("/sessions"))
          return new Response(JSON.stringify(snapshot()), { status: 200 });
        return new Response("{}", { status: 404 });
      })
    );
    const onOpenSession = vi.fn();
    render(
      <Board
        onPaired={vi.fn()}
        onUnpaired={vi.fn()}
        onOpenHistory={() => {}}
        onOpenSession={onOpenSession}
      />
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("A 会话")).toBeTruthy();
    expect(currentConfirmedHostId()).toBe(HOST_A);
    const original = MockEventSource.latest();
    if (archivePending) {
      fireEvent.click(screen.getByTestId("card-close-shared"));
      await act(async () => {
        await Promise.resolve();
      });
      expect(archiveWrites).toBe(1);
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(hostCalls).toBeGreaterThanOrEqual(3);
    return { recovery, archive, original, onOpenSession, archiveWrites: () => archiveWrites };
  }

  it("A 退化后恢复为 B：清除旧身份，旧卡片不能发起操作", async () => {
    const state = await startDegradation(false);
    expect(currentConfirmedHostId()).toBe("");
    await act(async () => {
      state.recovery.resolve(host(hostB));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(currentConfirmedHostId()).toBe(hostB);
    const oldCard = screen.queryByText("A 会话");
    if (oldCard) {
      fireEvent.click(oldCard.closest("li")!);
      const close = screen.queryByTestId("card-close-shared");
      if (close) fireEvent.click(close);
    }
    await act(async () => {
      await Promise.resolve();
    });
    expect(state.onOpenSession).not.toHaveBeenCalled();
    expect(state.archiveWrites()).toBe(0);
    expect(oldCard).toBeNull();
  });

  it("归档在途时身份退化并恢复：不等旧回执即可重建 SSE", async () => {
    const state = await startDegradation(true);
    expect(currentConfirmedHostId()).toBe("");
    await act(async () => {
      state.recovery.resolve(host(hostB));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(currentConfirmedHostId()).toBe(hostB);
    expect(MockEventSource.latest()).not.toBe(state.original);
    expect(state.original.closed).toBe(true);
    act(() =>
      MockEventSource.latest().emit("snapshot", {
        hostId: hostB,
        sessions: [{ ...session, projectName: "B 会话" }],
        totalCount: 1,
        waitingCount: 0,
      })
    );
    expect(screen.getByText("B 会话")).toBeTruthy();
    await act(async () => {
      state.archive.resolve(new Response('{"ok":true}', { status: 200 }));
      await Promise.resolve();
    });
    expect(screen.getByText("B 会话")).toBeTruthy();
    expect(state.archiveWrites()).toBe(1);
  });

  it("退化关闭的旧连接排队回调不能恢复 A 快照或污染 B 缓存", async () => {
    const state = await startDegradation(false);
    expect(currentConfirmedHostId()).toBe("");
    await act(async () => {
      state.recovery.resolve(host(hostB));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(currentConfirmedHostId()).toBe(hostB);
    const current = MockEventSource.latest();
    expect(current).not.toBe(state.original);
    act(() =>
      current.emit("snapshot", {
        hostId: hostB,
        sessions: [{ ...session, projectName: "B 会话" }],
        totalCount: 1,
        waitingCount: 0,
      })
    );
    expect(screen.getByText("B 会话")).toBeTruthy();
    act(() => {
      state.original.emitQueued("snapshot", snapshot());
      state.original.emitQueued("transition", {
        hostId: HOST_A,
        sessionId: "shared",
        agentType: "claude",
        from: "processing",
        to: "waiting",
        projectName: "A 会话",
        lastMessage: null,
        ts: 42,
      });
    });
    expect(screen.queryByText("A 会话")).toBeNull();
    expect(screen.getByText("B 会话").closest("li")!.textContent).toContain("运行中");
    expect(currentConfirmedHostId()).toBe(hostB);
  });
});

describe("C04 首帧身份同步竞态", () => {
  it("A 插队迟到回执不触发 B 对账", async () => {
    const jump = deferred<Response>();
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("session-send-info"))
          return new Response(JSON.stringify({ injectable: true, channels: ["tmux"] }));
        if (url.includes("session-queue/jump")) return jump.promise;
        if (url.includes("session-queue")) {
          reads++;
          return new Response(
            JSON.stringify({
              hostId: HOST_A,
              items: [{ id: 7, content: "A queue", position: 1, enqueuedAt: 1 }],
            })
          );
        }
        return new Response(JSON.stringify({ available: false }), { status: 200 });
      })
    );
    render(<MessageComposer session={session} expectedHostId={HOST_A} />);
    fireEvent.click(await screen.findByTestId("queue-jump"));
    fireEvent.click(screen.getByTestId("queue-jump-confirm-yes"));
    await act(async () => {
      await Promise.resolve();
    });
    const before = reads;
    act(() => {
      advancePairingEpoch();
    });
    await act(async () => {
      jump.resolve(new Response(JSON.stringify({ status: "failed", error: "busy" })));
      await Promise.resolve();
    });
    expect(reads).toBe(before);
  });
  it("同地址 B 的同 ID 队列不能进入 A 工作区", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ hostId: "first-sync-host-b", items: [{ id: 1, content: "B queue" }] }),
            { status: 200 }
          )
      )
    );
    await expect(
      fetchQueue("shared", { expectedHostId: HOST_A, agentType: "claude" })
    ).rejects.toMatchObject({ status: 409 });
  });
  it("同地址 B 文件表不能进入 A 工作区", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input).includes("session-files"))
        return new Response(
          JSON.stringify({
            hostId: "first-sync-host-b",
            files: [{ path: "/B-secret.txt", lastSeq: 1, lastTs: null, hits: 1, modified: false }],
            truncated: false,
          }),
          { status: 200 }
        );
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);
    await expect(
      fetchSessionFiles("claude", "shared", 200, { expectedHostId: HOST_A })
    ).rejects.toMatchObject({
      status: 409,
    });
    render(<SessionDetail session={session} onBack={() => {}} expectedHostId={HOST_A} />);
    fireEvent.click(screen.getByTestId("file-panel-button"));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.queryByText("B-secret.txt")).toBeNull();
    expect(
      fetchMock.mock.calls.some(
        ([url]) =>
          String(url).includes("/session-files/guarded") &&
          String(url).includes(`expected_host_id=${HOST_A}`)
      )
    ).toBe(true);
  });
  it("同地址 B 先响应时不将 B 正文当成 A 的详情", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/session-messages")) {
        return new Response(
          JSON.stringify({
            hostId: "first-sync-host-b",
            messages: [
              {
                seq: 1,
                role: "assistant",
                kind: "assistant",
                content: "B 的正文",
                ts: null,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<SessionDetail session={session} onBack={() => {}} expectedHostId={HOST_A} />);
    await waitFor(() =>
      expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/session-messages"))).toBe(
        true
      )
    );
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.queryByText("B 的正文")).toBeNull();
    expect(
      fetchMock.mock.calls.some(
        ([url]) =>
          String(url).includes("/session-messages/guarded") &&
          String(url).includes(`expected_host_id=${HOST_A}`)
      )
    ).toBe(true);
  });
  it("当前代际 sessions 403 后，卸载前旧 host 200 不得恢复配对", async () => {
    vi.useFakeTimers();
    const pendingHost = deferred<Response>();
    const pendingSessions = deferred<Response>();
    let connections = 0;
    class InitialOnlyEventSource extends MockEventSource {
      constructor(url: string) {
        super(url);
        if (++connections === 1) setTimeout(() => this.emit("snapshot", snapshot()), 0);
      }
    }
    vi.stubGlobal("EventSource", InitialOnlyEventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn((input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/host")) return pendingHost.promise;
        if (url.endsWith("/sessions")) return pendingSessions.promise;
        return Promise.resolve(new Response("{}", { status: 404 }));
      })
    );
    const onPaired = vi.fn();
    const onUnpaired = vi.fn();
    render(<Board onPaired={onPaired} onUnpaired={onUnpaired} onOpenHistory={() => {}} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    act(() => MockEventSource.latest().fail());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });
    act(() => MockEventSource.latest().fail());
    await act(async () => {
      await Promise.resolve();
    });
    expect(onPaired).not.toHaveBeenCalled();
    await act(async () => {
      pendingSessions.resolve(new Response("{}", { status: 403 }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onUnpaired).toHaveBeenCalledTimes(1);
    // 保持 Board 挂载，模拟父组件尚未提交卸载时旧 /host 响应到达。
    await act(async () => {
      pendingHost.resolve(host());
      await Promise.resolve();
    });
    expect(onPaired).not.toHaveBeenCalled();
  });

  it("403 后重配：新 /host 未确认前不信任上一轮缓存身份和同 ID 快照", async () => {
    const nextHost = deferred<Response>();
    let hostCalls = 0;
    let forbidden = false;
    installSse();
    vi.spyOn(window, "confirm").mockReturnValue(true);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/host")) return ++hostCalls === 1 ? host() : nextHost.promise;
        if (url.endsWith("/sessions"))
          return forbidden
            ? new Response("{}", { status: 403 })
            : new Response(JSON.stringify(snapshot()), { status: 200 });
        if (url.endsWith("/session-hide/guarded") || url.endsWith("/pair/pin"))
          return new Response('{"ok":true}', { status: 200 });
        return new Response("{}", { status: 404 });
      })
    );
    render(<App />);
    await screen.findByText("A 会话");
    await screen.findByText("A host");
    forbidden = true;
    fireEvent.click(screen.getByTestId("card-close-shared"));
    const pin = await screen.findByTestId("pin-input");
    forbidden = false;
    fireEvent.change(pin, { target: { value: "1234" } });
    fireEvent.submit(pin.closest("form")!);
    await waitFor(() => expect(hostCalls).toBeGreaterThanOrEqual(2));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(screen.queryByText("A 会话")).toBeNull();
    expect(screen.queryByTestId("session-detail")).toBeNull();
    nextHost.resolve(host());
  });

  it("主机身份退化后恢复：重建 SSE 并接收后续可信跃迁", async () => {
    vi.useFakeTimers();
    const recovered = deferred<Response>();
    let hostCalls = 0;
    installSse();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/m/api/v1/pair/status")) return new Response("{}", { status: 404 });
        if (url.endsWith("/host")) {
          hostCalls += 1;
          if (hostCalls === 1) return host();
          if (hostCalls === 2) return host(null);
          return recovered.promise;
        }
        if (url.endsWith("/sessions"))
          return new Response(JSON.stringify(snapshot()), { status: 200 });
        return new Response("{}", { status: 404 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={() => {}} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("A 会话")).toBeTruthy();
    const original = MockEventSource.latest();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(hostCalls).toBeGreaterThanOrEqual(3);
    await act(async () => {
      recovered.resolve(host());
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(MockEventSource.latest()).not.toBe(original);
    expect(original.closed).toBe(true);
    act(() =>
      MockEventSource.latest().emit("transition", {
        hostId: HOST_A,
        sessionId: "shared",
        agentType: "claude",
        from: "processing",
        to: "waiting",
        projectName: "A 会话",
        lastMessage: null,
        ts: 42,
      })
    );
    expect(screen.getByText("A 会话").closest("li")!.textContent).toContain("等待操作");
  });
});
