// C07 队列动作查账的边界回归（独立文件，避免与并行用例争用同一文件）。
//
// 覆盖 C07QueueActionReadOnlyReconcile 之外的五个缺口：
// 1. action GET 自身耗时 4 秒（> 3 秒队列轮询）时，同动作仍必须最终收敛；
// 2. 同一 actionId 最多只允许一个在途 GET /codex/action（轮询不得叠发）；
// 3. 卸载或换配对代际时，在途 action GET 必须被取消（AbortSignal）；
// 4. accepted / rejected / cancelled 各有跨卸载重挂仍可见的终态，且收敛不得
//    误清等待期间新写的草稿；
// 5. 畸形队列响应不得把更早发出的合法快照判为过期（不能提前推进 applied 序号）。
//
// 生产接线与既有 C07 用例同口径：真实 workspace store + useSyncExternalStore
// harness 模拟 SessionDetail → MessageComposer；fetch 按 URL 分路，只读核对只走
// GET /codex/action?action_id=，任何 mutation 都会被记录并断言。
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type {
  ActionReceipt,
  CodexActionState,
  CodexActionView,
  CodexQueueView,
} from "@/mobile/codexIpcApi";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  resetPairingEpochForTests();
});

const WORKSPACE_KEY = "https://test-host|codex:sess-c07-hardening";

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status });
}

function queueView(actions: CodexActionView[] = []): CodexQueueView {
  return { actions, blockedReasonCode: null };
}

function actionView(
  actionId: string,
  state: CodexActionState,
  over: Partial<CodexActionView> = {}
): CodexActionView {
  const stage: CodexActionView["stage"] =
    state === "queued" ? "queued" : state === "reserved" ? "dispatching" : "settled";
  return {
    actionId,
    state,
    position: state === "queued" ? 1 : null,
    receipt: null,
    stage,
    ...over,
  };
}

function receiptFor(actionId: string, delivery: ActionReceipt["delivery"]): ActionReceipt {
  return {
    actionId,
    delivery,
    route: "desktop_ipc",
    turnId: delivery === "accepted" ? "turn-c07-hardening" : null,
    envelopeId: null,
    reasonCode: null,
  };
}

function sendInfo() {
  return {
    injectable: true,
    channels: ["headless_codex_queue"],
    visibility: "realtime" as const,
  };
}

function WorkspaceComposer({ store }: { store: WorkspaceStore }) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(WORKSPACE_KEY, onChange),
    [store]
  );
  const getSnapshot = useCallback(() => store.get(WORKSPACE_KEY), [store]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  const workspaceSendBinding = useMemo(() => bindWorkspaceSend(store, WORKSPACE_KEY), [store]);
  return (
    <MessageComposer
      expectedHostId="test-host"
      workspaceSendBinding={workspaceSendBinding}
      session={{ id: "sess-c07-hardening", agentType: "codex" }}
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(WORKSPACE_KEY, value)}
      onClearSubmittedDraft={(submittedVersion) =>
        store.clearDraftIfVersion(WORKSPACE_KEY, submittedVersion)
      }
      attachments={state.attachments}
      attachmentVersion={state.attachmentVersion}
      onAttachmentsChange={(value) => store.setAttachments(WORKSPACE_KEY, value)}
      onClearSubmittedAttachments={(ids) => store.clearSubmittedAttachments(WORKSPACE_KEY, ids)}
      pendingSend={state.pendingSend}
      sendOutcome={state.sendOutcome}
      onPendingSendChange={(pending) => store.setPendingSend(WORKSPACE_KEY, pending)}
    />
  );
}

interface DeferredResponse {
  promise: Promise<Response>;
  resolve: (response: Response) => void;
  reject: (reason: unknown) => void;
}

function deferredResponse(): DeferredResponse {
  let resolve!: (response: Response) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<Response>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface ActionRead {
  actionId: string;
  method: string;
  pathname: string;
  signal: AbortSignal | null | undefined;
}

let actionReads: ActionRead[];
let queueReads: string[];
let sendPosts: Array<Record<string, unknown>>;
let mutationPaths: string[];
let queueResponder: () => Response | Promise<Response>;
let actionResponder: (
  actionId: string,
  signal: AbortSignal | null | undefined
) => Response | Promise<Response>;

function installFetch(): void {
  actionReads = [];
  queueReads = [];
  sendPosts = [];
  mutationPaths = [];
  queueResponder = () => json(queueView());
  actionResponder = (actionId) => json(actionView(actionId, "unknown"));

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const parsed = new URL(url, "http://localhost");
    if (method !== "GET") mutationPaths.push(parsed.pathname);

    if (parsed.pathname === "/m/api/v1/channel") {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    if (parsed.pathname === "/m/api/v1/codex/action") {
      const actionId = parsed.searchParams.get("action_id") ?? "";
      const signal = init?.signal;
      actionReads.push({ actionId, method, pathname: parsed.pathname, signal });
      return actionResponder(actionId, signal);
    }
    if (parsed.pathname === "/m/api/v1/codex/action/verify") {
      throw new Error("C07：队列对账不得调用 action/verify");
    }
    if (parsed.pathname === "/m/api/v1/codex/action/manual-resume") {
      throw new Error("C07：队列对账不得创建后继动作");
    }
    if (parsed.pathname === "/m/api/v1/codex/queue") {
      queueReads.push(parsed.pathname);
      return queueResponder();
    }
    if (parsed.pathname === "/m/api/v1/session-send-info") {
      return json(sendInfo());
    }
    if (parsed.pathname === "/m/api/v1/session-send/guarded" && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      sendPosts.push(body);
      return json({ status: "codex_queued", actionId: body.actionId, position: 1 });
    }
    if (parsed.pathname === "/m/api/v1/session-approve-options") {
      return json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    }
    if (parsed.pathname === "/m/api/v1/session-question") {
      return json({ available: false, questions: [] });
    }
    if (parsed.pathname === "/m/api/v1/session-queue/guarded") {
      return json({ hostId: "test-host", items: [] });
    }
    if (parsed.pathname === "/m/api/v1/session-files") {
      return json({ files: [], truncated: false });
    }
    throw new Error(`C07 边界用例 unexpected fetch: ${url} ${method}`);
  });
  vi.stubGlobal("fetch", fetchMock);
}

async function flushAsync(): Promise<void> {
  for (let i = 0; i < 12; i += 1) {
    await act(async () => {
      // T05：持久发送槽是 IndexedDB 事务（fake-indexeddb 用 macrotask 调度）。
      // 只等 microtask 会让「认领提交 → POST」永远不落地；fake timers 下推进
      // 1ms 排空即时任务（0ms 不会点火 setImmediate），真实计时器下让出 macrotask。
      if (vi.isFakeTimers()) await vi.advanceTimersByTimeAsync(1);
      else await new Promise<void>((resolve) => setTimeout(resolve, 0));
    });
  }
}

async function mountComposer(store: WorkspaceStore) {
  const view = render(<WorkspaceComposer store={store} />);
  await screen.findByTestId("composer-input");
  await flushAsync();
  return view;
}

async function sendMessage(text: string): Promise<void> {
  const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
  await act(async () => {
    fireEvent.change(input, { target: { value: text } });
  });
  await flushAsync();
  fireEvent.click(screen.getByTestId("composer-send"));
  await flushAsync();
}

async function tickQueuePoll(ms = 3000): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
  await flushAsync();
}

function queuedChip() {
  return screen.queryByTestId("send-receipt-codex-queued");
}

function sentActionId(index: number): string {
  const actionId = sendPosts[index]?.actionId;
  expect(typeof actionId).toBe("string");
  return String(actionId);
}

function expectNoRetryOrMutation() {
  expect(sendPosts).toHaveLength(1);
  expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
}

describe("C07 边界：慢 action GET 与在途唯一", () => {
  it("action GET 持续 4 秒（大于 3 秒轮询）时仍最终收敛，零重发", async () => {
    installFetch();
    actionResponder = (actionId) =>
      new Promise<Response>((resolve) => {
        setTimeout(
          () =>
            resolve(
              json(
                actionView(actionId, "accepted", {
                  receipt: receiptFor(actionId, "accepted"),
                })
              )
            ),
          4000
        );
      });
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("慢核对消息");
    const actionId = sentActionId(0);
    expect(queuedChip()).not.toBeNull();

    // 以 1 秒步进推进 15 秒：期间会跨过多个 3 秒轮询窗，慢 action GET 才返回。
    for (let i = 0; i < 15 && queuedChip() !== null; i += 1) {
      await tickQueuePoll(1000);
    }

    expect(queuedChip()).toBeNull();
    expect(actionReads.length).toBeGreaterThan(0);
    expect(actionReads.every((read) => read.actionId === actionId)).toBe(true);
    expect(actionReads.every((read) => read.method === "GET")).toBe(true);
    expectNoRetryOrMutation();
  });

  it("同一 actionId 最多只有一个在途 GET /codex/action", async () => {
    installFetch();
    const pending: Array<{ resolve: (response: Response) => void }> = [];
    let inFlight = 0;
    let maxInFlight = 0;
    actionResponder = () => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      return new Promise<Response>((resolve) => {
        pending.push({
          resolve: (response) => {
            inFlight -= 1;
            resolve(response);
          },
        });
      });
    };
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("单飞核对");
    const actionId = sentActionId(0);

    await tickQueuePoll(3000);
    expect(actionReads).toHaveLength(1);
    expect(maxInFlight).toBe(1);

    // 第二个轮询窗到来时第一个查询仍在途：不得再叠发同动作查询。
    await tickQueuePoll(3000);
    expect(actionReads).toHaveLength(1);
    expect(maxInFlight).toBe(1);

    await act(async () => {
      pending[0].resolve(
        json(actionView(actionId, "accepted", { receipt: receiptFor(actionId, "accepted") }))
      );
    });
    await flushAsync();

    expect(queuedChip()).toBeNull();
    expectNoRetryOrMutation();
  });
});

describe("C07 边界：在途查询随卸载/换配对取消", () => {
  it("卸载时取消在途 action GET，迟到结果不改变任何状态", async () => {
    installFetch();
    const gate = deferredResponse();
    actionResponder = () => gate.promise;
    const store = createWorkspaceStore();
    const view = await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("卸载取消核对");
    const actionId = sentActionId(0);

    await tickQueuePoll();
    expect(actionReads).toHaveLength(1);
    const signal = actionReads[0].signal;
    expect(signal).toBeDefined();

    view.unmount();
    await flushAsync();
    expect(signal?.aborted).toBe(true);

    await act(async () => {
      gate.resolve(
        json(actionView(actionId, "accepted", { receipt: receiptFor(actionId, "accepted") }))
      );
    });
    await flushAsync();
    expectNoRetryOrMutation();
  });

  it("换配对代际时取消在途 action GET", async () => {
    installFetch();
    const gate = deferredResponse();
    actionResponder = () => gate.promise;
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("换配对取消核对");
    sentActionId(0);

    await tickQueuePoll();
    expect(actionReads).toHaveLength(1);
    const signal = actionReads[0].signal;
    expect(signal).toBeDefined();

    await act(async () => {
      advancePairingEpoch();
    });
    // 配对代际通知后允许一次常规重渲染（store 更新）落地 abort cleanup。
    await act(async () => {
      store.setDraft(WORKSPACE_KEY, "换配对后的新稿");
    });
    await flushAsync();
    expect(signal?.aborted).toBe(true);
  });
});

describe("C07 边界：终态跨卸载重挂持久可见", () => {
  function terminalVisible(state: CodexActionState): boolean {
    if (state === "accepted") return screen.queryByTestId("send-receipt-codex-accepted") !== null;
    if (state === "rejected") return screen.queryByTestId("send-receipt-codex-failed") !== null;
    return screen.queryByText(/已取消/) !== null;
  }

  it.each(["accepted", "rejected", "cancelled"] as const)(
    "%s 收敛后终态跨卸载重挂仍可见",
    async (state) => {
      installFetch();
      actionResponder = (actionId) =>
        json(
          actionView(actionId, state, {
            receipt:
              state === "accepted"
                ? receiptFor(actionId, "accepted")
                : state === "rejected"
                  ? receiptFor(actionId, "rejected")
                  : null,
          })
        );
      const store = createWorkspaceStore();
      const first = await mountComposer(store);
      vi.useFakeTimers();
      await sendMessage("终态原稿");
      sentActionId(0);
      expect(queuedChip()).not.toBeNull();

      await tickQueuePoll();

      expect(terminalVisible(state)).toBe(true);
      expect(queuedChip()).toBeNull();

      first.unmount();
      vi.useRealTimers();
      await flushAsync();
      await mountComposer(store);

      expect(terminalVisible(state)).toBe(true);
      expect(queuedChip()).toBeNull();
      expectNoRetryOrMutation();
    }
  );
});

describe("C07 边界：终态收敛不误清新草稿", () => {
  it.each(["accepted", "rejected", "cancelled"] as const)(
    "%s 收敛不误清等待期间新写的草稿",
    async (state) => {
      installFetch();
      actionResponder = (actionId) =>
        json(
          actionView(actionId, state, {
            receipt:
              state === "accepted"
                ? receiptFor(actionId, "accepted")
                : state === "rejected"
                  ? receiptFor(actionId, "rejected")
                  : null,
          })
        );
      const store = createWorkspaceStore();
      await mountComposer(store);
      vi.useFakeTimers();
      await sendMessage("终态原稿");
      sentActionId(0);
      expect(queuedChip()).not.toBeNull();

      // 等待核对期间用户写新稿：收敛只能结束排队身份，绝不能代清这份新稿。
      const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
      await act(async () => {
        fireEvent.change(input, { target: { value: "等待期新稿" } });
      });
      await flushAsync();
      expect(store.get(WORKSPACE_KEY).draft).toBe("等待期新稿");

      await tickQueuePoll();
      expect(queuedChip()).toBeNull();
      expect(store.get(WORKSPACE_KEY).draft).toBe("等待期新稿");
      expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
        "等待期新稿"
      );

      vi.useRealTimers();
      await flushAsync();
      expect(store.get(WORKSPACE_KEY).draft).toBe("等待期新稿");
      expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
        "等待期新稿"
      );
      expectNoRetryOrMutation();
    }
  );
});

describe("C07 边界：畸形队列响应不淘汰早先合法快照", () => {
  it("后发的畸形队列响应不得把更早发出的合法快照判为过期", async () => {
    installFetch();
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("队列快照对账");
    const actionId = sentActionId(0);

    const earlierValid = deferredResponse();
    queueResponder = () => earlierValid.promise;
    await tickQueuePoll();
    expect(queueReads).toHaveLength(1);

    // 第二个轮询窗返回 200 但形状畸形：解析并未真正落地任何合法结果。
    queueResponder = () => json({ actions: "not-an-array" });
    await tickQueuePoll();
    expect(queuedChip()).not.toBeNull();

    // 更早发出的合法快照（位次 4）此刻才返回：畸形响应不能让它被丢弃。
    await act(async () => {
      earlierValid.resolve(json(queueView([actionView(actionId, "queued", { position: 4 })])));
    });
    await flushAsync();

    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第4位");
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId,
      position: 4,
    });
    expectNoRetryOrMutation();
  });
});
