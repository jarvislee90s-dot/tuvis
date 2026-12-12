import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import Board from "@/mobile/Board";
import { MockEventSource } from "./eventSourceMock";
import type { Session } from "@/types/session";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
const card = (id: string): Session => ({
  id,
  agentType: "opencode",
  projectName: id,
  projectPath: "/project",
  title: null,
  gitBranch: null,
  githubUrl: null,
  status: "processing",
  lastMessage: null,
  lastMessageRole: null,
  lastActivityAt: "2026-01-01T00:00:00Z",
  pid: 100,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "cli",
  jumpSupported: false,
  unread: false,
  flapFromSubagentActivity: false,
  windowCreationKey: "133000000000000001",
});
const snapshot = (bootId: string, version: number, ids: string[]) => ({
  bootId,
  hostId: "board-test-host",
  version,
  sessions: ids.map(card),
  totalCount: ids.length,
  waitingCount: 0,
});
const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
const emit = (data: unknown) => act(() => MockEventSource.latest().emit("snapshot", data));
const response = (data: unknown) => new Response(JSON.stringify(data), { status: 200 });

const hostResponse = () =>
  Promise.resolve(
    Response.json({
      host: { hostId: "board-test-host", name: "test", platform: "windows", version: "1" },
      enabledTools: ["opencode"],
      installedTools: ["opencode"],
    })
  );
beforeEach(() => {
  vi.useFakeTimers();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("boot 与对账请求的交错", () => {
  it("旧 boot SSE 首帧与新 boot GET 交错时保留新 boot", async () => {
    const get = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => (url.includes("/sessions") ? get.promise : hostResponse()))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(30_000);
    expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("/sessions"))).toBe(
      true
    );
    emit(snapshot("boot-a", 20, ["old"]));
    expect(screen.getByTestId("card-close-old")).toBeTruthy();
    await act(async () => {
      get.resolve(response(snapshot("boot-b", 1, ["new"])));
    });
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    expect(screen.queryByTestId("card-close-old")).toBeNull();
  });

  it("CLI 关闭后迟到的同版本 GET 不复活卡片", async () => {
    const get = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => (url.includes("/sessions") ? get.promise : hostResponse()))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    emit(snapshot("boot-a", 10, ["closed"]));
    await advance(30_000);
    emit(snapshot("boot-a", 11, []));
    expect(screen.queryByTestId("card-close-closed")).toBeNull();
    await act(async () => {
      get.resolve(response(snapshot("boot-a", 11, ["closed"])));
    });
    expect(screen.queryByTestId("card-close-closed")).toBeNull();
  });

  it("旧 boot 悬挂 GET 不阻塞新 boot 对账", async () => {
    const oldGet = deferred<Response>();
    const newGet = deferred<Response>();
    let calls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url.includes("/sessions")) return ++calls === 1 ? oldGet.promise : newGet.promise;
        return hostResponse();
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    emit(snapshot("boot-a", 10, ["old"]));
    await advance(30_000);
    expect(calls).toBe(1);
    emit(snapshot("boot-b", 1, ["new"]));
    await advance(30_000);
    expect(calls).toBeGreaterThanOrEqual(2);
    await act(async () => {
      newGet.resolve(response(snapshot("boot-b", 2, ["reconciled"])));
    });
    expect(screen.getByTestId("card-close-reconciled")).toBeTruthy();
  });
});
