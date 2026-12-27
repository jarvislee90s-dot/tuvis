import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useControlView } from "@/mobile/antigravity/useControlView";
import type { ControlView } from "@/mobile/antigravity/api";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";

const hostId = "host";
const sid = "sid";
const noopExpire = () => {};

function readonlyDecl(overrides: Partial<ControlView> = {}): ControlView {
  return {
    hostId,
    sessionId: sid,
    form: "cli",
    phase: "unknown",
    allowed: [],
    reason: "antigravity_read_only",
    ...overrides,
  };
}

function writableView(overrides: Partial<ControlView> = {}): ControlView {
  return {
    hostId,
    sessionId: sid,
    form: "cli",
    viewId: "v-new",
    binding: "ticket-new",
    turn: "turn-1",
    phase: "idle",
    allowed: ["send"],
    ...overrides,
  };
}

function jsonResponse(data: unknown, status = 200) {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "content-type": "application/json" },
  });
}

const flushMicrotasks = async () => {
  await act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });
};

const advance = async (ms: number) => {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
  await flushMicrotasks();
};

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("agy_r4_t07_use_control_view_recovery", () => {
  it("agy_r4_t07_useControlView_retries_readonly_view_after_15s_and_recovers_writable", async () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const declaration = readonlyDecl();
    const epoch = currentPairingEpoch();
    let viewCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL | Request) => {
        const url = String(input);
        if (url.includes("/antigravity/view?")) {
          viewCalls += 1;
          return jsonResponse(viewCalls === 1 ? readonlyDecl() : writableView());
        }
        throw new Error("unexpected fetch " + url);
      })
    );

    const { result } = renderHook(() => useControlView(declaration, epoch, noopExpire));
    await flushMicrotasks();
    expect(viewCalls).toBe(1);
    expect(result.current.display?.allowed).not.toContain("send");

    await advance(14999);
    expect(viewCalls, "只读视图不应在 15 秒前重取").toBe(1);

    await advance(2);
    expect(viewCalls, "前台只读状态应在 15 秒后自动重取 /view").toBeGreaterThanOrEqual(2);
    await flushMicrotasks();

    expect(result.current.display?.binding).toBe("ticket-new");
    expect(result.current.display?.allowed).toContain("send");
    expect(result.current.control?.allowed).toContain("send");
  });

  it("agy_r4_t07_useControlView_recovers_after_503_and_online_event_triggers_immediate_retry", async () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const declaration = readonlyDecl();
    const epoch = currentPairingEpoch();
    let viewCalls = 0;
    let fail503 = true;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL | Request) => {
        const url = String(input);
        if (url.includes("/antigravity/view?")) {
          viewCalls += 1;
          if (fail503) return jsonResponse({}, 503);
          return jsonResponse(writableView());
        }
        throw new Error("unexpected fetch " + url);
      })
    );

    const { result } = renderHook(() => useControlView(declaration, epoch, noopExpire));
    await flushMicrotasks();
    expect(viewCalls).toBe(1);
    expect(result.current.failed).toBe(true);

    // 15 秒内有界自动重试：前进一步 15s 应已发起第 2 次请求
    fail503 = false;
    await advance(15000);
    expect(viewCalls, "失败后 15 秒应自动重取 /view").toBeGreaterThanOrEqual(2);

    // 再把后端置为失败，触发 online 事件应立即重取
    fail503 = true;
    await flushMicrotasks();
    const beforeOnline = viewCalls;
    await act(async () => {
      window.dispatchEvent(new Event("online"));
      await Promise.resolve();
    });
    await flushMicrotasks();
    expect(viewCalls, "online 事件应立即触发 /view 重取").toBeGreaterThan(beforeOnline);
  });

  it("agy_r4_t07_useControlView_reloads_immediately_on_focus_and_visibilitychange_visible", async () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const declaration = readonlyDecl();
    const epoch = currentPairingEpoch();
    let viewCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL | Request) => {
        if (String(input).includes("/antigravity/view?")) {
          viewCalls += 1;
          return jsonResponse(readonlyDecl());
        }
        throw new Error("unexpected fetch");
      })
    );

    renderHook(() => useControlView(declaration, epoch, noopExpire));
    await flushMicrotasks();
    expect(viewCalls).toBe(1);

    // 当前实现 focus 只清 blurred 标记不重取，visibilitychange 直接 invalidate 不重取
    await act(async () => {
      fireVisibility();
      await Promise.resolve();
    });
    await flushMicrotasks();
    expect(viewCalls, "visibilitychange(visible) 应立即重取 /view").toBeGreaterThan(1);

    const beforeFocus = viewCalls;
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      await Promise.resolve();
    });
    await flushMicrotasks();
    expect(viewCalls, "window focus 应立即重取 /view").toBeGreaterThan(beforeFocus);
  });

  it("agy_r4_t07_useControlView_keeps_8s_timeout_abort", async () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const declaration = readonlyDecl();
    const epoch = currentPairingEpoch();
    const signals: AbortSignal[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((_input: string | URL | Request, init?: RequestInit) => {
        const signal = init?.signal as AbortSignal;
        signals.push(signal);
        return new Promise<Response>((_resolve, reject) => {
          signal.addEventListener("abort", () =>
            reject(new DOMException("The operation was aborted.", "AbortError"))
          );
        });
      })
    );

    const { result } = renderHook(() => useControlView(declaration, epoch, noopExpire));
    await flushMicrotasks();
    expect(signals).toHaveLength(1);
    expect(signals[0].aborted).toBe(false);

    await advance(8000);
    expect(signals[0].aborted, "8 秒请求超时必须 abort 在途请求").toBe(true);
    expect(result.current.control).toBeUndefined();
  });

  it("agy_r4_t07_useControlView_clears_timer_and_ignores_old_response_on_unmount_or_target_change", async () => {
    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const epoch = currentPairingEpoch();
    const callsBySession: Record<string, number> = {};
    const resolvers: Array<{ sid: string; resolve: (r: Response) => void }> = [];

    vi.stubGlobal(
      "fetch",
      vi.fn((input: string | URL | Request) => {
        const url = new URL(String(input), "https://local.test");
        const reqSid = url.searchParams.get("session_id") ?? "";
        callsBySession[reqSid] = (callsBySession[reqSid] ?? 0) + 1;
        return new Promise<Response>((resolve) => {
          resolvers.push({ sid: reqSid, resolve });
        });
      })
    );

    const first = readonlyDecl({ sessionId: "sid-a" });
    const second = readonlyDecl({ sessionId: "sid-b" });
    const hook = renderHook(
      ({ decl }: { decl: ControlView }) => useControlView(decl, epoch, noopExpire),
      { initialProps: { decl: first } }
    );
    await flushMicrotasks();
    expect(callsBySession["sid-a"]).toBe(1);

    // 切换到新目标 sid-b 并让其成功
    hook.rerender({ decl: second });
    await flushMicrotasks();
    const sidBRes = resolvers.find((r) => r.sid === "sid-b")!;
    await act(async () => {
      sidBRes.resolve(jsonResponse(writableView({ sessionId: "sid-b", binding: "tok-b" })));
      await Promise.resolve();
    });
    await flushMicrotasks();
    expect(hook.result.current.display?.binding).toBe("tok-b");

    // 旧目标 sid-a 的迟到响应返回 writable 也不得覆盖新目标
    const sidARes = resolvers.find((r) => r.sid === "sid-a")!;
    const beforeLate = callsBySession["sid-a"];
    await act(async () => {
      sidARes.resolve(jsonResponse(writableView({ sessionId: "sid-a", binding: "tok-a-late" })));
      await Promise.resolve();
    });
    await flushMicrotasks();
    expect(hook.result.current.display?.sessionId).toBe("sid-b");
    expect(hook.result.current.display?.binding).toBe("tok-b");

    // 推进 60 秒也不得再用旧目标 sid-a 发起请求；随后卸载清理所有 timer
    await advance(60000);
    expect(callsBySession["sid-a"]).toBe(beforeLate);
    hook.unmount();
    await advance(60000);
    expect(callsBySession["sid-a"]).toBe(beforeLate);
  });
});

function fireVisibility(hidden = false) {
  Object.defineProperty(document, "hidden", { value: hidden, configurable: true });
  document.dispatchEvent(new Event("visibilitychange"));
}

it("agy_r6_pc negotiates the current pre-execution view and expires at the original deadline", async () => {
  vi.useFakeTimers();
  const declaration = readonlyDecl();
  const view = writableView({
    phase: "blocked",
    turn: "t1",
    binding: "d-pretool-abc.sig",
    checkScope: "a".repeat(64),
    allowed: ["approve"],
    sendState: "window_busy",
    reason: "decision_pending",
    preToolRemainingMs: 1000,
    operationStatus: {
      approve: { availability: "ready", reasonCode: "ready", recovery: "none", generationRef: "g" },
    },
    pending: {
      id: "item",
      revision: "rev",
      turn: "t1",
      type: "preToolReadFile",
      summary: "read_file",
      questions: [],
      choices: ["approve"],
    },
    preToolFile: { fileName: "demo.txt", startLine: 1, endLine: 2, byteOffset: null },
  });
  const fetchMock = vi.fn(async (_url: string, _init: RequestInit) => jsonResponse(view));
  vi.stubGlobal("fetch", fetchMock);
  const { result } = renderHook(() =>
    useControlView(declaration, currentPairingEpoch(), noopExpire)
  );
  await flushMicrotasks();
  expect(result.current.control?.pending?.type).toBe("preToolReadFile");
  expect(new Headers(fetchMock.mock.calls[0][1].headers).get("X-Tuvis-Pretool")).toBe(
    "read-file-v1"
  );
  await advance(1001);
  expect(result.current.control?.binding).toBeUndefined();
});
