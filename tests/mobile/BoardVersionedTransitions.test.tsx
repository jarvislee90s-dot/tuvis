import i18n from "@/i18n";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import Board from "@/mobile/Board";
import { MockEventSource } from "./eventSourceMock";
import type { Session } from "@/types/session";

const card = (id: string, generation = "133000000000000001", status = "processing"): Session => ({
  id,
  agentType: "opencode",
  projectName: id,
  projectPath: "/project",
  title: null,
  gitBranch: null,
  githubUrl: null,
  status,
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
  windowCreationKey: generation,
});
const snapshot = (version: number, sessions: Session[]) => ({
  hostId: "board-test-host",
  version,
  sessions,
  totalCount: sessions.length,
  waitingCount: sessions.filter((s) => s.status === "waiting").length,
});
const event = (
  id: string,
  snapshotVersion: number,
  generation = "133000000000000001",
  to = "waiting"
) => ({
  bootId: "boot-a",
  hostId: "board-test-host",
  snapshotVersion,
  sessionId: id,
  agentType: "opencode",
  pid: 100,
  windowCreationKey: generation,
  from: "processing",
  to,
  projectName: id,
  lastMessage: null,
  flapFromSubagentActivity: false,
  ts: 0,
});
const emit = (name: string, payload: unknown) =>
  act(() => MockEventSource.latest().emit(name, payload));
const advance = async (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
let vibrate: ReturnType<typeof vi.fn>;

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
  vibrate = vi.fn();
  Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string) =>
      url === "/m/api/v1/sessions" ? new Promise<Response>(() => {}) : hostResponse()
    )
  );
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  delete (navigator as unknown as Record<string, unknown>).vibrate;
});

async function start(sessions: Session[] = [], onSessionsChanged?: (rows: Session[]) => void) {
  render(<Board onPaired={() => {}} onUnpaired={() => {}} onSessionsChanged={onSessionsChanged} />);
  await advance(0);
  emit("snapshot", { ...snapshot(10, sessions), bootId: "boot-a" });
  await advance(0);
}

describe("版本跃迁与新代际待确认", () => {
  it("审批→问题→运行→异常按事件替换原因与对象，重复或倒序事件不覆盖", async () => {
    const row = {
      ...card("agy", undefined, "waiting"),
      agentType: "antigravity" as const,
      windowCreationKey: undefined,
      statusReason: "tool_confirmation_pending",
      pendingObjectId: "A",
    };
    let current = row as Session;
    await start([row], (rows) => {
      current = rows[0];
    });
    const edge = (version: number, to: string, reason?: string, id?: string) => ({
      ...event("agy", version, undefined, to),
      agentType: "antigravity",
      from: "waiting",
      windowCreationKey: undefined,
      statusReason: reason,
      pendingObjectId: id,
    });
    const question = edge(11, "waiting", "subagent_question_pending", "B");
    emit("transition", question);
    expect(current.statusReason).toBe("subagent_question_pending");
    expect(screen.getByTestId("transition-banners")).toHaveTextContent(
      i18n.t("sessions.antigravitySubagent.question")
    );
    expect(current.pendingObjectId).toBe("B");
    emit("transition", question);
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("transition", edge(12, "processing"));
    expect(current.statusReason).toBeUndefined();
    expect(current.pendingObjectId).toBeUndefined();
    emit("transition", { ...edge(13, "waiting", "stop_error"), from: "processing" });
    expect(current.statusReason).toBe("stop_error");
    expect(current.pendingObjectId).toBeUndefined();
    emit("transition", edge(12, "waiting", "tool_confirmation_pending", "old"));
    expect(current.statusReason).toBe("stop_error");
    expect(vibrate).toHaveBeenCalledTimes(3);
    emit("transition", edge(14, "waiting"));
    expect(current.statusReason).toBeUndefined();
  });
  it("可信度恢复且仍是红灯时更新原因和对象，只提醒一次", async () => {
    const row = {
      ...card("agy", undefined, "waiting"),
      agentType: "antigravity" as const,
      windowCreationKey: undefined,
      statusUncertain: true,
      unread: true,
    };
    let current = row as Session;
    await start([row], (rows) => {
      current = rows[0];
    });
    const edge = {
      ...event("agy", 11),
      agentType: "antigravity",
      windowCreationKey: undefined,
      from: "waiting",
      statusReason: "question_pending",
      pendingObjectId: "B",
    };
    emit("transition", edge);
    expect(current).toMatchObject({
      statusUncertain: false,
      unread: false,
      statusReason: "question_pending",
      pendingObjectId: "B",
    });
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("transition", { ...edge, snapshotVersion: 12, statusUncertain: true });
    expect(current.statusUncertain).toBe(true);
    expect(vibrate).toHaveBeenCalledTimes(1);
  });
  it.each(["waiting", "idle"] as const)("灰灯后先到的已确认 %s 跃迁即时提醒一次", async (to) => {
    const row = {
      ...card("agy"),
      agentType: "antigravity" as const,
      windowCreationKey: undefined,
      statusUncertain: true,
    };
    await start([row]);
    const edge = {
      ...event("agy", 11, undefined, to),
      agentType: "antigravity",
      windowCreationKey: undefined,
    };
    emit("transition", edge);
    expect(vibrate).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("transition-banners")).toHaveTextContent("Antigravity CLI");
    expect(screen.queryByText("回合状态未知")).toBeNull();
    emit("snapshot", {
      ...snapshot(11, [{ ...row, status: to, statusUncertain: false }]),
      bootId: "boot-a",
    });
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同版 GET 先到，只允许匹配当前待办的红灯事件提醒一次", async () => {
    const row = {
      ...card("agy", undefined, "waiting"),
      agentType: "antigravity" as const,
      windowCreationKey: undefined,
      statusReason: "tool_confirmation_pending",
      pendingObjectId: "A",
    };
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/m/api/v1/sessions") ? get.promise : hostResponse()
    );
    await start([row]);
    await advance(30000);
    await act(async () =>
      get.resolve(
        Response.json({
          ...snapshot(11, [{ ...row, pendingObjectId: "B", statusReason: "question_pending" }]),
          bootId: "boot-a",
        })
      )
    );
    const edge = {
      ...event("agy", 11),
      windowCreationKey: undefined,
      agentType: "antigravity",
      from: "waiting",
      statusReason: "question_pending",
      pendingObjectId: "B",
    };
    emit("transition", { ...edge, pendingObjectId: "A" });
    expect(vibrate).not.toHaveBeenCalled();
    emit("transition", edge);
    emit("transition", edge);
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同版快照明确未知时不采信冲突的完成事件", async () => {
    const row = { ...card("agy"), agentType: "antigravity" as const, windowCreationKey: undefined };
    await start([row]);
    emit("snapshot", {
      ...snapshot(11, [{ ...row, status: "idle", statusUncertain: true }]),
      bootId: "boot-a",
    });
    emit("transition", {
      ...event("agy", 11, undefined, "idle"),
      agentType: "antigravity",
      windowCreationKey: undefined,
    });
    expect(vibrate).not.toHaveBeenCalled();
    expect(screen.queryByTestId("transition-banners")).toBeNull();
  });

  it("换主机清除旧 boot 退休记录和水位，拒绝旧主机抢占新快照", async () => {
    await start([card("old")]);
    emit("snapshot", { ...snapshot(50, [card("old-restarted")]), bootId: "boot-b" });
    expect(screen.getByTestId("card-close-old-restarted")).toBeTruthy();
    const newHost = "second-host";
    vi.mocked(fetch).mockImplementation(async (url) => {
      if (String(url).endsWith("/host"))
        return Response.json({
          host: { hostId: newHost, name: "second", platform: "windows", version: "1" },
          enabledTools: ["opencode"],
          installedTools: ["opencode"],
        });
      throw new Error("unexpected fetch: " + String(url));
    });
    emit("snapshot", { ...snapshot(1, [card("new")]), hostId: newHost, bootId: "boot-a" });
    await advance(0);
    await advance(0);
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    expect(screen.queryByTestId("card-close-old-restarted")).toBeNull();
    emit("snapshot", { ...snapshot(99, [card("stale")]), bootId: "boot-b" });
    await advance(0);
    expect(screen.queryByTestId("card-close-stale")).toBeNull();
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    emit("transition", { ...event("new", 2), hostId: newHost });
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("首帧后丢弃不高于首帧的跃迁，同一新版本不同卡均生效", async () => {
    await start([card("a"), card("b")]);
    emit("transition", event("a", 9));
    emit("transition", event("a", 10));
    expect(vibrate).toHaveBeenCalledTimes(0);
    emit("transition", event("a", 11));
    emit("transition", event("b", 11));
    expect(vibrate).toHaveBeenCalledTimes(2);
  });

  it("重复事件只提醒一次", async () => {
    await start([card("a")]);
    const e = event("a", 11);
    emit("transition", e);
    emit("transition", e);
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("待确认事件跨无关快照保留，精确且版本足够的快照才提醒", async () => {
    await start();
    emit("transition", event("a", 12));
    emit("snapshot", snapshot(11, [card("other")]));
    emit("snapshot", snapshot(11, [card("a", "133000000000000001", "waiting")]));
    expect(vibrate).not.toHaveBeenCalled();
    emit("snapshot", snapshot(12, [card("a", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", snapshot(13, [card("a", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("待确认事件在低版本快照补出同代卡后重放，只直接提醒一次", async () => {
    await start();
    const e = event("a", 12);
    emit("transition", e);
    emit("snapshot", snapshot(11, [card("a")]));
    expect(vibrate).not.toHaveBeenCalled();
    emit("transition", e);
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", snapshot(12, [card("a", undefined, "waiting")]));
    emit("snapshot", snapshot(13, [card("a", undefined, "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同代待确认只保留最新事件", async () => {
    await start();
    emit("transition", event("a", 11));
    emit("transition", event("a", 12, "133000000000000001", "idle"));
    emit("snapshot", snapshot(12, [card("a", "133000000000000001", "idle")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("重复事件不续期，超过单调时钟 35 秒后静默", async () => {
    await start();
    const e = event("a", 11);
    emit("transition", e);
    emit("transition", event("control", 11));
    await advance(34_000);
    emit("snapshot", snapshot(11, [card("control", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("transition", e);
    await advance(1_001);
    emit("snapshot", snapshot(12, [card("a", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("足够新的精确快照状态反证后，即使之后匹配也不提醒", async () => {
    await start();
    emit("transition", event("a", 11));
    emit("transition", event("control", 11));
    emit("snapshot", snapshot(11, [card("a"), card("control", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", snapshot(12, [card("a", "133000000000000001", "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同版本 GET 夹在两张卡的 SSE 跃迁之间时第二张卡仍提醒", async () => {
    const get = deferred<Response>();
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockImplementation((url) =>
      String(url).includes("/m/api/v1/sessions") ? get.promise : hostResponse()
    );
    await start([card("a"), card("b")]);
    emit("transition", event("a", 11));
    expect(vibrate).toHaveBeenCalledTimes(1);
    await advance(30_000);
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/m/api/v1/sessions"))).toBe(
      true
    );
    await act(async () => {
      get.resolve(
        new Response(
          JSON.stringify(
            snapshot(11, [
              card("a", undefined, "waiting"),
              {
                ...card("b", undefined, "waiting"),
                lastMessage: "快照最新预览",
              },
            ])
          ),
          { status: 200 }
        )
      );
    });
    expect(screen.getByText("快照最新预览")).toBeTruthy();
    emit("transition", { ...event("b", 11), lastMessage: "跃迁旧预览" });
    expect(vibrate).toHaveBeenCalledTimes(2);
    expect(screen.getByText("快照最新预览")).toBeTruthy();
    expect(screen.queryByText("跃迁旧预览")).toBeNull();
  });

  it("同版本 GET 状态与后到跃迁目标不符时不提醒", async () => {
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/m/api/v1/sessions") ? get.promise : hostResponse()
    );
    await start([card("a"), card("b")]);
    emit("transition", event("a", 11));
    expect(vibrate).toHaveBeenCalledTimes(1);
    await advance(30_000);
    await act(async () => {
      get.resolve(
        new Response(JSON.stringify(snapshot(11, [card("a", undefined, "waiting"), card("b")])), {
          status: 200,
        })
      );
    });
    emit("transition", event("b", 11));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("事件更新后归档摘卡、失败恢复，旧快照不能结算已确认归档", async () => {
    const hide = deferred<Response>();
    const session = { ...card("archive"), form: "app" as const };
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/host")
        ? hostResponse()
        : String(url).includes("/session-hide")
          ? hide.promise
          : new Promise<Response>(() => {})
    );
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await start([session]);
      emit("transition", event("archive", 11));
      expect(vibrate).toHaveBeenCalledTimes(1);
      fireEvent.click(screen.getByTestId("card-close-archive"));
      expect.soft(screen.queryByTestId("card-close-archive")).toBeNull();
      await act(async () => {
        hide.resolve(new Response("{}", { status: 500 }));
      });
      await advance(0);
      expect(screen.getByTestId("card-close-archive")).toBeTruthy();

      const success = deferred<Response>();
      vi.mocked(fetch).mockImplementation((url) =>
        String(url).includes("/session-hide") ? success.promise : new Promise<Response>(() => {})
      );
      fireEvent.click(screen.getByTestId("card-close-archive"));
      expect.soft(screen.queryByTestId("card-close-archive")).toBeNull();
      await act(async () => {
        success.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      });
      await advance(0);
      emit("snapshot", snapshot(10, []));
      emit("snapshot", snapshot(12, [session]));
      expect(screen.queryByTestId("card-close-archive")).toBeNull();
    } finally {
      confirm.mockRestore();
    }
  });

  it("同代 v13 直接生效后撤销待确认的 v12", async () => {
    await start();
    emit("transition", event("a", 12));
    emit("snapshot", snapshot(11, [card("a")]));
    emit("transition", event("a", 13, undefined, "idle"));
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", snapshot(13, [card("a", undefined, "waiting")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("新 boot B 后迟到的 boot A 首帧不得回切", async () => {
    await start();
    emit("snapshot", { ...snapshot(1, [card("new-boot")]), bootId: "boot-b" });
    expect(screen.getByTestId("card-close-new-boot")).toBeTruthy();
    emit("snapshot", { ...snapshot(20, [card("old-boot")]), bootId: "boot-a" });
    expect(screen.getByTestId("card-close-new-boot")).toBeTruthy();
    expect(screen.queryByTestId("card-close-old-boot")).toBeNull();
    emit("transition", { ...event("new-boot", 2), bootId: "boot-b" });
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同版 GET 未包含目标后，更高版本事件淘汰旧 pending", async () => {
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/m/api/v1/sessions") ? get.promise : hostResponse()
    );
    await start();
    emit("transition", event("a", 11));
    await act(async () => {
      get.resolve(new Response(JSON.stringify(snapshot(11, [])), { status: 200 }));
    });
    emit("transition", event("a", 12, undefined, "idle"));
    emit("transition", event("control", 12));
    emit(
      "snapshot",
      snapshot(12, [card("a", undefined, "waiting"), card("control", undefined, "waiting")])
    );
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", snapshot(13, [card("a", undefined, "idle")]));
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("归档失败后恢复归档期间最新远端行", async () => {
    const hide = deferred<Response>();
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/session-hide")
        ? hide.promise
        : String(url).includes("/sessions")
          ? get.promise
          : hostResponse()
    );
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await start([{ ...card("a"), form: "app", lastMessage: "旧预览" }]);
      fireEvent.click(screen.getByTestId("card-close-a"));
      expect(screen.queryByTestId("card-close-a")).toBeNull();
      await advance(30_000);
      await act(async () => {
        get.resolve(
          new Response(
            JSON.stringify(
              snapshot(11, [
                { ...card("a", undefined, "waiting"), form: "app", lastMessage: "远端新预览" },
              ])
            ),
            { status: 200 }
          )
        );
      });
      await act(async () => {
        hide.resolve(new Response("{}", { status: 500 }));
      });
      await advance(0);
      expect(screen.getByText("远端新预览")).toBeTruthy();
      expect(screen.queryByText("旧预览")).toBeNull();
    } finally {
      confirm.mockRestore();
    }
  });

  it("归档失败不得复活新 boot 快照已移除的旧卡", async () => {
    const hide = deferred<Response>();
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/session-hide")
        ? hide.promise
        : String(url).includes("/sessions")
          ? get.promise
          : hostResponse()
    );
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await start([{ ...card("old"), form: "app" }]);
      fireEvent.click(screen.getByTestId("card-close-old"));
      await advance(30_000);
      await act(async () => {
        get.resolve(
          new Response(JSON.stringify({ ...snapshot(1, [card("new")]), bootId: "boot-b" }), {
            status: 200,
          })
        );
      });
      expect(screen.getByTestId("card-close-new")).toBeTruthy();
      await act(async () => {
        hide.resolve(new Response("{}", { status: 500 }));
      });
      await advance(0);
      expect(screen.getByTestId("card-close-new")).toBeTruthy();
      expect(screen.queryByTestId("card-close-old")).toBeNull();
    } finally {
      confirm.mockRestore();
    }
  });

  it("无关 SSE 跃迁不阻止进行中的更高版本 GET 生效", async () => {
    const get = deferred<Response>();
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockImplementation((url) =>
      String(url).includes("/sessions") ? get.promise : hostResponse()
    );
    await start([card("a")]);
    await advance(30_000);
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/sessions"))).toBe(true);
    emit("transition", event("a", 11));
    await act(async () => {
      get.resolve(
        new Response(
          JSON.stringify({
            ...snapshot(12, [card("a", undefined, "waiting"), card("newer")]),
            bootId: "boot-a",
          }),
          { status: 200 }
        )
      );
    });
    expect(screen.getByTestId("card-close-newer")).toBeTruthy();
  });

  it("无 bootId 的 GET 与并发 SSE 更新相遇时不能凭版本猜测接纳", async () => {
    const get = deferred<Response>();
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockImplementation((url) =>
      String(url).includes("/sessions") ? get.promise : hostResponse()
    );
    await start([card("a")]);
    await advance(30_000);
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes("/sessions"))).toBe(true);
    emit("transition", event("a", 11));
    expect(vibrate).toHaveBeenCalledTimes(1);
    await act(async () => {
      get.resolve(
        new Response(JSON.stringify(snapshot(12, [card("a"), card("unproven")])), { status: 200 })
      );
    });
    expect(screen.queryByTestId("card-close-unproven")).toBeNull();
    expect(screen.getByTestId("card-close-a")).toBeTruthy();
  });

  it("旧物理 SSE 连接在重连后迟到的回调不得回切", async () => {
    await start([card("old")]);
    const old = MockEventSource.latest();
    act(() => old.fail());
    await advance(1000);
    expect(MockEventSource.latest()).not.toBe(old);
    emit("snapshot", { ...snapshot(1, [card("new")]), bootId: "boot-b" });
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    act(() => old.emitQueued("snapshot", { ...snapshot(20, [card("old")]), bootId: "boot-a" }));
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    expect(screen.queryByTestId("card-close-old")).toBeNull();
  });

  it("GET 切到新 boot 后旧物理 SSE 的迟到首帧不能回切", async () => {
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/sessions") ? get.promise : hostResponse()
    );
    await start([card("old")]);
    const old = MockEventSource.latest();
    await advance(30_000);
    await act(async () => {
      get.resolve(
        new Response(JSON.stringify({ ...snapshot(1, [card("new")]), bootId: "boot-b" }), {
          status: 200,
        })
      );
    });
    await advance(0);
    expect(MockEventSource.latest()).not.toBe(old);
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    act(() => old.emitQueued("snapshot", { ...snapshot(20, [card("old")]), bootId: "boot-a" }));
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    expect(screen.queryByTestId("card-close-old")).toBeNull();
  });

  it.each([200, 500])("旧 boot 归档回执 %i 与遮罩不影响新 boot 同 ID 卡", async (status) => {
    const hide = deferred<Response>();
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/session-hide")
        ? hide.promise
        : String(url).includes("/sessions")
          ? get.promise
          : hostResponse()
    );
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await start([{ ...card("same"), form: "app", lastMessage: "旧卡" }]);
      fireEvent.click(screen.getByTestId("card-close-same"));
      expect(screen.queryByTestId("card-close-same")).toBeNull();
      await advance(30_000);
      await act(async () => {
        get.resolve(
          new Response(
            JSON.stringify({
              ...snapshot(1, [{ ...card("same"), form: "app", lastMessage: "新卡" }]),
              bootId: "boot-b",
            }),
            { status: 200 }
          )
        );
      });
      expect(screen.getByText("新卡")).toBeTruthy();
      const calls = vi.mocked(fetch).mock.calls.length;
      await act(async () => {
        hide.resolve(new Response("{}", { status }));
      });
      await advance(0);
      expect(screen.getByText("新卡")).toBeTruthy();
      expect(screen.queryByText("旧卡")).toBeNull();
      expect(vi.mocked(fetch)).toHaveBeenCalledTimes(calls);
    } finally {
      confirm.mockRestore();
    }
  });

  it("配对代次未变时，较新的 SSE 快照不能吞掉在途 GET 的 403", async () => {
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/sessions") ? get.promise : hostResponse()
    );
    const onUnpaired = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0);
    emit("snapshot", { ...snapshot(10, [card("a")]), bootId: "boot-a" });
    await advance(30_000);
    emit("snapshot", { ...snapshot(11, [card("b")]), bootId: "boot-a" });
    await act(async () => {
      get.resolve(new Response("", { status: 403 }));
    });
    await advance(0);
    expect(onUnpaired).toHaveBeenCalledTimes(1);
  });

  it.each(["403", "失败"])("卸载后旧 GET 的%s不影响重挂用户或触发对账", async (result) => {
    let rejectGet!: (reason: Error) => void;
    let resolveGet!: (value: Response) => void;
    const get = new Promise<Response>((resolve, reject) => {
      rejectGet = reject;
      resolveGet = resolve;
    });
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockImplementation((url) =>
      String(url).includes("/sessions") ? get : hostResponse()
    );
    const oldUnpaired = vi.fn();
    const newUnpaired = vi.fn();
    const first = render(<Board onPaired={vi.fn()} onUnpaired={oldUnpaired} />);
    await advance(0);
    emit("snapshot", { ...snapshot(10, [card("old")]), bootId: "boot-a" });
    await advance(30_000);
    expect(fetchMock.mock.calls.filter(([url]) => String(url).includes("/sessions"))).toHaveLength(
      1
    );
    first.unmount();
    render(<Board onPaired={vi.fn()} onUnpaired={newUnpaired} />);
    await advance(0);
    emit("snapshot", { ...snapshot(1, [card("new")]), bootId: "boot-b" });
    const calls = fetchMock.mock.calls.length;
    await act(async () => {
      if (result === "403") resolveGet(new Response("", { status: 403 }));
      else rejectGet(new Error("offline"));
    });
    await advance(0);
    expect(oldUnpaired).not.toHaveBeenCalled();
    expect(newUnpaired).not.toHaveBeenCalled();
    expect(screen.getByTestId("card-close-new")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledTimes(calls);
  });

  it("容量淘汰的事件重放不能重新入队或续期", async () => {
    await start();
    for (let i = 0; i < 65; i++) emit("transition", event(`s${i}`, 11));
    emit("transition", event("s0", 11));
    emit("snapshot", snapshot(11, [card("s0", undefined, "waiting")]));
    expect(vibrate).not.toHaveBeenCalled();
    emit(
      "snapshot",
      snapshot(
        12,
        Array.from({ length: 64 }, (_, i) => card(`s${i + 1}`, undefined, "waiting"))
      )
    );
    expect(vibrate).toHaveBeenCalledTimes(64);
  });

  it("容量淘汰事件在原始过期前重放不会延长其有效期", async () => {
    await start();
    for (let i = 0; i < 65; i++) emit("transition", event(`s${i}`, 11));
    await advance(34_000);
    emit("transition", event("s0", 11));
    emit("transition", event("control", 12));
    await advance(1_001);
    emit(
      "snapshot",
      snapshot(12, [card("s0", undefined, "waiting"), card("control", undefined, "waiting")])
    );
    expect(vibrate).toHaveBeenCalledTimes(1);
  });

  it("同版本旧 GET 晚于 SSE 快照时不回滚原生投影", async () => {
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/sessions") ? get.promise : hostResponse()
    );
    await start([{ ...card("a"), lastMessage: "旧投影" }]);
    await advance(30_000);
    emit("snapshot", {
      ...snapshot(11, [{ ...card("a"), lastMessage: "新原生投影" }]),
      bootId: "boot-a",
    });
    await act(async () => {
      get.resolve(
        new Response(
          JSON.stringify({
            ...snapshot(11, [{ ...card("a"), lastMessage: "旧投影" }]),
            bootId: "boot-a",
          })
        )
      );
    });
    expect(screen.getByText("新原生投影")).toBeTruthy();
    expect(screen.queryByText("旧投影")).toBeNull();
  });

  it("归档成功后同 boot 权威快照包含已被其他设备恢复的卡时解除遮罩", async () => {
    const hide = deferred<Response>();
    const get = deferred<Response>();
    vi.mocked(fetch).mockImplementation((url) =>
      String(url).includes("/session-hide")
        ? hide.promise
        : String(url).includes("/sessions")
          ? get.promise
          : hostResponse()
    );
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      const session = { ...card("a"), form: "app" as const };
      await start([session]);
      fireEvent.click(screen.getByTestId("card-close-a"));
      await act(async () => {
        hide.resolve(new Response("{}"));
      });
      await act(async () => {
        get.resolve(new Response(JSON.stringify({ ...snapshot(11, [session]), bootId: "boot-a" })));
      });
      expect(screen.getByTestId("card-close-a")).toBeTruthy();
    } finally {
      confirm.mockRestore();
    }
  });

  it("旧 boot 的悬挂 GET 不阻止新 boot 周期对账", async () => {
    const oldGet = deferred<Response>();
    const fetchMock = vi.mocked(fetch);
    let calls = 0;
    fetchMock.mockImplementation((url) => {
      if (!String(url).includes("/sessions")) return hostResponse();
      calls++;
      return calls === 1
        ? oldGet.promise
        : Promise.resolve(
            new Response(JSON.stringify({ ...snapshot(2, [card("reconciled")]), bootId: "boot-b" }))
          );
    });
    await start([card("old")]);
    await advance(30_000);
    expect(calls).toBe(1);
    emit("snapshot", { ...snapshot(1, [card("new")]), bootId: "boot-b" });
    await advance(30_000);
    expect(calls).toBe(2);
    expect(screen.getByTestId("card-close-reconciled")).toBeTruthy();
  });

  it("pending 超过 35 秒后卡出现时直接重放不提醒", async () => {
    await start();
    const e = event("a", 12);
    emit("transition", e);
    emit("snapshot", snapshot(11, [card("a")]));
    await advance(35_001);
    emit("transition", e);
    expect(vibrate).not.toHaveBeenCalled();
  });

  it("容量淘汰的旧事件过期后重放不能重新获得期限", async () => {
    await start();
    for (let i = 0; i < 65; i++) emit("transition", event(`s${i}`, 12));
    await advance(35_001);
    emit("transition", event("s0", 12));
    emit("snapshot", snapshot(12, [card("s0", undefined, "waiting")]));
    expect(vibrate).not.toHaveBeenCalled();
  });

  it("boot 切换清除同卡同方向提醒节流", async () => {
    await start([card("a")]);
    emit("transition", event("a", 11, undefined, "idle"));
    expect(vibrate).toHaveBeenCalledTimes(1);
    emit("snapshot", { ...snapshot(1, [card("a")]), bootId: "boot-b" });
    emit("transition", { ...event("a", 2, undefined, "idle"), bootId: "boot-b" });
    expect(vibrate).toHaveBeenCalledTimes(2);
  });

  it("65 条待确认事件中恰好 64 条可被确认", async () => {
    await start();
    for (let i = 0; i < 65; i++) emit("transition", event(`s${i}`, 11));
    emit(
      "snapshot",
      snapshot(
        11,
        Array.from({ length: 65 }, (_, i) => card(`s${i}`, "133000000000000001", "waiting"))
      )
    );
    expect(vibrate).toHaveBeenCalledTimes(64);
  });
});
