// C07 独立回归：desktop_ipc ActionReceipt 的字段形状完整性。
//
// 契约（本文件只加测试，不改生产代码）：
// `POST /session-send` 返回 `{status:"desktop_ipc", receipt}` 时，receipt 必须能证明
// 它属于**本次原动作**，否则不得按 delivery 结算原动作：
//   - receipt 是非数组对象；actionId 是非空字符串且等于请求携带的 actionId；
//   - delivery 是字符串枚举 accepted / not_sent / rejected / unknown_delivery
//     （数组即使 `String(["accepted"]) === "accepted"` 也不是合法回执）；
//   - route 是字符串枚举 desktop_ipc / headless_compat / none；
//   - turnId / envelopeId / reasonCode 三个键**必须存在**，且值只能是 string 或 null
//     （后端 serde 恒输出这三个键；缺键 = 无法证明协议完整）。
//
// 任一不满足 = 归属不可证明：原动作落 unknown（WorkspacePendingSend phase =
// "unknown"），不得清原提交的草稿/附件，不得释放为普通重投；待确认面板必须沿
// **请求携带的原 actionId** 挂出，核对接口也用该 ID。
//
// 另覆盖一个时序回归：旧 not_sent（failed chip）回执后，用户显式重试创建新动作，
// 新动作收到 malformed 回执时，旧 failed 回执不得挡住新动作的 unknown 面板。
//
// 正例同时锁定 route=none / turnId=null / envelopeId=null / reasonCode=null 等
// 真实后端会下发的合法形态，防止修复时把合法回执误判成 malformed。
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

const SESSION_A = "sess-c07-ipc-shape-a";
const KEY_A = `https://test-host|codex:${SESSION_A}`;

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
      throw new Error("C07 回执形状用例不得创建人工继续后继");
    }
    if (url.pathname === "/m/api/v1/codex/action") {
      const actionId = url.searchParams.get("action_id") ?? "";
      actionReads.push(actionId);
      // 待确认面板挂载后的只读轮询：如实返回「仍未知」，不冒充送达。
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
    throw new Error(`C07 desktop_ipc 回执形状用例 unexpected fetch: ${url} ${method}`);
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

/** 生产接线的等价 harness：真实 workspace store 持有草稿/附件/未决身份。 */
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

/** 归属不可证明的共同验收：unknown + 原稿/附件保留 + 面板沿原 actionId + 无普通重试。
 *  面板在场时再点一次「检查是否送达」，证明核对接口用的也是原 actionId。 */
async function expectUnknownPreserved(
  store: WorkspaceStore,
  actionId: string,
  expectedDraft: string,
  expectedAttachmentId: string
): Promise<void> {
  const state = store.get(KEY_A);
  expect.soft(state.pendingSend).not.toBeNull();
  expect.soft(state.pendingSend?.actionId).toBe(actionId);
  expect.soft(state.pendingSend?.phase).toBe("unknown");
  expect.soft(state.draft).toBe(expectedDraft);
  expect.soft(state.attachments.map((item) => item.id)).toEqual([expectedAttachmentId]);
  expect.soft(screen.queryByTestId("codex-recovery-panel")).not.toBeNull();
  expect.soft(panelActionShort()).toBe(actionId.slice(0, 8));
  // 结果未知时绝不出现普通重试（双投窗口）。
  expect.soft(screen.queryByTestId("codex-retry-notsent")).toBeNull();
  expect.soft(screen.queryByTestId("send-receipt-codex-accepted")).toBeNull();
  expect.soft(screen.queryByTestId("send-receipt-codex-failed")).toBeNull();
  expect.soft(screen.queryByTestId("send-receipt-failed")).toBeNull();

  const check = screen.queryByTestId("codex-recovery-check");
  if (check !== null) {
    fireEvent.click(check);
    await flushAsync();
    expect.soft(verifyUrls.at(-1)).toBe(actionId);
  }
}

/** 普通发送入口不得建立第二个动作/重投。 */
async function expectNoOrdinaryResend(
  store: WorkspaceStore,
  actionId: string,
  expectedSends: number
): Promise<void> {
  await clickSend();
  await flushAsync();
  expect.soft(sendBodies).toHaveLength(expectedSends);
  expect.soft(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
}

describe("C07 desktop_ipc 回执形状：有效正例", () => {
  it("字段完整的 accepted 回执正常受理，只清本次提交的稿与附件", async () => {
    installFetch();
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-shape-valid",
        envelopeId: "env-shape-valid",
        reasonCode: null,
      },
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "形状完整 accepted 原稿");
    store.setAttachments(KEY_A, [attachment("att-shape-valid-accepted")]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const actionId = String(sendBodies[0].actionId ?? "");
    expect(actionId).not.toBe("");
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("");
    expect(store.get(KEY_A).attachments).toEqual([]);
    expect(screen.getByTestId("send-receipt-codex-accepted")).toBeTruthy();
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
  });

  it("route=none、turnId/envelopeId/reasonCode=null 的 not_sent 回执是合法明确未送达", async () => {
    installFetch();
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "not_sent",
        // 后端前台预算耗尽的 not_sent 回执即 ControlRoute::None。
        route: "none",
        turnId: null,
        envelopeId: null,
        reasonCode: null,
      },
    });
    const store = createWorkspaceStore();
    const draft = "形状完整 not_sent 原稿";
    const attachmentId = "att-shape-valid-not-sent";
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
  });

  it("字段完整的 unknown_delivery 回执挂原 actionId 的待确认面板", async () => {
    installFetch();
    routes.send = (body) => ({
      status: "desktop_ipc",
      receipt: {
        actionId: body.actionId,
        delivery: "unknown_delivery",
        route: "desktop_ipc",
        turnId: null,
        envelopeId: "env-shape-valid-unknown",
        reasonCode: "ipc_timeout",
      },
    });
    const store = createWorkspaceStore();
    const draft = "形状完整 unknown 原稿";
    const attachmentId = "att-shape-valid-unknown";
    store.setDraft(KEY_A, draft);
    store.setAttachments(KEY_A, [attachment(attachmentId)]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const actionId = String(sendBodies[0].actionId ?? "");
    expect(actionId).not.toBe("");
    await expectUnknownPreserved(store, actionId, draft, attachmentId);
    await expectNoOrdinaryResend(store, actionId, 1);
  });
});

describe("C07 desktop_ipc 回执形状：字段缺失/类型错误一律落 unknown", () => {
  type ReceiptFactory = (actionId: string) => Record<string, unknown>;
  const malformedReceipts: Array<[string, ReceiptFactory]> = [
    [
      'delivery 为单元素数组（String(["accepted"]) 会被误当成 accepted）',
      (actionId) => ({
        actionId,
        delivery: ["accepted"],
        route: "desktop_ipc",
        turnId: "turn-array-delivery",
        envelopeId: "env-array-delivery",
        reasonCode: null,
      }),
    ],
    [
      "route 缺失",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        turnId: "turn-missing-route",
        envelopeId: "env-missing-route",
        reasonCode: null,
      }),
    ],
    [
      "route 类型错误（数字）",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: 42,
        turnId: "turn-bad-route",
        envelopeId: "env-bad-route",
        reasonCode: null,
      }),
    ],
    [
      "turnId 缺失",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        envelopeId: "env-missing-turn",
        reasonCode: null,
      }),
    ],
    [
      "turnId 类型错误（数字）",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: 7,
        envelopeId: "env-bad-turn",
        reasonCode: null,
      }),
    ],
    [
      "envelopeId 缺失",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-missing-envelope",
        reasonCode: null,
      }),
    ],
    [
      "envelopeId 类型错误（数组）",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-bad-envelope",
        envelopeId: [],
        reasonCode: null,
      }),
    ],
    [
      "reasonCode 缺失",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-missing-reason",
        envelopeId: "env-missing-reason",
      }),
    ],
    [
      "reasonCode 类型错误（对象）",
      (actionId) => ({
        actionId,
        delivery: "accepted",
        route: "desktop_ipc",
        turnId: "turn-bad-reason",
        envelopeId: "env-bad-reason",
        reasonCode: { code: "not_a_string" },
      }),
    ],
  ];

  it.each(malformedReceipts)(
    "%s：原动作落 unknown，原稿/附件保留，面板沿原 actionId",
    async (label, makeReceipt) => {
      installFetch();
      routes.send = (body) => ({
        status: "desktop_ipc",
        receipt: makeReceipt(String(body.actionId ?? "")),
      });
      const store = createWorkspaceStore();
      const draft = `malformed（${label}）原稿`;
      const attachmentId = `att-shape-${label.replace(/[^a-zA-Z0-9_-]/g, "-")}`;
      store.setDraft(KEY_A, draft);
      store.setAttachments(KEY_A, [attachment(attachmentId)]);

      await mountComposer(store, KEY_A, SESSION_A);
      await clickSend();
      await waitFor(() => expect(sendBodies).toHaveLength(1));
      await flushAsync();

      const actionId = String(sendBodies[0].actionId ?? "");
      expect(actionId).not.toBe("");
      await expectUnknownPreserved(store, actionId, draft, attachmentId);
      await expectNoOrdinaryResend(store, actionId, 1);
    }
  );
});

describe("C07 desktop_ipc 回执形状：旧 failed 回执后的新动作", () => {
  it("旧 not_sent 回执后重试的新动作收到缺 turnId 的 accepted：沿新 actionId 落 unknown，原稿/附件保留", async () => {
    installFetch();
    let sendCount = 0;
    routes.send = (body) => {
      sendCount += 1;
      if (sendCount === 1) {
        return {
          status: "desktop_ipc",
          receipt: {
            actionId: body.actionId,
            delivery: "not_sent",
            route: "desktop_ipc",
            turnId: null,
            envelopeId: "env-old-failed",
            reasonCode: "not_sent",
          },
        };
      }
      // 新动作的 malformed 回执：actionId 匹配但 turnId 缺键。
      return {
        status: "desktop_ipc",
        receipt: {
          actionId: body.actionId,
          delivery: "accepted",
          route: "desktop_ipc",
          envelopeId: "env-new-malformed",
          reasonCode: null,
        },
      };
    };
    const store = createWorkspaceStore();
    const draft = "旧 failed 后新动作原稿";
    const attachmentId = "att-old-failed-then-malformed";
    store.setDraft(KEY_A, draft);
    store.setAttachments(KEY_A, [attachment(attachmentId)]);

    await mountComposer(store, KEY_A, SESSION_A);
    await clickSend();
    await waitFor(() => expect(sendBodies).toHaveLength(1));
    await flushAsync();

    const oldActionId = String(sendBodies[0].actionId ?? "");
    expect(oldActionId).not.toBe("");
    // 第一次明确未送达：稿/附件仍在，failed chip 与重试入口在场。
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe(draft);
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual([attachmentId]);
    expect(screen.getByTestId("send-receipt-codex-failed")).toBeTruthy();

    // 用户显式重试 → 新动作（新 actionId），随后收到 malformed 回执。
    fireEvent.click(screen.getByTestId("codex-retry-notsent"));
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    await flushAsync();

    const newActionId = String(sendBodies[1].actionId ?? "");
    expect(newActionId).not.toBe("");
    expect(newActionId).not.toBe(oldActionId);
    await expectUnknownPreserved(store, newActionId, draft, attachmentId);
    // 新动作的待确认面板保留父子关系：原 failed 动作仍可核对。
    expect
      .soft(screen.queryByTestId("codex-recovery-resumed-from")?.textContent ?? "")
      .toContain(oldActionId.slice(0, 8));
    // 旧 failed chip 不得冒充新动作的结算，也不得挡住 unknown 面板。
    expect.soft(screen.queryByTestId("send-receipt-codex-failed")).toBeNull();
    await expectNoOrdinaryResend(store, newActionId, 2);
  });
});
