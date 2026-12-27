import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import Composer from "@/mobile/antigravity/Composer";
import {
  confirmAgyObserved,
  getAgyReceipt,
  ownsReceipt,
  type ControlView,
  type Receipt,
} from "@/mobile/antigravity/api";
import { clearAgyMarkers, prefix as markerPrefix, recall } from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import { advancePairingEpoch, currentPairingEpoch } from "@/mobile/pairing-epoch";
import { pinZhNavigator } from "./pinZhNavigator";

const OBSERVED_TEXT = "已观察到原会话更新（尚未唯一确认）";
const UNKNOWN_TEXT = "结果未知，请核对送达情况，勿重复发送。";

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

const markerKey = (viewId = "v1", host = "h", sid = "s") =>
  markerPrefix + JSON.stringify([host, sid, "cli", "send", viewId]);

function receiptResponse(
  actionId: string,
  state: Receipt["state"],
  extra: Partial<Receipt> = {},
  hostId = "h",
  sessionId = "s"
) {
  return Response.json({ hostId, sessionId, actionId, state, ...extra });
}

function abortablePending(signal: AbortSignal): Promise<Response> {
  return new Promise((_, reject) => {
    const onAbort = () => reject(new DOMException("Aborted", "AbortError"));
    if (signal.aborted) onAbort();
    else signal.addEventListener("abort", onAbort, { once: true });
  });
}

type Hooks = {
  post?: (body: Record<string, unknown>, signal: AbortSignal) => Promise<Response> | Response;
  get?: (actionId: string, callIndex: number, signal: AbortSignal) => Promise<Response> | Response;
  confirm?: (body: Record<string, unknown>, signal: AbortSignal) => Promise<Response> | Response;
};

function installFetch(hooks: Hooks = {}) {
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

function renderComposer(
  overrides: {
    view?: Partial<ControlView>;
    active?: boolean;
    refresh?: () => void;
    expire?: () => void;
  } = {}
) {
  const refresh = overrides.refresh ?? vi.fn();
  const expire = overrides.expire ?? vi.fn();
  const view = cliView(overrides.view);
  const renderTree = (v: ControlView, active: boolean) => (
    <Composer
      view={v}
      active={active}
      windowKey="test-window"
      epoch={currentPairingEpoch()}
      refresh={refresh}
      expire={expire}
    />
  );
  const utils = render(renderTree(view, overrides.active ?? true));
  return {
    ...utils,
    refresh,
    expire,
    rerenderTarget: (v: Partial<ControlView>, active = true) =>
      utils.rerender(renderTree(cliView(v), active)),
  };
}

async function typeAndSend(text = "第一条消息", times = 1) {
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: text } });
  const sendButton = screen.getByRole("button", { name: "发送" });
  for (let i = 0; i < times; i++) fireEvent.click(sendButton);
  await flushMicrotasks();
  return box as HTMLTextAreaElement;
}

describe("agy_r4_useAction_auto_tracking", () => {
  it("agy_r4_backoff_follows_1_2_3_5_8_10_cap_after_each_get_completes", async () => {
    const { posts, gets } = installFetch();
    renderComposer();
    await typeAndSend();
    const postDoneAt = Date.now();

    expect(posts).toHaveLength(1);
    await advanceSteps(55_000, 500);
    expect(gets[0].at - postDoneAt, "首个自动 GET 应在 POST 完成后 1s 发起").toBe(1000);

    expect(
      gets.length,
      "POST checking 后必须自动发起多轮只读核对，而不是停在首次 POST"
    ).toBeGreaterThanOrEqual(7);
    const gaps = gets.slice(1, 8).map((entry, index) => entry.at - gets[index].at);
    // 首次 GET 在 POST 完成后 1s 发起，其后间隔依次为 2/3/5/8/10/10s（契约：完成后再调度）。
    expect(gaps).toEqual([2000, 3000, 5000, 8000, 10000, 10000, 10000]);
    expect(posts).toHaveLength(1);
  });

  it.each([3, 10, 16, 25])(
    "agy_r4_auto_displays_observed_when_evidence_appears_at_%is_and_never_reposts",
    async (evidenceAtSec) => {
      const t0 = Date.now();
      const { posts, confirms } = installFetch({
        get: (actionId) => {
          const elapsedSec = (Date.now() - t0) / 1000;
          if (elapsedSec >= evidenceAtSec) return receiptResponse(actionId, "observed");
          return receiptResponse(actionId, "checking");
        },
      });
      renderComposer();
      const box = await typeAndSend(`迟到 ${evidenceAtSec}s 的消息`);

      // 跨过旧 15s 超时线（16s 与 25s 场景尤其验证不在 15s 判死或重发）。
      const budgetSec = Math.max(22, evidenceAtSec + 16);
      await advanceSteps(budgetSec * 1000, 500);

      expect(
        screen.queryByTestId("agy-confirm-observed"),
        `${evidenceAtSec}s 出现正式输入后应无需点击「核对送达」就自动展示 observed 与「我已确认」`
      ).not.toBeNull();
      expect(screen.queryByText(OBSERVED_TEXT)).not.toBeNull();
      expect(posts, "全程只发一次 POST /actions，绝不因超时或重试重复投递").toHaveLength(1);
      expect(confirms, "普通 observed 不得自动核销，必须等用户确认").toHaveLength(0);
      const actionId = String(posts[0].actionId);
      expect(recall(markerKey())).toBe(actionId);
      expect(box).toHaveValue(`迟到 ${evidenceAtSec}s 的消息`);
    }
  );

  it("agy_r4_unknown_at_15s_still_checks_late_evidence_at_25s_and_keeps_manual_gate", async () => {
    const t0 = Date.now();
    const { posts, confirms, gets } = installFetch({
      get: (actionId) => {
        const elapsedSec = (Date.now() - t0) / 1000;
        if (elapsedSec >= 25) return receiptResponse(actionId, "observed");
        if (elapsedSec >= 14) return receiptResponse(actionId, "unknown");
        return receiptResponse(actionId, "checking");
      },
    });
    renderComposer();
    await typeAndSend();

    await advanceSteps(20_000, 500);
    expect(screen.queryByText(UNKNOWN_TEXT)).not.toBeNull();

    await advanceSteps(20_000, 500);
    expect(
      screen.queryByTestId("agy-confirm-observed"),
      "已登记 unknown 在 25s 迟到的正式输入出现后仍应通过只读 GET 恢复 observed"
    ).not.toBeNull();
    expect(gets.some((g) => g.at - t0 >= 25_000)).toBe(true);
    expect(posts).toHaveLength(1);
    expect(confirms).toHaveLength(0);
  });

  it("agy_r4_manual_confirm_settles_once_clears_marker_and_draft_and_refreshes", async () => {
    const events: string[] = [];
    let observedReady = false;
    const { posts, gets, confirms } = installFetch({
      post: (body) => {
        events.push("POST /actions");
        return receiptResponse(String(body.actionId), "checking");
      },
      get: (actionId) => {
        events.push(observedReady ? "GET observed" : "GET checking");
        return receiptResponse(actionId, observedReady ? "observed" : "checking");
      },
      confirm: (body) => {
        events.push("POST /confirm");
        return new Promise<Response>((resolve) => {
          setTimeout(() => {
            events.push("resolve /confirm");
            resolve(
              receiptResponse(String(body.actionId), "observed", {
                manualConfirmed: true,
              })
            );
          }, 100);
        });
      },
    });
    const refresh = vi.fn(() => {
      events.push("refresh");
    });
    renderComposer({ refresh });
    const box = await typeAndSend("需要人工确认的文本");
    const actionId = String(posts[0].actionId);

    await advanceSteps(5_000, 500);
    expect(gets.length).toBeGreaterThanOrEqual(1);
    expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();

    observedReady = true;
    await advance(12_000);
    expect(screen.queryByTestId("agy-confirm-observed")).not.toBeNull();

    // 未人工确认前：标记与草稿都保留，普通 observed 不触发 refresh 结算。
    expect(recall(markerKey())).toBe(actionId);
    expect(box).toHaveValue("需要人工确认的文本");
    expect(refresh).not.toHaveBeenCalled();

    const confirmButton = screen.getByTestId("agy-confirm-observed");
    fireEvent.click(confirmButton);
    fireEvent.click(confirmButton);
    await advance(200);

    expect(confirms).toHaveLength(1);
    expect(confirms[0]).toEqual({
      expectedHostId: "h",
      sessionId: "s",
      actionId,
      kind: "observed",
    });
    expect(recall(markerKey())).toBeUndefined();
    expect(box).toHaveValue("");
    expect(refresh).toHaveBeenCalledTimes(1);

    const confirmPostIndex = events.indexOf("POST /confirm");
    const observedGetIndex = events.lastIndexOf("GET observed", confirmPostIndex);
    const firstCheckingGet = events.indexOf("GET checking");
    expect(events[0]).toBe("POST /actions");
    expect(firstCheckingGet).toBeGreaterThan(0);
    expect(observedGetIndex).toBeGreaterThan(firstCheckingGet);
    expect(events[confirmPostIndex + 1]).toBe("resolve /confirm");
    expect(events.indexOf("refresh")).toBeGreaterThan(confirmPostIndex);

    // 重复迟到回包/继续推进时间不得二次结算。
    await advanceSteps(20_000, 500);
    expect(confirms).toHaveLength(1);
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("agy_r4_404_keeps_marker_draft_and_blocks_manual_confirm_without_repost_or_fast_poll", async () => {
    let firstDoneAt = 0;
    const { posts, gets, confirms } = installFetch({
      get: (actionId, callIndex) => {
        if (callIndex === 1) {
          firstDoneAt = Date.now();
          return new Response(null, { status: 404 });
        }
        return receiptResponse(actionId, "checking");
      },
    });
    renderComposer();
    const box = await typeAndSend("404 草稿");

    await advanceSteps(2_000, 250);
    expect(screen.queryByTestId("agy-action-not-found")).not.toBeNull();
    expect(firstDoneAt).toBeGreaterThan(0);

    const getsAt404 = gets.length;
    await advanceSteps(5_000, 500);

    const actionId = String(posts[0].actionId);
    expect(recall(markerKey())).toBe(actionId);
    expect(box).toHaveValue("404 草稿");
    expect(posts).toHaveLength(1);

    const afterGets = gets.length - getsAt404;
    expect(
      afterGets,
      "404 后应降为低频或等待恢复触发，不得在 5s 内连续高频打 GET"
    ).toBeLessThanOrEqual(1);

    const notObservedButton = screen.queryByTestId("agy-confirm-not-observed");
    if (notObservedButton) {
      expect(notObservedButton).toBeDisabled();
      fireEvent.click(notObservedButton);
      await flushMicrotasks();
    }
    expect(confirms).toHaveLength(0);
    expect(posts).toHaveLength(1);
  });

  it("agy_r4_single_get_timeout_aborts_at_15s_and_recovers_from_503_and_network_error", async () => {
    const { posts, gets } = installFetch({
      get: (actionId, callIndex, signal) => {
        if (callIndex === 1) return abortablePending(signal);
        if (callIndex === 2) return new Response(null, { status: 503 });
        if (callIndex === 3) throw new TypeError("network down");
        return receiptResponse(actionId, "observed");
      },
    });
    renderComposer();
    const box = await typeAndSend("超时恢复草稿");

    await advance(14_000);
    expect(gets).toHaveLength(1);
    expect(gets[0].signal.aborted).toBe(false);
    // 第 1 个请求挂起期间不允许并发第二个核对请求。
    expect(gets.filter((g) => !g.signal.aborted)).toHaveLength(1);

    await advance(2_000);
    expect(gets[0].signal.aborted).toBe(true);
    expect(recall(markerKey())).toBe(String(posts[0].actionId));

    await advanceSteps(30_000, 500);
    expect(
      screen.queryByTestId("agy-confirm-observed"),
      "单次 15s 超时、503 与断网后应继续按退避恢复，最终读到 observed"
    ).not.toBeNull();
    expect(posts).toHaveLength(1);
    expect(box).toHaveValue("超时恢复草稿");
  });

  it("agy_r4_known_observed_is_not_overwritten_by_later_network_error_or_503", async () => {
    let failLater = false;
    installFetch({
      get: (actionId) => {
        if (failLater) return new Response(null, { status: 503 });
        return receiptResponse(actionId, "observed");
      },
    });
    renderComposer();
    await typeAndSend();

    await advanceSteps(5_000, 500);
    expect(screen.queryByText(OBSERVED_TEXT)).not.toBeNull();

    failLater = true;
    // 显式手动核对触发一次真实 503 GET，断言已展示 observed 不被网络错误覆盖。
    fireEvent.click(screen.getByText("核对送达"));
    await flushMicrotasks();
    await advanceSteps(15_000, 500);
    expect(screen.queryByText(OBSERVED_TEXT)).not.toBeNull();
    expect(screen.queryByTestId("agy-confirm-observed")).not.toBeNull();
  });

  it("agy_r4_online_event_triggers_immediate_check_and_resets_backoff", async () => {
    const { gets } = installFetch();
    renderComposer();
    await typeAndSend();
    await advanceSteps(40_000, 500);

    const gaps = gets.slice(1).map((g, i) => g.at - gets[i].at);
    expect(Math.max(...gaps)).toBeGreaterThanOrEqual(5_000);

    const beforeOnline = gets.length;
    await act(async () => {
      window.dispatchEvent(new Event("online"));
    });
    await flushMicrotasks();
    expect(gets.length, "online 恢复应立即核对一次，不等当前长退避到期").toBeGreaterThan(
      beforeOnline
    );

    const onlineCheckAt = gets[gets.length - 1].at;
    await advanceSteps(3_000, 100);
    const nextAfterOnline = gets.find((g) => g.at > onlineCheckAt);
    expect(nextAfterOnline, "online 后应重置退避，下一次核对很快恢复").toBeDefined();
    expect(nextAfterOnline!.at - onlineCheckAt).toBeLessThanOrEqual(2_500);
  });

  it("agy_r4_active_false_aborts_inflight_and_stops_timers_and_unmount_cleans_up", async () => {
    const { gets, posts } = installFetch({
      get: (_id, _n, signal) => abortablePending(signal),
    });
    const page = renderComposer();
    await typeAndSend();
    await advance(1_500);
    expect(gets.length).toBe(1);

    page.rerenderTarget({}, false);
    await flushMicrotasks();
    expect(gets[0].signal.aborted).toBe(true);

    const countAfterHide = gets.length;
    await advanceSteps(40_000, 500);
    expect(gets.length).toBe(countAfterHide);
    expect(posts).toHaveLength(1);

    // 卸载场景：重新挂载并恢复前台后再次发起挂起 GET，卸载即 abort 且不再排新请求。
    page.unmount();
    await flushMicrotasks();
    cleanup();

    const second = renderComposer();
    await typeAndSend("第二次");
    await advance(1_500);
    const secondGets = gets.length;
    expect(secondGets).toBeGreaterThan(countAfterHide);
    second.unmount();
    await flushMicrotasks();
    expect(gets[gets.length - 1].signal.aborted).toBe(true);
    await advanceSteps(40_000, 500);
    expect(gets.length).toBe(secondGets);
  });

  it("agy_r4_target_switch_and_pairing_epoch_change_ignore_late_old_action_response", async () => {
    let resolveOld!: (r: Response) => void;
    const { gets, posts } = installFetch({
      get: (actionId, callIndex, signal) => {
        if (callIndex === 1) {
          return new Promise<Response>((resolve, reject) => {
            resolveOld = resolve;
            signal.addEventListener(
              "abort",
              () => reject(new DOMException("Aborted", "AbortError")),
              { once: true }
            );
          });
        }
        return receiptResponse(actionId, "checking");
      },
    });
    const page = renderComposer();
    await typeAndSend("发给旧窗");
    await advance(1_200);
    expect(gets.length).toBeGreaterThanOrEqual(1);

    page.rerenderTarget({ viewId: "v2", binding: "b2", sessionId: "s2" });
    await flushMicrotasks();
    expect(gets[0].signal.aborted).toBe(true);

    await act(async () => {
      resolveOld(receiptResponse(String(posts[0].actionId), "observed"));
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });
    await advanceSteps(5_000, 500);
    expect(screen.queryByText(OBSERVED_TEXT)).toBeNull();
    expect(recall(markerKey("v1"))).toBe(String(posts[0].actionId));

    // 配对代际变化：取消在途并停止自动跟踪。
    const beforePairingChange = gets.length;
    await act(async () => {
      advancePairingEpoch();
      for (let i = 0; i < 10; i++) await Promise.resolve();
    });
    await advanceSteps(20_000, 500);
    expect(gets.length).toBe(beforePairingChange);
  });

  it("agy_r4_revoked_403_expires_pairing_clears_marker_and_stops_tracking", async () => {
    const expireSpy = vi.fn();
    const { posts, gets } = installFetch({
      get: () => new Response("", { status: 403 }),
    });
    renderComposer({ expire: expireSpy });
    await typeAndSend();
    await advanceSteps(10_000, 500);

    expect(expireSpy).toHaveBeenCalledTimes(1);
    expect(recall(markerKey())).toBeUndefined();
    expect(posts).toHaveLength(1);
    const getsAtRevoke = gets.length;
    await advanceSteps(10_000, 500);
    expect(gets.length).toBe(getsAtRevoke);
  });

  it("agy_r4_double_click_send_produces_one_action_id_and_one_post", async () => {
    const { posts, gets } = installFetch();
    renderComposer();
    await typeAndSend("防双击", 4);

    expect(posts).toHaveLength(1);
    await advanceSteps(20_000, 500);
    expect(posts).toHaveLength(1);
    for (const entry of gets) {
      expect(entry.actionId).toBe(posts[0].actionId);
    }
  });

  it("agy_r4_receipt_reasonCode_and_ownsReceipt_keep_strict_matching", async () => {
    const withReason: Receipt = {
      hostId: "h",
      sessionId: "s",
      actionId: "a1",
      state: "unknown",
      reasonCode: "spawn_failed",
    };
    // 通过真实 fetch 包装验证 api.ts 两个入口都能透传 reasonCode 且不错放错配回执。
    const fetchMock = vi.fn(async (input: string | URL | Request) => {
      const url = String(input);
      if (url.includes("/confirm"))
        return receiptResponse("a1", "observed", {
          manualConfirmed: true,
          reasonCode: "spawn_failed",
        });
      return receiptResponse("a1", "unknown", { reasonCode: "spawn_failed" });
    });
    vi.stubGlobal("fetch", fetchMock);

    const got = await getAgyReceipt("h", "s", "a1", new AbortController().signal);
    expect(got.reasonCode).toBe("spawn_failed");
    const confirmed = await confirmAgyObserved("h", "s", "a1");
    expect(confirmed.manualConfirmed).toBe(true);
    expect(confirmed.reasonCode).toBe("spawn_failed");

    const target = { expectedHostId: "h", sessionId: "s", actionId: "a1" };
    expect(ownsReceipt(target, withReason, 3, 3)).toBe(true);
    expect(ownsReceipt(target, { ...withReason, actionId: "other" }, 3, 3)).toBe(false);
    expect(ownsReceipt(target, { ...withReason, hostId: "h2" }, 3, 3)).toBe(false);
    expect(ownsReceipt(target, { ...withReason, sessionId: "s2" }, 3, 3)).toBe(false);
    expect(ownsReceipt(target, withReason, 2, 3)).toBe(false);
  });
});
