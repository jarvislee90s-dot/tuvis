// C07 独立回归：队列快照 / 终态在「旧动作、重挂、畸形载荷」下的隔离边界。
//
// 本文件独立存在，避免与并行 C07 用例争用同一文件。覆盖三个缺口：
// 1. 旧 queued 动作 A 的 GET /codex/action 晚返回时，共享工作区已切到动作 B 的
//    unknown 待核对；A 不得写 sendOutcome 终态，也不得遮住 B 的核对面板与核对锚。
// 2. 终态（accepted/rejected/cancelled）写入共享工作区后卸载重挂，若
//    /session-send-info 失败（输入区无法渲染），仍必须显示**本配对**终态。
// 3. 畸形队列快照（state 枚举外 / 重复 actionId / 位次非正整数）不得推进
//    已应用序号，从而不得淘汰更早发出、更晚返回的合法快照。
//
// 只新增测试文件，不改生产。接线与 C07QueueAction* 同口径：真实 workspace store
// + useSyncExternalStore harness 模拟 SessionDetail → MessageComposer；fetch 按
// URL 分路，只读核对只走 GET /codex/action?action_id=，任何 mutation 都被记录并断言。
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
import {
  advancePairingEpoch,
  currentPairingEpoch,
  resetPairingEpochForTests,
} from "@/mobile/pairing-epoch";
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

const WORKSPACE_KEY = "https://test-host|codex:sess-c07-isolation";

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status });
}

function queueView(actions: CodexActionView[] = []): CodexQueueView {
  return { actions, blockedReasonCode: null };
}

/** 现有 CodexActionView 类型夹具（stage 按 state 派生，与后端 view_of 同口径）。 */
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
    turnId: delivery === "accepted" ? "turn-c07-isolation" : null,
    envelopeId: null,
    reasonCode: null,
  };
}

/** desktop_ipc unknown_delivery 回执（actionId 与请求体一致——真实服务端口径）。 */
function unknownDelivery(actionId: string) {
  return {
    status: "desktop_ipc",
    receipt: {
      actionId,
      delivery: "unknown_delivery",
      route: "desktop_ipc",
      turnId: null,
      envelopeId: null,
      reasonCode: "ipc_timeout",
    },
  };
}

function sendInfo() {
  return {
    injectable: true,
    channels: ["headless_codex_queue"],
    visibility: "realtime" as const,
  };
}

/** 生产接线的等价 harness：真实 workspace store 按 key 持有草稿/附件/未决身份。 */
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
      session={{ id: "sess-c07-isolation", agentType: "codex" }}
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
let verifyReads: Array<{ actionId: string; method: string }>;
let sendPosts: Array<Record<string, unknown>>;
/** 非 GET 请求路径：只读核对期间除用户显式发送外不得出现任何 mutation。 */
let mutationPaths: string[];
let actionResponder: (
  actionId: string,
  signal: AbortSignal | null | undefined
) => Response | Promise<Response>;
let queueResponder: () => Response | Promise<Response>;
let sendResponder: (body: Record<string, unknown>) => Response | Promise<Response>;
let sendInfoResponder: () => Response | Promise<Response>;

function installFetch(): void {
  actionReads = [];
  queueReads = [];
  verifyReads = [];
  sendPosts = [];
  mutationPaths = [];
  actionResponder = (actionId) => json(actionView(actionId, "unknown"));
  queueResponder = () => json(queueView());
  sendResponder = (body) => json({ status: "codex_queued", actionId: body.actionId, position: 1 });
  sendInfoResponder = () => json(sendInfo());

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const parsed = new URL(url, "http://localhost");
    if (method !== "GET") mutationPaths.push(parsed.pathname);

    if (parsed.pathname === "/m/api/v1/channel") {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 长路径先判（前缀包含关系）：verify ⊃ action。
    if (parsed.pathname === "/m/api/v1/codex/action/verify") {
      const actionId = parsed.searchParams.get("action_id") ?? "";
      verifyReads.push({ actionId, method });
      return json({ outcome: "unresolved", stage: "settled" });
    }
    if (parsed.pathname === "/m/api/v1/codex/action/manual-resume") {
      throw new Error("C07：队列对账不得创建后继动作");
    }
    if (parsed.pathname === "/m/api/v1/codex/action") {
      const actionId = parsed.searchParams.get("action_id") ?? "";
      const signal = init?.signal;
      actionReads.push({ actionId, method, pathname: parsed.pathname, signal });
      return actionResponder(actionId, signal);
    }
    if (parsed.pathname === "/m/api/v1/codex/queue") {
      queueReads.push(parsed.pathname);
      return queueResponder();
    }
    if (parsed.pathname === "/m/api/v1/session-send-info") {
      return sendInfoResponder();
    }
    if (parsed.pathname === "/m/api/v1/session-send/guarded" && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      sendPosts.push(body);
      return sendResponder(body);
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
    throw new Error(`C07 独立用例 unexpected fetch: ${url} ${method}`);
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

function queuedChip(): HTMLElement | null {
  return screen.queryByTestId("send-receipt-codex-queued");
}

function sentActionId(index: number): string {
  const actionId = sendPosts[index]?.actionId;
  expect(typeof actionId).toBe("string");
  return String(actionId);
}

function terminalChip(state: "accepted" | "rejected" | "cancelled"): HTMLElement | null {
  return screen.queryByTestId(
    state === "accepted"
      ? "send-receipt-codex-accepted"
      : state === "rejected"
        ? "send-receipt-codex-failed"
        : "send-receipt-codex-cancelled"
  );
}

function recoveryActionIdText(): string {
  return screen.getByTestId("codex-recovery-action-id").textContent ?? "";
}

describe("C07 独立：旧 queued 动作的迟到核对不污染新动作的 unknown 待核对", () => {
  it("A 的 action GET 迟到 accepted：不写 A 终态，也不遮住 B 的核对", async () => {
    installFetch();
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();

    await sendMessage("旧动作 A");
    const actionA = sentActionId(0);
    expect(queuedChip()).not.toBeNull();

    // A 从队列列表缺席 → 前端只读核对 A；响应挂起。
    const lateA = deferredResponse();
    actionResponder = (actionId) =>
      actionId === actionA ? lateA.promise : json(actionView(actionId, "unknown"));
    await tickQueuePoll();
    expect(actionReads.map((read) => read.actionId)).toContain(actionA);
    expect(actionReads.every((read) => read.method === "GET")).toBe(true);

    // 用户发起新动作 B，发送结果未知：共享工作区进入 B unknown 待核对。
    sendResponder = (body) => json(unknownDelivery(String(body.actionId)));
    await sendMessage("新动作 B");
    const actionB = sentActionId(1);
    expect(actionB).not.toBe(actionA);
    expect(store.get(WORKSPACE_KEY).pendingSend).toMatchObject({
      actionId: actionB,
      phase: "unknown",
    });
    expect(store.get(WORKSPACE_KEY).sendOutcome).toBeNull();
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(recoveryActionIdText()).toContain(actionB.slice(0, 8));

    // A 的只读核对此刻才以终态返回：不得写本地终态、不得换掉 B 的面板。
    await act(async () => {
      lateA.resolve(
        json(actionView(actionA, "accepted", { receipt: receiptFor(actionA, "accepted") }))
      );
    });
    await flushAsync();

    expect(store.get(WORKSPACE_KEY).sendOutcome).toBeNull();
    expect(store.get(WORKSPACE_KEY).pendingSend).toMatchObject({
      actionId: actionB,
      phase: "unknown",
    });
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(recoveryActionIdText()).toContain(actionB.slice(0, 8));
    expect(screen.queryByTestId("send-receipt-codex-accepted")).toBeNull();
    expect(queuedChip()).toBeNull();

    // B 的核对入口仍沿 B 的 actionId 发出：A 的迟到结果没有夺走核对锚。
    verifyReads = [];
    await act(async () => {
      fireEvent.click(screen.getByTestId("codex-recovery-check"));
    });
    await flushAsync();
    expect(verifyReads).toHaveLength(1);
    expect(verifyReads[0].actionId).toBe(actionB);

    expect(sendPosts).toHaveLength(2);
    expect(mutationPaths).toEqual([
      "/m/api/v1/session-send/guarded",
      "/m/api/v1/session-send/guarded",
    ]);
  });
});

describe("C07 独立：终态持久后重挂 send-info 失败仍显示本配对终态", () => {
  it.each(["accepted", "rejected", "cancelled"] as const)(
    "%s 终态跨卸载重挂仍可见（send-info 失败）",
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
      await sendMessage("终态持久消息");
      const actionId = sentActionId(0);

      await tickQueuePoll();
      expect(terminalChip(state)).not.toBeNull();
      const persisted = store.get(WORKSPACE_KEY).sendOutcome;
      expect(persisted).toMatchObject({ actionId, queued: false, terminal: state });
      expect(persisted?.pairingEpoch).toBe(currentPairingEpoch());

      first.unmount();
      vi.useRealTimers();
      await flushAsync();

      // 重挂时 send-info 失败：输入区无法渲染，但共享终态必须保留可见。
      sendInfoResponder = () => json({ reason: "send-info 暂不可用" }, 503);
      render(<WorkspaceComposer store={store} />);
      await flushAsync();

      expect(terminalChip(state)).not.toBeNull();
      expect(screen.queryByTestId("composer-input")).toBeNull();
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
        actionId,
        queued: false,
        terminal: state,
      });
      expect(sendPosts).toHaveLength(1);
      expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
    }
  );

  it("换配对后重挂 send-info 失败，不显示旧配对终态", async () => {
    installFetch();
    actionResponder = (actionId) =>
      json(actionView(actionId, "accepted", { receipt: receiptFor(actionId, "accepted") }));
    const store = createWorkspaceStore();
    const first = await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("旧配对终态");
    sentActionId(0);

    await tickQueuePoll();
    expect(terminalChip("accepted")).not.toBeNull();
    const oldEpoch = store.get(WORKSPACE_KEY).sendOutcome?.pairingEpoch;
    expect(oldEpoch).toBe(currentPairingEpoch());

    first.unmount();
    vi.useRealTimers();
    await flushAsync();

    act(() => {
      advancePairingEpoch();
    });
    expect(currentPairingEpoch()).not.toBe(oldEpoch);

    sendInfoResponder = () => json({ reason: "send-info 暂不可用" }, 503);
    render(<WorkspaceComposer store={store} />);
    await flushAsync();

    // 旧配对的终态即使仍在共享 store 里，也不得跨配对显示。
    expect(terminalChip("accepted")).toBeNull();
    expect(screen.queryByTestId("composer-input")).toBeNull();
    expect(sendPosts).toHaveLength(1);
    expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
  });
});

describe("C07 独立：畸形队列快照不淘汰更早发出的合法快照", () => {
  type MalformedQueueFactory = (actionId: string) => unknown;
  const malformedQueues: Array<[string, MalformedQueueFactory]> = [
    [
      "state 枚举外",
      (actionId) => ({
        actions: [{ ...actionView(actionId, "queued"), state: "bogus_state" }],
        blockedReasonCode: null,
      }),
    ],
    [
      "重复 actionId",
      (actionId) =>
        queueView([
          actionView(actionId, "queued", { position: 1 }),
          actionView(actionId, "queued", { position: 2 }),
        ]),
    ],
    ["位次为 0", (actionId) => queueView([actionView(actionId, "queued", { position: 0 })])],
    ["位次为负", (actionId) => queueView([actionView(actionId, "queued", { position: -2 })])],
    ["位次非整数", (actionId) => queueView([actionView(actionId, "queued", { position: 1.5 })])],
  ];

  it.each(malformedQueues)(
    "后发的畸形快照（%s）不推进应用序号，更早合法快照仍生效",
    async (_label, makeMalformed) => {
      installFetch();
      const store = createWorkspaceStore();
      await mountComposer(store);
      vi.useFakeTimers();
      await sendMessage("快照顺序");
      const actionId = sentActionId(0);

      // 第一个轮询窗的合法快照先发出，但响应挂起。
      const earlierValid = deferredResponse();
      queueResponder = () => earlierValid.promise;
      await tickQueuePoll();
      expect(queueReads).toHaveLength(1);

      // 第二个轮询窗返回形状畸形：不得落地，也不得把 applied 序号推前。
      queueResponder = () => json(makeMalformed(actionId));
      await tickQueuePoll();
      expect(queueReads).toHaveLength(2);
      expect(queuedChip()?.textContent).toContain("第1位");
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({ actionId, position: 1 });

      // 更早发出的合法快照（位次 4）此刻才返回：必须仍能应用。
      await act(async () => {
        earlierValid.resolve(json(queueView([actionView(actionId, "queued", { position: 4 })])));
      });
      await flushAsync();

      expect(queuedChip()?.textContent).toContain("第4位");
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({ actionId, position: 4 });
      expect(sendPosts).toHaveLength(1);
      expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
    }
  );
});
