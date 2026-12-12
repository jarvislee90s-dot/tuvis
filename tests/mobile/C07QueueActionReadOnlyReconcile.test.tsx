// C07：Codex 队列列表缺少本动作时的只读核对（本轮独立回归）。
//
// 背景：GET /codex/queue 只返回“仍需排队”的动作；动作进入 reserved/unknown/
// accepted/rejected/cancelled 后可能从列表缺席。前端不能把“列表没看到”当成
// 终态证据，也不能用新 actionId 重发；必须用既有 GET /codex/action?action_id=
// （同一动作、只读）核对，并按 CodexActionView.state 收敛：
// - reserved / unknown / 404 / 网络错误：不是终态，保留排队身份，零重发；
// - accepted / rejected / cancelled：只收敛该 actionId 对应的动作；
// - 旧配对、旧 action 的迟到核对结果不得改写新动作；
// - 终态收敛后重挂不得复活排队 chip。
//
// 证据契约直接使用现有类型：CodexQueueView / CodexActionView / ActionReceipt。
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

const WORKSPACE_KEY = "https://test-host|codex:sess-c07-queue";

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

function acceptedReceipt(actionId: string): ActionReceipt {
  return {
    actionId,
    delivery: "accepted",
    route: "desktop_ipc",
    turnId: "turn-c07",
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

/** 按工作区 store 接线的最小生产等价 harness（与 SessionDetail 传给 composer 的
 *  四个写入口同口径）。 */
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
      session={{ id: "sess-c07-queue", agentType: "codex" }}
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
}

let actionReads: ActionRead[];
let sendPosts: Array<Record<string, unknown>>;
/** 非 GET 请求路径：只读核对期间除用户显式发送外不得出现任何 mutation。 */
let mutationPaths: string[];
let queueData: CodexQueueView;
let actionResponder: (actionId: string) => Response | Promise<Response>;

function installFetch(): void {
  actionReads = [];
  sendPosts = [];
  mutationPaths = [];
  queueData = queueView();
  actionResponder = (actionId) => json(actionView(actionId, "unknown"));

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const parsed = new URL(url, "http://localhost");
    if (method !== "GET") mutationPaths.push(parsed.pathname);

    if (parsed.pathname === "/m/api/v1/channel") {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 只读核对：队列列表缺少动作时才允许走这条 GET；绝不落到 verify/mutation。
    if (parsed.pathname === "/m/api/v1/codex/action") {
      const actionId = parsed.searchParams.get("action_id") ?? "";
      actionReads.push({ actionId, method, pathname: parsed.pathname });
      return actionResponder(actionId);
    }
    if (parsed.pathname === "/m/api/v1/codex/action/verify") {
      throw new Error("C07：队列对账不得调用 action/verify");
    }
    if (parsed.pathname === "/m/api/v1/codex/action/manual-resume") {
      throw new Error("C07：队列对账不得创建后继动作");
    }
    if (parsed.pathname === "/m/api/v1/codex/queue") {
      return json(queueData);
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
    throw new Error(`C07 unexpected fetch: ${url} ${method}`);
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

describe("C07：队列列表缺少 actionId 时以同 actionId 只读核对", () => {
  it("队列列表缺席 → GET /codex/action?action_id=<同一 ID>（GET、零重发）", async () => {
    installFetch();
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("第一条");
    const actionId = sentActionId(0);

    await tickQueuePoll();

    expect(actionReads.length).toBeGreaterThanOrEqual(1);
    expect(actionReads.every((read) => read.actionId === actionId)).toBe(true);
    expect(actionReads.every((read) => read.method === "GET")).toBe(true);
    expect(actionReads.every((read) => read.pathname === "/m/api/v1/codex/action")).toBe(true);
    expect(sendPosts).toHaveLength(1);
    expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
    expect(queuedChip()).not.toBeNull();
  });

  it("队列列表有他人动作但缺少本动作 → 仍只核对本动作", async () => {
    installFetch();
    queueData = queueView([actionView("someone-else", "queued", { position: 1 })]);
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("夹在他人队列中");
    const actionId = sentActionId(0);

    await tickQueuePoll();

    expect(actionId).not.toBe("someone-else");
    expect(actionReads.length).toBeGreaterThanOrEqual(1);
    expect(actionReads.every((read) => read.actionId === actionId)).toBe(true);
    expect(queuedChip()).not.toBeNull();
    expect(sendPosts).toHaveLength(1);
    expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
  });

  it.each([
    ["reserved", (actionId: string) => json(actionView(actionId, "reserved"))],
    ["unknown", (actionId: string) => json(actionView(actionId, "unknown"))],
    ["404", () => json({ error: "no_action" }, 404)],
    ["网络错误", () => Promise.reject(new TypeError("network down"))],
  ])("非终态证据（%s）保留排队身份且绝不重发", async (_label, responseFactory) => {
    installFetch();
    actionResponder = responseFactory;
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("待核对");
    const actionId = sentActionId(0);

    await tickQueuePoll();
    expect(actionReads.map((read) => read.actionId)).toContain(actionId);
    expect(queuedChip()).not.toBeNull();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId,
      queued: true,
    });
    expect(sendPosts).toHaveLength(1);

    // 再过一个轮询窗：仍然不是终态、仍不重发。
    await tickQueuePoll();
    expect(queuedChip()).not.toBeNull();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId,
      queued: true,
    });
    expect(sendPosts).toHaveLength(1);
    expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
  });
});

describe("C07：权威终态只收敛对应动作", () => {
  it.each(["accepted", "rejected", "cancelled"] as const)(
    "%s 只收敛本动作并停止排队 chip",
    async (state) => {
      installFetch();
      actionResponder = (actionId) =>
        json(
          actionView(actionId, state, {
            receipt: state === "accepted" ? acceptedReceipt(actionId) : null,
          })
        );
      const store = createWorkspaceStore();
      await mountComposer(store);
      vi.useFakeTimers();
      await sendMessage("终态消息");
      const actionId = sentActionId(0);

      await tickQueuePoll();

      expect(actionReads.map((read) => read.actionId)).toContain(actionId);
      expect(queuedChip()).toBeNull();
      // 终态不得静默消失：sendOutcome 保留可见终态（不是 null/排队态）。
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
        actionId,
        queued: false,
        terminal: state,
      });
      expect(sendPosts).toHaveLength(1);
      expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
    }
  );

  it("终态证据的 actionId 不匹配 = 不是本动作的结论，不收敛", async () => {
    installFetch();
    actionResponder = () => json(actionView("other-action", "cancelled"));
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();
    await sendMessage("别把他人终态当我");
    const actionId = sentActionId(0);

    await tickQueuePoll();

    // 核对确实沿本动作发出；返回的 other-action 不是本动作的权威证据。
    expect(actionReads.length).toBeGreaterThanOrEqual(1);
    expect(actionReads.every((read) => read.actionId === actionId)).toBe(true);
    expect(queuedChip()).not.toBeNull();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId,
      queued: true,
    });
    expect(sendPosts).toHaveLength(1);
    expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
  });
});

describe("C07：旧动作/旧配对的迟到核对不污染新动作", () => {
  it("旧 action 的迟到终态不得改写新动作的排队身份", async () => {
    installFetch();
    const oldRead = deferredResponse();
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();

    await sendMessage("旧动作");
    const oldActionId = sentActionId(0);
    actionResponder = (actionId) =>
      actionId === oldActionId ? oldRead.promise : json(actionView(actionId, "queued"));
    await tickQueuePoll();
    expect(actionReads.map((read) => read.actionId)).toContain(oldActionId);

    await sendMessage("新动作");
    const newActionId = sentActionId(1);
    expect(newActionId).not.toBe(oldActionId);
    await tickQueuePoll();
    expect(actionReads.map((read) => read.actionId)).toContain(newActionId);
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId: newActionId,
      queued: true,
    });

    // 旧动作的核对现在才返回 cancelled：不得清掉新动作。
    await act(async () => {
      oldRead.resolve(json(actionView(oldActionId, "cancelled")));
    });
    await flushAsync();

    expect(queuedChip()).not.toBeNull();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId: newActionId,
      queued: true,
    });
    expect(sendPosts).toHaveLength(2);
    expect(mutationPaths).toEqual([
      "/m/api/v1/session-send/guarded",
      "/m/api/v1/session-send/guarded",
    ]);
  });

  it("旧配对代际的迟到终态不得改写新配对动作", async () => {
    installFetch();
    const oldRead = deferredResponse();
    const store = createWorkspaceStore();
    await mountComposer(store);
    vi.useFakeTimers();

    await sendMessage("旧配对动作");
    const oldActionId = sentActionId(0);
    actionResponder = (actionId) =>
      actionId === oldActionId ? oldRead.promise : json(actionView(actionId, "queued"));
    await tickQueuePoll();
    expect(actionReads.map((read) => read.actionId)).toContain(oldActionId);

    // 进入新配对代际后，用户显式发送新动作。
    act(() => {
      advancePairingEpoch();
    });
    await sendMessage("新配对动作");
    const newActionId = sentActionId(1);
    expect(newActionId).not.toBe(oldActionId);
    await tickQueuePoll();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId: newActionId,
      queued: true,
    });

    // 旧代际的核对结果迟到：不得改写新动作。
    await act(async () => {
      oldRead.resolve(
        json(
          actionView(oldActionId, "accepted", {
            receipt: acceptedReceipt(oldActionId),
          })
        )
      );
    });
    await flushAsync();

    expect(queuedChip()).not.toBeNull();
    expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
      actionId: newActionId,
      queued: true,
    });
    expect(sendPosts).toHaveLength(2);
    expect(mutationPaths).toEqual([
      "/m/api/v1/session-send/guarded",
      "/m/api/v1/session-send/guarded",
    ]);
  });
});

describe("C07：终态收敛后重挂不复活", () => {
  it.each(["accepted", "rejected", "cancelled"] as const)(
    "%s 收敛后卸载重挂不复活排队 chip、零重发",
    async (state) => {
      installFetch();
      actionResponder = (actionId) =>
        json(
          actionView(actionId, state, {
            receipt: state === "accepted" ? acceptedReceipt(actionId) : null,
          })
        );
      const store = createWorkspaceStore();
      const first = await mountComposer(store);
      vi.useFakeTimers();
      await sendMessage("终态后重挂");
      const actionId = sentActionId(0);
      await tickQueuePoll();
      expect(actionReads.map((read) => read.actionId)).toContain(actionId);
      expect(queuedChip()).toBeNull();
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
        actionId,
        queued: false,
        terminal: state,
      });
      first.unmount();
      vi.useRealTimers();
      await flushAsync();

      await mountComposer(store);

      expect(queuedChip()).toBeNull();
      // 跨重挂仍保留同一终态，不复活排队 chip。
      expect(store.get(WORKSPACE_KEY).sendOutcome).toMatchObject({
        actionId,
        queued: false,
        terminal: state,
      });
      expect(sendPosts).toHaveLength(1);
      expect(mutationPaths).toEqual(["/m/api/v1/session-send/guarded"]);
    }
  );
});
