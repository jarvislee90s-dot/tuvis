import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { sessionIdentityKey } from "@/mobile/board-logic";
import Board from "@/mobile/Board";
import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { applyInitialTheme, applyUiConfig, resetUiConfigForTests } from "@/mobile/theme";
import {
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  loadBoardPreferencesFromAuthority,
  nextBoardPreferenceOperationId,
  publishBoardMilestone,
  saveBoardPreferenceOperationWithReceipt,
  saveBoardPreferences,
} from "@/mobile/board-preferences";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { MockEventSource } from "./eventSourceMock";
import type { Session, SessionsResponse, TransitionEvent } from "@/types/session";

// 文案走 mobile.board.* 双语键后按 zh 断言（QuestionCard.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：Board 挂载拉 /host 后做连接时语言重评估（无语言字段 → 浏览器
// 兜底），jsdom 默认 en-US 会把语言翻回 en——浏览器语言一并钉到 zh（language-toggle 同款）
import i18n from "@/i18n";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// M3 Task 6 后，Board 的主数据通道是 SSE（首帧 snapshot + transition 增量），
// 3s 轮询只在连续 2 次失败降级后启用。因此本文件的夹具统一走「脚本化 EventSource」：
// 连接建立后自动送达首帧快照（setTimeout 0，fake timers 下由 advance(0) 驱动），
// 后续快照 / 跃迁由用例显式 emit 推送——与真实服务端行为同形。
const POLL_MS = 3000;
const BANNER_TTL_MS = 4000;
/** SSE 模式低频对账周期（评审修复 R1）：新会话成员资格兜底上卡的周期上限 */
const RECONCILE_MS = 30_000;

function okSessions(totalCount = 0): SessionsResponse {
  // C04：载荷必须带可信 hostId；缺失字段不再走显示兼容放行（fail-closed）。
  return { hostId: "board-test-host", sessions: [], totalCount, waitingCount: 0 };
}

// 带会话卡的成功载荷（M3 Task 3 chips 测试用）
function sessionsWith(sessions: Session[]): SessionsResponse {
  return {
    hostId: "board-test-host",
    sessions,
    totalCount: sessions.length,
    waitingCount: sessions.filter((s) => s.status === "waiting").length,
  };
}

// 最小会话夹具：仅 chips / 卡片链路消费的字段有语义，其余给合法默认值
function chipSession(
  overrides: Partial<Session> & Pick<Session, "id" | "agentType" | "lastActivityAt">
): Session {
  return {
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: null,
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    flapFromSubagentActivity: false,
    ...overrides,
  };
}

function okHost(enabledTools: string[]): Response {
  return new Response(
    JSON.stringify({
      host: { hostId: "board-test-host", name: "JARVIS-Mac", platform: "macos", version: "0.4.1" },
      enabledTools,
      installedTools: ["claude", "codex", "kimi", "opencode"],
    }),
    { status: 200 }
  );
}

/** 安装脚本化 EventSource：每次连接自动送达对应快照（模拟初连与归档后重连首帧） */
function installSse(snapshot: SessionsResponse | ((connection: number) => SessionsResponse)) {
  let connections = 0;
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      const initial = typeof snapshot === "function" ? snapshot(++connections) : snapshot;
      setTimeout(() => this.emit("snapshot", initial), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** 当前连接（不存在时抛错——用例顺序写错立即失败） */
function sse(): MockEventSource {
  return MockEventSource.latest();
}

/** 投递一帧（act 包裹：事件分发触发 React 状态更新） */
function emitFrame(type: string, data: unknown) {
  act(() => {
    sse().emit(type, data);
  });
}

/** 推一条跃迁事件（与后端 TransitionEvent camelCase 形状一致） */
function transitionEvent(overrides: Partial<TransitionEvent> = {}): TransitionEvent {
  return {
    sessionId: "s1",
    agentType: "claude",
    from: "processing",
    to: "waiting",
    projectName: "proj",
    lastMessage: "needs approval",
    flapFromSubagentActivity: false,
    hostId: "board-test-host",
    ts: 42,
    ...overrides,
  };
}

/** 让当前 SSE 连接连续失败 N 次（跨退避重连），返回实际失败次数 */
async function failSse(times: number) {
  for (let i = 0; i < times; i += 1) {
    act(() => {
      sse().fail(); // 失败分发触发重连/降级状态更新，须在 act 内
    });
    await advance(1000 * (i + 1)); // 退避 1s×第几次失败：推进到重连完成
  }
}

/** T08：Board 偏好权威在 IndexedDB；每个用例前清空 protocol 仓（host 固定）。 */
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

async function readBoardPreferencesIdbHost(host: string): Promise<unknown | null> {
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
  return new Promise((resolve, reject) => {
    const transaction = database.transaction("protocol", "readonly");
    const request = transaction.objectStore("protocol").get(host);
    let result: unknown | null = null;
    request.onsuccess = () => {
      result = (request.result as unknown) ?? null;
    };
    transaction.oncomplete = () => {
      database.close();
      resolve(result);
    };
    transaction.onerror = () => reject(transaction.error);
  });
}

/** 把 IDB 权威状态回退成低 token（默认正高度 1，模拟乱序旧读取）。 */
async function resetBoardPreferencesIdbState(host: string, height = 1): Promise<void> {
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
    const store = transaction.objectStore("protocol");
    const get = store.get(host);
    get.onsuccess = () => {
      const current = get.result as Record<string, unknown>;
      const initial = {
        round: 0,
        preferences: createDefaultBoardPreferences(host),
        clock: 0,
        legacyIds: [],
        appliedOperationIds: [],
        foldedThroughId: null,
        foldedLogIds: [],
        versions: {},
        pinFloor: null,
        parentDigest: null,
        digest: null,
      };
      const checkpoint = {
        ...initial,
        round: height,
        clock: 1,
        parentDigest: "00000000",
        digest: "00000000",
      };
      const checkpoints: Record<string, unknown> = { "0": initial };
      if (height > 0) checkpoints[String(height)] = checkpoint;
      store.put(
        {
          ...current,
          clock: 1,
          attempts: [],
          legacyRounds: [],
          legacyNoRound: [],
          late: [],
          sealedThrough: height,
          doneThrough: height,
          checkpoints,
          head: null,
          milestone: null,
        },
        host
      );
    };
    transaction.oncomplete = () => {
      database.close();
      resolve();
    };
    transaction.onerror = () => reject(transaction.error);
  });
}

beforeEach(async () => {
  await clearBoardPreferencesIdb();
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) =>
      url === "/m/api/v1/host"
        ? okHost(["claude", "codex"])
        : new Response(JSON.stringify(okSessions()), { status: 200 })
    )
  );
  MockEventSource.reset();
  // C04：夹具载荷统一带 test-host；确认缓存同值，快照/跃迁才可按可信身份消费。
  resetConfirmedHostIdForTests();
  rememberConfirmedHostId("board-test-host");
  // T04 起排序/密度/置顶/组序会写入浏览器偏好（每主机一个槽位）；用例间清掉所有
  // 槽位，避免上一条用例的用户动作（如切紧凑）污染下一条的默认呈现断言。
  // T07：主题/字号/提示音同属按主机隔离的本地偏好记录，一并清理。
  for (let i = localStorage.length - 1; i >= 0; i -= 1) {
    const key = localStorage.key(i);
    if (
      key?.startsWith("tuvis.mobile.board-prefs.v1") ||
      key?.startsWith("tuvis.mobile.remote-prefs.v1")
    ) {
      localStorage.removeItem(key);
    }
  }
});
afterEach(async () => {
  // R09 的操作日志/快照写入经 Promise 写链提交；先让本用例动作全部落盘，
  // 再由下一用例的 beforeEach 清理，禁止上一用例迟到写入污染空槽前置。
  await advance(0);
  cleanup();
  resetUiConfigForTests();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

// fake timers 下推进定时器并让微任务落地（act 包裹消状态更新警告）
async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
  // IDB 事务完成走真实 setImmediate（未 fake）；在 act 内让出事件循环，
  // 等保存回执/派生缓存落地后再断言。
  await act(async () => {
    for (let i = 0; i < 20; i += 1) {
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

// Board 对外契约（App 状态机依赖这两个回调的方向与次数）：
describe("Board 数据通道契约", () => {
  it("SSE 首帧快照：onPaired 恰好回调一次；后续快照（含重连）不重复回调（幂等）", async () => {
    installSse(okSessions(1));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude"]) : new Response("", { status: 403 })
      )
    );
    const onPaired = vi.fn();
    const onUnpaired = vi.fn();

    render(<Board onPaired={onPaired} onUnpaired={onUnpaired} />);
    await advance(0); // 首帧快照送达（= 探测）
    expect(onPaired).toHaveBeenCalledTimes(1);
    expect(onUnpaired).not.toHaveBeenCalled();
    expect(screen.getByText("1 个会话")).toBeInTheDocument();

    // 后续快照（服务端再次推送）：数据更新但成功通知不再重复
    emitFrame("snapshot", okSessions(2));
    await advance(0);
    expect(screen.getByText("2 个会话")).toBeInTheDocument();
    expect(onPaired).toHaveBeenCalledTimes(1);
  });

  it("对账遇到 503 时保留旧快照且不解除配对", async () => {
    const old = chipSession({
      id: "kept",
      agentType: "claude",
      lastActivityAt: "2026-01-01T00:00:00Z",
      title: "保留的会话",
    });
    installSse(sessionsWith([old]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") return okHost(["claude"]);
        return new Response('{"error":"snapshot_unavailable"}', { status: 503 });
      })
    );
    const onUnpaired = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0);
    expect(screen.getByText("保留的会话")).toBeInTheDocument();
    await advance(RECONCILE_MS);
    expect(screen.getByText("保留的会话")).toBeInTheDocument();
    expect(onUnpaired).not.toHaveBeenCalled();
  });

  it("对账收到成功的空快照时清除旧会话", async () => {
    const old = chipSession({
      id: "removed",
      agentType: "claude",
      lastActivityAt: "2026-01-01T00:00:00Z",
      title: "待清除的会话",
    });
    installSse(sessionsWith([old]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") return okHost(["claude"]);
        return new Response(JSON.stringify(okSessions()), { status: 200 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    expect(screen.getByText("待清除的会话")).toBeInTheDocument();
    await advance(RECONCILE_MS);
    expect(screen.queryByText("待清除的会话")).not.toBeInTheDocument();
    expect(screen.getByText("0 个会话")).toBeInTheDocument();
  });

  it("SSE 模式下新会话 30s 对账内上卡（成员资格不再冻结）", async () => {
    // 背景（评审 Critical）：transition 只更新已存在卡（watcher 对新增会话不发事件），
    // SSE 模式又无周期快照——新会话的「上卡/下卡」成员资格在 SSE 主通道里是冻结的。
    // 兜底 = SSE effect 内 30s 低频对账 tick（全量拉取）。本用例锁该机制：
    // 无任何 transition / snapshot 推送，仅桌面侧新增会话，advance 30s 后必须上卡
    installSse(okSessions(0));
    let remoteCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") return okHost([]);
        return new Response(JSON.stringify(okSessions(remoteCount)), { status: 200 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    expect(screen.getByText("0 个会话")).toBeInTheDocument();

    remoteCount = 1; // 桌面侧出现新会话（SSE 不推送任何帧）
    await advance(RECONCILE_MS); // 30s 对账 tick → fetchSessions 全量拉取
    expect(screen.getByText("1 个会话")).toBeInTheDocument();
  });

  it("SSE 断线不触发 onUnpaired（断线≠403，不误踢回配对页）", async () => {
    installSse(okSessions(1));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? okHost(["claude"])
          : new Response(JSON.stringify(okSessions(1)), { status: 200 })
      )
    );
    const onPaired = vi.fn();
    const onUnpaired = vi.fn();
    render(<Board onPaired={onPaired} onUnpaired={onUnpaired} />);
    await advance(0);

    await failSse(2); // 连断两次 → 降级轮询
    expect(onUnpaired).not.toHaveBeenCalled();
    expect(onPaired).toHaveBeenCalledTimes(1);
  });

  it("连续 2 次失败降级：3s 轮询接管数据（fetch 收到会话），403 才回配对页", async () => {
    installSse(okSessions(1));
    const fetchMock = vi.fn(async (url: string) =>
      url === "/m/api/v1/host" ? okHost(["claude"]) : new Response("", { status: 403 })
    );
    vi.stubGlobal("fetch", fetchMock);
    const onUnpaired = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0);

    await failSse(2);
    // 降级即刻补一拍：403 → 设备失效 → 回配对页（唯一判废通道）
    expect(onUnpaired).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      "/m/api/v1/sessions",
      expect.objectContaining({ signal: expect.any(AbortSignal) })
    );

    // 降级后无 SSE 重建：轮询接管期间不再新建连接
    const created = MockEventSource.instances.length;
    await advance(POLL_MS * 3);
    expect(MockEventSource.instances).toHaveLength(created);
  });

  it("降级轮询防拍重叠：上一拍未返回时跳过新拍；返回后恢复轮询", async () => {
    installSse(okSessions(0));
    let resolveFirst!: (r: Response) => void;
    const pendingFirst = new Promise<Response>((resolve) => {
      resolveFirst = resolve;
    });
    // 按 URL 分流：首个 /sessions 请求挂起（慢网），其余（含 /host 品牌行）即时应答——
    // 若用 mockReturnValueOnce，挂起会被挂载时的 /host 请求抢走（调用序不再等于数据序）
    let sessionCalls = 0;
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/host") return okHost(["claude"]);
      sessionCalls += 1;
      if (sessionCalls === 1) return pendingFirst;
      return new Response(JSON.stringify(okSessions(0)), { status: 200 });
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);

    await failSse(2); // 降级 → 立即起一拍（挂起）
    expect(sessionCalls).toBe(1);
    await advance(POLL_MS * 2 + 100); // 挂起期间到点的两拍全部跳过
    expect(sessionCalls).toBe(1);

    resolveFirst(new Response(JSON.stringify(okSessions(3)), { status: 200 }));
    await advance(0); // 首拍落地
    expect(screen.getByText("3 个会话")).toBeInTheDocument();

    await advance(POLL_MS + 100); // 恢复后正常走下一拍
    expect(sessionCalls).toBe(2);
  });
});

// M3 Task 6：跃迁实时提醒（横幅 + 提示音 + 振动）与看板卡实时刷新
describe("Board 跃迁提醒（SSE transition）", () => {
  it.each([
    ["缺失", undefined],
    ["null", null],
    ["空字符串", ""],
    ["不匹配", "other-host"],
  ])("C04：hostId %s 的跃迁不改会话或触发跨主机副作用", async (_label, hostId) => {
    const session = chipSession({
      id: "s1",
      agentType: "claude",
      status: "processing",
      projectName: "mam",
      lastActivityAt: "2026-09-15T10:00:00Z",
    });
    installSse(sessionsWith([session]));
    const fetchMock = vi.fn(async (url: string) =>
      url === "/m/api/v1/host"
        ? okHost(["claude"])
        : new Response(JSON.stringify(sessionsWith([session])), { status: 200 })
    );
    vi.stubGlobal("fetch", fetchMock);
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    const sound = await import("@/mobile/sound");
    const chime = vi.spyOn(sound, "playCompletionChime").mockImplementation(() => {});
    const onSessionsChanged = vi.fn();
    const onUnpaired = vi.fn();
    try {
      render(
        <Board onPaired={vi.fn()} onUnpaired={onUnpaired} onSessionsChanged={onSessionsChanged} />
      );
      await advance(0);
      const badge = () => screen.getByText("mam").closest("li")!.querySelector("span.mt-2")!;
      expect(badge().className).toContain("bg-[#FBF3D9]");
      const callsBefore = onSessionsChanged.mock.calls.length;
      const sessionReadsBefore = fetchMock.mock.calls.filter(
        ([url]) => url === "/m/api/v1/sessions"
      ).length;
      const prefsBefore = localStorage.getItem(boardPreferencesStorageKey("board-test-host"));

      // 已有同 ID 会话不得被改变；未知会话也不得触发补拉。
      emitFrame("transition", { ...transitionEvent({ to: "idle" }), hostId });
      emitFrame("transition", { ...transitionEvent({ sessionId: "foreign", to: "idle" }), hostId });
      await advance(0);
      expect(badge().className).toContain("bg-[#FBF3D9]");
      expect(onSessionsChanged).toHaveBeenCalledTimes(callsBefore);
      expect(fetchMock.mock.calls.filter(([url]) => url === "/m/api/v1/sessions")).toHaveLength(
        sessionReadsBefore
      );
      expect(localStorage.getItem(boardPreferencesStorageKey("board-test-host"))).toBe(prefsBefore);
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
      expect(vibrate).not.toHaveBeenCalled();
      expect(chime).not.toHaveBeenCalled();
      expect(onUnpaired).not.toHaveBeenCalled();

      // 合法同源跃迁仍生效，证明状态与提醒断言能够观察到变化。
      emitFrame("transition", transitionEvent({ to: "idle" }));
      await advance(0);
      expect(badge().className).toContain("bg-[#E3F2E7]");
      expect(onSessionsChanged.mock.calls.length).toBeGreaterThan(callsBefore);
      expect(screen.getByTestId("transition-banners")).toBeInTheDocument();
      expect(vibrate).toHaveBeenCalledTimes(1);
      expect(chime).toHaveBeenCalledTimes(1);
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
      chime.mockRestore();
    }
  });

  it("transition → 横幅出现（工具 · 项目 · 变化方向 · 消息预览），并自动消失", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "s1", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();

    emitFrame("transition", transitionEvent({ projectName: "mam", lastMessage: "需要批准" }));
    await advance(0);
    const banners = screen.getByTestId("transition-banners");
    expect(banners.textContent).toContain("Claude");
    expect(banners.textContent).toContain("mam");
    expect(banners.textContent).toContain("运行中 → 等待操作");
    expect(banners.textContent).toContain("需要批准");

    // 几秒后自动消失（不长期占据看板顶部）
    await advance(BANNER_TTL_MS + 100);
    expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
  });

  it("transition → 对应会话卡状态实时刷新（数据去重在服务端，前端来一条应用一条）", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "s1",
          agentType: "claude",
          status: "processing",
          projectName: "mam",
          lastActivityAt: "2026-09-15T10:00:00Z",
        }),
      ])
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 初始：processing → 状态徽标黄（淡底彩字 pill，参考稿 01）
    const badge = () => {
      const card = screen.getByText("mam").closest("li") as HTMLElement;
      return card.querySelector("span.mt-2") as HTMLElement;
    };
    expect(badge().className).toContain("bg-[#FBF3D9]");

    emitFrame(
      "transition",
      transitionEvent({ sessionId: "s1", from: "processing", to: "waiting", projectName: "mam" })
    );
    await advance(0);
    // 跃迁后：waiting → 徽标转红且圆点挂呼吸动画（卡片随 SSE 实时变化，无需等下一拍）
    expect(badge().className).toContain("bg-[#FEE9E5]");
    expect(badge().textContent).toContain("等待操作");
    expect(badge().querySelector("span.animate-pulse")).toBeTruthy();
  });

  it("同 sessionId 的连续跃迁：横幅覆盖为最新一条（展示层防叠），不同会话可并存", async () => {
    installSse(okSessions(0));
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);

    emitFrame("transition", transitionEvent({ sessionId: "a", projectName: "first" }));
    await advance(0);
    emitFrame("transition", transitionEvent({ sessionId: "a", projectName: "second" }));
    await advance(0);
    let items = within(screen.getByTestId("transition-banners")).getAllByRole("listitem");
    expect(items).toHaveLength(1); // 同会话覆盖，不叠加
    expect(items[0].textContent).toContain("second");

    emitFrame("transition", transitionEvent({ sessionId: "b", projectName: "other" }));
    await advance(0);
    items = within(screen.getByTestId("transition-banners")).getAllByRole("listitem");
    expect(items).toHaveLength(2); // 不同会话各自一条
    expect(items.map((i) => i.textContent).join("|")).toContain("other");
  });

  it("振动与提示音为能力检测路径：有 navigator.vibrate 时触发一次 200ms", async () => {
    installSse(okSessions(0));
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent());
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1);
      expect(vibrate).toHaveBeenCalledWith(200);
    } finally {
      // 还原：jsdom 的 navigator 无 vibrate，删除本次注入
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it("无 navigator.vibrate（桌面浏览器 / iOS Safari）与无 AudioContext 时静默跳过，提醒链路不中断", async () => {
    installSse(okSessions(0));
    // jsdom 默认即无 vibrate / AudioContext——此用例锁「缺失不抛错且横幅照常」
    expect((navigator as unknown as { vibrate?: unknown }).vibrate).toBeUndefined();
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    expect(() => emitFrame("transition", transitionEvent({ projectName: "no-cap" }))).not.toThrow();
    await advance(0);
    expect(screen.getByTestId("transition-banners").textContent).toContain("no-cap");
  });
});

// 终审发现 C（决策 4）：子 agent 活动打标静默 + 同方向 60s 节流——手机端
// 横幅/提示音/振动三件套共用同一静默门与节流门（口径镜像桌面 useNotification）。
// 手机端仅消费**默认静默**（开关可见面在桌面设置页，无远程设置读取）
describe("Board 子 agent 活动静默与同方向节流（终审发现 C）", () => {
  beforeEach(() => {
    localStorage.removeItem("mam-mobile-sound");
  });

  async function withChimeSpy() {
    const chime = vi.fn();
    const sound = await import("@/mobile/sound");
    const spy = vi.spyOn(sound, "playCompletionChime").mockImplementation(chime);
    return { chime, spy };
  }

  it.each([true, false])(
    "原窗标题补帧和同版 Claude、B2 边沿各提醒一次（补帧先到 %s）",
    async (frameFirst) => {
      const frame = (version: number, status: "processing" | "idle") => ({
        ...sessionsWith([
          chipSession({
            id: "ses",
            agentType: "opencode",
            pid: 31,
            windowIdentity: "native",
            windowCreationKey: "31",
            windowRevision: version,
            title: "标题" + version,
            lastActivityAt: "",
            runtimeStateKnown: false,
          }),
          chipSession({ id: "s1", agentType: "claude", status, pid: 32, lastActivityAt: "" }),
          chipSession({
            id: "ses",
            agentType: "opencode",
            status,
            pid: 33,
            windowCreationKey: "33",
            lastActivityAt: "",
          }),
        ]),
        version,
        bootId: "boot",
      });
      installSse(frame(1, "processing"));
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => okHost(["opencode", "claude"]))
      );
      const vibrate = vi.fn();
      Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
      const { chime, spy } = await withChimeSpy();
      try {
        render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
        await advance(0);
        const edges = (version: number) => {
          emitFrame(
            "transition",
            transitionEvent({
              pid: 32,
              projectName: "Claude提醒",
              to: "idle",
              snapshotVersion: version,
              bootId: "boot",
            })
          );
          emitFrame(
            "transition",
            transitionEvent({
              pid: 33,
              sessionId: "ses",
              agentType: "opencode",
              windowCreationKey: "33",
              projectName: "B2提醒",
              to: "idle",
              snapshotVersion: version,
              bootId: "boot",
            })
          );
        };
        edges(1);
        expect(vibrate).not.toHaveBeenCalled();
        if (frameFirst) emitFrame("snapshot", frame(2, "idle"));
        edges(2);
        if (!frameFirst) emitFrame("snapshot", frame(2, "idle"));
        await advance(0);
        expect(screen.getByText("标题2")).toBeInTheDocument();
        expect(chime).toHaveBeenCalledTimes(2);
        expect(vibrate).toHaveBeenCalledTimes(2);
        expect(screen.getByTestId("transition-banners")).toHaveTextContent("Claude提醒");
        expect(screen.getByTestId("transition-banners")).toHaveTextContent("B2提醒");
        edges(2);
        emitFrame("snapshot", frame(3, "idle"));
        edges(2);
        await advance(0);
        expect(chime).toHaveBeenCalledTimes(2);
        expect(vibrate).toHaveBeenCalledTimes(2);
        expect(screen.getByText("标题3")).toBeInTheDocument();
      } finally {
        delete (navigator as unknown as Record<string, unknown>).vibrate;
        spy.mockRestore();
      }
    }
  );

  it("同版原窗补帧后的红色提醒只消费一次，不依赖提示音或同方向节流", async () => {
    const frame = (version: number) => ({
      ...sessionsWith([
        chipSession({
          id: "s1",
          agentType: "claude",
          pid: 32,
          lastActivityAt: "",
          status: "waiting",
        }),
      ]),
      version,
      bootId: "board-1",
    });
    installSse(frame(1));
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      const edge = (version: number) =>
        emitFrame(
          "transition",
          transitionEvent({ pid: 32, bootId: "board-1", snapshotVersion: version })
        );
      edge(1);
      emitFrame("snapshot", frame(2));
      edge(2);
      edge(2);
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1);
      emitFrame("snapshot", frame(4));
      edge(3);
      expect(vibrate).toHaveBeenCalledTimes(1);
      edge(4);
      expect(vibrate).toHaveBeenCalledTimes(2);
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it("打标跃迁默认静默：无横幅/不振动/不响，卡片状态刷新照常（数据与提醒分离）", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "s1",
          agentType: "claude",
          status: "processing",
          projectName: "mam",
          lastActivityAt: "2026-09-15T10:00:00Z",
        }),
      ])
    );
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({ from: "processing", to: "idle", flapFromSubagentActivity: true })
      );
      await advance(0);
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
      expect(vibrate).not.toHaveBeenCalled();
      expect(chime).not.toHaveBeenCalled();
      // 卡片数据刷新不受静默门影响：徽标已转绿（teammate 活动引发的翻绿如实上板）
      const card = screen.getByText("mam").closest("li") as HTMLElement;
      const badge = card.querySelector("span.mt-2") as HTMLElement;
      expect(badge.className).toContain("bg-[#E3F2E7]");
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
      spy.mockRestore();
    }
  });

  it("同方向 60s 内只提醒一次（黄→绿边）；反方向与红边不节流", async () => {
    installSse(okSessions(0));
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);

      // 第一次黄→绿：横幅 + 振动 + 提示音
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1);
      expect(chime).toHaveBeenCalledTimes(1);

      // 60s 内再次黄→绿（teammate 抖动形态）：三件套全免
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1); // 同方向 60s 内不得重复振动
      expect(chime).toHaveBeenCalledTimes(1);

      // 反方向（绿→黄）：不节流
      emitFrame("transition", transitionEvent({ from: "idle", to: "processing" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(2);

      // 红边（黄→waiting）重复两次：waiting 提醒永不节流（既有语义）
      emitFrame("transition", transitionEvent({ from: "processing", to: "waiting" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(3);
      emitFrame("transition", transitionEvent({ from: "processing", to: "waiting" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(4); // waiting 提醒永不节流（既有语义）
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
      spy.mockRestore();
    }
  });

  it("跨过 60s 节流窗后，同方向跃迁恢复提醒", async () => {
    installSse(okSessions(0));
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1);

      // 跨过节流窗（fake timers 同步推进 Date.now）
      await advance(60_000);
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(2);
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });
});

// 提示音触发口径（2026-09-19 用户裁决）：**仅「变为绿」时响**，与桌面端统一。
// 修正前移动端对任意状态值变化无条件发声——一轮回合内 processing↔thinking↔compacting
// 多次跃迁会连响数次，用户实测为噪声（黄→黄的细分跃迁视觉上只看到「一直是黄」）。
describe("Board 提示音触发口径（仅转绿 + 5 秒去重）", () => {
  // 提示音开关持久化在 localStorage——本组内有用例会写 off，若不清理会
  // 污染后续用例的挂载初值（实测：开关态用例读到上一用例留下的 off 而假红）
  beforeEach(() => {
    localStorage.removeItem("mam-mobile-sound");
  });

  /** 装 Web Audio 桩并 spy 播放函数；返回调用计数查询口。
   *  spy 打在 Board 实际 import 的 sound 模块上——真实渲染路径，不是重写副本 */
  async function withChimeSpy() {
    const chime = vi.fn();
    const sound = await import("@/mobile/sound");
    const spy = vi.spyOn(sound, "playCompletionChime").mockImplementation(chime);
    return { chime, spy };
  }

  it("黄→黄细分跃迁（processing→thinking）不响——视觉上仍是黄，响即为噪声", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "thinking" }));
      await advance(0);
      expect(chime).not.toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });

  it("黄→黄（processing→compacting）同样不响", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "compacting" }));
      await advance(0);
      expect(chime).not.toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });

  it("转绿（processing→idle）响一次", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(1);
    } finally {
      spy.mockRestore();
    }
  });

  it("红→绿（waiting→idle）也响——口径按目标颜色，与桌面端一致", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "waiting", to: "idle" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(1);
    } finally {
      spy.mockRestore();
    }
  });

  it("转红（processing→waiting）不响——红是「等你操作」不是「完成」", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "waiting" }));
      await advance(0);
      expect(chime).not.toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });

  it("finished 也算绿：processing→finished 响", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "finished" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(1);
    } finally {
      spy.mockRestore();
    }
  });

  it("同一会话 5 秒内二次转绿被去重（防状态抖动连响）", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(1);
      // 立刻再转一次绿（抖动）：去重窗口内不响
      emitFrame("transition", transitionEvent({ from: "processing", to: "finished" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(1); // 仍是 1
    } finally {
      spy.mockRestore();
    }
  });

  it("不同会话各自独立去重：s1 转绿后 s2 转绿照响", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      emitFrame("transition", transitionEvent({ sessionId: "s1", to: "idle" }));
      await advance(0);
      emitFrame("transition", transitionEvent({ sessionId: "s2", to: "idle" }));
      await advance(0);
      expect(chime).toHaveBeenCalledTimes(2);
    } finally {
      spy.mockRestore();
    }
  });

  it("关闭开关后转绿不响", async () => {
    installSse(okSessions(0));
    const { chime, spy } = await withChimeSpy();
    try {
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
      await advance(0);
      // 点开关关掉
      act(() => {
        fireEvent.click(screen.getByTestId("sound-toggle"));
      });
      emitFrame("transition", transitionEvent({ from: "processing", to: "idle" }));
      await advance(0);
      expect(chime).not.toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });

  it("开关按钮反映状态：开/关切换 aria-label 与图标", async () => {
    installSse(okSessions(0));
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    const btn = screen.getByTestId("sound-toggle");
    expect(btn).toHaveAttribute("aria-label", "关闭完成提示音");
    expect(btn).toHaveAttribute("aria-pressed", "true");
    act(() => {
      fireEvent.click(btn);
    });
    expect(btn).toHaveAttribute("aria-label", "开启完成提示音");
    expect(btn).toHaveAttribute("aria-pressed", "false");
    // 持久化：重新读取为关
    expect(localStorage.getItem("mam-mobile-sound")).toBe("off");
  });
});

// M3 Task 1：页头品牌行（P8a 版本号 + P8b 本机名）
describe("Board 页头品牌行", () => {
  it("挂载时拉一次 /host，品牌行显示 Tuvis + v{version} + 本机名；host 403 不踢回配对页", async () => {
    installSse(okSessions(3));
    const fetchMock = vi.fn(async (url: string) => {
      if (url === "/m/api/v1/host") {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Win",
              platform: "windows",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      return new Response("", { status: 403 });
    });
    vi.stubGlobal("fetch", fetchMock);
    const onUnpaired = vi.fn();
    const { container } = render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);

    await advance(0);
    // host 只在挂载时拉一次（不随数据通道重复；F05 修复轮 2 起带 AbortSignal）
    expect(fetchMock).toHaveBeenCalledWith(
      "/m/api/v1/host",
      expect.objectContaining({ signal: expect.anything() })
    );
    const hostCalls = fetchMock.mock.calls.filter(([u]) => u === "/m/api/v1/host").length;
    await advance(POLL_MS + 100);
    expect(fetchMock.mock.calls.filter(([u]) => u === "/m/api/v1/host").length).toBe(hostCalls);

    expect(screen.getByText("Tuvis")).toBeInTheDocument();
    expect(screen.getByText("v0.4.1")).toBeInTheDocument();
    expect(screen.getByText("JARVIS-Win")).toBeInTheDocument();
    // C11：看板只有单一顶栏，不再有「会话看板」标题行
    expect(container.textContent).not.toContain("会话看板");
    expect(container.querySelectorAll("header")).toHaveLength(1);
    expect(onUnpaired).not.toHaveBeenCalled();
  });

  it("host 拉取失败（网络异常）：隐藏品牌行且不消费快照", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") throw new TypeError("network down");
        return new Response(JSON.stringify(okSessions(0)), { status: 200 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    expect(screen.queryByText("兔维斯")).not.toBeInTheDocument();
    // 未确认身份时不能消费即使带 hostId 的快照。
    expect(screen.queryByText("0 个会话")).not.toBeInTheDocument();
    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();
  });

  it("F05 修复轮 1：/host 失败有限重试，耗尽后可显式重试恢复身份", async () => {
    installSse(okSessions(0));
    let hostAttempts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") {
          hostAttempts += 1;
          if (hostAttempts <= 3) throw new TypeError("network down");
          return okHost(["claude"]);
        }
        return new Response(JSON.stringify(okSessions(0)), { status: 200 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0); // 第 1 次失败 → 1.2s 后第 2 次
    expect(screen.queryByTestId("host-identity-failed")).toBeNull();
    await advance(1200); // 第 2 次失败 → 1.2s 后第 3 次
    await advance(1200); // 第 3 次失败 → 判定失败
    expect(screen.getByTestId("host-identity-failed")).toBeTruthy();

    // 显式重试：第 4 次成功 → 原因条消失、品牌行出现
    fireEvent.click(screen.getByTestId("host-identity-retry"));
    await advance(0);
    expect(screen.queryByTestId("host-identity-failed")).toBeNull();
    expect(screen.getByText("JARVIS-Mac")).toBeInTheDocument();
    expect(hostAttempts).toBe(4);
  });

  it("F05 修复轮 2：/host 挂起超时计入重试，耗尽后可显式重试恢复", async () => {
    installSse(okSessions(0));
    let hostHangs = true;
    let hostAttempts = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url === "/m/api/v1/host") {
          hostAttempts += 1;
          if (hostHangs) {
            return await new Promise<Response>((_resolve, reject) => {
              init?.signal?.addEventListener("abort", () => reject(new Error("aborted")));
            });
          }
          return okHost(["claude"]);
        }
        return new Response(JSON.stringify(okSessions(0)), { status: 200 });
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    // 每次挂起 5s 超时 → 1.2s 后下一次；3 次耗尽后显示显式重试
    await advance(0);
    await advance(5000); // 第 1 次超时
    await advance(1200);
    await advance(5000); // 第 2 次超时
    await advance(1200);
    await advance(5000); // 第 3 次超时 → 失败
    expect(hostAttempts).toBe(3);
    expect(screen.getByTestId("host-identity-failed")).toBeTruthy();

    hostHangs = false;
    fireEvent.click(screen.getByTestId("host-identity-retry"));
    await advance(0);
    expect(screen.queryByTestId("host-identity-failed")).toBeNull();
    expect(screen.getByText("JARVIS-Mac")).toBeInTheDocument();
    expect(hostAttempts).toBe(4);
  });

  it("host 403（设备失效）：不回调 onUnpaired——设备有效性只以会话数据通道的 403 为准", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? new Response("", { status: 403 })
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    const onUnpaired = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0);
    expect(onUnpaired).not.toHaveBeenCalled();
  });

  it("F05 修复轮 1：旧配对的 403 迟到不得判废当前配对（epoch 已变）", async () => {
    resetPairingEpochForTests();
    const sessions = deferred<Response>();
    vi.stubGlobal("EventSource", undefined); // 立即降级轮询 → 发起 tick 请求
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude"]) : sessions.promise
      )
    );
    const onUnpaired = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0); // tick 已发出，/sessions 挂起

    // A 请求在途时进入 B 配对代际
    advancePairingEpoch();
    await act(async () => {
      sessions.resolve(new Response(JSON.stringify({ error: "unpaired" }), { status: 403 }));
      await Promise.resolve();
    });
    await advance(0);
    expect(onUnpaired).not.toHaveBeenCalled();
  });
});

// M3 Task 3：P8d 受管过滤 + P8e 品牌色多行折叠 chips + 活跃排序
//
// 注意口径（控制者裁决）：chips 集合 = ["全部"] ∪ filterEnabledTools(有卡工具, 受管名单)，
// 即 chip 是「受管 ∩ 有卡」——受管但当前无卡的工具不上板（有卡只影响排序与准入）。
// 卡片主行也渲染工具名（如 "Claude"），与 chip 文本同名，故 chip 断言一律在
// data-testid="tool-chips" 行内做（within），避免全局 getByText 多重匹配歧义。
describe("Board 工具 chips（P8d/P8e）", () => {
  // chips 行内的按钮文本序列（DOM 顺序即展示顺序）
  function chipLabels(): Array<string | null> {
    return Array.from(screen.getByTestId("tool-chips").querySelectorAll("button")).map(
      (b) => b.textContent
    );
  }

  it("chips 随 host 与 sessions 异步到达收敛：host 未到只有「全部」，到了并入受管∩有卡", async () => {
    // host 响应挂起：模拟 host 与 sessions 异步到达的竞态窗口
    let resolveHost!: (r: Response) => void;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? pendingHost : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // sessions 已到但 host 挂起：不猜全量八工具，chips 只有「全部」
    expect(chipLabels()).toEqual(["全部"]);

    // host 到达：受管∩有卡收敛出 Claude chip；受管但无卡（zcode）不上板
    resolveHost(okHost(["claude", "zcode"]));
    await advance(0);
    expect(chipLabels()).toEqual(["全部", "Claude"]);
  });

  it("chips = 受管∩有卡；点击 chip 切换过滤（停车场：顺带锁卡片主行渲染）", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "a",
          agentType: "claude",
          projectName: "proj-a",
          lastActivityAt: "2026-09-15T10:00:00Z",
        }),
        chipSession({
          id: "b",
          agentType: "claude",
          projectName: "proj-b",
          lastActivityAt: "2026-09-15T09:00:00Z",
        }),
        chipSession({
          id: "x",
          agentType: "codex",
          projectName: "proj-x",
          lastActivityAt: "2026-09-15T08:00:00Z",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 有卡受管工具都上板；按最新活跃排序（claude 10:00 > codex 08:00）
    expect(chipLabels()).toEqual(["全部", "Claude", "Codex"]);

    // 点击 Codex chip：只显示 codex 卡
    const codexChip = within(screen.getByTestId("tool-chips")).getByText("Codex").closest("button");
    fireEvent.click(codexChip as HTMLElement);
    expect(screen.getByText("proj-x")).toBeInTheDocument();
    expect(screen.queryByText("proj-a")).not.toBeInTheDocument();

    // 点回「全部」：卡片恢复；停车场 Minor（Task 2 遗留）：顺带锁卡片主行（工具名+项目名）渲染
    fireEvent.click(within(screen.getByTestId("tool-chips")).getByText("全部"));
    const list = within(screen.getByRole("list"));
    expect(list.getAllByText("Claude")).toHaveLength(2);
    expect(list.getByText("proj-x")).toBeInTheDocument();
  });

  it("chips 按工具最新活跃时间降序，「全部」恒在首位", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
        chipSession({ id: "z", agentType: "zcode", lastActivityAt: "2026-09-15T12:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "zcode"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // DOM 顺序即展示顺序：zcode（12:00）在 claude（10:00）之前，「全部」最前
    expect(chipLabels()).toEqual(["全部", "ZCode", "Claude"]);
  });

  it("选中 chip 近黑主控实底、未选中中性描边（2026-10-05 中性化，品牌色移交卡片檐）", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(["claude"]) : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 默认选中「全部」：Claude chip 未选中 = 中性描边 + 弱文字，无实底主控色
    const claudeChip = () =>
      within(screen.getByTestId("tool-chips")).getByText("Claude").closest("button") as HTMLElement;
    expect(claudeChip().className).toContain("text-[var(--mut)]");
    expect(claudeChip().className).not.toContain("bg-[var(--btnp)]");
    // 点 Claude 后 = 近黑主控实底（--btnp/--btnpt），不再使用品牌色内联样式
    fireEvent.click(claudeChip());
    expect(claudeChip().className).toContain("bg-[var(--btnp)]");
    expect(claudeChip().className).toContain("text-[var(--btnpt)]");
  });

  it("chips 整体不出现品牌色内联样式（识别色只保留卡片檐用途）", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(["claude"]) : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 台账 Claude 檐色 #D97757 与旧紫 #6445A2 都不得出现在 chips 区域
    const html = screen.getByTestId("tool-chips").innerHTML;
    expect(html).not.toContain("#D97757");
    expect(html).not.toContain("#6445A2");
  });

  it("多行折叠：无溢出时不出现展开/收起按钮，容器无折叠裁剪样式", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex", "zcode"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    const chipsRow = screen.getByTestId("tool-chips");
    // jsdom 无布局引擎（度量恒 0），只 mock「浏览器度量层」：单行内容高 28 ≤ 折叠上限 36。
    // 阈值比较 / 状态切换 / 按钮渲染全走真实逻辑；真实浏览器下的度量语义
    // 见 task-3-report.md fix 追记（实测：折叠态 scrollHeight 96 / clientHeight 36，
    // 宽屏单行 28 / 28——mock 值取真实量级）
    vi.spyOn(chipsRow, "scrollHeight", "get").mockReturnValue(28);
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });
    expect(screen.queryByText("展开")).not.toBeInTheDocument();
    expect(screen.queryByText("收起")).not.toBeInTheDocument();
    expect(chipsRow.style.maxHeight).toBe(""); // 未折叠：无固定高度裁剪
  });

  it("多行折叠：溢出时容器固定高度裁剪（Critical 回归锁）且展开按钮在裁剪行外（Important 回归锁）", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex", "zcode"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    const chipsRow = screen.getByTestId("tool-chips");
    // mock 度量层：三行内容高 96 > 折叠上限 36 ⇒ 溢出（真实浏览器实测 375 宽下为 96/36）。
    // Critical 修复点：折叠态容器必须有固定 max-height——旧实现 auto-height 下
    // scrollHeight === clientHeight 恒等，检测恒 false（评审实测 101/101）
    vi.spyOn(chipsRow, "scrollHeight", "get").mockReturnValue(96);
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });
    expect(chipsRow.style.maxHeight).toBe("36px");
    expect(chipsRow.style.overflow).toBe("hidden");
    // 保留 flex-wrap：折叠裁掉的是「第二行起」（纵向），不是行尾横向裁切——
    // 旧实现 nowrap+overflow-hidden 曾把行尾按钮整体裁到屏外
    expect(chipsRow.className).toContain("flex-wrap");
    expect(chipsRow.className).not.toContain("flex-nowrap");

    // Important 修复点：展开按钮是裁剪行的兄弟节点（结构上不可能被行内裁剪）且可见可点
    const toggle = screen.getByText("展开").closest("button") as HTMLElement;
    expect(chipsRow.contains(toggle)).toBe(false);
    expect(toggle.parentElement?.contains(chipsRow)).toBe(true);
    expect(toggle).toBeEnabled();

    fireEvent.click(toggle);
    // 展开态：解除裁剪、按钮变「收起」
    expect(chipsRow.style.maxHeight).toBe("");
    fireEvent.click(screen.getByText("收起"));
    expect(chipsRow.style.maxHeight).toBe("36px");
    expect(screen.getByText("展开")).toBeInTheDocument();
  });

  it("重测依赖 chip 集合签名：数量相同、内容变化时也重测（Minor ④ 回归锁）", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
        chipSession({ id: "x", agentType: "codex", lastActivityAt: "2026-09-15T09:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex", "dsh"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 首帧集合 全部/Claude/Codex（3 个）；spy 安装在首帧渲染之后，计数基线另行确定
    const chipsRow = screen.getByTestId("tool-chips");
    let reads = 0;
    vi.spyOn(chipsRow, "scrollHeight", "get").mockImplementation(() => {
      reads += 1;
      return 28;
    });
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });
    const baseline = reads; // 手工 resize 触发的确定读数
    // 下一帧快照：集合 全部/Codex/DSH（数量同为 3、内容不同）——旧实现依赖裸数量不重测
    emitFrame(
      "snapshot",
      sessionsWith([
        chipSession({ id: "x", agentType: "codex", lastActivityAt: "2026-09-15T09:00:00Z" }),
        chipSession({ id: "d", agentType: "dsh", lastActivityAt: "2026-09-15T08:00:00Z" }),
      ])
    );
    await advance(0);
    expect(reads).toBeGreaterThan(baseline);
  });

  it("filter 残留回落：过滤工具在集合收敛中消失时回到「全部」（Minor ⑤ 回归锁）", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
        chipSession({
          id: "x",
          agentType: "codex",
          projectName: "proj-x",
          lastActivityAt: "2026-09-15T09:00:00Z",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    const chipsRow = screen.getByTestId("tool-chips");
    const allChip = () => within(chipsRow).getByText("全部").closest("button") as HTMLElement;
    fireEvent.click(within(chipsRow).getByText("Claude").closest("button") as HTMLElement);
    expect(within(chipsRow).getByText("Claude").closest("button")).toHaveAttribute(
      "aria-pressed",
      "true"
    );

    // 下一帧快照：claude 卡消失 ⇒ chip 集合只剩余 codex。filter 残留会使看板停在空列表
    // 且无对应 chip 可取消高亮 ⇒ 应回落「全部」
    emitFrame(
      "snapshot",
      sessionsWith([
        chipSession({
          id: "x",
          agentType: "codex",
          projectName: "proj-x",
          lastActivityAt: "2026-09-15T09:00:00Z",
        }),
      ])
    );
    await advance(0);
    expect(screen.queryByText("Claude")).not.toBeInTheDocument();
    expect(allChip()).toHaveAttribute("aria-pressed", "true");
    // 回落生效的证据：codex 卡可见（filter 残留则显示空态提示）
    expect(screen.getByText("proj-x")).toBeInTheDocument();
  });
});

// M3 Task 4：P8f 日/夜双皮肤（顶部切换按钮 + 容器双态底色）
//
// 测试口径：按钮以 data-testid="theme-toggle" 定位（对齐 sound-toggle/language-toggle
// 惯例，可达名随语言键漂移不影响定位），可达名描述「点下去会切到什么」仍以
// i18n 键值断言（语言自适应 M5 文案双语化）；主题初值来自 getInitialTheme
// （localStorage > matchMedia > 默认 dark，详见 theme.test.ts）。
describe("Board 主题切换（P8f）", () => {
  // jsdom 无 matchMedia：安装可控 shim（同 tests/pet/petSettings.test.tsx:11 模式）
  function installMatchMedia(matches: boolean) {
    window.matchMedia = ((query: string) => ({
      matches,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })) as unknown as typeof window.matchMedia;
  }

  beforeEach(() => {
    localStorage.clear();
    document.documentElement.classList.remove("dark", "light");
    installMatchMedia(false); // 系统非浅色偏好
    // 终审 Important 3 起镜像真实挂载序：main.tsx 在 React 挂载前调 applyInitialTheme()，
    // 生产环境 DOM 类与 theme state 恒一致；fixture 补齐这步（此前缺失时 DOM 类从未真正
    // 打上，toggleTheme 改为按当前生效态推导后必须真实建 DOM 前置）
    applyInitialTheme();
  });
  afterEach(() => {
    localStorage.clear();
    document.documentElement.classList.remove("dark", "light");
  });

  it("初始暗色：点击翻转浅色只改本页草稿，不写浏览器主题", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["claude"]))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);

    const toggle = screen.getByTestId("theme-toggle");
    expect(toggle.getAttribute("aria-label")).toBe(i18n.t("mobile.board.themeToLight"));
    fireEvent.click(toggle);
    // 翻转后：documentElement 去掉 dark 类（dark: 前缀类随之全部失效）
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    expect(localStorage.getItem("tuvis-theme")).toBeNull();
    // 图标/可达名同步为「切回深色」（键值断言，文案编辑不破测试）
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe(
      i18n.t("mobile.board.themeToDark")
    );

    // 再点一次回暗色：仍不落浏览器主题。
    fireEvent.click(screen.getByTestId("theme-toggle"));
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(localStorage.getItem("tuvis-theme")).toBeNull();
  });

  it("S5：旧 tuvis-theme 不再覆盖系统；系统暗色 → 初始按钮为「切换到浅色模式」", async () => {
    localStorage.setItem("tuvis-theme", "light");
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["claude"]))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 系统暗色：可达名描述「切到浅色」（键值断言）。
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe(
      i18n.t("mobile.board.themeToLight")
    );
  });

  it("容器底色双态回归锁：浅色底（bg-white）+ dark: 前缀深色底，body 同款不残留黑底", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "c", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(["claude"]) : okSessions(0)))
    );
    const { container } = render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 2026-10-05 Token 化：底色双态由语义变量 --pg/--cbg 承载（mobile.css 六皮肤表），
    // 组件不再写死 bg-white/dark: 前缀。T03 起看板承载面消费 T01 的 .surface-board
    // 角色类（--surface-board 由 --pg 派生），根容器与卡片仍走 Token。
    const root = container.querySelector("div.min-h-screen") as HTMLElement;
    expect(root.className).toContain("surface-board");
    expect(root.className).toContain("[font-family:var(--font-ui)]");
    // 卡片同理：卡底 Token + 台账圆角档位
    const card = container.querySelector("ul > li") as HTMLElement;
    expect(card.className).toContain("bg-[var(--cbg)]");
    expect(card.className).toContain("rounded-[var(--rr)]");
  });
});

// 2026-10-05 Token 化：卡片边框走 --cb（夜间皮肤=台账亮边 #55432A/#3A3A3A/#2C4A3E），
// 柔影走 --sh；transparent 消边不复存在
describe("Board 卡片边框与阴影 Token（2026-10-05 改版）", () => {
  it("卡片边框消费 --cb 变量（夜间亮边），带 --sh 柔影与品牌檐", async () => {
    installSse(
      sessionsWith([
        chipSession({ id: "s1", agentType: "claude", lastActivityAt: "2026-09-15T10:00:00Z" }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(["claude"]) : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    // 「Claude」在 chip 与卡片两处出现 → 从卡片列表（ul）内取
    const cardList = document.querySelector("ul.space-y-2\\.5") as HTMLElement;
    const card = cardList.querySelector("li") as HTMLElement;
    expect(card).toBeTruthy();
    expect(card.style.borderColor).toBe("var(--cb)");
    expect(card.style.boxShadow).toBe("var(--sh)");
    // 品牌檐：jsdom 无 matchMedia → theme.ts 默认夜间，查 TOOL_BRAND_COLORS_DARK
    // （claude = 台账夜间提亮橙 #E08A66；白天表 #D97757 由 board-logic.test 值锁覆盖）
    const edge = card.querySelector("span[aria-hidden]") as HTMLElement;
    // jsdom 会把内联样式归一化为 rgb 形式
    expect(["#E08A66", "rgb(224, 138, 102)", "rgb(224,138,102)"]).toContain(edge.style.background);
  });
});

// ==== 卡片关闭/归档开关（体验批二）====
describe("Board 卡片关闭/归档开关", () => {
  function renderWithCard(s: Session, afterReconnect = sessionsWith([s])) {
    installSse((connection) => (connection === 1 ? sessionsWith([s]) : afterReconnect));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex"]) : new Response("{}", { status: 404 })
      )
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    return advance(0);
  }

  it("CLI 卡片显示关闭终端钮：确认后调 session-close 并乐观移除卡片", async () => {
    await renderWithCard(
      chipSession({ id: "c1", agentType: "claude", lastActivityAt: "2026-09-20T10:00:00Z" })
    );
    const closeCalls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (String(url).includes("/session-close")) {
          closeCalls.push(String(url));
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        return new Response("{}", { status: 404 });
      })
    );
    const confirmSpy = vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    expect(screen.getByTestId("card-close-c1")).toBeTruthy();
    fireEvent.click(screen.getByTestId("card-close-c1"));
    await advance(0);
    expect(confirmSpy).toHaveBeenCalledTimes(1);
    expect(closeCalls).toHaveLength(1);
    expect(screen.queryByTestId("card-close-c1")).toBeNull(); // 乐观移除
  });

  it("APP 绿态卡片显示归档钮：确认后调 session-hide", async () => {
    await renderWithCard(
      chipSession({
        id: "a1",
        agentType: "codex",
        lastActivityAt: "2026-09-20T10:00:00Z",
        form: "app",
        status: "idle",
      }),
      sessionsWith([])
    );
    const hideCalls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (String(url).includes("/session-hide")) {
          hideCalls.push(String(url));
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        if (String(url).includes("/m/api/v1/sessions")) {
          return new Response(JSON.stringify(sessionsWith([])), { status: 200 });
        }
        return new Response("{}", { status: 404 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    expect(screen.getByTestId("card-close-a1")).toBeTruthy();
    fireEvent.click(screen.getByTestId("card-close-a1"));
    await advance(0);
    expect(hideCalls).toHaveLength(1);
    expect(screen.queryByTestId("card-close-a1")).toBeNull();
  });

  it("APP 非绿态卡片同样显示归档钮且可归档（叉不挑颜色）", async () => {
    await renderWithCard(
      chipSession({
        id: "a2",
        agentType: "codex",
        lastActivityAt: "2026-09-20T10:00:00Z",
        form: "app",
        status: "processing",
      }),
      sessionsWith([])
    );
    const hideCalls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (String(url).includes("/session-hide")) {
          hideCalls.push(String(url));
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        if (String(url).includes("/m/api/v1/sessions")) {
          return new Response(JSON.stringify(sessionsWith([])), { status: 200 });
        }
        return new Response("{}", { status: 404 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    expect(screen.getByTestId("card-close-a2")).toBeTruthy();
    fireEvent.click(screen.getByTestId("card-close-a2"));
    await advance(0);
    expect(hideCalls).toHaveLength(1);
    expect(screen.queryByTestId("card-close-a2")).toBeNull();
  });

  it("F05 修复轮 2：hideSession 回执迟到（epoch 已变）→ 不发起归档后刷新", async () => {
    resetPairingEpochForTests();
    const session = chipSession({
      id: "a7",
      agentType: "codex",
      lastActivityAt: "2026-09-20T10:00:00Z",
      form: "app",
      status: "idle",
    });
    installSse(sessionsWith([session]));
    const hideRequest = deferred<Response>();
    let sessionsCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url === "/m/api/v1/host") return Promise.resolve(okHost(["claude", "codex"]));
        if (String(url).includes("/session-hide")) return hideRequest.promise;
        if (String(url).includes("/m/api/v1/sessions")) {
          sessionsCalls += 1;
          return Promise.resolve(new Response(JSON.stringify(sessionsWith([])), { status: 200 }));
        }
        return Promise.resolve(new Response("{}", { status: 404 }));
      })
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    fireEvent.click(screen.getByTestId("card-close-a7"));
    await advance(0);

    // 原归档操作开始后进入新配对代际：回执释放也不得再发 refresh 请求
    advancePairingEpoch();
    await act(async () => {
      hideRequest.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      await Promise.resolve();
    });
    await advance(0);
    expect(sessionsCalls).toBe(0);
  });

  it("归档立即隐藏并丢弃旧 REST 与归档前 SSE 连接的回调", async () => {
    const session = chipSession({
      id: "a3",
      agentType: "codex",
      lastActivityAt: "2026-09-20T10:00:00Z",
      form: "app",
      status: "idle",
    });
    installSse((connection) => (connection === 1 ? sessionsWith([session]) : sessionsWith([])));
    const staleRest = deferred<Response>();
    const hideRequest = deferred<Response>();
    let sessionsCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url === "/m/api/v1/host") return Promise.resolve(okHost(["claude", "codex"]));
        if (String(url).includes("/session-hide")) return hideRequest.promise;
        if (String(url).includes("/m/api/v1/sessions")) {
          sessionsCalls += 1;
          return sessionsCalls === 1
            ? staleRest.promise
            : Promise.resolve(new Response(JSON.stringify(sessionsWith([])), { status: 200 }));
        }
        return Promise.resolve(new Response("{}", { status: 404 }));
      })
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    const oldStream = sse();
    await advance(RECONCILE_MS); // 开始一条归档前的旧 REST 请求
    expect(sessionsCalls).toBe(1);

    vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    fireEvent.click(screen.getByTestId("card-close-a3"));
    await advance(0);
    expect(screen.queryByTestId("card-close-a3")).toBeNull();
    expect(oldStream.closed).toBe(true);

    await act(async () => {
      staleRest.resolve(new Response(JSON.stringify(sessionsWith([session])), { status: 200 }));
    });
    await advance(0);
    expect(screen.queryByTestId("card-close-a3")).toBeNull();

    await act(async () => {
      hideRequest.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    });
    await advance(0);
    expect(sessionsCalls).toBe(2);
    expect(MockEventSource.instances).toHaveLength(2);
    await advance(0); // 新连接首帧是归档后的权威列表
    act(() => oldStream.emitQueued("snapshot", sessionsWith([session])));
    await advance(0); // close 前已经排队的旧 SSE 回调不能穿过连接代次闸
    const callsBeforeStaleTransition = sessionsCalls;
    act(() =>
      oldStream.emitQueued(
        "transition",
        transitionEvent({ sessionId: session.id, agentType: session.agentType })
      )
    );
    await advance(0);
    expect(sessionsCalls).toBe(callsBeforeStaleTransition);
    expect(screen.queryByTestId("card-close-a3")).toBeNull();
  });

  it("归档请求失败时撤销 pending 并恢复卡片", async () => {
    const session = chipSession({
      id: "a4",
      agentType: "codex",
      lastActivityAt: "2026-09-20T10:00:00Z",
      form: "app",
      status: "processing",
    });
    installSse((_connection) => sessionsWith([session]));
    const hideRequest = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) => {
        if (url === "/m/api/v1/host") return Promise.resolve(okHost(["claude", "codex"]));
        if (String(url).includes("/session-hide")) return hideRequest.promise;
        return Promise.resolve(new Response("{}", { status: 404 }));
      })
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);

    vi.spyOn(window, "confirm").mockReturnValueOnce(true);
    fireEvent.click(screen.getByTestId("card-close-a4"));
    await advance(0);
    expect(screen.queryByTestId("card-close-a4")).toBeNull();

    await act(async () => {
      hideRequest.resolve(new Response(JSON.stringify({ error: "failed" }), { status: 500 }));
    });
    await advance(0);
    expect(screen.getByTestId("card-close-a4")).toBeTruthy();
    expect(MockEventSource.instances).toHaveLength(2);
  });

  it("并发归档保留各自 owner，最后一个请求完成前不重启 SSE", async () => {
    const sessionA = chipSession({
      id: "a5",
      agentType: "codex",
      lastActivityAt: "2026-09-20T10:00:00Z",
      form: "app",
      status: "idle",
    });
    const sessionB = chipSession({
      id: "a6",
      agentType: "claude",
      lastActivityAt: "2026-09-20T09:00:00Z",
      form: "app",
      status: "processing",
    });
    installSse((connection) =>
      connection === 1 ? sessionsWith([sessionA, sessionB]) : sessionsWith([])
    );
    const requests = new Map([
      [sessionA.id, deferred<Response>()],
      [sessionB.id, deferred<Response>()],
    ]);
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (url === "/m/api/v1/host") return Promise.resolve(okHost(["claude", "codex"]));
        if (String(url).includes("/session-hide")) {
          const id = JSON.parse(String(init?.body)).sessionId as string;
          return requests.get(id)!.promise;
        }
        if (String(url).includes("/m/api/v1/sessions")) {
          return Promise.resolve(new Response(JSON.stringify(sessionsWith([])), { status: 200 }));
        }
        return Promise.resolve(new Response("{}", { status: 404 }));
      })
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    vi.spyOn(window, "confirm").mockReturnValue(true);

    fireEvent.click(screen.getByTestId("card-close-a5"));
    await advance(0);
    expect(screen.queryByTestId("card-close-a5")).toBeNull();
    expect(screen.getByTestId("card-close-a6")).toBeTruthy();

    fireEvent.click(screen.getByTestId("card-close-a6"));
    await advance(0);
    expect(screen.queryByTestId("card-close-a6")).toBeNull();
    expect(MockEventSource.instances).toHaveLength(1);

    await act(async () => {
      requests
        .get(sessionA.id)!
        .resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    });
    await advance(0);
    expect(MockEventSource.instances).toHaveLength(1);
    expect(screen.queryByTestId("card-close-a6")).toBeNull();

    await act(async () => {
      requests
        .get(sessionB.id)!
        .resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    });
    await advance(0);
    expect(MockEventSource.instances).toHaveLength(2);
    await advance(0);
    expect(screen.queryByTestId("card-close-a5")).toBeNull();
    expect(screen.queryByTestId("card-close-a6")).toBeNull();
  });

  it("取消确认不发请求不移除卡片", async () => {
    await renderWithCard(
      chipSession({ id: "c2", agentType: "claude", lastActivityAt: "2026-09-20T10:00:00Z" })
    );
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        calls.push(String(url));
        return new Response("{}", { status: 200 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValueOnce(false);
    fireEvent.click(screen.getByTestId("card-close-c2"));
    await advance(0);
    expect(calls.filter((c) => c.includes("/session-close"))).toHaveLength(0);
    expect(screen.getByTestId("card-close-c2")).toBeTruthy(); // 卡片保留
  });

  it("未知会话补拉遇到 403 也应判废当前配对", async () => {
    installSse(sessionsWith([]));
    const onUnpaired = vi.fn();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude"]) : new Response("", { status: 403 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={onUnpaired} />);
    await advance(0);
    expect(onUnpaired).not.toHaveBeenCalled();
    emitFrame("transition", transitionEvent({ sessionId: "unknown-1" }));
    await advance(0);
    expect(onUnpaired).toHaveBeenCalledTimes(1);
  });

  it("未知会话的跃迁触发静默重拉（软归档自动回归到达路径）", async () => {
    installSse(sessionsWith([]));
    let sessionsCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") return okHost(["claude", "codex"]);
        if (String(url).includes("/m/api/v1/sessions")) {
          sessionsCalls += 1;
          return new Response(JSON.stringify(sessionsWith([])), { status: 200 });
        }
        return new Response("", { status: 403 });
      })
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    const before = sessionsCalls;
    emitFrame("transition", transitionEvent({ sessionId: "unknown-1" }));
    await advance(0);
    expect(sessionsCalls).toBeGreaterThan(before);
  });
});

// ==== T03：三种排序 × 两种密度 × 项目分组 ====
// 任务书夹具：旧等待 A、新空闲 B、同目录跨工具 C（路径带尾斜杠）、同名异目录 D、
// 无有效目录 E。默认按时间，B 必须排在 A 之前；按状态时 A 在 B 之前。
describe("Board 看板视图（T03 排序 / 密度 / 项目分组）", () => {
  const A = chipSession({
    id: "a",
    agentType: "claude",
    status: "waiting",
    lastActivityAt: "2026-11-20T10:00:00Z",
    projectName: "alpha",
    projectPath: "/work/alpha",
    title: "Old waiting A",
    lastMessage: "waiting preview",
  });
  const B = chipSession({
    id: "b",
    agentType: "codex",
    status: "idle",
    lastActivityAt: "2026-11-20T12:00:00Z",
    projectName: "beta",
    projectPath: "/work/beta",
    title: "New idle B",
    lastMessage: "idle preview",
  });
  const C = chipSession({
    id: "c",
    agentType: "codex",
    status: "idle",
    lastActivityAt: "2026-11-20T11:00:00Z",
    projectName: "alpha",
    projectPath: "/work/alpha/",
    title: "Same dir C",
  });
  const D = chipSession({
    id: "d",
    agentType: "opencode",
    status: "idle",
    lastActivityAt: "2026-11-20T09:00:00Z",
    projectName: "alpha",
    projectPath: "/other/alpha",
    title: "Same name D",
  });
  const E = chipSession({
    id: "e",
    agentType: "kimi",
    status: "waiting",
    lastActivityAt: "2026-11-20T08:00:00Z",
    projectName: "misc",
    projectPath: "   ",
    title: "No valid path E",
    unread: true,
  });
  const VIEW_SESSIONS: Session[] = [B, D, A, E, C];

  /** DOM 顺序的稳定会话 key（卡片与紧凑行共用 data-session-key） */
  function keysInDom(): string[] {
    return Array.from(document.querySelectorAll("[data-session-key]")).map(
      (el) => el.getAttribute("data-session-key") ?? ""
    );
  }

  async function renderWith(
    sessions: Session[],
    onOpenHistory: () => void = () => {},
    enabled: string[] = ["claude", "codex", "opencode", "kimi"]
  ) {
    installSse(sessionsWith(sessions));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(enabled) : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={onOpenHistory} />);
    await advance(0);
  }

  it.each(["full", "compact"])(
    "同 SID 的 OpenCode 原窗在 %s 卡保留时间与可读窗口标识，点击仍指向原窗",
    async (density) => {
      const original = chipSession({
        agentType: "opencode",
        id: "same",
        title: "同标题",
        windowIdentity: "opaque-A",
        pid: 301,
        lastActivityAt: new Date().toISOString(),
      });
      const other = { ...original, windowIdentity: "opaque-B", pid: 302 };
      const sessions = [
        original,
        other,
        { ...original, id: "other", windowIdentity: "opaque-C", pid: 303 },
        { ...original, id: "untimed", windowIdentity: "opaque-D", pid: 304, lastActivityAt: "" },
        { ...original, windowIdentity: "opaque-E", pid: 0, lastActivityAt: "" },
      ];
      installSse(sessionsWith(sessions));
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => okHost(["opencode"]))
      );
      const open = vi.fn();
      render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenSession={open} />);
      await advance(0);
      fireEvent.click(screen.getByTestId("board-density-" + density));
      for (const row of [original, other]) {
        const button = screen.getByText("窗口 " + row.pid).closest("button")!;
        expect(button).toHaveAccessibleName(expect.stringContaining("窗口 " + row.pid));
        expect(within(button).getByText(i18n.t("mobile.time.justNow"))).toBeVisible();
        fireEvent.click(button);
        expect(open).toHaveBeenLastCalledWith(
          expect.objectContaining({ windowIdentity: row.windowIdentity })
        );
      }
      expect(screen.getAllByText(/^窗口 /)).toHaveLength(3);
      expect(screen.getByText("窗口 304")).toBeVisible();
      emitFrame("snapshot", sessionsWith([original, sessions[2]]));
      expect(screen.queryByText(/^窗口 /)).toBeNull();
    }
  );

  it("默认按时间 + 完整卡片：新的空闲 B 在旧的等待 A 之前，四行卡片与顶部入口保留", async () => {
    const onOpenHistory = vi.fn();
    await renderWith(VIEW_SESSIONS, onOpenHistory);
    expect(screen.getByTestId("board-sort-time")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-full")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-list")).toHaveAttribute("data-density", "full");
    // 时间降序：B(12:00) → C(11:00) → A(10:00) → D(09:00) → E(08:00)
    expect(keysInDom()).toEqual([
      "codex:b",
      "codex:c",
      "claude:a",
      sessionIdentityKey(D),
      "kimi:e",
    ]);
    // 完整卡片保留：会话名、最新消息摘要、状态徽标
    const bCard = screen.getByTestId("session-codex-b");
    expect(within(bCard).getByText("New idle B")).toBeInTheDocument();
    expect(within(bCard).getByText("idle preview")).toBeInTheDocument();
    expect(within(bCard).getByText("空闲")).toBeInTheDocument();
    // 顶部新建/历史入口仍在（手机宽度可继续点击）
    expect(screen.getByTestId("create-open")).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "历史会话" }));
    expect(onOpenHistory).toHaveBeenCalledTimes(1);
  });

  it("两个分段控件独立：切换排序保留密度与工具过滤，切换密度保留排序", async () => {
    await renderWith([A, B], () => {}, ["claude", "codex"]);
    // 先按 Claude 过滤
    fireEvent.click(
      within(screen.getByTestId("tool-chips")).getByText("Claude").closest("button") as HTMLElement
    );
    expect(screen.getByTestId("session-claude-a")).toBeInTheDocument();
    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();

    // 切项目排序：密度仍完整，Claude chip 仍选中，过滤结果不丢
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(screen.getByTestId("board-sort-project")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-sort-time")).toHaveAttribute("aria-pressed", "false");
    expect(screen.getByTestId("board-density-full")).toHaveAttribute("aria-pressed", "true");
    expect(
      within(screen.getByTestId("tool-chips")).getByText("Claude").closest("button")
    ).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("session-claude-a")).toBeInTheDocument();
    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();

    // 切紧凑：项目排序保留，过滤仍生效，列表变为一行式
    fireEvent.click(screen.getByTestId("board-density-compact"));
    expect(screen.getByTestId("board-sort-project")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    expect(
      within(screen.getByTestId("project-group-/work/alpha")).getByText("Claude")
    ).toBeInTheDocument();
    expect(keysInDom()).toEqual(["claude:a"]);

    // 再切回时间：密度保持紧凑
    fireEvent.click(screen.getByTestId("board-sort-time"));
    expect(screen.getByTestId("board-sort-time")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-list")).toHaveAttribute("data-density", "compact");
  });

  it("紧凑字段随排序变化：项目排序把项目移到组标题，其他排序行内显示项目", async () => {
    await renderWith(VIEW_SESSIONS);
    fireEvent.click(screen.getByTestId("board-density-compact"));

    // 按时间：行 = 工具 · 项目 + 会话名 + 时间
    const timeRow = screen.getByTestId("session-claude-a");
    expect(within(timeRow).getByText("Old waiting A")).toBeInTheDocument();
    expect(timeRow.textContent).toContain("Claude");
    expect(timeRow.textContent).toContain("alpha");
    expect(timeRow.querySelector("span.font-mono")?.textContent).toBeTruthy();

    // 按项目：组标题显示项目；组内行只显示工具，不重复项目
    fireEvent.click(screen.getByTestId("board-sort-project"));
    const alphaGroup = screen.getByTestId("project-group-/work/alpha");
    expect(within(alphaGroup).getByText("alpha")).toBeInTheDocument();
    const projectRow = screen.getByTestId("session-claude-a");
    expect(within(projectRow).getByText("Old waiting A")).toBeInTheDocument();
    expect(projectRow.textContent).toContain("Claude");
    expect(projectRow.textContent).not.toContain("alpha");
    expect(projectRow.querySelector("span.font-mono")?.textContent).toBeTruthy();

    // 按状态：A/E（等待）在 B/C/D（空闲）之前；字段沿用时间排序的紧凑字段
    fireEvent.click(screen.getByTestId("board-sort-status"));
    expect(keysInDom()).toEqual([
      "claude:a",
      "kimi:e",
      "codex:b",
      "codex:c",
      sessionIdentityKey(D),
    ]);
    const statusRow = screen.getByTestId("session-claude-a");
    expect(statusRow.textContent).toContain("Claude");
    expect(statusRow.textContent).toContain("alpha");

    // 等待与未读可同时呈现：紧凑行只用状态点 + 未读小标，完整状态文字进入可达名/title
    const unreadWaitingRow = screen.getByTestId("session-kimi-e");
    expect(unreadWaitingRow.textContent).toContain("未读");
    const unreadOpen = within(unreadWaitingRow).getByTestId("session-open-kimi-e");
    expect(unreadOpen.getAttribute("aria-label")).toContain("等待操作");
    expect(unreadOpen.getAttribute("aria-label")).toContain("未读");
  });

  it("项目组可折叠：aria-expanded 切换、组内行退出/恢复 DOM，且会话不重不漏", async () => {
    await renderWith(VIEW_SESSIONS);
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(keysInDom()).toHaveLength(5);
    expect(new Set(keysInDom()).size).toBe(5);

    const alphaToggle = screen.getByTestId("project-group-toggle-/work/alpha");
    expect(alphaToggle).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(alphaToggle);
    expect(alphaToggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("session-claude-a")).not.toBeInTheDocument();
    expect(screen.queryByTestId("session-codex-c")).not.toBeInTheDocument();
    expect(screen.getByTestId("session-codex-b")).toBeInTheDocument();
    expect(screen.getByTestId("session-opencode-d")).toBeInTheDocument();
    expect(screen.getByTestId("session-kimi-e")).toBeInTheDocument();

    // 再展开：alpha 组两行恢复，整体仍是 5 条唯一会话
    fireEvent.click(alphaToggle);
    expect(alphaToggle).toHaveAttribute("aria-expanded", "true");
    expect(keysInDom()).toHaveLength(5);
    expect(new Set(keysInDom()).size).toBe(5);
    // 同名不同目录仍是独立组（组标题都叫 alpha，key 不同）
    expect(screen.getByTestId("project-group-/other/alpha")).toBeInTheDocument();
  });

  it("同名项目组补完整路径：视觉可截断、title 与收起/展开可达名带全路径", async () => {
    await renderWith(VIEW_SESSIONS);
    fireEvent.click(screen.getByTestId("board-sort-project"));

    const alphaToggle = screen.getByTestId("project-group-toggle-/work/alpha");
    const otherToggle = screen.getByTestId("project-group-toggle-/other/alpha");
    const betaToggle = screen.getByTestId("project-group-toggle-/work/beta");

    // 两个 alpha 组都补路径：可见副行、title 全路径、可达名含路径
    for (const [toggle, path] of [
      [alphaToggle, "/work/alpha"],
      [otherToggle, "/other/alpha"],
    ] as const) {
      const pathNode = within(toggle).getByTestId("project-group-path");
      expect(pathNode.textContent).toBe(path);
      expect(pathNode).toHaveAttribute("title", path);
      expect(toggle.getAttribute("aria-label")).toContain(path);
      expect(toggle.getAttribute("aria-label")).toContain("alpha");
    }

    // 不重名的 beta 组保持紧凑标签，不额外显示路径
    expect(within(betaToggle).queryByTestId("project-group-path")).toBeNull();
    expect(betaToggle.getAttribute("aria-label")).not.toContain("/work/beta");
  });

  it("两种密度的会话主区都是真按钮：可聚焦点击打开；关闭按钮为兄弟节点", async () => {
    const onOpenSession = vi.fn();
    installSse(sessionsWith([A]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost(["claude"]) : okSessions(0)))
    );
    render(
      <Board
        onPaired={vi.fn()}
        onUnpaired={vi.fn()}
        onOpenSession={onOpenSession}
        onOpenHistory={vi.fn()}
      />
    );
    await advance(0);

    // 完整卡片：主区 = 真 button，可 Tab 聚焦；关闭按钮在 button 之外
    const fullOpen = screen.getByTestId("session-open-claude-a");
    expect(fullOpen.tagName).toBe("BUTTON");
    expect((fullOpen as HTMLButtonElement).tabIndex).toBe(0);
    expect(fullOpen).not.toBeDisabled();
    expect(fullOpen.textContent).toContain("Old waiting A");
    expect(fullOpen.textContent).toContain("等待操作");
    expect(fullOpen.contains(screen.getByTestId("card-close-a"))).toBe(false);
    fireEvent.click(fullOpen);
    expect(onOpenSession).toHaveBeenCalledWith(A);

    // 紧凑行：同一结构（主按钮 + 兄弟关闭按钮）
    fireEvent.click(screen.getByTestId("board-density-compact"));
    const compactOpen = screen.getByTestId("session-open-claude-a");
    expect(compactOpen.tagName).toBe("BUTTON");
    expect((compactOpen as HTMLButtonElement).tabIndex).toBe(0);
    expect(compactOpen.contains(screen.getByTestId("card-close-a"))).toBe(false);
    fireEvent.click(compactOpen);
    expect(onOpenSession).toHaveBeenCalledTimes(2);
  });

  it("紧凑行 320 可读性：状态点+未读小标替代文字徽标，关闭命中区 ≥32px", async () => {
    await renderWith(VIEW_SESSIONS);
    fireEvent.click(screen.getByTestId("board-density-compact"));

    const row = screen.getByTestId("session-kimi-e");
    const open = within(row).getByTestId("session-open-kimi-e");
    // 会话标题仍是主文本，完整标题在 title 里可查看
    expect(row.textContent).toContain("No valid path E");
    expect(within(open).getByText("No valid path E")).toHaveAttribute("title", "No valid path E");
    // 可见 = 状态彩点 + 未读小标；完整状态文字不再占行宽，但在可达名/title 中
    expect(open.textContent).not.toContain("等待操作");
    expect(open.textContent).toContain("未读");
    expect(open.getAttribute("aria-label")).toContain("等待操作");
    expect(open.getAttribute("title")).toContain("等待操作");
    const statusDot = open.querySelector("span.animate-pulse");
    expect(statusDot?.className).toContain("bg-red-500");

    // 关闭/归档命中区 32px，触屏指针 44px
    const close = screen.getByTestId("card-close-e");
    expect(close.className).toContain("h-8");
    expect(close.className).toContain("w-8");
    expect(close.className).toContain("pointer:coarse");
    expect(close.className).toContain("h-11");
    expect(close.className).toContain("w-11");
  });

  it("切换排序/密度不触发额外网络读取、不改变 lastActivityAt、不重连 SSE", async () => {
    const fetchMock = vi.fn(async (url: string) =>
      url === "/m/api/v1/host" ? okHost(["claude", "codex"]) : okSessions(0)
    );
    vi.stubGlobal("fetch", fetchMock);
    installSse(sessionsWith([A, B]));
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);
    const callsAfterLoad = fetchMock.mock.calls.length;
    const times = [A.lastActivityAt, B.lastActivityAt];
    const connections = MockEventSource.instances.length;

    for (const testId of [
      "board-sort-project",
      "board-density-compact",
      "board-sort-status",
      "board-density-full",
      "board-sort-time",
    ]) {
      fireEvent.click(screen.getByTestId(testId));
    }
    await advance(0);

    expect(fetchMock.mock.calls.length).toBe(callsAfterLoad);
    expect(MockEventSource.instances).toHaveLength(connections);
    expect([A.lastActivityAt, B.lastActivityAt]).toEqual(times);
  });

  it("空看板仍显示两个控件与既有空态", async () => {
    installSse(okSessions(0));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => (url === "/m/api/v1/host" ? okHost([]) : okSessions(0)))
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);
    expect(screen.getByTestId("board-view-controls")).toBeInTheDocument();
    expect(screen.getByText("暂无会话")).toBeInTheDocument();
    expect(screen.queryByTestId("board-list")).not.toBeInTheDocument();
  });
});

// ==== T04：置顶 / 项目手动组序 / 浏览器偏好 ====
// 偏好真实写入 localStorage（key = tuvis.mobile.board-prefs.v1），因此每条用例前
// 由上方的全局 beforeEach 清空；主机指纹由 okHost 的 JARVIS-Mac|macos 决定。
describe("Board 看板偏好（T04 置顶 / 项目顺序 / 持久化）", () => {
  // okHost 固定返回 hostId=board-test-host；当前主机槽位
  const PREFS_KEY = boardPreferencesStorageKey("board-test-host");
  const CACHE_KEY = `${PREFS_KEY}:idb-cache`;
  const OTHER_PREFS_KEY = boardPreferencesStorageKey("OTHER-Mac|macos");

  const A = chipSession({
    id: "a",
    agentType: "claude",
    status: "waiting",
    lastActivityAt: "2026-11-20T10:00:00Z",
    projectName: "alpha",
    projectPath: "/work/alpha",
    title: "Old waiting A",
    lastMessage: "waiting preview",
  });
  const B = chipSession({
    id: "b",
    agentType: "codex",
    status: "idle",
    lastActivityAt: "2026-11-20T12:00:00Z",
    projectName: "beta",
    projectPath: "/work/beta",
    title: "New idle B",
    lastMessage: "idle preview",
  });
  const C = chipSession({
    id: "c",
    agentType: "codex",
    status: "idle",
    lastActivityAt: "2026-11-20T11:00:00Z",
    projectName: "alpha",
    projectPath: "/work/alpha/",
    title: "Same dir C",
  });
  const D = chipSession({
    id: "d",
    agentType: "opencode",
    status: "idle",
    lastActivityAt: "2026-11-20T09:00:00Z",
    projectName: "alpha",
    projectPath: "/other/alpha",
    title: "Same name D",
  });
  const E = chipSession({
    id: "e",
    agentType: "kimi",
    status: "waiting",
    lastActivityAt: "2026-11-20T08:00:00Z",
    projectName: "misc",
    projectPath: "   ",
    title: "No valid path E",
  });
  const VIEW_SESSIONS: Session[] = [B, D, A, E, C];

  async function renderT04(sessions: Session[] = VIEW_SESSIONS) {
    installSse(sessionsWith(sessions));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude", "codex", "opencode", "kimi"]) : okSessions(0)
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    // IDB 权威读是异步的：等 /host 装载 + 暂存快照消费完成（出现会话卡）再返回。
    for (let attempt = 0; attempt < 40; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("session-claude-a") !== null) return;
    }
    await advance(0);
  }

  function storedPreferences(): Record<string, unknown> | null {
    const raw = localStorage.getItem(CACHE_KEY);
    return raw ? (JSON.parse(raw) as Record<string, unknown>) : null;
  }

  function groupOrder(): string[] {
    return Array.from(document.querySelectorAll("section[data-project-path]")).map(
      (el) => el.getAttribute("data-project-path") ?? ""
    );
  }

  /** DOM 顺序的稳定会话 key（卡片与紧凑行共用 data-session-key） */
  function keysInDom(): string[] {
    return Array.from(document.querySelectorAll("[data-session-key]")).map(
      (el) => el.getAttribute("data-session-key") ?? ""
    );
  }

  it("置顶按钮 aria-pressed/可达名含标题；置顶后只在置顶区出现（六种呈现均去重）", async () => {
    await renderT04();
    const pinB = screen.getByTestId("pin-codex-b");
    expect(pinB).toHaveAttribute("aria-pressed", "false");
    expect(pinB.getAttribute("aria-label")).toContain("New idle B");
    expect(pinB.getAttribute("aria-label")).toContain("置顶");

    fireEvent.click(pinB);
    const pinned = screen.getByTestId("pinned-section");
    expect(within(pinned).getByTestId("session-codex-b")).toBeInTheDocument();
    expect(screen.getByTestId("pin-codex-b")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("pin-codex-b").getAttribute("aria-label")).toContain("取消置顶");
    expect(keysInDom()).toHaveLength(5);
    expect(new Set(keysInDom()).size).toBe(5);
    expect(keysInDom().filter((key) => key === "codex:b")).toHaveLength(1);
    // 触屏指针下 pin+close 各 44px：标题/预览行留出同级右内边距，文字不钻到按钮下
    expect(
      within(screen.getByTestId("session-codex-b")).getByText("New idle B").className
    ).toContain("[@media(pointer:coarse)]:pr-[5.75rem]");

    for (const sort of ["project", "status", "time"] as const) {
      for (const density of ["compact", "full"] as const) {
        fireEvent.click(screen.getByTestId(`board-sort-${sort}`));
        fireEvent.click(screen.getByTestId(`board-density-${density}`));
        const section = screen.getByTestId("pinned-section");
        expect(within(section).getByTestId("session-codex-b")).toBeInTheDocument();
        const keys = keysInDom();
        expect(keys).toHaveLength(5);
        expect(new Set(keys).size).toBe(5);
        expect(keys.filter((key) => key === "codex:b")).toHaveLength(1);
      }
    }

    // 取消置顶：回到按时间的正常位置（B 12:00 首位），置顶区消失
    fireEvent.click(screen.getByTestId("board-sort-time"));
    fireEvent.click(screen.getByTestId("board-density-full"));
    fireEvent.click(screen.getByTestId("pin-codex-b"));
    expect(screen.queryByTestId("pinned-section")).not.toBeInTheDocument();
    expect(keysInDom()).toEqual([
      "codex:b",
      "codex:c",
      "claude:a",
      sessionIdentityKey(D),
      "kimi:e",
    ]);
  });

  it("连续在途动作合并：最终权威态包含全部动作，慢回执不得回退", async () => {
    await renderT04();
    fireEvent.click(screen.getByTestId("board-sort-project"));
    fireEvent.click(screen.getByTestId("board-density-compact"));
    fireEvent.click(screen.getByTestId("pin-claude-a"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      const stored = storedPreferences() as {
        view?: { sort?: string; density?: string };
        pinned?: Record<string, number>;
      } | null;
      if (stored?.view?.density === "compact" && stored.pinned?.["claude:a"] !== undefined) break;
    }
    const stored = storedPreferences() as {
      view?: { sort?: string; density?: string };
      pinned?: Record<string, number>;
    } | null;
    expect(stored?.view).toEqual({ sort: "project", density: "compact" });
    expect(stored?.pinned?.["claude:a"]).toBeTypeOf("number");
    expect(screen.getByTestId("pinned-section")).toBeTruthy();
  });

  it("派生缓存缺失时接受异步权威读：首屏最终显示 IDB 已存偏好", async () => {
    const HOST = "board-test-host";
    await saveBoardPreferenceOperationWithReceipt(HOST, {
      kind: "pin",
      key: "claude:a",
      pinned: true,
      at: 1234,
    });
    // 清掉派生缓存/旧槽位，模拟首次打开：同步读只能拿默认，必须靠异步权威读补齐。
    localStorage.clear();
    await renderT04();
    for (let attempt = 0; attempt < 20; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(screen.getByTestId("pinned-section")).toBeTruthy();
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
  });

  it("focus/pageshow 唤醒重读：另一页权威动作出现且不回退", async () => {
    const HOST = "board-test-host";
    await renderT04();
    await saveBoardPreferenceOperationWithReceipt(HOST, {
      kind: "pin",
      key: "claude:a",
      pinned: true,
      at: 2000,
    });
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();

    await saveBoardPreferenceOperationWithReceipt(HOST, {
      kind: "pin",
      key: "codex:b",
      pinned: true,
      at: 2001,
    });
    window.dispatchEvent(new Event("pageshow"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      if (
        screen.queryByTestId("pinned-section") !== null &&
        within(screen.getByTestId("pinned-section")).queryByTestId("session-codex-b") !== null
      ) {
        break;
      }
    }
    const pinned = within(screen.getByTestId("pinned-section"));
    expect(pinned.getByTestId("session-claude-a")).toBeTruthy();
    expect(pinned.getByTestId("session-codex-b")).toBeTruthy();
  });

  it.each(["focus", "pageshow"] as const)(
    "N05：首开偏好读失败后由 %s 恢复权威视图并重新启用 IDB 发布",
    async (eventType) => {
      const HOST = "board-test-host";
      await saveBoardPreferenceOperationWithReceipt(HOST, {
        kind: "pin",
        key: "claude:a",
        pinned: true,
        at: 1999,
      });
      // 首开没有可用派生缓存；同步 base 与第一次后台权威读都暂时失败。
      localStorage.removeItem(CACHE_KEY);
      const originalGetItem = Storage.prototype.getItem;
      const readSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
        this: Storage,
        key: string
      ) {
        if (key.startsWith(PREFS_KEY)) throw new DOMException("denied", "SecurityError");
        return originalGetItem.call(this, key);
      });
      try {
        await renderT04([A]);
        for (let attempt = 0; attempt < 10; attempt += 1) await advance(0);
        expect(screen.queryByTestId("pinned-section")).toBeNull();
      } finally {
        readSpy.mockRestore();
      }

      window.dispatchEvent(new Event(eventType));
      for (let attempt = 0; attempt < 20; attempt += 1) {
        await advance(0);
        if (screen.queryByTestId("pinned-section") !== null) break;
      }
      expect(
        within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
      ).toBeTruthy();

      // 恢复不只更新展示：后续取消置顶必须经真实权威写链提交到 IDB。
      fireEvent.click(screen.getByTestId("pin-claude-a"));
      for (let attempt = 0; attempt < 20; attempt += 1) {
        await advance(0);
        const authority = await loadBoardPreferencesFromAuthority(HOST);
        if (authority?.preferences.pinned["claude:a"] === undefined) break;
      }
      expect(
        (await loadBoardPreferencesFromAuthority(HOST))?.preferences.pinned
      ).not.toHaveProperty("claude:a");
    }
  );

  it("保存失败只保留失败动作：后续成功同步/刷新不吞该动作", async () => {
    const HOST = "board-test-host";
    await renderT04();
    const putSpy = vi.spyOn(IDBObjectStore.prototype, "put");
    putSpy.mockImplementationOnce(() => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    });
    fireEvent.click(screen.getByTestId("pin-claude-a"));
    await advance(0);
    expect(screen.getByTestId("board-prefs-save-failed")).toBeInTheDocument();
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
    // 无权威 token 时 focus 走兼容读，也必须重放失败动作而不是覆盖。
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) await advance(0);
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();

    // 后续动作成功写入权威（不含失败的 pin）；刷新应用权威后仍须重放失败动作。
    fireEvent.click(screen.getByTestId("board-sort-project"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      const stored = storedPreferences() as { view?: { sort?: string } } | null;
      if (stored?.view?.sort === "project") break;
    }
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
    const authority = await loadBoardPreferencesFromAuthority(HOST);
    expect(authority?.preferences.pinned).not.toHaveProperty("claude:a");
    expect(authority?.preferences.view.sort).toBe("project");
  });

  it("更晚的成功动作覆盖同目标的更早失败乐观态", async () => {
    await renderT04();
    const putSpy = vi.spyOn(IDBObjectStore.prototype, "put");
    putSpy.mockImplementationOnce(() => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    });
    fireEvent.click(screen.getByTestId("pin-claude-a"));
    await advance(0);
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
    // 同一目标（pin claude:a）后一次成功：失败乐观态被覆盖，权威视图生效。
    fireEvent.click(screen.getByTestId("pin-claude-a"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") === null) break;
    }
    expect(screen.queryByTestId("pinned-section")).toBeNull();
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
    }
    expect(screen.queryByTestId("pinned-section")).toBeNull();
  });

  it("正高度低 token 晚到读取不覆盖本页较新权威视图", async () => {
    const HOST = "board-test-host";
    await renderT04();
    await saveBoardPreferenceOperationWithReceipt(HOST, {
      kind: "pin",
      key: "claude:a",
      pinned: true,
      at: 3000,
    });
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();

    // 权威仍在完成高度 1，但 clock 更旧：token 高度相同、时钟更小必须拒绝。
    await resetBoardPreferencesIdbState(HOST, 1);
    window.dispatchEvent(new Event("focus"));
    for (let attempt = 0; attempt < 10; attempt += 1) {
      await advance(0);
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
  });

  it("四事件在途只触发一次权威重读", async () => {
    const HOST = "board-test-host";
    await renderT04();
    for (let i = 0; i < 5; i += 1) await advance(0);
    const originalGet = IDBObjectStore.prototype.get;
    let readonlyHostReads = 0;
    let readwriteHostReads = 0;
    const getSpy = vi.spyOn(IDBObjectStore.prototype, "get").mockImplementation(function (
      this: IDBObjectStore,
      key: IDBValidKey
    ) {
      if (this.name === "protocol" && key === HOST) {
        if (this.transaction.mode === "readonly") readonlyHostReads += 1;
        else readwriteHostReads += 1;
      }
      return originalGet.call(this, key);
    } as typeof IDBObjectStore.prototype.get);
    try {
      fireEvent.click(screen.getByTestId("pin-claude-a"));
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: `${boardPreferencesStorageKey(HOST)}:idb-cache`,
        })
      );
      window.dispatchEvent(new Event("focus"));
      window.dispatchEvent(new Event("pageshow"));
      document.dispatchEvent(new Event("visibilitychange"));
      for (let attempt = 0; attempt < 30; attempt += 1) {
        await advance(0);
        const stored = storedPreferences() as { pinned?: Record<string, number> } | null;
        if (stored?.pinned?.["claude:a"] !== undefined && readonlyHostReads >= 1) break;
      }
    } finally {
      getSpy.mockRestore();
    }
    // 保存事务自身一次 readwrite + 四事件归零后恰好一次 readonly 权威重读。
    expect(readwriteHostReads).toBeGreaterThanOrEqual(1);
    expect(readonlyHostReads).toBe(1);
  });

  it("升级后只打开不点击：旧 cp + accepted 尾部由只读预览直接显示", async () => {
    const HOST = "board-test-host";
    const slot = boardPreferencesStorageKey(HOST);
    const base = createDefaultBoardPreferences(HOST);
    saveBoardPreferences(HOST, base, localStorage);
    expect(publishBoardMilestone(HOST, base, localStorage, [], 0, null, []).kind).toBe("published");
    const id = nextBoardPreferenceOperationId(5000);
    localStorage.setItem(
      `${slot}:op/2/${encodeURIComponent(id)}`,
      JSON.stringify({
        id,
        round: 2,
        state: "accepted",
        clock: 5000,
        operation: { kind: "pin", key: "claude:a", pinned: true, at: 1234 },
      })
    );
    await renderT04();
    for (let attempt = 0; attempt < 30; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
    // 只读预览不得写 IDB、不得迁移标记、不得删旧键。
    expect(await readBoardPreferencesIdbHost(HOST)).toBeNull();
    expect(localStorage.getItem(`${slot}:op/2/${encodeURIComponent(id)}`)).not.toBeNull();
  });

  it("只有旧 late 记录的首开：可信只读预览 height=0 仍显示旧置顶", async () => {
    const HOST = "board-test-host";
    const slot = boardPreferencesStorageKey(HOST);
    const lateId = nextBoardPreferenceOperationId(6000);
    const lateKey = `${slot}:late/${encodeURIComponent(lateId)}`;
    localStorage.setItem(
      lateKey,
      JSON.stringify({
        id: lateId,
        state: "accepted",
        clock: 6000,
        operation: { kind: "pin", key: "claude:a", pinned: true, at: 4321 },
      })
    );
    await renderT04();
    for (let attempt = 0; attempt < 30; attempt += 1) {
      await advance(0);
      if (screen.queryByTestId("pinned-section") !== null) break;
    }
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-claude-a")
    ).toBeTruthy();
    expect(await readBoardPreferencesIdbHost(HOST)).toBeNull();
    expect(localStorage.getItem(lateKey)).not.toBeNull();
  });

  it("排序/密度/置顶/组序动作才写偏好：初次渲染不写，动作后立即落盘", async () => {
    await renderT04();
    expect(localStorage.getItem(PREFS_KEY)).toBeNull();
    expect(localStorage.getItem(CACHE_KEY)).toBeNull();

    fireEvent.click(screen.getByTestId("board-sort-project"));
    await advance(0);
    let stored = storedPreferences();
    expect(stored?.version).toBe(1);
    expect(stored?.hostFingerprint).toBe("board-test-host");
    expect(stored?.view).toEqual({ sort: "project", density: "full" });

    fireEvent.click(screen.getByTestId("board-density-compact"));
    await advance(0);
    stored = storedPreferences();
    expect(stored?.view).toEqual({ sort: "project", density: "compact" });

    fireEvent.click(screen.getByTestId("pin-claude-a"));
    await advance(0);
    stored = storedPreferences();
    expect(stored?.pinned).toEqual({ "claude:a": expect.any(Number) });

    // alpha 组下移一位（可见邻居 = other/alpha）：只改整组顺序，组内/会话数据不动
    fireEvent.click(screen.getByTestId("project-move-down-/work/alpha"));
    await advance(0);
    stored = storedPreferences();
    expect(stored?.projectOrder).toEqual(["/work/beta", "/other/alpha", "/work/alpha"]);
  });

  it("C06：当前主机偏好保存真实失败时显示常驻横幅", async () => {
    await renderT04();
    expect(screen.queryByTestId("board-prefs-save-failed")).not.toBeInTheDocument();
    // 权威提交在 IDB：注入一次 put 配额失败（事务 abort = 真实未保存）。
    const putSpy = vi.spyOn(IDBObjectStore.prototype, "put");
    putSpy.mockImplementationOnce(() => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    });
    try {
      fireEvent.click(screen.getByTestId("pin-codex-b"));
      await advance(0);
      expect(screen.getByTestId("board-prefs-save-failed")).toBeInTheDocument();
    } finally {
      putSpy.mockRestore();
    }
  });

  it("C06：hostA 的迟到保存失败不出现在 hostB 的横幅", async () => {
    const SESSION = chipSession({
      id: "s1",
      agentType: "claude",
      status: "waiting",
      lastActivityAt: "2026-11-20T10:00:00Z",
      projectName: "alpha",
      projectPath: "/work/alpha",
      title: "Waiting A",
    });
    const hostPayload = (hostId: string, name: string, platform: string) => ({
      host: { hostId, name, platform, version: "0.4.1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    });
    let hostCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") {
          hostCalls += 1;
          // 首次确认 A；换机复核与重新装载都返回 B。
          return new Response(
            JSON.stringify(
              hostCalls === 1
                ? hostPayload("host-a", "HOST-A", "macos")
                : hostPayload("host-b", "HOST-B", "linux")
            ),
            { status: 200 }
          );
        }
        return new Response(
          JSON.stringify({
            ...sessionsWith([SESSION]),
            hostId: hostCalls === 1 ? "host-a" : "host-b",
          }),
          { status: 200 }
        );
      })
    );
    installSse((connection) => ({
      ...sessionsWith([SESSION]),
      hostId: connection === 1 ? "host-a" : "host-b",
    }));
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);
    await advance(0);
    expect(screen.getByText("HOST-A")).toBeInTheDocument();

    // 挂起 A 的偏好保存，让失败结果在换机之后才回来。
    const gate = deferred<null>();
    const delayedLocks = {
      request<T>(
        _name: string,
        _options: { mode: "exclusive" },
        callback: () => T | Promise<T>
      ): Promise<T> {
        return gate.promise.then(callback);
      },
    };
    Object.defineProperty(navigator, "locks", { configurable: true, value: delayedLocks });
    const originalSetItem = Storage.prototype.setItem;
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string
    ) {
      // A 的日志与快照都写不进；B 不受影响。
      if (String(key).startsWith(boardPreferencesStorageKey("host-a"))) {
        throw new DOMException("quota exceeded", "QuotaExceededError");
      }
      originalSetItem.call(this, key, value);
    });
    try {
      fireEvent.click(screen.getByTestId("pin-claude-s1"));
      await advance(0);
      // A 的保存仍在挂起：还没有失败结果，也没有横幅。
      expect(screen.queryByTestId("board-prefs-save-failed")).not.toBeInTheDocument();

      // 带 B 身份的快照到达 → Board 复核 /host 并完成换机。
      emitFrame("snapshot", { ...sessionsWith([SESSION]), hostId: "host-b" });
      await advance(0);
      await advance(0);
      await advance(0);
      expect(screen.getByText("HOST-B")).toBeInTheDocument();

      // A 的失败现在才返回：提示必须归属 A 的配对代际，不能显示在 B。
      gate.resolve(null);
      await advance(0);
      expect(screen.queryByTestId("board-prefs-save-failed")).not.toBeInTheDocument();
    } finally {
      setItemSpy.mockRestore();
      delete (navigator as Partial<Navigator> & { locks?: unknown }).locks;
    }
  });

  it("键盘移动命令可达且生效：上移/下移、边界禁用、未归类无移序入口", async () => {
    await renderT04();
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(groupOrder()).toEqual(["/work/beta", "/work/alpha", "/other/alpha"]);

    const up = screen.getByTestId("project-move-up-/work/alpha");
    expect(up.getAttribute("aria-label")).toContain("上移项目");
    expect(up.getAttribute("aria-label")).toContain("alpha");
    fireEvent.click(up);
    expect(groupOrder()).toEqual(["/work/alpha", "/work/beta", "/other/alpha"]);
    await advance(0);
    expect((storedPreferences()?.projectOrder as string[] | undefined)?.slice(0, 2)).toEqual([
      "/work/alpha",
      "/work/beta",
    ]);

    const down = screen.getByTestId("project-move-down-/work/alpha");
    expect(down.getAttribute("aria-label")).toContain("下移项目");
    fireEvent.click(down);
    expect(groupOrder()).toEqual(["/work/beta", "/work/alpha", "/other/alpha"]);

    // 边界：首个项目组不能上移，最后一个项目组不能下移
    expect(screen.getByTestId("project-move-up-/work/beta")).toBeDisabled();
    expect(screen.getByTestId("project-move-down-/other/alpha")).toBeDisabled();
    // 未归类组恒最后且不提供拖拽/移序入口（本次夹具 E 路径无效）
    expect(screen.getByTestId("project-group-ungrouped")).toBeInTheDocument();
    expect(screen.queryByTestId("project-drag-ungrouped")).not.toBeInTheDocument();
    expect(screen.queryByTestId("project-move-up-ungrouped")).not.toBeInTheDocument();
  });

  it("长项目名截断且不挤走组操作：toggle 可收缩、操作控件 shrink-0", async () => {
    const longName = "very-long-project-directory-name-that-must-not-push-controls-off-screen";
    const longSession = chipSession({
      id: "long",
      agentType: "claude",
      status: "idle",
      lastActivityAt: "2026-11-22T00:00:00Z",
      projectName: longName,
      projectPath: `/work/${longName}`,
      title: "Long project session",
    });
    await renderT04([longSession]);
    fireEvent.click(screen.getByTestId("board-sort-project"));

    const toggle = screen.getByTestId(`project-group-toggle-/work/${longName}`);
    expect(toggle.className).toContain("min-w-0");
    const label = within(toggle).getByText(longName);
    expect(label.className).toContain("truncate");
    const dragHandle = screen.getByTestId(`project-drag-/work/${longName}`);
    expect(dragHandle.className).toContain("shrink-0");
    expect(dragHandle).toHaveAttribute("tabindex", "-1");
    expect(dragHandle).toHaveAttribute("aria-hidden", "true");
    // 键盘用户使用上移/下移按钮（拖拽把手不进 Tab 序）
    expect(screen.getByTestId(`project-move-up-/work/${longName}`)).toBeInTheDocument();
    expect(screen.getByTestId(`project-move-down-/work/${longName}`)).toBeInTheDocument();
  });

  it("指针拖拽整组：拖动把手到目标组，pointerup 恰好提交一次", async () => {
    await renderT04();
    fireEvent.click(screen.getByTestId("board-sort-project"));
    await advance(0);

    const target = screen.getByTestId("project-group-/other/alpha");
    const originalElementFromPoint = document.elementFromPoint;
    document.elementFromPoint = () => target;
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem");
    let prefWrites: unknown[][];
    try {
      const handle = screen.getByTestId("project-drag-/work/alpha");
      fireEvent.pointerDown(handle, {
        button: 0,
        pointerId: 7,
        clientX: 1,
        clientY: 1,
        pointerType: "mouse",
      });
      expect(screen.getByTestId("project-group-/work/alpha")).toHaveAttribute(
        "data-dragging",
        "true"
      );
      fireEvent.pointerMove(window, {
        clientX: 20,
        clientY: 20,
        pointerType: "mouse",
        buttons: 1,
      });
      expect(target).toHaveAttribute("data-drop-target", "true");
      fireEvent.pointerUp(window);
      await advance(0);
      prefWrites = setItemSpy.mock.calls.filter(([key]) => String(key) === CACHE_KEY);
    } finally {
      setItemSpy.mockRestore();
      if (originalElementFromPoint) document.elementFromPoint = originalElementFromPoint;
      else delete (document as Partial<Document>).elementFromPoint;
    }

    expect(groupOrder()).toEqual(["/work/beta", "/other/alpha", "/work/alpha"]);
    expect((storedPreferences()?.projectOrder as string[] | undefined) ?? []).toEqual([
      "/work/beta",
      "/other/alpha",
      "/work/alpha",
    ]);
    // 松手只提交一次（拖拽过程本身不写偏好）；追加日志是同一操作的恢复记录，主槽仅合并一次。
    expect(prefWrites).toHaveLength(1);
  });

  it("取消路径不写组序：pointercancel / lostpointercapture / blur / 鼠标丢按键", async () => {
    await renderT04();
    fireEvent.click(screen.getByTestId("board-sort-project"));
    await advance(0);
    const saved = localStorage.getItem(CACHE_KEY);

    const target = screen.getByTestId("project-group-/other/alpha");
    const originalElementFromPoint = document.elementFromPoint;
    document.elementFromPoint = () => target;
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem");
    let prefWrites: unknown[][];

    const startDrag = () => {
      fireEvent.pointerDown(screen.getByTestId("project-drag-/work/alpha"), {
        button: 0,
        pointerId: 1,
        clientX: 1,
        clientY: 1,
        pointerType: "mouse",
      });
      fireEvent.pointerMove(window, {
        clientX: 20,
        clientY: 20,
        pointerType: "mouse",
        buttons: 1,
      });
      expect(target).toHaveAttribute("data-drop-target", "true");
    };
    const expectCancelled = () => {
      expect(screen.getByTestId("project-group-/work/alpha")).not.toHaveAttribute("data-dragging");
      expect(target).not.toHaveAttribute("data-drop-target");
      expect(localStorage.getItem(CACHE_KEY)).toBe(saved);
    };

    try {
      startDrag();
      fireEvent.pointerCancel(screen.getByTestId("project-drag-/work/alpha"));
      expectCancelled();

      startDrag();
      fireEvent.lostPointerCapture(screen.getByTestId("project-drag-/work/alpha"));
      expectCancelled();

      startDrag();
      fireEvent(window, new Event("blur"));
      expectCancelled();

      // 鼠标按键已在窗口外松开（收不到 pointerup），下一次 pointermove 的 buttons=0 必须取消
      startDrag();
      fireEvent.pointerMove(window, {
        clientX: 24,
        clientY: 24,
        pointerType: "mouse",
        buttons: 0,
      });
      expectCancelled();

      prefWrites = setItemSpy.mock.calls.filter(([key]) =>
        String(key).startsWith("tuvis.mobile.board-prefs.v1")
      );
    } finally {
      setItemSpy.mockRestore();
      if (originalElementFromPoint) document.elementFromPoint = originalElementFromPoint;
      else delete (document as Partial<Document>).elementFromPoint;
    }

    expect(prefWrites).toHaveLength(0);
    expect(groupOrder()).toEqual(["/work/beta", "/work/alpha", "/other/alpha"]);
  });

  it("不同主机指纹的记录互不影响：当前主机读自己的空槽位并正常持久化", async () => {
    const foreign = JSON.stringify({
      version: 1,
      hostFingerprint: "OTHER-Mac|macos",
      view: { sort: "status", density: "compact" },
      pinned: { "codex:b": 42 },
      projectOrder: ["/work/beta"],
    });
    localStorage.setItem(OTHER_PREFS_KEY, foreign);
    await renderT04();

    // 不应用另一主机的记录
    expect(screen.getByTestId("board-sort-time")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-full")).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByTestId("pinned-section")).not.toBeInTheDocument();
    expect(screen.getByTestId("pin-codex-b")).toHaveAttribute("aria-pressed", "false");

    // 当前主机写自己的槽位；另一主机槽位一字不动
    fireEvent.click(screen.getByTestId("board-sort-project"));
    fireEvent.click(screen.getByTestId("pin-codex-b"));
    await advance(0);
    expect(localStorage.getItem(OTHER_PREFS_KEY)).toBe(foreign);
    const own = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      hostFingerprint: string;
      view: { sort: string };
      pinned: Record<string, number>;
    };
    expect(own.hostFingerprint).toBe("board-test-host");
    expect(own.view.sort).toBe("project");
    expect(own.pinned).toHaveProperty("codex:b");
  });

  it("同一主机指纹的已存记录在重载后应用（排序/密度/置顶/组序）", async () => {
    localStorage.setItem(
      PREFS_KEY,
      JSON.stringify({
        version: 1,
        hostFingerprint: "board-test-host",
        view: { sort: "status", density: "compact" },
        pinned: { "codex:b": 42 },
        projectOrder: ["/other/alpha"],
      })
    );
    await renderT04();

    expect(screen.getByTestId("board-sort-status")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    const pinned = screen.getByTestId("pinned-section");
    expect(within(pinned).getByTestId("session-codex-b")).toBeInTheDocument();

    // 项目组序也从同一记录恢复（B 已置顶，beta 组不在主体；other/alpha 排最前）
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(groupOrder()).toEqual(["/other/alpha", "/work/alpha"]);
  });

  it("/host 晚到不吞早动作：早改字段覆盖磁盘值，未改字段继续吃磁盘记录", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "status", density: "compact" },
      pinned: { "codex:b": 42 },
      projectOrder: ["/other/alpha"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    installSse(sessionsWith(VIEW_SESSIONS));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0); // SSE 快照到达；/host 仍挂起

    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();
    expect(screen.queryByTestId("pinned-section")).not.toBeInTheDocument();
    // host 未到：不落盘，磁盘记录保持原样
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);

    hostResponse.resolve(okHost(["claude", "codex", "opencode", "kimi"]));
    await advance(0);

    // 早动作（排序）保留；未改的密度/置顶/组序来自磁盘记录；随后补写合并结果
    expect(JSON.parse(localStorage.getItem(CACHE_KEY) as string).view.sort).toBe("project");
    expect(screen.getAllByTestId("session-codex-b")).toHaveLength(1);
    expect(screen.getByTestId("board-sort-project")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-codex-b")
    ).toBeInTheDocument();
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      view: { sort: string; density: string };
      pinned: Record<string, number>;
      projectOrder: string[];
    };
    expect(persisted.view).toEqual({ sort: "project", density: "compact" });
    expect(persisted.pinned).toEqual({ "codex:b": 42 });
    expect(persisted.projectOrder).toEqual(["/other/alpha"]);
  });

  it("C04：host 确认后操作不覆盖已存置顶，隐藏项目组保留原槽位", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: { "claude:p1": 1000, "codex:p2": 2000 },
      projectOrder: ["/proj/x", "/proj/p2", "/proj/z"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    // P1/P2 = 磁盘已置顶；P3 = 早动作置顶；X/Z = 早动作移组目标。
    // P1 无有效项目路径（未归类，不占组序槽位）；P2 是其项目组唯一会话：置顶后该组
    // 从主体抽走（隐藏组），磁盘组序仍须保留它。
    const p1 = chipSession({
      id: "p1",
      agentType: "claude",
      lastActivityAt: "2026-11-20T09:00:00Z",
      projectName: "p1",
      projectPath: "   ",
    });
    const p2 = chipSession({
      id: "p2",
      agentType: "codex",
      lastActivityAt: "2026-11-20T08:00:00Z",
      projectName: "p2",
      projectPath: "/proj/p2",
    });
    const p3 = chipSession({
      id: "p3",
      agentType: "claude",
      lastActivityAt: "2026-11-20T10:00:00Z",
      projectName: "p3",
      projectPath: "/proj/p3",
    });
    const x = chipSession({
      id: "x",
      agentType: "claude",
      lastActivityAt: "2026-11-20T12:00:00Z",
      projectName: "x",
      projectPath: "/proj/x",
    });
    const z = chipSession({
      id: "z",
      agentType: "claude",
      lastActivityAt: "2026-11-20T11:00:00Z",
      projectName: "z",
      projectPath: "/proj/z",
    });

    installSse(sessionsWith([p1, p2, p3, x, z]));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0); // SSE 快照到达；/host 仍挂起

    expect(screen.queryByTestId("session-claude-p3")).not.toBeInTheDocument();
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude", "codex"]));
    await advance(0);
    expect(screen.getAllByTestId("session-claude-p3")).toHaveLength(1);
    fireEvent.click(screen.getByTestId("board-sort-project"));
    fireEvent.click(screen.getByTestId("pin-claude-p3"));
    fireEvent.click(screen.getByTestId("project-move-up-/proj/z"));
    await advance(0);

    // 置顶重放：磁盘 P1/P2 仍在，早动作 P3 追加
    const pinned = screen.getByTestId("pinned-section");
    expect(within(pinned).getByTestId("session-claude-p1")).toBeInTheDocument();
    expect(within(pinned).getByTestId("session-codex-p2")).toBeInTheDocument();
    expect(within(pinned).getByTestId("session-claude-p3")).toBeInTheDocument();

    // 组序重放在磁盘 [X,P2,Z] 上：Z 前移到 X 之前，P2（当前被置顶隐藏）保留原槽位
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      pinned: Record<string, number>;
      projectOrder: string[];
    };
    expect(Object.keys(persisted.pinned).sort()).toEqual(["claude:p1", "claude:p3", "codex:p2"]);
    expect(persisted.projectOrder).toEqual(["/proj/z", "/proj/x", "/proj/p2"]);

    // 隐藏项目组不渲染（P2 已置顶），但取消置顶后按保留的槽位回到 Z/X 之后
    expect(groupOrder()).toEqual(["/proj/z", "/proj/x"]);
    fireEvent.click(screen.getByTestId("pin-codex-p2"));
    expect(groupOrder()).toEqual(["/proj/z", "/proj/x", "/proj/p2"]);
  });

  it("F08：早动作只改排序/密度时，置顶与组序仍来自磁盘记录", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: { "codex:b": 42 },
      projectOrder: ["/other/alpha"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    installSse(sessionsWith(VIEW_SESSIONS));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    fireEvent.click(screen.getByTestId("board-sort-project"));
    fireEvent.click(screen.getByTestId("board-density-compact"));
    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);

    hostResponse.resolve(okHost(["claude", "codex", "opencode", "kimi"]));
    await advance(0);

    // 早改的单值字段生效并写入已确认主机的偏好槽位。
    expect(JSON.parse(localStorage.getItem(CACHE_KEY) as string).view).toEqual({
      sort: "project",
      density: "compact",
    });
    expect(screen.getAllByTestId("session-codex-b")).toHaveLength(1);
    expect(screen.getByTestId("board-sort-project")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    // 未改字段（置顶/组序）来自磁盘记录
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-codex-b")
    ).toBeInTheDocument();
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      view: { sort: string; density: string };
      pinned: Record<string, number>;
      projectOrder: string[];
    };
    expect(persisted.view).toEqual({ sort: "project", density: "compact" });
    expect(persisted.pinned).toEqual({ "codex:b": 42 });
    expect(persisted.projectOrder).toEqual(["/other/alpha"]);
  });

  it("F08：无早动作时 /host 装载照常应用磁盘记录，不额外写盘", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "status", density: "compact" },
      pinned: { "codex:b": 42 },
      projectOrder: ["/other/alpha"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    const setItemSpy = vi.spyOn(Storage.prototype, "setItem");
    let prefWrites: unknown[][];
    try {
      await renderT04();
      prefWrites = setItemSpy.mock.calls.filter(([key]) =>
        String(key).startsWith("tuvis.mobile.board-prefs.v1")
      );
    } finally {
      setItemSpy.mockRestore();
    }

    expect(prefWrites).toHaveLength(0);
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    expect(screen.getByTestId("board-sort-status")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("board-density-compact")).toHaveAttribute("aria-pressed", "true");
    expect(
      within(screen.getByTestId("pinned-section")).getByTestId("session-codex-b")
    ).toBeInTheDocument();
  });

  it("C04：确认主机后可取消已存置顶，暂存会话不重复", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: { "claude:a": 1000 },
      projectOrder: [],
    });
    localStorage.setItem(PREFS_KEY, stored);

    installSse(sessionsWith(VIEW_SESSIONS));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(screen.queryByTestId("pin-claude-a")).not.toBeInTheDocument();
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude", "codex", "opencode", "kimi"]));
    await advance(0);
    const pinA = () => screen.getByTestId("pin-claude-a");
    expect(screen.getAllByTestId("session-claude-a")).toHaveLength(1);
    expect(pinA()).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(pinA());
    await advance(0);

    // 重放目标态 true→false：最终取消（旧「按磁盘取反」会先删后加 → 复活磁盘置顶）
    expect(screen.queryByTestId("pinned-section")).not.toBeInTheDocument();
    expect(pinA()).toHaveAttribute("aria-pressed", "false");
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      pinned: Record<string, number>;
    };
    expect(persisted.pinned).toEqual({});
  });

  it("C04：确认主机后保留已存置顶并按时间加入新置顶", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: { "claude:a": 1000 },
      projectOrder: [],
    });
    localStorage.setItem(PREFS_KEY, stored);

    installSse(sessionsWith(VIEW_SESSIONS));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(screen.queryByTestId("pin-claude-a")).not.toBeInTheDocument();
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude", "codex", "opencode", "kimi"]));
    await advance(0);
    expect(screen.getAllByTestId("session-claude-a")).toHaveLength(1);
    expect(screen.getByTestId("pin-claude-a")).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByTestId("pin-codex-b"));
    await advance(0);

    const pinned = screen.getByTestId("pinned-section");
    const pinnedKeys = Array.from(pinned.querySelectorAll("[data-session-key]")).map((el) =>
      el.getAttribute("data-session-key")
    );
    expect(pinnedKeys).toEqual(["codex:b", "claude:a"]);
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      pinned: Record<string, number>;
    };
    expect(Object.keys(persisted.pinned).sort()).toEqual(["claude:a", "codex:b"]);
    expect(persisted.pinned["codex:b"]).toBeGreaterThan(persisted.pinned["claude:a"]);
  });

  it("C04：确认后应用已存组序 [Z,X] 且暂存会话不重复", async () => {
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: {},
      projectOrder: ["/proj/z", "/proj/x"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    const x = chipSession({
      id: "x",
      agentType: "claude",
      lastActivityAt: "2026-11-20T12:00:00Z",
      projectName: "x",
      projectPath: "/proj/x",
    });
    const z = chipSession({
      id: "z",
      agentType: "claude",
      lastActivityAt: "2026-11-20T11:00:00Z",
      projectName: "z",
      projectPath: "/proj/z",
    });

    installSse(sessionsWith([x, z]));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(groupOrder()).toEqual([]);
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude"]));
    await advance(0);
    expect(screen.getAllByTestId("session-claude-z")).toHaveLength(1);
    fireEvent.click(screen.getByTestId("board-sort-project"));
    await advance(0);

    // 磁盘组序已是 [Z,X]：方位已满足 → 保持原序，不得按合并后下标反向成 [X,Z]
    expect(groupOrder()).toEqual(["/proj/z", "/proj/x"]);
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      projectOrder: string[];
    };
    expect(persisted.projectOrder).toEqual(["/proj/z", "/proj/x"]);
  });

  it("C04：确认后空组序按可见顺序补全并移动 C", async () => {
    // 首次使用、磁盘无组序：早动作必须把整个可见组顺序纳入重放，不能只剩 moved/target
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: {},
      projectOrder: [],
    });
    localStorage.setItem(PREFS_KEY, stored);

    const a = chipSession({
      id: "a",
      agentType: "claude",
      lastActivityAt: "2026-11-20T12:00:00Z",
      projectName: "a",
      projectPath: "/proj/a",
    });
    const b = chipSession({
      id: "b",
      agentType: "claude",
      lastActivityAt: "2026-11-20T11:00:00Z",
      projectName: "b",
      projectPath: "/proj/b",
    });
    const c = chipSession({
      id: "c",
      agentType: "claude",
      lastActivityAt: "2026-11-20T10:00:00Z",
      projectName: "c",
      projectPath: "/proj/c",
    });

    installSse(sessionsWith([a, b, c]));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(groupOrder()).toEqual([]);
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude"]));
    await advance(0);
    expect(screen.getAllByTestId("session-claude-c")).toHaveLength(1);
    fireEvent.click(screen.getByTestId("board-sort-project"));
    expect(groupOrder()).toEqual(["/proj/a", "/proj/b", "/proj/c"]);
    fireEvent.click(screen.getByTestId("project-move-up-/proj/c"));
    await advance(0);

    // 重放：磁盘为空 → 先按可见顺序补全 [A,B,C]，再上移 C → [A,C,B]（A 不得丢失）
    expect(groupOrder()).toEqual(["/proj/a", "/proj/c", "/proj/b"]);
    const persisted = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      projectOrder: string[];
    };
    expect(persisted.projectOrder).toEqual(["/proj/a", "/proj/c", "/proj/b"]);
  });

  it("C04：确认后移动组保留暂时不可见的路径槽位", async () => {
    // 磁盘组序 [X,H,Y,Z]；H 组当前无会话（不在可见快照），Y 组稍后被工具筛选隐藏。
    const stored = JSON.stringify({
      version: 1,
      hostFingerprint: "board-test-host",
      view: { sort: "time", density: "full" },
      pinned: {},
      projectOrder: ["/proj/x", "/proj/h", "/proj/y", "/proj/z"],
    });
    localStorage.setItem(PREFS_KEY, stored);

    const x = chipSession({
      id: "x",
      agentType: "claude",
      lastActivityAt: "2026-11-20T12:00:00Z",
      projectName: "x",
      projectPath: "/proj/x",
    });
    const y = chipSession({
      id: "y",
      agentType: "codex",
      lastActivityAt: "2026-11-20T10:00:00Z",
      projectName: "y",
      projectPath: "/proj/y",
    });
    const z = chipSession({
      id: "z",
      agentType: "claude",
      lastActivityAt: "2026-11-20T11:00:00Z",
      projectName: "z",
      projectPath: "/proj/z",
    });
    // 只在后续快照出现：证明 /proj/h 在早动作时确实不在可见组集合里
    const h = chipSession({
      id: "h",
      agentType: "codex",
      lastActivityAt: "2026-11-20T09:00:00Z",
      projectName: "h",
      projectPath: "/proj/h",
    });

    installSse(sessionsWith([x, y, z]));
    const hostResponse = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? hostResponse.promise
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(groupOrder()).toEqual([]);
    expect(screen.queryByTestId("session-claude-z")).not.toBeInTheDocument();
    expect(localStorage.getItem(PREFS_KEY)).toBe(stored);
    hostResponse.resolve(okHost(["claude", "codex"]));
    await advance(0);
    expect(screen.getAllByTestId("session-claude-z")).toHaveLength(1);
    fireEvent.click(screen.getByTestId("board-sort-project"));
    fireEvent.click(screen.getByTestId("project-move-up-/proj/z"));
    fireEvent.click(screen.getByTestId("project-move-up-/proj/z"));
    await advance(0);
    const afterLoad = JSON.parse(localStorage.getItem(CACHE_KEY) as string) as {
      projectOrder: string[];
    };
    expect(afterLoad.projectOrder).toEqual(["/proj/z", "/proj/x", "/proj/h", "/proj/y"]);

    // 工具筛选隐藏 Y 组：仅剩 Z/X；落盘组序仍保留 H/Y 的原槽位
    const chips = screen.getByTestId("tool-chips");
    fireEvent.click(within(chips).getByText("Claude").closest("button") as HTMLElement);
    expect(groupOrder()).toEqual(["/proj/z", "/proj/x"]);
    expect(
      (JSON.parse(localStorage.getItem(CACHE_KEY) as string) as { projectOrder: string[] })
        .projectOrder
    ).toEqual(["/proj/z", "/proj/x", "/proj/h", "/proj/y"]);

    // 隐藏 Y 期间移动可见组：H/Y 仍保留原槽位（不因不在可见集被抹掉）
    fireEvent.click(screen.getByTestId("project-move-down-/proj/z"));
    expect(groupOrder()).toEqual(["/proj/x", "/proj/z"]);
    await advance(0);
    expect(
      (JSON.parse(localStorage.getItem(CACHE_KEY) as string) as { projectOrder: string[] })
        .projectOrder
    ).toEqual(["/proj/x", "/proj/z", "/proj/h", "/proj/y"]);

    // 解除筛选：Y 按保留槽位恢复；H 仍无会话不可见
    fireEvent.click(within(chips).getByText("全部").closest("button") as HTMLElement);
    expect(groupOrder()).toEqual(["/proj/x", "/proj/z", "/proj/y"]);

    // H 后续有了会话（快照新增）：按落盘保留的槽位出现在 Z 之后、Y 之前
    emitFrame("snapshot", sessionsWith([x, y, z, h]));
    await advance(0);
    expect(groupOrder()).toEqual(["/proj/x", "/proj/z", "/proj/h", "/proj/y"]);
  });

  it("host 载荷缺 host 字段：不消费快照，不装载或写入偏好", async () => {
    installSse(sessionsWith(VIEW_SESSIONS));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? new Response(JSON.stringify({ enabledTools: ["claude"], installedTools: ["claude"] }), {
              status: 200,
            })
          : new Response(JSON.stringify(okSessions(0)), { status: 200 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(screen.queryByTestId("session-codex-b")).not.toBeInTheDocument();
    expect(screen.queryByText("4 个会话")).not.toBeInTheDocument();
    expect(screen.getByTestId("board-sort-time")).toHaveAttribute("aria-pressed", "true");
    expect(localStorage.getItem(PREFS_KEY)).toBeNull();
    expect(localStorage.getItem(CACHE_KEY)).toBeNull();
  });

  it("SSE 快照 / 3s 轮询 / 30s 对账 / 筛选 / 归档确认都不写偏好", async () => {
    await renderT04([A, B]);
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem");
    let prefWrites: unknown[][];
    try {
      emitFrame("snapshot", sessionsWith([A, B]));
      await advance(0);

      const chips = screen.getByTestId("tool-chips");
      fireEvent.click(within(chips).getByText("Claude").closest("button") as HTMLElement);
      fireEvent.click(within(chips).getByText("全部").closest("button") as HTMLElement);

      vi.spyOn(window, "confirm").mockReturnValue(true);
      fireEvent.click(screen.getByTestId("card-close-a"));
      await advance(0);

      // 归档后 SSE 重连；连续失败进入降级 → 3s 轮询接管一拍
      await failSse(2);
      await advance(POLL_MS);
      await advance(RECONCILE_MS);
      prefWrites = setItemSpy.mock.calls.filter(([key]) =>
        String(key).startsWith("tuvis.mobile.board-prefs.v1")
      );
    } finally {
      setItemSpy.mockRestore();
      vi.restoreAllMocks();
    }
    expect(prefWrites).toHaveLength(0);
  });
});

// T06 修复：窄甲栏（ab/abc 或手机单栏）的紧凑页头——按看板自身栏宽触发，
// 不按视口宽度；桌面窄栏保留入口短名称，窄视口图标化，声音/主题/语言仍可达。
describe("Board 窄栏紧凑页头", () => {
  it("新建/历史/布局在宽窄栏均为同尺寸纯图标并保留可访问名称", async () => {
    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      writable: true,
      value: 330,
    });
    installSse(okSessions(1));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude"]) : new Response("", { status: 403 })
      )
    );
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} />);
    await advance(0);

    expect(screen.getByTestId("board-root").getAttribute("data-compact-header")).toBe("true");
    const create = screen.getByTestId("create-open");
    expect(create.getAttribute("aria-label")).toBe("新建会话");
    expect(create.getAttribute("title")).toBe("新建会话");
    // UI-3：按甲栏实际宽度收为图标（窄栏不渲染文字 span），可访问名仍在。
    expect(create.querySelector("span")).toBeNull();
    const history = screen.getByTestId("history-open");
    expect(history.getAttribute("aria-label")).toBe("历史会话");
    expect(history.getAttribute("title")).toBe("历史会话");
    expect(history.querySelector("span")).toBeNull();
    // 计数隐藏；C11：音量/皮肤/文字三钮收进齿轮菜单（不再渲染），新建/历史/语言/齿轮仍在
    expect(screen.queryByText("1 个会话")).toBeNull();
    expect(screen.queryByTestId("sound-toggle")).toBeNull();
    expect(screen.queryByTestId("theme-toggle")).toBeNull();
    expect(screen.queryByTestId("font-scale-quick")).toBeNull();
    expect(screen.getByTestId("board-settings-menu")).toBeTruthy();
    expect(screen.getByTestId("create-open")).toBeTruthy();
    expect(screen.getByTestId("history-open")).toBeTruthy();
    expect(screen.getByTestId("language-toggle")).toBeTruthy();

    // 变宽（视口 1024）：三主按钮仍是纯图标；计数与低频声音/主题入口恢复
    await act(async () => {
      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        writable: true,
        value: 1024,
      });
      window.dispatchEvent(new Event("resize"));
    });
    expect(screen.getByTestId("board-root").getAttribute("data-compact-header")).toBe("false");
    expect(screen.getByTestId("create-open").textContent).not.toContain("新建");
    expect(screen.getByTestId("history-open").textContent).not.toContain("历史");
    expect(screen.getByText("1 个会话")).toBeTruthy();
    // 宽容器：音量/皮肤回到顶栏；字号入口只归远程设置（不在顶栏）。
    expect(screen.getByTestId("sound-toggle")).toBeTruthy();
    expect(screen.getByTestId("theme-toggle")).toBeTruthy();
    expect(screen.queryByTestId("font-scale-quick")).toBeNull();
  });
});

// ==== C11：看板单一顶栏在 320/360/390 窄容器下的收纳与可达性 ====
describe("C11 Board 窄屏单一顶栏", () => {
  class ControlledResizeObserver {
    static instances: ControlledResizeObserver[] = [];
    private readonly callback: ResizeObserverCallback;
    readonly targets: Element[] = [];
    constructor(callback: ResizeObserverCallback) {
      this.callback = callback;
      ControlledResizeObserver.instances.push(this);
    }
    observe(target: Element) {
      this.targets.push(target);
    }
    unobserve() {}
    disconnect() {}
    trigger(width: number) {
      this.callback(
        [{ contentRect: { width } } as ResizeObserverEntry],
        this as unknown as ResizeObserver
      );
    }
  }
  /** 只给观察 board-root 的 observer 送宽度：模拟「视口很宽、甲栏很窄」 */
  function setBoardWidth(width: number) {
    const root = screen.getByTestId("board-root");
    const observer = ControlledResizeObserver.instances.find((o) => o.targets.includes(root));
    expect(observer).toBeDefined();
    act(() => observer?.trigger(width));
  }

  async function renderBoard(extra: Partial<Parameters<typeof Board>[0]> = {}) {
    ControlledResizeObserver.instances = [];
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      writable: true,
      value: 1024,
    });
    installSse(okSessions(1));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host" ? okHost(["claude"]) : new Response("", { status: 403 })
      )
    );
    const view = render(
      <Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenHistory={vi.fn()} {...extra} />
    );
    await advance(0);
    return view;
  }

  for (const width of [320, 360, 390]) {
    it(`${width}px：顶栏只有一组按钮、无标题行；音量/皮肤/文字不在场，齿轮在场`, async () => {
      const { container } = await renderBoard();
      setBoardWidth(width);
      const root = screen.getByTestId("board-root");
      expect(root.getAttribute("data-compact-header")).toBe("true");
      // 单一顶栏：board-root 内只有一个 header，且没有标题行（中文文案与 i18n 键都不出现）
      expect(root.querySelectorAll("header")).toHaveLength(1);
      expect(container.textContent).not.toContain("会话看板");
      expect(container.textContent).not.toContain("mobile.board.title");
      // 顶栏按钮恰好是：新建 / 历史 / 语言 / 齿轮
      const buttons = Array.from(root.querySelectorAll("header button")).map((b) =>
        b.getAttribute("data-testid")
      );
      expect(buttons).toEqual([
        "create-open",
        "history-open",
        "language-toggle",
        "board-settings-menu",
      ]);
      expect(screen.queryByTestId("sound-toggle")).toBeNull();
      expect(screen.queryByTestId("theme-toggle")).toBeNull();
      expect(screen.queryByTestId("font-scale-quick")).toBeNull();
      // 语言钮窄屏只留图标（ZH/EN 文字隐藏），仍有可访问名
      expect(screen.getByTestId("language-toggle").getAttribute("aria-label")).toBeTruthy();
    });
  }

  it("宽容器（≥480）：同一顶栏内含 sound/theme/分栏/齿轮，仍只有一个 header 且无字号快捷", async () => {
    await renderBoard({ onOpenLayout: vi.fn(), onOpenSettings: vi.fn() });
    setBoardWidth(600);
    const root = screen.getByTestId("board-root");
    expect(root.getAttribute("data-compact-header")).toBe("false");
    expect(root.querySelectorAll("header")).toHaveLength(1);
    for (const id of ["sound-toggle", "theme-toggle", "board-layout-open", "board-settings-menu"]) {
      expect(within(root.querySelector("header") as HTMLElement).getByTestId(id)).toBeTruthy();
    }
    expect(screen.queryByTestId("font-scale-quick")).toBeNull();
  });

  it("UI-3：分栏与齿轮各自独立直达——布局一键开菜单，齿轮一击进设置", async () => {
    const onOpenLayout = vi.fn();
    const onOpenSettings = vi.fn();
    await renderBoard({ onOpenLayout, onOpenSettings });
    setBoardWidth(320);

    // 分栏独立入口：不再经过齿轮二级菜单。
    fireEvent.click(screen.getByTestId("board-layout-open"));
    expect(onOpenLayout).toHaveBeenCalledTimes(1);
    expect(onOpenSettings).not.toHaveBeenCalled();

    // 齿轮一击直达设置（无二级菜单、无 aria-expanded 展开态）。
    expect(screen.queryByTestId("board-settings-menu-panel")).toBeNull();
    const gear = screen.getByTestId("board-settings-menu");
    expect(gear.getAttribute("aria-expanded")).toBeNull();
    fireEvent.click(gear);
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
    expect(onOpenSettings.mock.calls[0][0]).toBe(gear);
  });

  it("未传 onOpenLayout 时不渲染分栏独立入口；齿轮仍可用", async () => {
    await renderBoard({ onOpenSettings: vi.fn() });
    expect(screen.queryByTestId("board-layout-open")).toBeNull();
    fireEvent.click(screen.getByTestId("board-settings-menu"));
    expect(screen.getByTestId("board-settings-menu")).toBeTruthy();
  });

  it("工具筛选行与排序/密度行按钮同为 32px 最小高度（两排同高）", async () => {
    // 工具筛选 chips 用 Tailwind min-h-8；排序/密度走 .ui-tab。
    // jsdom 不加载样式表，所以对 .ui-tab 直接读源 CSS，避免「类名在场但无高度」的假绿。
    //
    // UI-2：`.ui-tab` 的 min-height 由 `32px` 改为 `2rem` —— 界面大小档
    // （`html { font-size: calc(1rem * var(--cb-ui-scale)) }`）放大时控件应同比
    // 增大，硬编码 px 会与 125% 档脱节。`2rem` 在标准档（16px 根字号）恰为
    // 32px，与 chips 的 min-h-8 同高；放大档下两排同步变大，仍满足「两排同高」。
    const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");
    const tabRule = /\.ui-tab\s*\{[^}]*\}/.exec(css)?.[0] ?? "";
    expect(tabRule).toMatch(/min-height:\s*(32px|2rem)/);

    await renderBoard();
    setBoardWidth(320);
    const chips = within(screen.getByTestId("tool-chips")).getAllByRole("button");
    expect(chips.length).toBeGreaterThan(0);
    for (const chip of chips) expect(chip).toHaveClass("min-h-8");

    const controls = screen.getByTestId("board-view-controls");
    const tabs = within(controls).getAllByRole("button");
    expect(tabs.length).toBe(5); // 3 种排序 + 2 种密度
    for (const tab of tabs) expect(tab).toHaveClass("ui-tab");
  });
});

describe("Board 顶栏粗指针命中区规范（A2）", () => {
  /** 取包含指定选择器的 `@media (pointer: coarse)` 块（花括号配对，避免被内层规则截断）。 */
  function coarsePointerBlockContaining(css: string, selector: string): string {
    let from = 0;
    while (from < css.length) {
      const start = css.indexOf("@media (pointer: coarse)", from);
      if (start < 0) return "";
      const open = css.indexOf("{", start);
      let depth = 0;
      let end = css.length;
      for (let i = open; i < css.length; i += 1) {
        if (css[i] === "{") depth += 1;
        else if (css[i] === "}") {
          depth -= 1;
          if (depth === 0) {
            end = i + 1;
            break;
          }
        }
      }
      const block = css.slice(start, end);
      if (block.includes(selector)) return block;
      from = end;
    }
    return "";
  }

  it("命中槽位用绝对 44px，不随根字号缩放回 rem", () => {
    // A2 复审锁定：90/100/125% 界面倍率下命中区都必须是独立 44px 槽位。
    // rem 会随根字号缩小（90% 时 2.75rem 仅 39.6px），与固定 44px 的 ::after
    // 产生横向重叠、截走邻钮触点；因此这里禁止命中槽宽度再写 rem。
    const css = readFileSync(resolve(__dirname, "../../src/mobile/mobile.css"), "utf8");
    const block = coarsePointerBlockContaining(css, ".board-header-btn");
    expect(block).not.toBe("");
    expect(block).toMatch(/\.board-header-btn\s*\{[^}]*min-width:\s*44px/);
    expect(block).toMatch(
      /\.board-header-btn::after\s*\{[^}]*width:\s*max\(\s*44px\s*,\s*100%\s*\)/
    );
    expect(block).toMatch(/\.board-header-btn::after\s*\{[^}]*height:\s*44px/);
    expect(block).not.toContain("2.75rem");
  });
});

describe("Board accent-only 外观更新", () => {
  it("只更新 UiConfig.accent 就刷新既有卡片，不重挂 Board", async () => {
    resetUiConfigForTests();
    installSse(
      sessionsWith([
        chipSession({
          id: "accent-session",
          agentType: "claude",
          lastActivityAt: "2026-11-20T10:00:00Z",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url === "/m/api/v1/host") return okHost(["claude"]);
        return new Response(JSON.stringify(okSessions(1)), { status: 200 });
      })
    );
    const view = render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} />);
    await advance(0);
    const card = screen.getByTestId("session-claude-accent-session");
    expect(card.className).toContain("pl-4");
    const board = screen.getByTestId("board-root");
    act(() => {
      applyUiConfig({
        daySkin: "lpaper",
        nightSkin: "npaper",
        font: "std",
        radius: 12,
        accent: "top",
      });
    });
    expect(screen.getByTestId("board-root")).toBe(board);
    expect(view.getByTestId("session-claude-accent-session").className).not.toContain("pl-4");
    expect(card.querySelector(".absolute.inset-x-0.top-0")).not.toBeNull();
  });
});

describe("Board 当前会话选中态", () => {
  it("完整卡片与紧凑行使用统一浅强调底，未选中卡保留 host 品牌淡底", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "selected",
          agentType: "claude",
          lastActivityAt: "2026-11-20T10:00:00Z",
        }),
        chipSession({
          id: "other",
          agentType: "codex",
          lastActivityAt: "2026-11-20T09:00:00Z",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/host"
          ? okHost(["claude", "codex"])
          : new Response(JSON.stringify(okSessions(2)), { status: 200 })
      )
    );
    render(
      <Board
        onPaired={vi.fn()}
        onUnpaired={vi.fn()}
        onOpenHistory={vi.fn()}
        selectedSessionKey="claude:selected"
      />
    );
    await advance(0);
    act(() => {
      applyUiConfig({
        daySkin: "lpaper",
        nightSkin: "npaper",
        font: "std",
        radius: 12,
        accent: "tint",
      });
    });

    const selected = screen.getByTestId("session-claude-selected");
    const other = screen.getByTestId("session-codex-other");
    expect(selected).toHaveAttribute("data-selected", "true");
    expect(other).toHaveAttribute("data-selected", "false");
    expect(selected.style.background).toBe("var(--selected)");
    expect(selected.style.borderColor).toBe("var(--accent-edge)");
    expect(other.style.background).toContain("color-mix");
    expect(other.style.background).not.toBe("var(--selected)");
    expect(screen.getByTestId("session-open-claude-selected")).toHaveAttribute(
      "aria-current",
      "page"
    );
    expect(screen.getByTestId("session-open-codex-other")).not.toHaveAttribute("aria-current");

    fireEvent.click(screen.getByTestId("board-density-compact"));
    expect(selected.style.background).toBe("var(--selected)");
    expect(selected.style.boxShadow).toContain("var(--accent-edge)");
    expect(other.style.background).not.toBe("var(--selected)");
    expect(screen.getByTestId("session-open-claude-selected")).toHaveAttribute(
      "aria-current",
      "page"
    );
  });
});

describe("Board 窗口元数据显示", () => {
  it("逐窗内容：双窗完整卡、紧凑卡及可达名独立，单独摘要状态变化原位更新", async () => {
    const row = chipSession({
      agentType: "opencode",
      id: "same",
      windowIdentity: "first",
      pid: 401,
      lastActivityAt: new Date().toISOString(),
      title: null,
      lastMessage: null,
      runtimeStateKnown: true,
    });
    const sibling = { ...row, windowIdentity: "second", pid: 402, title: " ", lastMessage: "原文" };
    const legacy = { ...row, id: "old", windowIdentity: undefined };
    installSse(sessionsWith([row, sibling, legacy]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["opencode"]))
    );
    const open = vi.fn();
    render(<Board onPaired={vi.fn()} onUnpaired={vi.fn()} onOpenSession={open} />);
    await advance(0);
    const card = screen.getByText("窗口 401").closest("li")!;
    const other = screen.getByText("窗口 402").closest("li")!;
    expect(card).toHaveTextContent("摘要未知");
    expect(other).toHaveTextContent("原文");
    expect(other).not.toHaveTextContent("摘要未知");
    expect(screen.getByTestId("session-opencode-old")).toHaveTextContent(
      i18n.t("mobile.board.untitled")
    );
    expect(screen.getByTestId("session-opencode-old")).not.toHaveTextContent("摘要未知");
    const checkNames = () => {
      for (const pid of [401, 402]) {
        const button = screen.getByText("窗口 " + pid).closest("button")!;
        expect(button).toHaveAccessibleName(expect.stringContaining("标题未知"));
        expect(button).toHaveAccessibleName(expect.stringContaining("窗口 " + pid));
        expect(within(button).getByText("标题未知")).toBeVisible();
        const pin = within(button.closest("li")!).getByTestId("pin-opencode-same");
        expect(pin).toHaveAccessibleName(expect.stringContaining("标题未知 · 窗口 " + pid));
      }
    };
    checkNames();
    fireEvent.click(screen.getByText("窗口 401"));
    expect(open).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: null, lastMessage: null, windowIdentity: "first" })
    );
    const update = (over: Partial<Session>) => {
      emitFrame("snapshot", sessionsWith([{ ...row, ...over }, sibling, legacy]));
      expect(screen.getByText("窗口 401").closest("li")).toBe(card);
    };
    update({ summaryState: "empty" });
    expect(card).toHaveTextContent("（无消息）");
    update({ summaryState: "noText" });
    expect(card).toHaveTextContent("无可预览的文字");
    update({ windowDisconnected: true, title: "已知标题", lastMessage: "保留文字" });
    expect(card).toHaveTextContent("已知标题");
    expect(card).toHaveTextContent("保留文字");
    expect(card).toHaveTextContent(i18n.t("sessions.disconnected"));
    update({ summaryState: "unknown" });
    expect(card).not.toHaveTextContent(i18n.t("sessions.disconnected"));
    expect(card).toHaveTextContent("摘要未知");
    fireEvent.click(screen.getByTestId("board-density-compact"));
    checkNames();
    expect(screen.queryByText("摘要未知")).toBeNull();
    expect(screen.queryByText("原文")).toBeNull();
  });

  it("已核验窗口显示标题、相对时间和真实状态", async () => {
    vi.setSystemTime(new Date("2026-12-05T12:00:00Z"));
    installSse(
      sessionsWith([
        chipSession({
          id: "window-known",
          agentType: "opencode",
          windowIdentity: "window-123",
          pid: 123,
          title: "真实标题",
          lastActivityAt: "2026-12-05T11:59:00Z",
          status: "processing",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["opencode"]))
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    const card = screen.getByText("真实标题").closest("li")!;
    expect(within(card).getByText(/1\s*分钟/)).toBeInTheDocument();
    expect(within(card).getByText("运行中")).toBeInTheDocument();
    expect(within(card).queryByText("窗口 123")).not.toBeInTheDocument();
    expect(within(card).queryByText("回合状态未知")).not.toBeInTheDocument();
  });

  it("有标题但没有活动时间时仍显示未知状态和窗口标签", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "window-title-unknown",
          agentType: "opencode",
          windowIdentity: "window-123",
          pid: 123,
          title: "已知标题",
          lastActivityAt: "",
          status: "processing",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["opencode"]))
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    const card = screen.getByText("已知标题").closest("li")!;
    expect(within(card).getByText("回合状态未知")).toBeInTheDocument();
    expect(within(card).getByText("窗口 123")).toBeInTheDocument();
  });

  it("缺少标题和活动时间的窗口保留未知占位", async () => {
    installSse(
      sessionsWith([
        chipSession({
          id: "window-unknown",
          agentType: "opencode",
          windowIdentity: "window-123",
          pid: 123,
          title: null,
          lastActivityAt: "",
          status: "processing",
        }),
      ])
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["opencode"]))
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    expect(screen.getByText("窗口 123")).toBeInTheDocument();
    expect(screen.getByText("回合状态未知")).toBeInTheDocument();
  });
});

// Task 7：实际 Board 回调（不是纯函数）必须按**精确代际**归属。
// 旧实现只要看板里存在同 SID 的原生卡就整条跃迁 return，会把另一进程的新终端
// 跃迁一起吞掉；这里用真实 SSE transition 帧驱动 Board 的状态更新。
describe("Board transition 回调按精确代际归属（Task 7）", () => {
  function openCodeCard(overrides: Partial<Session> = {}): Session {
    return chipSession({
      id: "ses-oc",
      agentType: "opencode",
      lastActivityAt: "t",
      projectName: "mam",
      status: "processing",
      lastMessage: "窗口旧消息",
      pid: 100,
      windowIdentity: "win-100",
      windowCreation: 1001,
      ...overrides,
    });
  }

  it("同 SID 新代事件先到时，仅在 GET 精确确认无损代际后提醒一次", async () => {
    const oldCard = openCodeCard({
      windowCreation: undefined,
      windowCreationKey: "133000000000000001",
    });
    const newCard = openCodeCard({
      windowIdentity: undefined,
      windowCreation: undefined,
      windowCreationKey: "133000000000000002",
      status: "waiting",
      lastMessage: "新代卡片",
    });
    const pending = deferred<Response>();
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    installSse(sessionsWith([oldCard]));
    const fetchMock = vi.fn((url: string) =>
      url === "/m/api/v1/sessions" ? pending.promise : Promise.resolve(okHost(["opencode"]))
    );
    vi.stubGlobal("fetch", fetchMock);
    try {
      render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({
          sessionId: "ses-oc",
          agentType: "opencode",
          pid: 100,
          windowCreationKey: "133000000000000002",
          snapshotVersion: 10,
          projectName: "新代提醒",
        })
      );
      await advance(0);
      expect(fetchMock).toHaveBeenCalledWith("/m/api/v1/sessions");
      expect(vibrate).not.toHaveBeenCalled();
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
      pending.resolve(
        new Response(JSON.stringify({ ...sessionsWith([oldCard, newCard]), version: 10 }), {
          status: 200,
        })
      );
      await advance(0);
      expect(vibrate).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId("transition-banners")).toHaveTextContent("新代提醒");
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it("GET 确认新代但快照状态与事件不符时不补提醒", async () => {
    const oldCard = openCodeCard({
      windowCreation: undefined,
      windowCreationKey: "133000000000000001",
    });
    const newCard = openCodeCard({
      windowIdentity: undefined,
      windowCreation: undefined,
      windowCreationKey: "133000000000000002",
      status: "processing",
      lastMessage: "状态不符的新代卡片",
    });
    const pending = deferred<Response>();
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    installSse(sessionsWith([oldCard]));
    const fetchMock = vi.fn((url: string) =>
      url === "/m/api/v1/sessions" ? pending.promise : Promise.resolve(okHost(["opencode"]))
    );
    vi.stubGlobal("fetch", fetchMock);
    try {
      render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({
          sessionId: "ses-oc",
          agentType: "opencode",
          pid: 100,
          windowCreationKey: "133000000000000002",
          snapshotVersion: 10,
          to: "waiting",
        })
      );
      await advance(0);
      expect(fetchMock).toHaveBeenCalledWith("/m/api/v1/sessions");
      pending.resolve(
        new Response(JSON.stringify({ ...sessionsWith([oldCard, newCard]), version: 10 }), {
          status: 200,
        })
      );
      await advance(0);
      expect(screen.getByText("状态不符的新代卡片")).toBeInTheDocument();
      expect(vibrate).not.toHaveBeenCalled();
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it.each([
    ["事件缺版本", undefined, 10],
    ["快照缺版本", 10, undefined],
  ])("%s 时不补提醒", async (_name, eventVersion, snapshotVersion) => {
    const oldCard = openCodeCard({
      windowCreation: undefined,
      windowCreationKey: "133000000000000001",
    });
    const newCard = openCodeCard({
      windowIdentity: undefined,
      windowCreation: undefined,
      windowCreationKey: "133000000000000002",
      status: "waiting",
      lastMessage: "缺版本的新代卡片",
    });
    const pending = deferred<Response>();
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    installSse(sessionsWith([oldCard]));
    const fetchMock = vi.fn((url: string) =>
      url === "/m/api/v1/sessions" ? pending.promise : Promise.resolve(okHost(["opencode"]))
    );
    vi.stubGlobal("fetch", fetchMock);
    try {
      render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({
          sessionId: "ses-oc",
          agentType: "opencode",
          pid: 100,
          windowCreationKey: "133000000000000002",
          snapshotVersion: eventVersion,
        })
      );
      await advance(0);
      expect(fetchMock).toHaveBeenCalledWith("/m/api/v1/sessions");
      pending.resolve(
        new Response(
          JSON.stringify({ ...sessionsWith([oldCard, newCard]), version: snapshotVersion }),
          { status: 200 }
        )
      );
      await advance(0);
      expect(screen.getByText("缺版本的新代卡片")).toBeInTheDocument();
      expect(vibrate).not.toHaveBeenCalled();
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it.each([
    ["非法字符串代际", { windowCreationKey: "invalid" }],
    ["不安全数字代际", { windowCreation: Number.MAX_SAFE_INTEGER + 1 }],
    ["多义无代际", {}],
  ])("%s 不提醒", async (_name, generation) => {
    const cards = [
      openCodeCard({ windowIdentity: undefined }),
      openCodeCard({ windowIdentity: undefined, windowCreation: 1002 }),
    ];
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    installSse(sessionsWith(cards));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/sessions"
          ? new Response(JSON.stringify(sessionsWith(cards)), { status: 200 })
          : okHost(["opencode"])
      )
    );
    try {
      render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({ sessionId: "ses-oc", agentType: "opencode", pid: 100, ...generation })
      );
      await advance(0);
      expect(vibrate).not.toHaveBeenCalled();
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it("迟到旧代事件经 GET 未确认时不提醒", async () => {
    const current = openCodeCard({ windowIdentity: undefined, windowCreation: 1002 });
    installSse(sessionsWith([current]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url === "/m/api/v1/sessions"
          ? new Response(JSON.stringify(sessionsWith([current])), { status: 200 })
          : okHost(["opencode"])
      )
    );
    const vibrate = vi.fn();
    Object.defineProperty(navigator, "vibrate", { value: vibrate, configurable: true });
    try {
      render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
      await advance(0);
      emitFrame(
        "transition",
        transitionEvent({
          sessionId: "ses-oc",
          agentType: "opencode",
          pid: 100,
          windowCreation: 1001,
          projectName: "迟到旧代",
        })
      );
      await advance(0);
      expect(vibrate).not.toHaveBeenCalled();
      expect(screen.queryByTestId("transition-banners")).not.toBeInTheDocument();
    } finally {
      delete (navigator as unknown as Record<string, unknown>).vibrate;
    }
  });

  it("同 SID 不同代际的横幅各自保留", async () => {
    const cards = [
      openCodeCard({ windowIdentity: undefined }),
      openCodeCard({ windowIdentity: undefined, windowCreation: 1002 }),
    ];
    installSse(sessionsWith(cards));
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => okHost(["opencode"]))
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    emitFrame(
      "transition",
      transitionEvent({
        sessionId: "ses-oc",
        agentType: "opencode",
        pid: 100,
        windowCreation: 1001,
        projectName: "第一代",
      })
    );
    await advance(0);
    emitFrame(
      "transition",
      transitionEvent({
        sessionId: "ses-oc",
        agentType: "opencode",
        pid: 100,
        windowCreation: 1002,
        projectName: "第二代",
      })
    );
    await advance(0);
    const banners = within(screen.getByTestId("transition-banners")).getAllByRole("listitem");
    expect(banners).toHaveLength(2);
    expect(banners.map((item) => item.textContent).join(" ")).toContain("第一代");
    expect(banners.map((item) => item.textContent).join(" ")).toContain("第二代");
  });

  it("同 SID 的新进程终端跃迁不被原生卡吞掉（实际 SSE 帧驱动）", async () => {
    const nativeCard = openCodeCard();
    const newTerminal = openCodeCard({
      windowIdentity: undefined,
      windowCreation: 1002,
      status: "processing",
      lastMessage: "新终端旧消息",
    });
    installSse(sessionsWith([nativeCard, newTerminal]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        String(url).includes("/m/api/v1/sessions")
          ? new Response(JSON.stringify(sessionsWith([nativeCard, newTerminal])), { status: 200 })
          : okHost(["opencode"])
      )
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);
    expect(screen.getAllByText("新终端旧消息").length).toBeGreaterThan(0);

    // 新进程代际（pid 相同、创建时刻不同）的跃迁：必须落到裸卡上。
    emitFrame(
      "transition",
      transitionEvent({
        sessionId: "ses-oc",
        agentType: "opencode",
        pid: 100,
        windowCreation: 1002,
        to: "waiting",
        lastMessage: "新终端完成",
      })
    );
    await advance(0);

    expect(screen.getAllByText("新终端完成").length).toBeGreaterThan(0);
    // 原生窗口卡保持自己的旧消息，没有被另一代际的事件改写。
    expect(screen.getAllByText("窗口旧消息").length).toBeGreaterThan(0);
  });

  it("代际不符的跃迁不改写原生卡（实际 SSE 帧驱动）", async () => {
    const nativeCard = openCodeCard();
    installSse(sessionsWith([nativeCard]));
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        String(url).includes("/m/api/v1/sessions")
          ? new Response(JSON.stringify(sessionsWith([nativeCard])), { status: 200 })
          : okHost(["opencode"])
      )
    );
    render(<Board onPaired={() => {}} onUnpaired={() => {}} />);
    await advance(0);

    emitFrame(
      "transition",
      transitionEvent({
        sessionId: "ses-oc",
        agentType: "opencode",
        pid: 100,
        windowCreation: 9999,
        to: "waiting",
        lastMessage: "不该出现的消息",
      })
    );
    await advance(0);

    expect(screen.queryAllByText("不该出现的消息")).toHaveLength(0);
    expect(screen.getAllByText("窗口旧消息").length).toBeGreaterThan(0);
  });
});
