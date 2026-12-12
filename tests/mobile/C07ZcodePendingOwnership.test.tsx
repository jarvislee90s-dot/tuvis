// C07：ZCode 直发／入队跨「面板卸载 → 重挂」的动作归属回归。
//
// 现有 ZCode 单挂载用例只证明 unknown 回执在**同一次挂载**内保留草稿与附件；本文件
// 补的是动作身份跨卸载重挂的归属边界：
// 1. 在途／unknown 的直发动作不得在重挂后被普通发送重投，也不得生成新的 actionId；
// 2. 明确终态（accepted / rejected）必须释放发送锁；accepted 只清原提交附件；
// 3. 入队请求结果未知后，同配对重挂保留原 requestId，只能核对，不得普通重投；
// 4. 迟到回执只作用原 actionId 与原工作区：后继动作、另一工作区、旧配对代际的
//    草稿/附件/锁都不得被它改写；
// 5. 同配对重挂保留锁；换配对后旧动作不得锁住新配对。
//
// 接线与 C07WorkspaceOwnership 同口径：真实 ZcodeControlPanel + 真实 workspace
// store（useSyncExternalStore harness），fetch 按 URL 分路、全部为合成 DTO。
// 面板尚未消费 pendingSend/workspaceSendBinding（这正是待实现的生产缺口），
// harness 按 MessageComposer 的既有接线提前把这些入口传下去；生产接线补齐后本
// 文件应转绿，不需要改断言。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore, type ComponentProps } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  workspaceKey,
  type WorkspacePendingSend,
  type WorkspaceSendBinding,
  type WorkspaceSendOutcome,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
  type ActionReceipt,
  type ActionState,
  type CapabilityView,
  type ConnectionView,
  type ControlAction,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";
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

const SID = "session_0000000000000000000000000000000a";
const GENERATION = 3;
const SCOPE_A = "https://zcode-ownership.example|host-a";
// 同一已确认主机下的另一工作区：分区必须与已确认 host 一致（T05 第九修：
// 无显式 host 且分区 ≠ 已确认主机 ⇒ 零 POST，不能再靠写资格门「按 B 授权、
// 槽却记 A」的错位夹具走通）。
const SCOPE_B = "https://zcode-ownership-b.example|host-a";

const keyOf = (scope: string, sessionId: string = SID) =>
  workspaceKey(scope, { agentType: "zcode", id: sessionId });

beforeEach(() => {
  // jsdom 无 EventSource：走「GET 首拍权威」路径，本文件只测面板写面。
  vi.stubGlobal("EventSource", undefined);
  installConfirmedTarget({ hostId: "host-a", sessions: [[SID, "zcode"]] });
  resetSessionOptionOperationsForTests();
  resetPairingEpochForTests();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  resetSessionOptionOperationsForTests();
  resetPairingEpochForTests();
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function flag(enabled = true) {
  return { enabled, reasonCode: enabled ? null : "needs_evidence" };
}

function capabilities(): CapabilityView {
  return {
    send: flag(true),
    singleSelect: flag(true),
    multiSelect: flag(true),
    freeText: flag(true),
    interrupt: flag(true),
    approvalReply: flag(true),
    model: flag(true),
    thoughtLevel: flag(true),
    queueEdit: flag(true),
    queueNow: flag(false),
    queueResume: flag(true),
    mode: flag(true),
  };
}

function connectionView(): ConnectionView {
  return {
    state: "paired",
    generation: GENERATION,
    reasonCode: null,
    deviceLabel: "Synthetic Mac",
  };
}

/** 运行中 = 有唯一 primaryTurn（发送走 Tuvis 本地待发）；空闲 = 直发。 */
function sessionView(running: boolean, sessionId: string = SID): SessionView {
  return {
    sessionId,
    generation: GENERATION,
    revision: 12,
    ready: true,
    pending: [],
    control: {
      activeWorks: running ? [{ kind: "primaryTurn", foregroundExecutionId: "exec-zcode-1" }] : [],
    },
    selection: null,
    capabilities: capabilities(),
  };
}

function localQueueView(sessionId: string = SID) {
  return {
    sessionId,
    version: 1,
    autoDrain: true,
    pauseReason: null,
    items: [],
    recoverableEdits: [],
  };
}

function receipt(
  actionId: string,
  state: ActionState,
  reasonCode: string | null = null
): ActionReceipt {
  return {
    actionId,
    sessionId: SID,
    generation: GENERATION,
    state,
    reasonCode,
  };
}

function readyAttachment(id: string, over: Partial<PendingAttachment> = {}): PendingAttachment {
  return {
    id,
    name: `${id}.bin`,
    isImage: false,
    status: "ready",
    path: `/tmp/${id}.bin`,
    zcodeOwner: { pairingEpoch: currentPairingEpoch(), sessionId: SID, projectPath: "/tmp" },
    ...over,
  };
}

type SendStep = "hang" | "accept" | "unknown" | "reject" | "network";
type EnqueueStep = "hang" | "success" | "network";

let fetchMock: ReturnType<typeof vi.fn>;
let sendSteps: SendStep[] = [];
let enqueueSteps: EnqueueStep[] = [];
let sendBodies: Array<{ actionId: string; action: ControlAction }> = [];
let enqueueBodies: Array<Record<string, unknown>> = [];
let hangingSends: Array<(response: Response) => void> = [];
let hangingEnqueues: Array<(response: Response) => void> = [];

function nextStep<T extends string>(steps: T[], fallback: T): T {
  if (steps.length > 1) return steps.shift() as T;
  return steps[0] ?? fallback;
}

/**
 * 确定性网络替身：连接/会话/本地队列只读；动作与入队分别按步骤返回。
 * 未登记 URL 直接抛（防「少调/多调一个接口」变成假阴性）。
 */
function installFetch(
  options: { running?: boolean; send?: SendStep[]; enqueue?: EnqueueStep[] } = {}
) {
  sendSteps = [...(options.send ?? ["accept"])];
  enqueueSteps = [...(options.enqueue ?? ["success"])];
  sendBodies = [];
  enqueueBodies = [];
  hangingSends = [];
  hangingEnqueues = [];
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url === ZCODE_CONNECTION_PATH) return json(connectionView());
    if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
      return json(sessionView(options.running === true));
    }
    if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(localQueueView());
    if (url.includes("/official-control")) return json({ configState: "missing", url: null });
    if (url === ZCODE_ACTIONS_PATH && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as {
        actionId: string;
        action: ControlAction;
      };
      sendBodies.push(body);
      const step = nextStep(sendSteps, "accept");
      if (step === "hang") {
        return new Promise<Response>((resolve) => hangingSends.push(resolve));
      }
      if (step === "network") throw new TypeError("synthetic network down");
      if (step === "unknown") return json(receipt(body.actionId, "unknown", "unknown"));
      if (step === "reject") return json(receipt(body.actionId, "rejected", "rejected"));
      return json(receipt(body.actionId, "accepted"));
    }
    if (url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue` && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      enqueueBodies.push(body);
      const step = nextStep(enqueueSteps, "success");
      if (step === "hang") {
        return new Promise<Response>((resolve) => hangingEnqueues.push(resolve));
      }
      if (step === "network") throw new TypeError("synthetic network down");
      return json({ itemId: "item-zcode-1", itemVersion: 1, queueVersion: 2, position: 1 });
    }
    throw new Error(`unexpected fetch: ${url} ${method}`);
  });
  vi.stubGlobal("fetch", fetchMock);
}

function postedActions() {
  return sendBodies;
}

function postedEnqueues() {
  return enqueueBodies;
}

async function flushAsync() {
  for (let i = 0; i < 12; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

/**
 * 生产接线的等价 harness：真实 workspace store 按 key 持有草稿、附件与未决动作。
 * pendingSend / sendOutcome / onPendingSendChange / workspaceSendBinding 是
 * MessageComposer 已有的同一组工作区入口；ZCode 面板补齐消费前，多出的 props
 * 会被当前组件忽略（本文件的 RED 断言即针对该缺口）。
 */
type PendingAwarePanelProps = ComponentProps<typeof ZcodeControlPanel> & {
  pendingSend?: WorkspacePendingSend | null;
  sendOutcome?: WorkspaceSendOutcome | null;
  onPendingSendChange?: (pending: WorkspacePendingSend | null) => void;
  workspaceSendBinding?: WorkspaceSendBinding;
};

function SharedZcodePanel({
  store,
  scope,
  sessionId = SID,
  expectedHostId,
}: {
  store: WorkspaceStore;
  scope: string;
  sessionId?: string;
  expectedHostId?: string;
}) {
  const key = keyOf(scope, sessionId);
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(key, onChange),
    [store, key]
  );
  const getSnapshot = useCallback(() => store.get(key), [store, key]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  const workspaceSendBinding = useMemo(() => bindWorkspaceSend(store, key), [store, key]);
  const props: PendingAwarePanelProps = {
    sessionId,
    projectPath: "/tmp",
    ...(expectedHostId === undefined ? {} : { expectedHostId }),
    draftText: state.draft,
    draftVersion: state.draftVersion,
    onDraftTextChange: (value) => store.setDraft(key, value),
    onClearSubmittedDraft: (version) => store.clearDraftIfVersion(key, version),
    attachments: state.attachments,
    attachmentStoreIdentity: store,
    onAttachmentsChange: (value) => store.setAttachments(key, value),
    pendingSend: state.pendingSend,
    sendOutcome: state.sendOutcome,
    onPendingSendChange: (pending) => store.setPendingSend(key, pending),
    workspaceSendBinding,
  };
  return <ZcodeControlPanel {...props} />;
}

async function mountPanel(
  store: WorkspaceStore,
  scope: string,
  sessionId: string = SID,
  expectedHostId?: string
): Promise<ReturnType<typeof render>> {
  const view = render(
    <SharedZcodePanel
      store={store}
      scope={scope}
      sessionId={sessionId}
      {...(expectedHostId === undefined ? {} : { expectedHostId })}
    />
  );
  await screen.findByTestId("zcode-draft");
  await flushAsync();
  return view;
}

function sendButton(): HTMLButtonElement {
  return screen.getByTestId("zcode-send") as HTMLButtonElement;
}

function draftInput(): HTMLTextAreaElement {
  return screen.getByTestId("zcode-draft") as HTMLTextAreaElement;
}

describe("C07 ZCode 直发：在途/unknown 跨重挂不得普通重投", () => {
  it("同配对重挂：在途直发仍锁定普通发送，不生成第二个 actionId", async () => {
    installFetch({ send: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "直发原稿");
    store.setAttachments(key, [readyAttachment("att-a")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionId = postedActions()[0].actionId;
    expect(actionId).not.toBe("");
    // 动作建立即写入会话工作区：这是跨卸载重挂保留归属的唯一事实源。
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "in_flight" });
    first.unmount();

    await mountPanel(store, SCOPE_A);
    fireEvent.click(sendButton());
    await flushAsync();

    // 普通发送入口不得把同一草稿当成新动作重投。
    expect(postedActions()).toHaveLength(1);
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "in_flight" });
    expect(store.get(key).draft).toBe("直发原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-a"]);
  });

  it("网络失败（无回执）同样保留 unknown 归属，重挂后不得换 ID 重发", async () => {
    installFetch({ send: ["network"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "网络未知原稿");

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionId = postedActions()[0].actionId;
    await flushAsync();
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "unknown" });
    first.unmount();

    await mountPanel(store, SCOPE_A);
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedActions()).toHaveLength(1);
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "unknown" });
  });

  it("同配对重挂：unknown 后仍锁定普通发送，不换新 ID 重发", async () => {
    installFetch({ send: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "结果未知原稿");

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionId = postedActions()[0].actionId;
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "in_flight" });
    first.unmount();

    await mountPanel(store, SCOPE_A);
    // 重挂后先点一次：在途身份仍应挡住普通发送（当前实现会在此新发一个 action）。
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedActions()).toHaveLength(1);

    // 原请求明确返回 unknown：身份保留，普通发送继续被挡。
    await act(async () => {
      hangingSends[0](json(receipt(actionId, "unknown", "unknown")));
    });
    await flushAsync();
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "unknown" });

    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedActions()).toHaveLength(1);
    expect(store.get(key).draft).toBe("结果未知原稿");
  });
});

describe("C07 ZCode 直发：明确终态释放锁并只清原提交附件", () => {
  it("accepted 跨重挂释放发送锁、清原附件并保留后来附件", async () => {
    installFetch({ send: ["hang", "accept"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "已提交原稿");
    store.setAttachments(key, [readyAttachment("att-submitted")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionId = postedActions()[0].actionId;
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "in_flight" });

    // 等待期用户续加附件：它不属于本次提交，终态不得清掉。
    act(() => {
      store.setAttachments(key, (prev) => [...prev, readyAttachment("att-later")]);
    });
    first.unmount();

    await mountPanel(store, SCOPE_A);
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedActions()).toHaveLength(1);

    // 原动作的明确受理终态到达（旧组件闭包落地）：释放锁并只清理提交批次。
    await act(async () => {
      hangingSends[0](json(receipt(actionId, "accepted")));
    });
    await flushAsync();
    expect(store.get(key).pendingSend).toBeNull();
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-later"]);
    expect(store.get(key).draft).toBe("");

    // 锁已释放：新内容可以建立新动作（新 ID）。
    fireEvent.change(draftInput(), { target: { value: "下一条" } });
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(2));
    expect(postedActions()[1].actionId).not.toBe(actionId);
  });

  it("rejected 跨重挂释放发送锁，但原稿与附件保留供用户重试", async () => {
    installFetch({ send: ["reject", "reject"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "被拒原稿");
    store.setAttachments(key, [readyAttachment("att-kept")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const firstActionId = postedActions()[0].actionId;
    first.unmount();

    await mountPanel(store, SCOPE_A);
    await flushAsync();
    // 明确拒绝不是 unknown：锁释放，原稿与附件原样保留。
    expect(store.get(key).pendingSend).toBeNull();
    expect(store.get(key).draft).toBe("被拒原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-kept"]);

    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(2));
    expect(postedActions()[1].actionId).not.toBe(firstActionId);
  });
});

describe("C07 ZCode HTTP 结果归属", () => {
  /**
   * **T05 补四条防御性覆盖（本文件两条）**：unknown 入队的原 ID 只读核对遇到
   * 404 `no_session` / 409 `not_ready` 时，既不是「未执行」也不是「已执行」的
   * 证据——必须保留原 requestId 与锁、零重投，原稿与原附件批次原样保留。
   */
  it.each([
    ["404 no_session", 404, "no_session"],
    ["409 not_ready", 409, "not_ready"],
  ])("unknown 入队按原 ID 只读核对遇到 %s 时保留身份与锁", async (_name, status, code) => {
    const HOST = "host-a";
    const enqueuePosts: Array<Record<string, unknown>> = [];
    const guardedReads: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
        const method = init?.method ?? "GET";
        if (url.pathname === ZCODE_CONNECTION_PATH) return json(connectionView());
        if (url.pathname === ZCODE_SESSION_PATH) return json(sessionView(true));
        if (url.pathname === ZCODE_LOCAL_QUEUE_PATH) return json(localQueueView());
        if (url.pathname.includes("/official-control"))
          return json({ configState: "missing", url: null });
        if (method === "POST" && url.pathname === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`) {
          enqueuePosts.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          // 结果未知：入队可能已登记，核对只能按原 ID 只读再查。
          throw new TypeError("synthetic network loss");
        }
        if (method === "GET" && url.pathname === `${ZCODE_LOCAL_QUEUE_PATH}/operations/guarded`) {
          guardedReads.push(url.searchParams.get("requestId") ?? "");
          return json({ error: code }, status);
        }
        throw new Error(`unexpected fetch: ${method} ${url.pathname}`);
      })
    );
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "入队核对原稿");
    store.setAttachments(key, [readyAttachment("att-guarded")]);
    await mountPanel(store, SCOPE_A, SID, HOST);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(enqueuePosts).toHaveLength(1));
    const requestId = String(enqueuePosts[0].requestId);
    expect(requestId).not.toBe("");
    await waitFor(() => expect(store.get(key).pendingSend?.phase).toBe("unknown"));
    // 只读核对确实按原 ID 发生（不是缺席就放行）。
    await waitFor(() => expect(guardedReads.length).toBeGreaterThan(0));
    expect(guardedReads.every((id) => id === requestId)).toBe(true);
    // 404/409 都不是终态证据：身份、锁、原稿与原批次全部保留，零重投。
    expect(store.get(key).pendingSend).toMatchObject({
      actionId: requestId,
      phase: "unknown",
      zcodeVerify: { mode: "enqueue", sessionId: SID },
    });
    expect(sendButton()).toBeDisabled();
    expect(screen.getByTestId("zcode-send-pending")).toBeVisible();
    fireEvent.click(sendButton());
    await flushAsync();
    expect(enqueuePosts).toHaveLength(1);
    expect(store.get(key).draft).toBe("入队核对原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-guarded"]);
  });
  it.each([
    [400, "payload_too_large"],
    [409, "stale_generation"],
    [409, "needs_evidence"],
  ])("直发 %i %s 确认写前拒绝，释放 pending 并保留草稿附件", async (status, code) => {
    installFetch({ send: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "直发 HTTP 原稿");
    store.setAttachments(key, [readyAttachment("att-http")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(store.get(key).pendingSend).toMatchObject({ phase: "in_flight" });
    await act(async () => hangingSends[0](json({ error: code }, status)));
    await flushAsync();
    expect(store.get(key).pendingSend).toBeNull();
    expect(store.get(key).draft).toBe("直发 HTTP 原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-http"]);
  });

  it.each([
    [409, { error: "stale_generation" }],
    [409, { error: "needs_evidence" }],
    [400, {}],
  ])("入队 %i %j 缺少确定拒绝证据时保留 unknown", async (status, body) => {
    installFetch({ running: true, enqueue: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "入队 HTTP 原稿");
    store.setAttachments(key, [readyAttachment("att-queue-http")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedEnqueues()).toHaveLength(1));
    const requestId = postedEnqueues()[0].requestId;
    await act(async () => hangingEnqueues[0](json(body, status)));
    await flushAsync();
    expect(store.get(key).pendingSend).toMatchObject({ actionId: requestId, phase: "unknown" });
    expect(store.get(key).draft).toBe("入队 HTTP 原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-queue-http"]);
  });

  it.each([
    [404, "not_found"],
    [409, "invalid_action"],
  ])("入队 %i %s 结果未知时保留原身份且禁止重投", async (status, code) => {
    installFetch({ running: true, enqueue: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "未知重试原稿");
    store.setAttachments(key, [readyAttachment("att-retry")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedEnqueues()).toHaveLength(1));
    const requestId = postedEnqueues()[0].requestId;
    await act(async () => hangingEnqueues[0](json({ error: code }, status)));
    await waitFor(() => expect(store.get(key).pendingSend?.phase).toBe("unknown"));
    expect(sendButton()).toBeDisabled();
    expect(screen.getByTestId("zcode-send-pending")).toBeVisible();
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedEnqueues()).toHaveLength(1);
    expect(store.get(key).pendingSend).toMatchObject({ actionId: requestId, phase: "unknown" });
    expect(store.get(key).draft).toBe("未知重试原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-retry"]);
  });
});

describe("C07 ZCode 入队：unknown 后跨重挂保留原 requestId", () => {
  it("同配对重挂后保留原请求待核对，不允许普通重投", async () => {
    installFetch({ running: true, enqueue: ["network"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "入队原稿");
    store.setAttachments(key, [readyAttachment("att-queued")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedEnqueues()).toHaveLength(1));
    const requestId = String(postedEnqueues()[0].requestId);
    expect(requestId).not.toBe("");
    await flushAsync();

    // 网络层未知：不得冒充入队成功，原稿/附件保留。
    expect(store.get(key).draft).toBe("入队原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-queued"]);
    first.unmount();

    await mountPanel(store, SCOPE_A);
    expect(sendButton()).toBeDisabled();
    expect(screen.getByTestId("zcode-send-pending")).toBeVisible();
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedEnqueues()).toHaveLength(1);
    expect(store.get(key).pendingSend).toMatchObject({
      actionId: requestId,
      phase: "unknown",
      zcodeQueue: { sessionId: SID, draft: postedEnqueues()[0].draft },
    });
    expect(store.get(key).draft).toBe("入队原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-queued"]);
  });
});

describe("ZCode 回执完整性", () => {
  it.each(["send", "enqueue"] as const)("%s 合法回执只清本次草稿及附件", async (mode) => {
    installFetch({ running: mode === "enqueue", send: ["hang"], enqueue: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "合法回执原稿");
    store.setAttachments(key, [readyAttachment("submitted")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() =>
      expect(mode === "send" ? postedActions() : postedEnqueues()).toHaveLength(1)
    );
    act(() => store.setAttachments(key, (previous) => [...previous, readyAttachment("later")]));
    await act(async () => {
      if (mode === "send") hangingSends[0](json(receipt(postedActions()[0].actionId, "accepted")));
      else
        hangingEnqueues[0](json({ itemId: "item", itemVersion: 1, queueVersion: 2, position: 1 }));
    });
    await flushAsync();
    expect(store.get(key).draft).toBe("");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["later"]);
  });

  const invalidActions = [
    ["actionId 错配", { actionId: "other-action" }],
    ["sessionId 错配", { sessionId: "other-session" }],
    ["generation 错配", { generation: GENERATION + 1 }],
    ["缺少 actionId", { actionId: undefined }],
    ["缺少 sessionId", { sessionId: undefined }],
    ["缺少 generation", { generation: undefined }],
    ["缺少 state", { state: undefined }],
  ] as const;

  it.each(invalidActions)("直发 %s 按 unknown 保留原稿与附件", async (_name, changes) => {
    installFetch({ send: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "回执原稿");
    store.setAttachments(key, [readyAttachment("receipt-attachment")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionId = postedActions()[0].actionId;
    await act(async () => {
      hangingSends[0](json({ ...receipt(actionId, "accepted"), ...changes }));
    });
    await flushAsync();
    expect(store.get(key).draft).toBe("回执原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["receipt-attachment"]);
    expect(store.get(key).pendingSend).toMatchObject({ actionId, phase: "unknown" });
  });

  it.each([
    ["空对象", {}],
    ["空 itemId", { itemId: "", itemVersion: 1, queueVersion: 2, position: 1 }],
    ["缺少 itemVersion", { itemId: "item", queueVersion: 2, position: 1 }],
    ["缺少 queueVersion", { itemId: "item", itemVersion: 1, position: 1 }],
    ["缺少 position", { itemId: "item", itemVersion: 1, queueVersion: 2 }],
    ["版本类型错误", { itemId: "item", itemVersion: "1", queueVersion: 2, position: 1 }],
    ["非对象", null],
  ])("入队 2xx %s 按 unknown 保留原稿与附件", async (_name, payload) => {
    installFetch({ running: true, enqueue: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "入队回执原稿");
    store.setAttachments(key, [readyAttachment("queue-attachment")]);
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedEnqueues()).toHaveLength(1));
    await act(async () => hangingEnqueues[0](json(payload)));
    await flushAsync();
    expect(store.get(key).draft).toBe("入队回执原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["queue-attachment"]);
    expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
      "data-reason-code",
      "unknown"
    );
  });

  it.each(["send", "enqueue"] as const)("%s 跨挂载迟到畸形回执保留原稿与附件", async (mode) => {
    installFetch({ running: mode === "enqueue", send: ["hang"], enqueue: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "迟到原稿");
    store.setAttachments(key, [readyAttachment("late-attachment")]);
    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() =>
      expect(mode === "send" ? postedActions() : postedEnqueues()).toHaveLength(1)
    );
    first.unmount();
    await mountPanel(store, SCOPE_A);
    await act(async () => {
      if (mode === "send") {
        hangingSends[0](
          json({ ...receipt(postedActions()[0].actionId, "accepted"), generation: GENERATION + 1 })
        );
      } else {
        hangingEnqueues[0](json({ itemId: "item" }));
      }
    });
    await flushAsync();
    expect(store.get(key).draft).toBe("迟到原稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["late-attachment"]);
    if (mode === "send") {
      expect(store.get(key).pendingSend).toMatchObject({
        actionId: postedActions()[0].actionId,
        phase: "unknown",
      });
    }
  });
});

describe("C07 ZCode 动作归属：晚回执、后继动作与配对隔离", () => {
  it("迟到 accepted 只结算原 actionId：后继动作的草稿、附件与锁不被清", async () => {
    installFetch({ send: ["hang"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "同一文案");
    store.setAttachments(key, [readyAttachment("att-original")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const originalActionId = postedActions()[0].actionId;
    expect(store.get(key).pendingSend).toMatchObject({ actionId: originalActionId });
    first.unmount();

    // 模拟另一入口已把会话工作区推进到后继动作 B（同一文案、同一草稿版本）。
    const successorActionId = "act-zcode-successor";
    act(() => {
      store.setPendingSend(key, {
        actionId: successorActionId,
        pairingEpoch: currentPairingEpoch(),
        phase: "in_flight",
        payload: "同一文案",
        draftVersion: store.get(key).draftVersion,
        attachmentIds: ["att-later"],
        createdAt: Date.now() + 1,
      });
      store.setAttachments(key, [readyAttachment("att-later")]);
    });

    // 原动作 A 的迟到受理：只能结算 A；B 仍持有工作区，草稿/附件不得被 A 清掉。
    await act(async () => {
      hangingSends[0](json(receipt(originalActionId, "accepted")));
    });
    await flushAsync();

    expect(store.get(key).pendingSend).toMatchObject({
      actionId: successorActionId,
      phase: "in_flight",
    });
    expect(store.get(key).draft).toBe("同一文案");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-later"]);
    expect(postedActions()).toHaveLength(1);
  });

  it("迟到 accepted 只清原工作区：另一工作区的新草稿与附件原样保留", async () => {
    installFetch({ send: ["hang", "accept"] });
    const store = createWorkspaceStore();
    const keyA = keyOf(SCOPE_A);
    const keyB = keyOf(SCOPE_B);
    store.setDraft(keyA, "A 原稿");
    store.setAttachments(keyA, [readyAttachment("att-a")]);
    store.setDraft(keyB, "B 草稿");
    store.setAttachments(keyB, [readyAttachment("att-b")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const actionA = postedActions()[0].actionId;
    expect(store.get(keyA).pendingSend).toMatchObject({ actionId: actionA });
    first.unmount();

    // 另一工作区完成自己的发送（受理终态清掉 B 的提交批次）。
    await mountPanel(store, SCOPE_B);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(2));
    expect(postedActions()[1].actionId).not.toBe(actionA);
    await flushAsync();
    expect(store.get(keyB).draft).toBe("");
    expect(store.get(keyB).attachments).toEqual([]);

    // B 的新未提交草稿与附件：A 的迟到回执不得碰。
    act(() => {
      store.setDraft(keyB, "B 新稿");
      store.setAttachments(keyB, [readyAttachment("att-b-new")]);
    });
    await act(async () => {
      hangingSends[0](json(receipt(actionA, "accepted")));
    });
    await flushAsync();

    expect(store.get(keyA).pendingSend).toBeNull();
    expect(store.get(keyA).attachments).toEqual([]);
    expect(store.get(keyB).draft).toBe("B 新稿");
    expect(store.get(keyB).attachments.map((item) => item.id)).toEqual(["att-b-new"]);
    expect(postedActions()).toHaveLength(2);
  });

  it("换配对后旧未决仍只读（不授予新 POST），迟到旧回执也不清新稿", async () => {
    installFetch({ send: ["hang", "accept"] });
    const store = createWorkspaceStore();
    const key = keyOf(SCOPE_A);
    store.setDraft(key, "旧配对原稿");
    store.setAttachments(key, [readyAttachment("att-old")]);

    const first = await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const oldActionId = postedActions()[0].actionId;
    expect(store.get(key).pendingSend).toMatchObject({ actionId: oldActionId });
    first.unmount();

    // **T05 / Blocker 1**：配对代际只是页内计数，不是跨页身份证明。换绑/重新配对
    // 后旧未决仍可能已写出 → 恢复为只读待核，**不**授予第二笔 POST；解除只能靠
    // 按原 ID 的只读核对（或用户显式处置）。
    advancePairingEpoch();
    await mountPanel(store, SCOPE_A);
    await waitFor(() => expect(store.get(key).pendingSend?.actionId).toBe(oldActionId));
    expect(sendButton()).toBeDisabled();
    fireEvent.click(sendButton());
    await flushAsync();
    expect(postedActions()).toHaveLength(1);

    // 新配对下的新未提交内容：旧配对的迟到回执不得清掉它。
    act(() => {
      store.setDraft(key, "新配对新稿");
      store.setAttachments(key, [readyAttachment("att-new")]);
    });
    await act(async () => {
      hangingSends[0](json(receipt(oldActionId, "accepted")));
    });
    await flushAsync();

    expect(store.get(key).draft).toBe("新配对新稿");
    expect(store.get(key).attachments.map((item) => item.id)).toEqual(["att-new"]);
  });
});
