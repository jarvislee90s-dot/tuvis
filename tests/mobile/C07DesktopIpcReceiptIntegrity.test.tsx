// C07 独立回归：desktop_ipc 回执的归属完整性。
//
// 契约（本文件只新增测试，不改生产代码）：
// 1. desktop_ipc 回执必须能证明属于**本次原动作**：receipt 是对象、actionId 是
//    非空字符串且等于请求携带的 actionId、delivery 属于
//    accepted / not_sent / rejected / unknown_delivery。
// 2. 任一条件不满足 = 归属不可证明。原动作必须落 unknown（WorkspacePendingSend
//    phase = "unknown"），不得按回执里的 delivery 结算：
//    - accepted 错配不得误清原稿/附件；
//    - not_sent / rejected 错配不得释放为普通重投（外来回执不是本动作零写的证据）；
//    - unknown_delivery 错配不得把核对锚换成外来 ID。
// 3. 共享工作区跨卸载/重挂仍以原 actionId 挂出待确认面板；普通发送入口不得重投。
//    不同会话的共享工作区不受 A 的未知锁影响。
// 4. 正例：actionId 匹配的 accepted 真实回执正常受理，只清本次提交版本与附件。
//
// 文案断言钉中文（与其它 C07 文件同款 pinZhNavigator）。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import type { SendInfo } from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";

import i18n from "@/i18n";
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

const SESSION_A = "sess-c07-ipc-receipt-a";
const SESSION_B = "sess-c07-ipc-receipt-b";
const KEY_A = `https://test-host|codex:${SESSION_A}`;
const KEY_B = `https://test-host|codex:${SESSION_B}`;

function codexSendInfo(): SendInfo {
  return { injectable: true, channels: ["headless_codex_queue"], visibility: "realtime" };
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

type SendPayloadFactory = (body: Record<string, unknown>) => Record<string, unknown>;

interface Routes {
  info?: SendInfo;
  /** POST /session-send 回执：静态对象或按请求体现算。 */
  send?: Record<string, unknown> | SendPayloadFactory;
}

let routes: Routes;
let sendBodies: Array<Record<string, unknown>>;
let actionReads: string[];
let verifyUrls: string[];

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status });
}

function installFetch(): void {
  routes = {};
  sendBodies = [];
  actionReads = [];
  verifyUrls = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost");
    const method = init?.method ?? "GET";
    if (url.pathname === "/m/api/v1/channel") {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 长路径先判：verify ⊃ action；send-info ⊃ send。
    if (url.pathname === "/m/api/v1/codex/action/verify") {
      verifyUrls.push(url.searchParams.get("action_id") ?? "");
      return json({ outcome: "unresolved", stage: "settled" });
    }
    if (url.pathname === "/m/api/v1/codex/action/manual-resume") {
      throw new Error("C07 回执完整性用例不得创建人工继续后继");
    }
    if (url.pathname === "/m/api/v1/codex/action") {
      const actionId = url.searchParams.get("action_id") ?? "";
      actionReads.push(actionId);
      return json({ actionId, state: "unknown", position: null, receipt: null });
    }
    if (url.pathname === "/m/api/v1/codex/queue") {
      return json({ actions: [], blockedReasonCode: null });
    }
    if (url.pathname === "/m/api/v1/session-send-info") {
      return json(routes.info ?? codexSendInfo());
    }
    if (url.pathname === "/m/api/v1/session-approve-options") {
      return json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.pathname === "/m/api/v1/session-question") {
      return json({ available: false, questions: [] });
    }
    if (url.pathname === "/m/api/v1/session-send/guarded" && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      sendBodies.push(body);
      const payload = typeof routes.send === "function" ? routes.send(body) : routes.send;
      return json(payload ?? { status: "delivered" });
    }
    if (url.pathname === "/m/api/v1/session-queue/guarded") {
      return json({ hostId: "test-host", items: [] });
    }
    throw new Error(`C07 desktop_ipc 回执用例 unexpected fetch: ${url} ${method}`);
  });
  vi.stubGlobal("fetch", fetchMock);
}

async function flushAsync(): Promise<void> {
  for (let i = 0; i < 12; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

/** 生产接线的等价 harness：真实 workspace store 持有草稿/附件/未决身份，
 *  composer 的写入口与 SessionDetail 传给它的回调同口径。 */
function SharedWorkspaceComposer({
  store,
  workspaceId,
  sessionId,
}: {
  store: WorkspaceStore;
  workspaceId: string;
  sessionId: string;
}) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(workspaceId, onChange),
    [store, workspaceId]
  );
  const getSnapshot = useCallback(() => store.get(workspaceId), [store, workspaceId]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  const workspaceSendBinding = useMemo(
    () => bindWorkspaceSend(store, workspaceId),
    [store, workspaceId]
  );
  return (
    <MessageComposer
      expectedHostId="test-host"
      key={`composer-${sessionId}-${workspaceId}`}
      session={{ id: sessionId, agentType: "codex" }}
      workspaceSendBinding={workspaceSendBinding}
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
  sessionId: string
): Promise<ReturnType<typeof render>> {
  const view = render(
    <SharedWorkspaceComposer store={store} workspaceId={workspaceId} sessionId={sessionId} />
  );
  await screen.findByTestId("composer-input");
  await flushAsync();
  return view;
}

async function clickSend(): Promise<void> {
  fireEvent.click(screen.getByTestId("composer-send"));
  await flushAsync();
}

/** 待确认面板展示的动作短 ID（前 8 位；面板缺失时返回空串供软断言报告）。 */
function panelActionShort(): string {
  const text = screen.queryByTestId("codex-recovery-action-id")?.textContent ?? "";
  const prefix = i18n.t("mobile.codex.composer.recoveryActionRef", { short: "" });
  return text.replace(prefix, "").trim();
}

/** 归属不可证明的共同验收：unknown + 原稿/附件保留 + 面板沿原 ID + 无普通重试。 */
function expectUnknownPreserved(
  store: WorkspaceStore,
  key: string,
  actionId: string,
  expectedDraft: string,
  expectedAttachmentId: string
): void {
  const state = store.get(key);
  expect.soft(state.pendingSend).not.toBeNull();
  expect.soft(state.pendingSend?.actionId).toBe(actionId);
  expect.soft(state.pendingSend?.phase).toBe("unknown");
  expect.soft(state.draft).toBe(expectedDraft);
  expect.soft(state.attachments.map((item) => item.id)).toEqual([expectedAttachmentId]);
  expect.soft(screen.queryByTestId("codex-recovery-panel")).not.toBeNull();
  expect.soft(panelActionShort()).toBe(actionId.slice(0, 8));
  // 结果未知时绝不出现普通重试（双投窗口）。
  expect.soft(screen.queryByTestId("codex-retry-notsent")).toBeNull();
}

/** 普通发送入口不得建立第二个动作/重投。 */
async function expectNoOrdinaryResend(
  store: WorkspaceStore,
  key: string,
  actionId: string,
  expectedSends: number
): Promise<void> {
  await clickSend();
  await flushAsync();
  expect.soft(sendBodies).toHaveLength(expectedSends);
  expect.soft(store.get(key).pendingSend?.actionId).toBe(actionId);
}

describe("C07 desktop_ipc：有效回执正例", () => {
  it("actionId 匹配的 accepted 回执正常受理，只清本次提交的稿与附件", async () => {
    installFetch();
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-valid-1",
        envelopeId: "env-valid-1",
        reasonCode: null,
      },
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "有效受理原稿");
    store.setAttachments(KEY_A, [attachment("valid-att")]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("");
    expect(store.get(KEY_A).attachments).toEqual([]);
    expect(screen.getByTestId("send-receipt-codex-accepted")).toBeTruthy();
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(screen.queryByTestId("codex-retry-notsent")).toBeNull();
  });

  it.each(["not_sent", "rejected"] as const)(
    "actionId 匹配的 %s 回执按明确未送达结算：保留稿/附件供显式重试",
    async (delivery) => {
      installFetch();
      routes.send = (body) => ({
        status: "desktop_ipc",
        receipt: {
          actionId: body.actionId,
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: "env-valid-not-sent",
          reasonCode: delivery,
        },
      });
      const store = createWorkspaceStore();
      const draft = `有效 ${delivery} 原稿`;
      const attachmentId = `att-valid-${delivery}`;
      store.setDraft(KEY_A, draft);
      store.setAttachments(KEY_A, [attachment(attachmentId)]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      expect(store.get(KEY_A).pendingSend).toBeNull();
      expect(store.get(KEY_A).draft).toBe(draft);
      expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual([attachmentId]);
      expect(screen.getByTestId("send-receipt-codex-failed")).toBeTruthy();
      expect(screen.getByTestId("codex-retry-notsent")).toBeTruthy();
      expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    }
  );

  it("actionId 匹配的 unknown_delivery 仍挂原动作待核面板，保留稿/附件且无普通重试", async () => {
    installFetch();
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "unknown_delivery",
        route: "desktop_ipc",
        turnId: null,
        envelopeId: "env-valid-unknown",
        reasonCode: "ipc_timeout",
      },
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "有效 unknown 原稿");
    store.setAttachments(KEY_A, [attachment("att-valid-unknown")]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    expectUnknownPreserved(store, KEY_A, actionId, "有效 unknown 原稿", "att-valid-unknown");
    await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
  });
});

describe("C07 desktop_ipc：终态回执 actionId 错配不得结算原动作", () => {
  it.each(["accepted", "not_sent", "rejected"] as const)(
    "delivery=%s 但 actionId 指向外来动作：原动作转 unknown、原稿/附件保留、不释放普通重投",
    async (delivery) => {
      installFetch();
      routes.send = () => ({
        status: "desktop_ipc",
        receipt: {
          actionId: `act-foreign-${delivery}`,
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: "env-foreign",
          reasonCode: delivery === "accepted" ? null : delivery,
        },
      });
      const store = createWorkspaceStore();
      const draft = `错配 ${delivery} 原稿`;
      const attachmentId = `att-mismatch-${delivery}`;
      store.setDraft(KEY_A, draft);
      store.setAttachments(KEY_A, [attachment(attachmentId)]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      const actionId = String(sendBodies[0].actionId);
      expect(actionId).not.toBe("");
      expectUnknownPreserved(store, KEY_A, actionId, draft, attachmentId);
      // 外来 accepted / not_sent / rejected 都不得出现在本动作的回执槽。
      expect.soft(screen.queryByTestId("send-receipt-codex-accepted")).toBeNull();
      expect.soft(screen.queryByTestId("send-receipt-codex-failed")).toBeNull();
      await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
    }
  );

  it("delivery=unknown_delivery 但 actionId 错配：核对面板仍沿原动作锚，不换成外来 ID", async () => {
    installFetch();
    routes.send = () => ({
      status: "desktop_ipc",
      receipt: {
        actionId: "act-foreign-unknown",
        delivery: "unknown_delivery",
        route: "desktop_ipc",
        turnId: null,
        envelopeId: "env-foreign",
        reasonCode: "ipc_timeout",
      },
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "unknown 错配原稿");
    store.setAttachments(KEY_A, [attachment("att-unknown-mismatch")]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    expectUnknownPreserved(store, KEY_A, actionId, "unknown 错配原稿", "att-unknown-mismatch");
    // 核对只读 GET 必须沿原动作锚。
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    expect.soft(verifyUrls.at(-1)).toBe(actionId);
    await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
  });
});

describe("C07 desktop_ipc：回执缺失或非法形状", () => {
  it.each(["accepted", "not_sent", "rejected"] as const)(
    "receipt 缺 actionId（delivery=%s）：不得按 delivery 结算原动作",
    async (delivery) => {
      installFetch();
      routes.send = () => ({
        status: "desktop_ipc",
        receipt: {
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: "env-missing-action-id",
          reasonCode: delivery === "accepted" ? null : delivery,
        },
      });
      const store = createWorkspaceStore();
      const draft = `缺 actionId ${delivery} 原稿`;
      const attachmentId = `att-missing-${delivery}`;
      store.setDraft(KEY_A, draft);
      store.setAttachments(KEY_A, [attachment(attachmentId)]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      const actionId = String(sendBodies[0].actionId);
      expect(actionId).not.toBe("");
      expectUnknownPreserved(store, KEY_A, actionId, draft, attachmentId);
      await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
    }
  );

  it.each(["delivered", "maybe_accepted", null] as const)(
    "delivery=%s 不是 desktop_ipc 合法枚举：按 unknown 保留原动作",
    async (delivery) => {
      installFetch();
      routes.send = (body) => ({
        status: "desktop_ipc",
        receipt: {
          actionId: body.actionId,
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: "env-invalid-delivery",
          reasonCode: null,
        },
      });
      const store = createWorkspaceStore();
      const draft = `非法 delivery ${String(delivery)} 原稿`;
      const attachmentId = `att-invalid-delivery-${String(delivery)}`;
      store.setDraft(KEY_A, draft);
      store.setAttachments(KEY_A, [attachment(attachmentId)]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      const actionId = String(sendBodies[0].actionId);
      expect(actionId).not.toBe("");
      expectUnknownPreserved(store, KEY_A, actionId, draft, attachmentId);
      await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
    }
  );

  const malformedShapes: Array<[string, SendPayloadFactory]> = [
    ["receipt 整体缺失", () => ({ status: "desktop_ipc" })],
    ["receipt 为 null", () => ({ status: "desktop_ipc", receipt: null })],
    ["receipt 为非对象字符串", () => ({ status: "desktop_ipc", receipt: "accepted" })],
    ["receipt 为数组", () => ({ status: "desktop_ipc", receipt: [] })],
  ];

  it.each(malformedShapes)(
    "非法形状（%s）不得清稿：按 unknown 保留原动作",
    async (_label, makePayload) => {
      installFetch();
      routes.send = makePayload;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "非法形状原稿");
      store.setAttachments(KEY_A, [attachment("att-malformed-shape")]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      const actionId = String(sendBodies[0].actionId);
      expect(actionId).not.toBe("");
      expectUnknownPreserved(store, KEY_A, actionId, "非法形状原稿", "att-malformed-shape");
      await expectNoOrdinaryResend(store, KEY_A, actionId, 1);
    }
  );
});

describe("C07 desktop_ipc：共享工作区与重挂", () => {
  it("错配 accepted 后卸载重挂：A 仍沿原 actionId 待核对；B 会话不受锁；普通发送不重投", async () => {
    installFetch();
    routes.send = (body) => {
      const text = String(body.text ?? "");
      if (text.includes("B 会话正常稿")) {
        return {
          status: "desktop_ipc",
          receipt: {
            actionId: body.actionId,
            delivery: "accepted",
            route: "desktop_ipc",
            turnId: "turn-b",
            envelopeId: "env-b",
            reasonCode: null,
          },
        };
      }
      return {
        status: "desktop_ipc",
        receipt: {
          actionId: "act-foreign-accepted",
          delivery: "accepted",
          route: "desktop_ipc",
          turnId: null,
          envelopeId: "env-foreign",
          reasonCode: null,
        },
      };
    };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "A 错配原稿");
    store.setAttachments(KEY_A, [attachment("att-a-kept")]);

    const first = await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();
    const actionA = String(sendBodies[0].actionId);
    expect(actionA).not.toBe("");
    expectUnknownPreserved(store, KEY_A, actionA, "A 错配原稿", "att-a-kept");

    // 卸载 → 重挂：共享工作区必须恢复同一 actionId 的待确认面板。
    first.unmount();
    const aRemount = await mountComposer(store, KEY_A, SESSION_A);
    expect.soft(screen.queryByTestId("codex-recovery-panel")).not.toBeNull();
    expect.soft(panelActionShort()).toBe(actionA.slice(0, 8));
    expect.soft(store.get(KEY_A).draft).toBe("A 错配原稿");
    expect.soft(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["att-a-kept"]);

    // 同一 store 的另一个会话：B 的未决身份不被 A 串锁，可正常发送并结算。
    aRemount.unmount();
    const second = await mountComposer(store, KEY_B, SESSION_B);
    act(() => store.setDraft(KEY_B, "B 会话正常稿"));
    act(() => store.setAttachments(KEY_B, [attachment("att-b")]));
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    await flushAsync();
    expect.soft(store.get(KEY_A).pendingSend?.actionId).toBe(actionA);
    expect.soft(store.get(KEY_B).pendingSend).toBeNull();
    expect.soft(store.get(KEY_B).draft).toBe("");
    expect.soft(store.get(KEY_B).attachments).toEqual([]);
    second.unmount();

    // 切回 A：仍是原动作的待确认面板，草稿/附件原样保留。
    await mountComposer(store, KEY_A, SESSION_A);
    expect.soft(screen.queryByTestId("codex-recovery-panel")).not.toBeNull();
    expect.soft(panelActionShort()).toBe(actionA.slice(0, 8));
    expect.soft(store.get(KEY_A).draft).toBe("A 错配原稿");
    expect.soft(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["att-a-kept"]);
    expect.soft(screen.queryByTestId("codex-retry-notsent")).toBeNull();
    await expectNoOrdinaryResend(store, KEY_A, actionA, 2);
  });
});
