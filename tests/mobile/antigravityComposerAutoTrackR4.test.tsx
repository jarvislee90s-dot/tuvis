import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import Composer from "@/mobile/antigravity/Composer";
import type { ControlView, Receipt } from "@/mobile/antigravity/api";
import { useAction } from "@/mobile/antigravity/useAction";
import {
  clearAgyMarkers,
  prefix as markerPrefix,
  recall,
  remember,
} from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import { advancePairingEpoch, currentPairingEpoch } from "@/mobile/pairing-epoch";
import { pinZhNavigator } from "./pinZhNavigator";

const OBSERVED_TEXT = "已观察到原会话更新（尚未唯一确认）";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

beforeEach(() => {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  clearAgyMarkers();
  clearDrafts();
  sessionStorage.clear();
  advancePairingEpoch();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const cliView = (overrides: Partial<ControlView> = {}): ControlView => ({
  hostId: "h",
  sessionId: "s",
  viewId: "v1",
  form: "cli",
  binding: "b1",
  phase: "idle",
  allowed: ["send"],
  ...overrides,
});

const markerKey = (viewId = "v1", form = "cli") =>
  markerPrefix + JSON.stringify(["h", "s", form, "send", viewId]);
const legacyKey = markerPrefix + JSON.stringify(["h", "s", "cli", "send"]);
const getsActive = (gets: Array<{ signal: AbortSignal }>) =>
  gets.filter((g) => !g.signal.aborted).length;

function receiptResponse(actionId: string, state: Receipt["state"], extra: Partial<Receipt> = {}) {
  return Response.json({ hostId: "h", sessionId: "s", actionId, state, ...extra });
}

function installFetch(
  hooks: {
    post?: (body: Record<string, unknown>, signal: AbortSignal) => Promise<Response> | Response;
    get?: (
      actionId: string,
      callIndex: number,
      signal: AbortSignal
    ) => Promise<Response> | Response;
    confirm?: (body: Record<string, unknown>, signal: AbortSignal) => Promise<Response> | Response;
  } = {}
) {
  const posts: Array<Record<string, unknown>> = [];
  const gets: Array<{ actionId: string; at: number; signal: AbortSignal }> = [];
  const confirms: Array<Record<string, unknown>> = [];
  const mock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const raw = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    const url = new URL(raw, "https://example.test");
    const signal = init?.signal ?? new AbortController().signal;
    if (url.pathname.endsWith("/antigravity/actions")) {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      posts.push(body);
      if (hooks.post) return hooks.post(body, signal);
      return receiptResponse(String(body.actionId), "checking");
    }
    if (url.pathname.endsWith("/antigravity/receipt")) {
      const actionId = url.searchParams.get("action_id")!;
      gets.push({ actionId, at: Date.now(), signal });
      if (hooks.get) return hooks.get(actionId, gets.length, signal);
      return receiptResponse(actionId, "checking");
    }
    if (url.pathname.endsWith("/antigravity/confirm")) {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      confirms.push(body);
      if (hooks.confirm) return hooks.confirm(body, signal);
      return receiptResponse(String(body.actionId), "observed", { manualConfirmed: true });
    }
    return Response.json({});
  });
  vi.stubGlobal("fetch", mock);
  return { posts, gets, confirms, mock };
}

const flushMicrotasks = async () => {
  await act(async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  });
};

async function advance(ms: number) {
  await act(async () => {
    vi.advanceTimersByTime(ms);
    for (let i = 0; i < 10; i++) await Promise.resolve();
  });
}

async function advanceSteps(totalMs: number, stepMs = 500) {
  for (let elapsed = 0; elapsed < totalMs; elapsed += stepMs) {
    await advance(Math.min(stepMs, totalMs - elapsed));
  }
}

function renderComposer(active = true) {
  const refresh = vi.fn();
  const expire = vi.fn();
  const utils = render(
    <Composer
      view={cliView()}
      active={active}
      windowKey="r4-window"
      epoch={currentPairingEpoch()}
      refresh={refresh}
      expire={expire}
    />
  );
  return { ...utils, refresh, expire };
}

async function sendText(text = "恢复测试") {
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: text } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await flushMicrotasks();
  return box as HTMLTextAreaElement;
}

describe("agy_r4_auto_track_recovery_and_isolation", () => {
  it("agy_r4_mount_restores_existing_marker_and_auto_checks_without_post", async () => {
    remember(markerKey(), "act-restored");
    const { posts, gets } = installFetch({
      get: (actionId, callIndex) =>
        receiptResponse(actionId, callIndex >= 2 ? "observed" : "checking"),
    });
    renderComposer();
    await advanceSteps(4_000, 500);

    expect(posts, "恢复原标记只查原动作，绝不重新 POST").toHaveLength(0);
    expect(gets.length).toBeGreaterThanOrEqual(2);
    expect(gets.every((g) => g.actionId === "act-restored")).toBe(true);
    expect(screen.queryByTestId("agy-confirm-observed")).not.toBeNull();
    expect(recall(markerKey())).toBe("act-restored");
  });

  it("agy_r4_post_timeout_keeps_marker_and_auto_checks_until_observed", async () => {
    const { posts, gets } = installFetch({
      post: () => {
        throw new TypeError("network lost");
      },
      get: (actionId) => receiptResponse(actionId, "observed"),
    });
    renderComposer();
    const box = await sendText("断网但标记仍在");

    await advanceSteps(6_000, 500);
    expect(gets.length, "POST 断网且标记仍在后必须自动核对原动作").toBeGreaterThanOrEqual(1);
    expect(posts).toHaveLength(1);
    expect(screen.queryByTestId("agy-confirm-observed")).not.toBeNull();
    expect(recall(markerKey())).toBe(posts[0].actionId);
    expect(box).toHaveValue("断网但标记仍在");
  });

  it("agy_r4_legacy_and_app_markers_do_not_start_cli_continuous_auto_tracking", async () => {
    remember(legacyKey, "legacy-act");
    const legacy = installFetch();
    renderHook(() =>
      useAction({
        form: "cli",
        viewId: "v1",
        queueOnly: false,
        objectIds: [],
        host: "h",
        sid: "s",
        epoch: currentPairingEpoch(),
        active: true,
        expire: vi.fn(),
        refresh: vi.fn(),
        confirmed: vi.fn(),
        submitted: vi.fn(),
        invalid: vi.fn(),
      })
    );
    await advanceSteps(30_000, 500);
    expect(legacy.posts).toHaveLength(0);
    expect(
      legacy.gets.length,
      "旧无物理身份 legacy 标记沿用原单次核对，不进入新 CLI 自动轮询"
    ).toBeLessThanOrEqual(2);
    cleanup();

    clearAgyMarkers();
    const appInstall = installFetch();
    renderHook(() =>
      useAction({
        form: "app",
        viewId: "v-app",
        queueOnly: false,
        objectIds: [],
        host: "h",
        sid: "s",
        epoch: currentPairingEpoch(),
        active: true,
        expire: vi.fn(),
        refresh: vi.fn(),
        confirmed: vi.fn(),
        submitted: vi.fn(),
        invalid: vi.fn(),
      })
    );
    await advanceSteps(30_000, 500);
    expect(appInstall.posts).toHaveLength(0);
    expect(appInstall.gets.length).toBeLessThanOrEqual(1);
    void legacy;
  });

  it("agy_r4_manual_check_and_auto_tracking_share_one_lock_no_concurrent_get", async () => {
    let release!: (r: Response) => void;
    let postedId = "";
    const fetchCtl = installFetch({
      post: (body) => {
        postedId = String(body.actionId);
        return receiptResponse(postedId, "checking");
      },
      get: (_actionId, _n, signal) =>
        new Promise<Response>((resolve, reject) => {
          release = resolve;
          signal.addEventListener(
            "abort",
            () => reject(new DOMException("Aborted", "AbortError")),
            { once: true }
          );
        }),
    });
    const { result } = renderHook(() =>
      useAction({
        form: "cli",
        viewId: "v1",
        queueOnly: false,
        objectIds: [],
        host: "h",
        sid: "s",
        epoch: currentPairingEpoch(),
        active: true,
        expire: vi.fn(),
        refresh: vi.fn(),
        confirmed: vi.fn(),
        submitted: vi.fn(),
        invalid: vi.fn(),
      })
    );

    await act(async () => {
      result.current.submit("b1", "hello");
    });
    await flushMicrotasks();

    await advance(1_000);
    expect(getsActive(fetchCtl.gets)).toBe(1);

    await act(async () => {
      result.current.check();
    });
    await flushMicrotasks();
    expect(getsActive(fetchCtl.gets)).toBe(1);

    await act(async () => {
      release(receiptResponse(postedId, "checking"));
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });
  });

  it("agy_r4_auto_tracking_respects_120s_threshold_switching_to_15s_interval", async () => {
    const { gets } = installFetch();
    renderComposer();
    await sendText();

    // 首发在 POST 后 +1s，退避序列在 50s 时已有 8 次 GET（0/1/3/6/11/19/29/39/49s 口径取 ≥8）。
    await advanceSteps(50_000, 500);
    const gapsBefore = gets.slice(1).map((g, i) => g.at - gets[i].at);
    expect(gapsBefore).toContain(10_000);
    expect(gapsBefore).not.toContain(15_000);
    expect(gets.length).toBeGreaterThanOrEqual(8);

    // 120s 阈值切换后需再积累 5 个 15s 间隔才 observable 到末尾；总推进到 220s。
    await advanceSteps(175_000, 1_000);
    const laterGaps = gets.slice(-6).map((g, i, arr) => (i === 0 ? 0 : g.at - arr[i - 1].at));
    laterGaps.shift();
    expect(
      laterGaps.every((gap) => gap === 15_000),
      "前台自动跟踪累计超过 120s 后应降为每 15s 核对一次"
    ).toBe(true);
  });

  it("agy_r4_late_confirm_response_after_target_switch_does_not_clear_new_marker", async () => {
    let releaseConfirm!: (r: Response) => void;
    const { posts, confirms } = installFetch({
      get: (actionId) => receiptResponse(actionId, "observed"),
      confirm: () =>
        new Promise<Response>((resolve) => {
          releaseConfirm = resolve;
        }),
    });
    const page = render(
      <Composer
        view={cliView()}
        active={true}
        windowKey="r4-window"
        epoch={currentPairingEpoch()}
        refresh={vi.fn()}
        expire={vi.fn()}
      />
    );
    await sendText("旧窗消息");
    await flushMicrotasks();
    // 先走一次手动核对拿到 observed（隔离测试迟到 confirm 回包，不依赖自动 GET）。
    fireEvent.click(screen.getByRole("button", { name: "核对送达" }));
    await flushMicrotasks();
    expect(screen.queryByTestId("agy-confirm-observed")).not.toBeNull();

    fireEvent.click(screen.getByTestId("agy-confirm-observed"));
    await flushMicrotasks();
    expect(confirms).toHaveLength(1);
    const oldActionId = String(posts[0].actionId);

    page.rerender(
      <Composer
        view={cliView({ sessionId: "s2", viewId: "v2", binding: "b2" })}
        active={true}
        windowKey="r4-window"
        epoch={currentPairingEpoch()}
        refresh={vi.fn()}
        expire={vi.fn()}
      />
    );
    await flushMicrotasks();

    await act(async () => {
      releaseConfirm(
        Response.json({
          hostId: "h",
          sessionId: "s",
          actionId: oldActionId,
          state: "observed",
          manualConfirmed: true,
        })
      );
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });

    // 旧动作迟到回包不能清掉旧目标标记去影响新目标；也不能把新目标显示为已确认。
    expect(screen.queryByText(OBSERVED_TEXT)).toBeNull();
  });

  it("agy_r4_foreground_visibility_restore_triggers_immediate_check", async () => {
    let hidden = false;
    const hiddenSpy = vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
    const { gets } = installFetch();
    renderComposer();
    await sendText();

    // 切入后台（挂起期间标记仍在）。
    hidden = true;
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await flushMicrotasks();

    await advanceSteps(30_000, 500);
    const beforeForeground = gets.length;

    // 回到前台：应触发立即只读核对。
    hidden = false;
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await flushMicrotasks();
    await advance(200);
    expect(gets.length).toBeGreaterThan(beforeForeground);
    hiddenSpy.mockRestore();
  });
});
