// C08-only 回归：真实 ZCode `kind: "selection"` 写入口必须在写前取权威生效组合，
// 只把本次编辑字段合并进去。陈旧模型起手、宿主已把模型改掉但前端尚未收到投影时，
// 用户**只编辑思考强度**提交，POST 的 model 必须是宿主最新权威值，绝不回写陈旧模型。
//
// 计划 §C08 写前 / R10：读取失败或目标字段冲突时不发旧组合；用测试断言实际
// `kind: "selection"` 载荷，不用终端权限路由或队列可用性代替。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_SESSION_PATH,
  type ActionReceipt,
  type CapabilityView,
  type ConnectionView,
  type ControlAction,
  type QueueView,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import {
  ZCODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  finishSessionOptionOperation,
  isSessionOptionOperationBusy,
  resetSessionOptionOperationsForTests,
} from "@/mobile/session-option-operations";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
beforeEach(() => {
  MockEventSource.reset();
  // C08：选项写 owner 保留到写后回读落地；跨用例清空避免延迟 owner 干扰。
  resetSessionOptionOperationsForTests();
  resetConfirmedHostIdForTests();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const flag = (enabled: boolean) => ({ enabled, reasonCode: enabled ? null : "needs_evidence" });
const caps = (): CapabilityView => ({
  send: flag(true),
  singleSelect: flag(true),
  multiSelect: flag(true),
  freeText: flag(true),
  interrupt: flag(true),
  approvalReply: flag(true),
  model: flag(true),
  thoughtLevel: flag(true),
  queueEdit: flag(false),
  queueNow: flag(false),
  queueResume: flag(false),
});
const connection = (): ConnectionView => ({
  state: "paired",
  generation: GEN,
  reasonCode: null,
  deviceLabel: "Synthetic",
});
const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

const sessionView = (model: string, thought: string, revision: number): SessionView => ({
  sessionId: SID,
  generation: GEN,
  revision,
  ready: true,
  pending: [],
  control: { activeWorks: [] },
  selection: {
    provider: "a",
    model,
    thought,
    models: [
      { modelId: "model-a", thoughtLevels: ["low", "high"] },
      { modelId: "model-b", thoughtLevels: ["low", "high"] },
    ],
  },
  capabilities: caps(),
});

/** 官方队列三态夹具：`known=false` 是「宿主未宣告」的未知，不是空队列。 */
const officialQueue = (known: boolean, items: QueueView["items"] = []): QueueView => ({
  known,
  paused: known ? false : null,
  pauseReason: null,
  items,
  availability: { known, queueEditAllowed: false, sendQueuedNowAllowed: false },
});

const localQueueEmpty = () => ({
  sessionId: SID,
  version: 0,
  autoDrain: true,
  pauseReason: null,
  items: [],
  recoverableEdits: [],
});

describe("C08：真实 Sheet 同时修改模型与模式", () => {
  const view = (
    model = "model-a",
    revision = 12,
    mode: "build" | "plan" = "build"
  ): SessionView => {
    const base = sessionView(model, "high", revision);
    return {
      ...base,
      capabilities: { ...caps(), mode: flag(true) },
      selection: { ...base.selection!, mode: { effectiveMode: mode } },
    };
  };

  async function applyBoth() {
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.model"), {
      target: { value: "model-b" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.collaboration"), {
      target: { value: "plan" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    return sheet;
  }

  function fieldState(sheet: HTMLElement, key: string): string | null {
    return (
      sheet
        .querySelector(`[data-option-key="${key}"] [data-field-state]`)
        ?.getAttribute("data-field-state") ?? null
    );
  }

  it("步间回读挂起时总时限到期并保留待核对选项", async () => {
    vi.stubGlobal("EventSource", undefined);
    let posts = 0;
    const hung = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`))
          return posts > 0 ? hung.promise : json(view());
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          posts++;
          const body = JSON.parse(String(init.body)) as { actionId: string };
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    await screen.findByTestId("session-options-summary");
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const sheet = await applyBoth();
      await waitFor(() => expect(posts).toBe(1));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(11_000);
      });
      expect(within(sheet).getByTestId("session-options-apply").textContent).not.toContain(
        i18n.t("mobile.sessionOptions.applying")
      );
      // 逐字段：selection 已发出且步间回读超时 → unknown；mode 尚未发出 → 明确零写。
      expect(fieldState(sheet, "zcode.model")).toBe("unknown");
      expect(fieldState(sheet, "zcode.collaboration")).toBe("failed");
      expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
        i18n.t("mobile.sessionOptions.writeConfirmed")
      );
      expect(within(sheet).getByTestId("session-option-select-zcode.model")).toHaveValue("model-b");
      expect(within(sheet).getByTestId("session-option-select-zcode.collaboration")).toHaveValue(
        "plan"
      );
      expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
      expect(posts).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("首步 selection 被拒绝后不再发送模式 POST", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(view());
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "rejected",
            reasonCode: "invalid_action",
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    const sheet = await applyBoth();
    await waitFor(() => expect(posts).toHaveLength(1));
    await waitFor(() => expect(within(sheet).getByTestId("session-options-status")).toBeVisible());
    await waitFor(() =>
      expect(within(sheet).getByTestId("session-options-apply")).toHaveTextContent(
        i18n.t("mobile.sessionOptions.apply")
      )
    );
    expect(posts.map((action) => action.kind)).toEqual(["selection"]);
  });

  it("写前现读保留宿主新模型时，强度与模式仍可依次生效", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads++;
          if (reads === 1) return json(view());
          const fresh = view("model-b", 13);
          if (posts.some((action) => action.kind === "selection")) fresh.selection!.thought = "low";
          if (posts.some((action) => action.kind === "mode"))
            fresh.selection!.mode = { effectiveMode: "plan" };
          return json(fresh);
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.thought"), {
      target: { value: "low" },
    });
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.collaboration"), {
      target: { value: "plan" },
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await waitFor(() =>
      expect(posts[0]).toMatchObject({ kind: "selection", model: "model-b", thought: "low" })
    );
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
  });

  it("首步回执在连接换代后到达时，旧代会话不得发模式 POST", async () => {
    vi.stubGlobal("EventSource", MockEventSource);
    const posts: ControlAction[] = [];
    const firstReceipt = deferred<Response>();
    let firstId = "";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`))
          return json(view(posts.length ? "model-b" : "model-a", posts.length ? 13 : 12));
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          firstId = body.actionId;
          if (posts.length === 1) return firstReceipt.promise;
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    await applyBoth();
    await waitFor(() => expect(posts).toHaveLength(1));
    await act(async () => {
      MockEventSource.latest().emit("connection", {
        seq: 1,
        generation: GEN + 1,
        sessionId: null,
        kind: "connection",
        data: { ...connection(), generation: GEN + 1 },
      });
    });
    await act(async () => {
      firstReceipt.resolve(
        json({
          actionId: firstId,
          sessionId: SID,
          generation: GEN,
          state: "confirmed",
          reasonCode: null,
        } satisfies ActionReceipt)
      );
    });
    await act(async () => {});
    expect(posts.map((action) => action.kind)).toEqual(["selection"]);
  });

  it("重复 SSE 动作回执与面板读回并发时，每步仍须取得有效读回", async () => {
    vi.stubGlobal("EventSource", MockEventSource);
    const posts: ControlAction[] = [];
    const firstReceipt = deferred<Response>();
    let firstId = "";
    const readsByPhase = [0, 0, 0];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          const phase = Math.min(posts.length, 2);
          readsByPhase[phase]++;
          const snapshot = view(phase ? "model-b" : "model-a", 12 + phase);
          if (phase === 2) snapshot.selection!.mode = { effectiveMode: "plan" };
          return json(snapshot);
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          if (posts.length === 1) {
            firstId = body.actionId;
            return firstReceipt.promise;
          }
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    await applyBoth();
    await waitFor(() => expect(posts).toHaveLength(1));
    await act(async () => {
      const frame = {
        generation: GEN,
        sessionId: SID,
        kind: "action",
        data: { actionId: firstId, state: "confirmed" },
      };
      MockEventSource.latest().emit("action", { ...frame, seq: 1 });
      MockEventSource.latest().emit("action", { ...frame, seq: 2 });
    });
    const readsBeforeReceipt = readsByPhase[1];
    await act(async () => {
      firstReceipt.resolve(
        json({
          actionId: firstId,
          sessionId: SID,
          generation: GEN,
          state: "confirmed",
          reasonCode: null,
        } satisfies ActionReceipt)
      );
    });
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
    await waitFor(() => expect(readsByPhase[2]).toBeGreaterThanOrEqual(1));
    // 回执前的 SSE GET 不计入首步回执后的有效读回。
    expect(readsByPhase[1] - readsBeforeReceipt).toBeGreaterThanOrEqual(1);
    await waitFor(() =>
      expect(screen.getByTestId("session-options-summary")).toHaveTextContent(
        i18n.t("mobile.zcodeControl.modePlan")
      )
    );
  });

  it("首步确认后须先完成其写后回读再发送模式 POST", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    const readback = deferred<Response>();
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads += 1;
          if (posts.length === 1) return readback.promise;
          return json(posts.length > 0 ? view("model-b", 13) : view());
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    await applyBoth();
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection"]));
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(3));
    expect(posts).toHaveLength(1);
    await act(async () => {
      readback.resolve(json(view("model-b", 13)));
    });
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
  });

  it("末读断网：步间已证实的 selection 字段保 confirmed，mode 待核对，面板不得称已生效", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads += 1;
          // #1 首拍 / #2 selection 写前现读 → 本地基线 build；
          // #3 步间回读 → selection 目标已生效（mode 仍 build）；
          // #4+ 终态回读 → 断网（无权威证据）。
          if (reads >= 4) return new Response("boom", { status: 500 });
          if (reads === 3) return json(view("model-b", 13));
          return json(view());
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    const sheet = await applyBoth();
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(4));
    await within(sheet).findByTestId("session-options-status");

    // 逐字段：步间已独立证实的 selection 三元组保住 confirmed；mode 只有终态读
    // 且末读断网 → unknown（绝不因同批其它字段而全部降级）。
    expect(fieldState(sheet, "zcode.model")).toBe("confirmed");
    expect(fieldState(sheet, "zcode.collaboration")).toBe("unknown");
    expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled();
    expect(within(sheet).getByTestId("session-options-status")).not.toHaveTextContent(
      i18n.t("mobile.sessionOptions.writeConfirmed")
    );
    // 面板与 Sheet 同步：不得显示「已生效」。
    const panelStatus = await screen.findByTestId("zcode-action-status");
    expect(panelStatus).toHaveAttribute("data-action-state", "unknown");
    expect(panelStatus).not.toHaveTextContent(i18n.t("mobile.zcodeControl.statusConfirmed"));
    expect(posts).toHaveLength(2);
  });

  it("整批单 owner：mode POST 在途时 ready GET 落地，竞争入口仍取不到写权", async () => {
    vi.stubGlobal("EventSource", MockEventSource);
    const posts: ControlAction[] = [];
    const modePost = deferred<Response>();
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads += 1;
          if (reads === 3) return json(view("model-b", 13));
          // SSE action 帧触发的 refresh（#4）与终态回读（#5+）都读到更高 revision、
          // mode 已生效：任何一次落地都不得释放整批 owner。
          if (reads >= 4) return json(view("model-b", 14, "plan"));
          return json(view());
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          if (posts.length === 2) return modePost.promise;
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    await applyBoth();
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
    // 第二步在途：另一个 ready GET（SSE action 帧 → refresh）落地。
    await act(async () => {
      MockEventSource.latest().emit("action", {
        seq: 1,
        generation: GEN,
        sessionId: SID,
        kind: "action",
        data: { actionId: "sse-correction", state: "confirmed" },
      });
    });
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(4));
    // 整批 owner 仍是生产 Apply 持有的那个：竞争入口拿不到写权。
    expect(beginSessionOptionOperation(SID, ZCODE_OPERATION_CHANNEL)).toBeNull();
    await act(async () => {
      modePost.resolve(
        json({
          actionId: "mode-2",
          sessionId: SID,
          generation: GEN,
          state: "confirmed",
          reasonCode: null,
        })
      );
    });
    // 收口后 owner 才释放（可再次取得）。
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, ZCODE_OPERATION_CHANNEL)).toBe(false)
    );
    const owner = beginSessionOptionOperation(SID, ZCODE_OPERATION_CHANNEL);
    expect(owner).not.toBeNull();
    finishSessionOptionOperation(owner!);
  });

  it.each(["read_failed", "drifted"] as const)(
    "mode 写前现读%s：零 mode POST，字段待核对",
    async (kind) => {
      vi.stubGlobal("EventSource", undefined);
      const posts: ControlAction[] = [];
      let reads = 0;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url === ZCODE_CONNECTION_PATH) return json(connection());
          if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
            reads += 1;
            if (reads === 1) return json(view());
            // mode-only Apply 的写前现读：读取失败或宿主 mode 已漂移（plan），
            // 本地基线是 build —— 两者都不得产生 mode POST。
            if (kind === "read_failed") return new Response("boom", { status: 500 });
            return json(view(undefined, 12, "plan"));
          }
          if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
          if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
            const body = JSON.parse(String(init.body)) as {
              actionId: string;
              action: ControlAction;
            };
            posts.push(body.action);
            return json({
              actionId: body.actionId,
              sessionId: SID,
              generation: GEN,
              state: "confirmed",
              reasonCode: null,
            } satisfies ActionReceipt);
          }
          throw new Error(`unexpected fetch: ${url}`);
        })
      );
      render(<ZcodeControlPanel sessionId={SID} />);
      const shell = await screen.findByTestId("zcode-control-panel");
      await waitFor(() =>
        expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
      );
      fireEvent.click(within(shell).getByTestId("session-options-summary"));
      const sheet = await screen.findByTestId("session-options-sheet");
      fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.collaboration"), {
        target: { value: "plan" },
      });
      fireEvent.click(within(sheet).getByTestId("session-options-apply"));
      await within(sheet).findByTestId("session-options-status");
      expect(posts).toHaveLength(0);
      // 写前现读失败/漂移 = mode POST 未发出：明确零写，不显示未知、不留待核对。
      expect(fieldState(sheet, "zcode.collaboration")).toBe("failed");
      expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("未提交");
      expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull();
    }
  );

  it("显式核对：旧值不清锁，逐字段命中目标才清，核对本身零 POST", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    let reads = 0;
    /** 核对读到的宿主 mode：先是旧值 build（未决目标是 plan），后是目标 plan。 */
    let recheckMode: "build" | "plan" = "build";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads += 1;
          // #1 首拍 / #2 selection 写前现读 → 本地基线 model-a + build。
          if (reads <= 2) return json(view());
          if (reads === 3) return json(view("model-b", 13));
          // #4 = 末读：断网（mode 只剩未证实 → 待核对）。
          if (reads === 4) return new Response("boom", { status: 500 });
          // 显式核对只 GET：读到旧值或目标值都由同一个权威视图给出。
          return json(view("model-b", 14, recheckMode));
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as {
            actionId: string;
            action: ControlAction;
          };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} />);
    const sheet = await applyBoth();
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection", "mode"]));
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(4));
    await within(sheet).findByTestId("session-options-status");
    expect(fieldState(sheet, "zcode.collaboration")).toBe("unknown");
    await waitFor(() =>
      expect(screen.getByTestId("zcode-action-status")).toHaveAttribute(
        "data-action-state",
        "unknown"
      )
    );
    await waitFor(() =>
      expect(isSessionOptionOperationBusy(SID, ZCODE_OPERATION_CHANNEL)).toBe(false)
    );

    // 旧值：核对读到宿主仍是 build ≠ 未决目标 plan → 不得清锁，也不得新增 POST。
    recheckMode = "build";
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(5));
    await act(async () => {});
    expect(within(sheet).getByTestId("session-options-recheck")).toBeInTheDocument();
    expect(fieldState(sheet, "zcode.collaboration")).toBe("unknown");
    expect(screen.getByTestId("zcode-action-status")).toHaveAttribute(
      "data-action-state",
      "unknown"
    );
    expect(posts).toHaveLength(2);

    // 目标命中：核对读到 mode=plan → 解锁；核对过程零新增 POST。
    recheckMode = "plan";
    await waitFor(() => expect(within(sheet).getByTestId("session-options-recheck")).toBeEnabled());
    fireEvent.click(within(sheet).getByTestId("session-options-recheck"));
    await waitFor(() => expect(within(sheet).queryByTestId("session-options-recheck")).toBeNull());
    expect(screen.getByTestId("zcode-action-status")).toHaveAttribute(
      "data-action-state",
      "confirmed"
    );
    expect(posts).toHaveLength(2);
  });

  it("Apply 中换宿主：冻结绑定失效，不再发第二个 POST", async () => {
    rememberConfirmedHostId("host-A");
    const posts: ControlAction[] = [];
    const stepRead = deferred<Response>();
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          reads += 1;
          if (reads === 3) return stepRead.promise;
          if (reads >= 4) return json(view("model-b", 14, "plan"));
          return json(view());
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as {
            actionId: string;
            action: ControlAction;
          };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} expectedHostId="host-A" />);
    const sheet = await applyBoth();
    await waitFor(() => expect(posts.map((action) => action.kind)).toEqual(["selection"]));
    // selection POST 已发出；步间回读在途时换宿主。
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(3));
    await act(async () => {
      rememberConfirmedHostId("host-B");
    });
    await act(async () => {
      stepRead.resolve(json(view("model-b", 13)));
    });
    await act(async () => {});
    // 冻结绑定失效：不再发 mode POST；已发出的 selection 结果不可归新目标。
    expect(posts).toHaveLength(1);
    expect(fieldState(sheet, "zcode.model")).toBe("unknown");
    expect(fieldState(sheet, "zcode.collaboration")).toBe("failed");
  });

  it("宿主绑定失效：Apply 零 POST 且明确未提交", async () => {
    rememberConfirmedHostId("host-A");
    const posts: ControlAction[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(view());
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as {
            actionId: string;
            action: ControlAction;
          };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(<ZcodeControlPanel sessionId={SID} expectedHostId="host-A" />);
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    fireEvent.change(within(sheet).getByTestId("session-option-select-zcode.collaboration"), {
      target: { value: "plan" },
    });
    // 写前宿主确认失效：冻结绑定不再成立 → 只读可继续，写一律零 POST。
    act(() => {
      rememberConfirmedHostId("");
    });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));
    await within(sheet).findByTestId("session-options-status");
    expect(posts).toHaveLength(0);
    expect(fieldState(sheet, "zcode.collaboration")).toBe("failed");
    expect(within(sheet).getByTestId("session-options-status")).toHaveTextContent("未提交");
  });
});

describe("C08：真实 selection POST 以写前权威回读的新模型为基线", () => {
  it("陈旧模型起手、宿主已换模型后只改强度：selection POST 带新模型不带旧模型", async () => {
    // 权威变化不会被事件推送，只能靠写入口写前现读拿到。
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    // 宿主权威视图：首次 GET 是陈旧 M0，之后宿主已把模型改成 M1。
    // 前端状态仍停在 M0；写前必须现读权威组合，不能用本地记忆拼完整三元组。
    let hostModel = "model-a";
    let sessionGetCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          sessionGetCount += 1;
          return json(sessionView(hostModel, "high", 12));
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) {
          return json({
            sessionId: SID,
            version: 0,
            autoDrain: true,
            pauseReason: null,
            items: [],
            recoverableEdits: [],
          });
        }
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "accepted",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
      })
    );

    render(<ZcodeControlPanel sessionId={SID} />);

    // 陈旧模型 M0 起手：当前下拉显示 model-a。
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    expect(sessionGetCount).toBe(1);

    // 宿主权威视图已把模型换成 M1（前端还没有收到任何投影更新）。
    hostModel = "model-b";

    // 打开会话选项 Sheet：草案以陈旧模型 M0 为基线。
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");

    // 只编辑思考强度：high -> low，不动模型。
    const thought = within(sheet).getByTestId(
      "session-option-select-zcode.thought"
    ) as HTMLSelectElement;
    fireEvent.change(thought, { target: { value: "low" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    await waitFor(() => expect(posts.length).toBeGreaterThan(0));
    const selectionPost = posts.find((action) => action.kind === "selection");
    expect(selectionPost).toBeDefined();
    // 关键断言：真正的 selection POST 必须带宿主最新权威模型 model-b，绝不回写陈旧 model-a。
    expect(selectionPost).toMatchObject({
      kind: "selection",
      sessionId: SID,
      generation: GEN,
      model: "model-b",
      thought: "low",
    });
  });

  it("迟到的 r12 GET 在 r13 SSE 落地后返回：旧组合不得产生 selection POST", async () => {
    // 用可驱动的 SSE 投 r13 权威帧；r12 的 GET 故意挂起，等 r13 落地后才返回。
    vi.stubGlobal("EventSource", MockEventSource);

    const posts: ControlAction[] = [];
    const deferredGet = deferred<Response>();
    let sessionGetCount = 0;

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          sessionGetCount += 1;
          // 第 2 次会话 GET（刷新）故意挂起：它代表 r12 的陈旧快照，
          // 但在 r13 SSE 落地后才返回——必须被有序读门作废。
          if (sessionGetCount === 2) return deferredGet.promise;
          // 其余（首拍 + 写前现读）返回 r12 的陈旧组合 model-a / high。
          return json(sessionView("model-a", "high", 12));
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) {
          return json({
            sessionId: SID,
            version: 0,
            autoDrain: true,
            pauseReason: null,
            items: [],
            recoverableEdits: [],
          });
        }
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as { actionId: string; action: ControlAction };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "accepted",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
      })
    );

    render(<ZcodeControlPanel sessionId={SID} />);

    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    expect(sessionGetCount).toBe(1);

    // 触发一次刷新 GET（resync），让它挂起在 r12 快照上。
    await act(async () => {
      MockEventSource.latest().emit("resync", { seq: 1 });
    });
    await waitFor(() => expect(sessionGetCount).toBe(2));

    // r13 SSE 帧落地：宿主权威组合已换成 model-b（更高 revision）。
    await act(async () => {
      MockEventSource.latest().emit("session", {
        seq: 2,
        generation: GEN,
        sessionId: SID,
        kind: "session",
        data: sessionView("model-b", "high", 13),
      });
    });
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-b")
    );

    // 迟到的 r12 GET 现在才返回：不得把 r13 权威视图倒退回 r12。
    await act(async () => {
      deferredGet.resolve(json(sessionView("model-a", "high", 12)));
    });

    // 打开选项 Sheet，只编辑思考强度 high -> low（不动模型）。
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const thought = within(sheet).getByTestId(
      "session-option-select-zcode.thought"
    ) as HTMLSelectElement;
    fireEvent.change(thought, { target: { value: "low" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    // 给在途写一条微任务机会；陈旧 r12 基线绝不允许发出 selection POST。
    await act(async () => {});
    const selectionPosts = posts.filter((action) => action.kind === "selection");
    expect(selectionPosts).toHaveLength(0);
  });

  it("写前权威回读失败：零 selection POST、冻结原因可见且可重新核对", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    let sessionGetCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          sessionGetCount += 1;
          // 首拍给出可用组合；写前现读（第 2 次及之后）失败：不得拿本地旧组合凑数。
          if (sessionGetCount === 1) return json(sessionView("model-a", "high", 12));
          return new Response("boom", { status: 500 });
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as {
            actionId: string;
            action: ControlAction;
          };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "accepted",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
      })
    );

    render(<ZcodeControlPanel sessionId={SID} />);
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    expect(sessionGetCount).toBe(1);

    // 真实入口：Sheet 只改思考强度 high -> low，点 Apply。
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const thought = within(sheet).getByTestId(
      "session-option-select-zcode.thought"
    ) as HTMLSelectElement;
    fireEvent.change(thought, { target: { value: "low" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    // 写前现读确实发出（第 2 次会话 GET），但**零 selection POST**。
    await waitFor(() => expect(sessionGetCount).toBeGreaterThanOrEqual(2));
    const status = await within(sheet).findByTestId("session-options-status");
    // 读取失败必须明确为「结果未知」，不得静默当成功，也不冒充「修改失败」。
    expect(status).toHaveTextContent(i18n.t("mobile.sessionOptions.writeUnknown"));
    // 未卡死：重新核对可用、表单控件恢复、Apply 已退出「应用中」。
    const recheck = within(sheet).getByTestId("session-options-recheck");
    await waitFor(() => expect(recheck).toBeEnabled());
    expect(thought).toBeEnabled();
    const apply = within(sheet).getByTestId("session-options-apply");
    expect(apply).toHaveTextContent(i18n.t("mobile.sessionOptions.apply"));
    expect(apply.textContent).not.toContain(i18n.t("mobile.sessionOptions.applying"));
    // 冻结原因面必须可见，`data-reason-code` 是冻结码本身（非空）。
    const reason = await screen.findByTestId("zcode-control-reason");
    expect(reason.getAttribute("data-reason-code")).toBeTruthy();
    // 失败不伪造回执，且没有任何 selection POST 发出。
    expect(screen.queryByTestId("zcode-action-status")).toBeNull();
    expect(posts.filter((action) => action.kind === "selection")).toHaveLength(0);
  });

  it("官方队列在写后回读中变为未知：confirmed 设置回执不被降格，队列面独立保持未知", async () => {
    vi.stubGlobal("EventSource", undefined);
    const posts: ControlAction[] = [];
    const queueRefresh = deferred<Response>();
    let sessionGetCount = 0;
    const knownQueue = officialQueue(true, [
      {
        inputId: "queue-item-1",
        text: "已排队的一条",
        position: 0,
        kind: "sendText",
        dispatchState: "queued",
        hasAttachments: false,
      },
    ]);
    const unknownQueue = officialQueue(false);

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH) return json(connection());
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          sessionGetCount += 1;
          // 首拍与写前现读都是「可用 selection + 已知队列」。
          if (sessionGetCount <= 2) {
            return json({ ...sessionView("model-a", "high", 12), queue: knownQueue });
          }
          // 写后有序回读故意挂起：先让 confirmed 回执落地，再投队列未知。
          if (sessionGetCount === 3) return queueRefresh.promise;
          return json({ ...sessionView("model-a", "low", 13), queue: unknownQueue });
        }
        if (url.startsWith("/m/api/v1/zcode/local-queue?")) return json(localQueueEmpty());
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as {
            actionId: string;
            action: ControlAction;
          };
          posts.push(body.action);
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "confirmed",
            reasonCode: null,
          } satisfies ActionReceipt);
        }
        throw new Error(`unexpected fetch: ${url} ${init?.method ?? "GET"}`);
      })
    );

    render(<ZcodeControlPanel sessionId={SID} />);
    const shell = await screen.findByTestId("zcode-control-panel");
    await waitFor(() =>
      expect(within(shell).getByTestId("session-options-summary")).toHaveTextContent("model-a")
    );
    // 队列面初始已知：官方队列根节点存在（与「未知」形成前置对照）。
    await waitFor(() => expect(screen.getByTestId("zcode-queue")).toBeVisible());

    // 真实入口：Sheet 改 thought high -> low，Apply。
    fireEvent.click(within(shell).getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    const thought = within(sheet).getByTestId(
      "session-option-select-zcode.thought"
    ) as HTMLSelectElement;
    fireEvent.change(thought, { target: { value: "low" } });
    fireEvent.click(within(sheet).getByTestId("session-options-apply"));

    // 一次真实 selection POST，回执 confirmed。
    await waitFor(() =>
      expect(posts.filter((action) => action.kind === "selection")).toHaveLength(1)
    );
    const actionStatus = await screen.findByTestId("zcode-action-status");
    await waitFor(() => expect(actionStatus).toHaveAttribute("data-action-state", "confirmed"));
    expect(actionStatus).toHaveTextContent(i18n.t("mobile.zcodeControl.statusConfirmed"));
    // 写后回读仍在途：队列面保持已知。
    await waitFor(() => expect(sessionGetCount).toBeGreaterThanOrEqual(3));
    expect(screen.getByTestId("zcode-queue")).toBeVisible();

    // 写后回读落地：设置已确认，但官方队列宣告未知（不是空队列）。
    await act(async () => {
      queueRefresh.resolve(json({ ...sessionView("model-a", "low", 13), queue: unknownQueue }));
    });

    // 队列面独立：未知 ≠ 空，绝不渲染成「空队列」。官方队列面板对
    // `known !== true` 按三态契约直接不渲染（没有 error 节点可断言），
    // 因此这里断言队列根节点消失且不冒充空队列，而不是把未知塞进设置面。
    await waitFor(() => expect(screen.queryByTestId("zcode-queue")).toBeNull());
    expect(screen.queryByText(/空队列/)).toBeNull();
    // 设置面：动作回执仍是 confirmed，不被队列未知清掉/降格。
    expect(screen.getByTestId("zcode-action-status")).toHaveAttribute(
      "data-action-state",
      "confirmed"
    );
    // 选项槽的回读结论同样必须是已生效：队列未知不是设置回读失败。
    const sheetStatus = within(sheet).getByTestId("session-options-status");
    expect(sheetStatus).toHaveTextContent(i18n.t("mobile.sessionOptions.writeConfirmed"));
    expect(sheetStatus).not.toHaveTextContent(i18n.t("mobile.sessionOptions.writeAccepted"));
  });
});
