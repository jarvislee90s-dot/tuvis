// C07 独立回归：MessageComposer 在「无工作区绑定」下的异常 codex_queued 失败安全，
// 以及未知发送状态跨重挂 / 跨会话 / 跨配对的隔离，外加旧队列快照 CAS 失效闸门。
//
// 本文件独立存在，只新增测试，不改生产代码。覆盖四组缺口：
// 1. 无 workspaceSendBinding 时，服务端/代理返回归属不可证明的 codex_queued
//    （原请求无 actionId、有 actionId 但回执缺失/错配/位次无效）：
//    必须显示「发送结果待核对」（codexUntracked），不冒充入队成功，不清原稿/附件，
//    不自动发起第二次投递；
// 2. 同一配对、同一会话卸载重挂后，未知态必须仍然可见且普通发送入口不得重投
//    （有 actionId 的挂起动作应写回 unknown；无 actionId 的不可跟踪结果也必须
//    fail-closed，不得因重挂而解锁）；
// 3. 切换会话或进入新配对后，旧会话/旧配对的未知锁不得串到新上下文；
// 4. 旧动作 A 的队列快照到达时共享工作区 CAS 已失效：不得用该快照更新本地位次，
//    也不得据此继续发起 GET /codex/action 查账。
//
// 接线口径：生产路径是 App 按 workspaceKey 持有 store，SessionDetail 把快照与写回
// 回调传给 MessageComposer。这里用同一套真实 workspace store + useSyncExternalStore
// harness，但**故意省略 workspaceSendBinding** 来覆盖独立用法；CAS 用例显式注入
// 一个 updateQueuedPosition 返回 false 的绑定包装，模拟 store 侧所有权已变化。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspacePendingSend,
  type WorkspaceSendBinding,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import type { SendInfo } from "@/mobile/api";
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

const SESSION_A = "sess-c07-queued-untracked-a";
const SESSION_B = "sess-c07-queued-untracked-b";
const KEY_A = `https://test-host|codex:${SESSION_A}`;
const KEY_B = `https://test-host|codex:${SESSION_B}`;

/** Codex APP 通道（headless_codex_ 前缀）→ composer 会生成 actionId。 */
function codexSendInfo(): SendInfo {
  return { injectable: true, channels: ["headless_codex_queue"], visibility: "realtime" };
}

/** 非 Codex 通道 → composer 不生成 actionId（请求体确实无 ID）。 */
function nonCodexSendInfo(): SendInfo {
  return { injectable: true, channels: ["tmux"], visibility: "realtime" };
}

function attachment(id: string): PendingAttachment {
  return {
    id,
    name: `${id}.bin`,
    isImage: false,
    status: "ready",
    path: `/tmp/${id}.bin`,
  };
}

interface Routes {
  info?: SendInfo;
  /** POST /session-send 回执：静态对象，或按请求体现算（回显 actionId）。 */
  send?: Record<string, unknown> | ((body: Record<string, unknown>) => Record<string, unknown>);
  /** GET /codex/queue 回执。 */
  queue?: () => Response | Promise<Response>;
  /** GET /codex/action?action_id= 回执。 */
  action?: (actionId: string) => Response | Promise<Response>;
}

let routes: Routes;
let sendBodies: Array<Record<string, unknown>>;
let actionReads: string[];

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status });
}

function installFetch(): void {
  routes = {};
  sendBodies = [];
  actionReads = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const parsed = new URL(url, "http://localhost");
    if (parsed.pathname === "/m/api/v1/channel") {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 长路径先判：verify ⊃ action；send-info ⊃ send。
    if (parsed.pathname === "/m/api/v1/codex/action/verify") {
      return json({ outcome: "unresolved", stage: "settled" });
    }
    if (parsed.pathname === "/m/api/v1/codex/action/manual-resume") {
      throw new Error("C07：本组用例不得创建后继动作");
    }
    if (parsed.pathname === "/m/api/v1/codex/action") {
      const actionId = parsed.searchParams.get("action_id") ?? "";
      actionReads.push(actionId);
      return routes.action?.(actionId) ?? json({ actionId, state: "unknown", position: null });
    }
    if (parsed.pathname === "/m/api/v1/codex/queue") {
      return routes.queue?.() ?? json({ actions: [], blockedReasonCode: null });
    }
    if (parsed.pathname === "/m/api/v1/session-send-info") {
      return json(routes.info ?? nonCodexSendInfo());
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
    if (parsed.pathname === "/m/api/v1/session-send/guarded" && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      sendBodies.push(body);
      const payload = typeof routes.send === "function" ? routes.send(body) : routes.send;
      return json(payload ?? { status: "delivered" });
    }
    if (parsed.pathname === "/m/api/v1/session-queue/guarded") {
      return json({ hostId: "test-host", items: [] });
    }
    throw new Error(`C07 队列归属用例 unexpected fetch: ${url} ${method}`);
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

/** 生产接线的等价 harness：真实 workspace store 持有草稿/附件/未决身份。
 *  binding 缺省 = 「无工作区绑定」的独立用法（但父层仍持快照，跨重挂可恢复）。 */
function ComposerHarness({
  store,
  workspaceId,
  sessionId,
  binding,
}: {
  store: WorkspaceStore;
  workspaceId: string;
  sessionId: string;
  binding?: WorkspaceSendBinding;
}) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(workspaceId, onChange),
    [store, workspaceId]
  );
  const getSnapshot = useCallback(() => store.get(workspaceId), [store, workspaceId]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  return (
    <MessageComposer
      expectedHostId="test-host"
      session={{ id: sessionId, agentType: "codex" }}
      workspaceSendBinding={binding}
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(workspaceId, value)}
      onClearSubmittedDraft={(submittedVersion) =>
        store.clearDraftIfVersion(workspaceId, submittedVersion)
      }
      attachments={state.attachments}
      attachmentVersion={state.attachmentVersion}
      onAttachmentsChange={(value) => store.setAttachments(workspaceId, value)}
      onClearSubmittedAttachments={(ids) => store.clearSubmittedAttachments(workspaceId, ids)}
      pendingSend={state.pendingSend}
      sendOutcome={state.sendOutcome}
      onPendingSendChange={(pending) => store.setPendingSend(workspaceId, pending)}
    />
  );
}

async function mountComposer(
  store: WorkspaceStore,
  workspaceId: string,
  sessionId: string,
  binding?: WorkspaceSendBinding
): Promise<ReturnType<typeof render>> {
  const view = render(
    <ComposerHarness
      store={store}
      workspaceId={workspaceId}
      sessionId={sessionId}
      binding={binding}
    />
  );
  await screen.findByTestId("composer-input");
  await flushAsync();
  return view;
}

async function typeDraft(text: string): Promise<void> {
  await act(async () => {
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: text } });
  });
  await flushAsync();
}

async function clickSend(): Promise<void> {
  fireEvent.click(screen.getByTestId("composer-send"));
  await flushAsync();
}

/** 未知发送状态的可观察面：可跟踪动作用待核对面板，不可跟踪结果用待核对 chip。 */
function unknownSurface(): HTMLElement | null {
  return (
    screen.queryByTestId("codex-recovery-panel") ??
    screen.queryByTestId("send-receipt-codex-untracked")
  );
}

/** 异常回执失败安全的共同验收：待核对可见、没有入队成功、原稿/附件保留、不重投。 */
async function expectUntrackedFailSafe(
  store: WorkspaceStore,
  key: string,
  expectedDraft: string,
  expectedAttachmentId: string,
  expectedSends: number
): Promise<void> {
  expect.soft(screen.queryByTestId("send-receipt-codex-untracked")).not.toBeNull();
  expect.soft(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
  expect.soft(store.get(key).draft).toBe(expectedDraft);
  expect.soft(store.get(key).attachments.map((item) => item.id)).toEqual([expectedAttachmentId]);
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  expect.soft(sendBodies).toHaveLength(expectedSends);
}

describe("C07 无绑定：异常 codex_queued 的失败安全", () => {
  const noIdCases: Array<[string, (body: Record<string, unknown>) => Record<string, unknown>]> = [
    ["回执也缺失 actionId", () => ({ status: "codex_queued", position: 1 })],
    [
      "回执带外来 actionId",
      () => ({ status: "codex_queued", actionId: "act-foreign", position: 1 }),
    ],
  ];

  it.each(noIdCases)(
    "原请求无 actionId（%s）：显示待核对而非入队成功，原稿/附件保留且不重投",
    async (_label, makeReceipt) => {
      installFetch();
      routes.info = nonCodexSendInfo();
      routes.send = makeReceipt;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "无 ID 异常原稿");
      store.setAttachments(KEY_A, [attachment("animated-no-id")]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      // 前置条件自证：本次请求确实没有 actionId。
      expect(sendBodies[0]?.actionId).toBeUndefined();
      expect(String(sendBodies[0]?.text)).toContain("无 ID 异常原稿");
      expect(String(sendBodies[0]?.text)).toContain('path="/tmp/animated-no-id.bin"');
      await expectUntrackedFailSafe(store, KEY_A, "无 ID 异常原稿", "animated-no-id", 1);
    }
  );

  const withIdCases: Array<[string, (body: Record<string, unknown>) => Record<string, unknown>]> = [
    ["回执缺失 actionId", () => ({ status: "codex_queued", position: 1 })],
    [
      "回执 actionId 错配",
      () => ({ status: "codex_queued", actionId: "act-foreign", position: 1 }),
    ],
    ["回执位次无效", (body) => ({ status: "codex_queued", actionId: body.actionId, position: 0 })],
  ];

  it.each(withIdCases)(
    "原请求有 actionId（%s）：不得冒充入队，保留原稿/附件且不重投",
    async (_label, makeReceipt) => {
      installFetch();
      routes.info = codexSendInfo();
      routes.send = makeReceipt;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "有 ID 异常原稿");
      store.setAttachments(KEY_A, [attachment("animated-has-id")]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      expect(typeof sendBodies[0]?.actionId).toBe("string");
      expect(String(sendBodies[0]?.actionId)).not.toBe("");
      await expectUntrackedFailSafe(store, KEY_A, "有 ID 异常原稿", "animated-has-id", 1);
    }
  );
});

describe("C07 无绑定：未知态跨卸载重挂（同配对同会话）", () => {
  it("原请求有 actionId：回执归属失败应写回 unknown，重挂仍显示待核对且普通发送不重投", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign", position: 1 };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "有 ID 重挂原稿");
    store.setAttachments(KEY_A, [attachment("remount-has-id")]);

    const first = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();
    const actionId = String(sendBodies[0]?.actionId);
    expect(actionId).not.toBe("");
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);

    // 回执已到且归属校验失败：这不是「仍在途」，必须落 unknown 供重挂恢复。
    expect.soft(store.get(KEY_A).pendingSend).toMatchObject({ actionId, phase: "unknown" });
    first.unmount();

    await mountComposer(store, KEY_A, SESSION_A);
    expect.soft(screen.queryByTestId("codex-recovery-panel")).not.toBeNull();
    expect
      .soft(screen.queryByTestId("codex-recovery-action-id")?.textContent ?? "")
      .toContain(actionId.slice(0, 8));
    expect.soft(store.get(KEY_A).draft).toBe("有 ID 重挂原稿");
    expect.soft(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["remount-has-id"]);

    // 普通发送入口不得重投同一逻辑发送。
    await clickSend();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect.soft(sendBodies).toHaveLength(1);
  });

  it("原请求无 actionId：重挂后未知态不得丢失，普通发送不得重投", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "无 ID 重挂原稿");
    store.setAttachments(KEY_A, [attachment("remount-no-id")]);

    const first = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();
    expect(screen.queryByTestId("send-receipt-codex-untracked")).not.toBeNull();
    expect(store.get(KEY_A).pendingSend).toBeNull();
    first.unmount();

    await mountComposer(store, KEY_A, SESSION_A);
    // 无 actionId 可锚定，但「结果未知」是会话级安全事实：重挂后仍须可见。
    expect.soft(unknownSurface()).not.toBeNull();
    expect.soft(store.get(KEY_A).draft).toBe("无 ID 重挂原稿");
    expect.soft(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["remount-no-id"]);

    // 未确认结果绝不允许普通重投（否则就是双投窗口）。
    await clickSend();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect.soft(sendBodies).toHaveLength(1);
  });
});

describe("C07 无绑定：会话 / 配对切换不得串锁", () => {
  it("同一工作区快照切换会话时，未跟踪未知不锁新会话", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "旧会话原稿");
    const view = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await act(async () => {
      view.rerender(<ComposerHarness store={store} workspaceId={KEY_A} sessionId={SESSION_B} />);
    });
    await flushAsync();
    expect(unknownSurface()).toBeNull();
    await typeDraft("新会话原稿");
    await clickSend();
    expect(sendBodies).toHaveLength(2);
  });

  it("A 会话的未跟踪未知不锁 B 会话，也不在 B 上显示", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "A 异常原稿");
    store.setAttachments(KEY_A, [attachment("cross-session-a")]);

    const view = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();
    expect(screen.queryByTestId("send-receipt-codex-untracked")).not.toBeNull();

    // 同一 composer 实例切换到 B（SessionDetail 换会话的共享实例路径）。
    await act(async () => {
      view.rerender(<ComposerHarness store={store} workspaceId={KEY_B} sessionId={SESSION_B} />);
    });
    await flushAsync();
    await screen.findByTestId("composer-input");
    await typeDraft("B 会话正常稿");

    expect.soft(unknownSurface()).toBeNull();
    await clickSend();
    await flushAsync();
    expect.soft(sendBodies).toHaveLength(2);
    expect.soft(String(sendBodies[1]?.text)).toContain("B 会话正常稿");
  });

  it("进入新配对后旧未跟踪未知不锁同一会话，也不继续显示", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "旧配对异常原稿");
    store.setAttachments(KEY_A, [attachment("cross-pairing")]);

    const view = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();
    expect(screen.queryByTestId("send-receipt-codex-untracked")).not.toBeNull();

    act(() => {
      advancePairingEpoch();
    });
    view.rerender(<ComposerHarness store={store} workspaceId={KEY_A} sessionId={SESSION_A} />);
    await flushAsync();
    await typeDraft("新配对正常稿");

    expect.soft(unknownSurface()).toBeNull();
    await clickSend();
    await flushAsync();
    expect.soft(sendBodies).toHaveLength(2);
    expect.soft(String(sendBodies[1]?.text)).toContain("新配对正常稿");
  });

  it("新配对不对旧配对遗留的 pendingSend 串锁：普通发送仍可建立新动作", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "新配对正常稿");
    const stalePending: WorkspacePendingSend = {
      actionId: "act-old-pairing",
      pairingEpoch: currentPairingEpoch(),
      phase: "unknown",
      payload: "旧配对原稿",
      draftVersion: 0,
      attachmentIds: [],
      createdAt: 1,
    };
    // 先在旧配对下写入，再进入新配对（store 不会因代际前进自动清历史键）。
    store.setPendingSend(KEY_A, stalePending);
    act(() => {
      advancePairingEpoch();
    });

    await mountComposer(store, KEY_A, SESSION_A);
    // 旧配对的待核对面板不得跨代际显示。
    expect.soft(screen.queryByTestId("codex-recovery-panel")).toBeNull();

    await clickSend();
    await flushAsync();
    expect.soft(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect.soft(sendBodies).toHaveLength(1);
    expect.soft(String(sendBodies[0]?.text)).toContain("新配对正常稿");
  });
});

describe("C07 队列快照 CAS 失效", () => {
  it("旧 A 队列快照 CAS 已失效：不更新本地位次，也不继续发起 action 查账", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = (body) => ({ status: "codex_queued", actionId: body.actionId, position: 1 });
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "CAS 快照原稿");

    // 模拟共享工作区所有权已变化：CAS 必然未命中（返回 false，无副作用）。
    const updateQueuedPosition = vi.fn(() => false);
    const binding: WorkspaceSendBinding = {
      ...bindWorkspaceSend(store, KEY_A),
      updateQueuedPosition,
    };

    await mountComposer(store, KEY_A, SESSION_A, binding);
    vi.useFakeTimers();
    await clickSend();
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    const actionId = String(sendBodies[0]?.actionId);
    expect(actionId).not.toBe("");
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect(store.get(KEY_A).sendOutcome).toMatchObject({
      actionId,
      queued: true,
      position: 1,
    });

    // 旧 A 快照到达（位次已变为 5）：CAS 未命中 → 本地回执/工作区都不得更新。
    routes.queue = () =>
      json({
        actions: [{ actionId, state: "queued", position: 5, receipt: null, stage: "queued" }],
        blockedReasonCode: null,
      });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flushAsync();

    expect(updateQueuedPosition).toHaveBeenCalledWith(currentPairingEpoch(), actionId, actionId, 5);
    expect.soft(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect
      .soft(store.get(KEY_A).sendOutcome)
      .toMatchObject({ actionId, queued: true, position: 1 });
    expect.soft(actionReads).toEqual([]);

    // 下一份旧快照不含 A：正常路径会触发 GET /codex/action；CAS 失效后不得继续查账。
    routes.queue = () => json({ actions: [], blockedReasonCode: null });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flushAsync();

    expect.soft(actionReads).toEqual([]);
    expect.soft(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect.soft(sendBodies).toHaveLength(1);
  });
});
