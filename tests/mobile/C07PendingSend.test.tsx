// C07：附件批次与未决 Codex 发送身份跨「composer 卸载 / 重挂」与「切会话」的
// 组件级回归。
//
// 生产接线是 App 按当前 workspaceKey 绑定 store 的四个写入口 → SessionDetail →
// MessageComposer。这里用等价的 React harness（真实 workspace store +
// useSyncExternalStore）模拟同一条链路，断言：
// - 共享 attachments 里的 uploading 条目在重挂时归一为「上传中断」失败态，
//   ready 条目保留，且不会重新上传 / 重发；
// - pendingSend 跨重挂恢复同一 actionId 的待确认面板（核对沿同一锚），
//   绝不出现普通重试；
// - 切换 workspaceKey（A→B→A）不串未决动作；
// - 迟到 delivered 只清「提交时冻结的草稿版本」与「实际提交的附件 ID」；
// - codexUnknown 不释放草稿/附件到普通发送路径，只有用户显式新动作
//   （retryNotSent）才清 pending。
//
// 文案断言钉中文（pinZhNavigator 同款）；fetch 全量 stub 按 URL 分路。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspacePendingSend,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import type { SendInfo } from "@/mobile/api";
import {
  advancePairingEpoch,
  currentPairingEpoch,
  resetPairingEpochForTests,
} from "@/mobile/pairing-epoch";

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

const KEY_A = "https://test-host|codex:sess-a";
const KEY_B = "https://test-host|codex:sess-b";

/** 附件条目夹具（默认就绪且已有落盘路径）。 */
function attachment(id: string, over: Partial<PendingAttachment> = {}): PendingAttachment {
  return {
    id,
    name: `${id}.bin`,
    isImage: false,
    status: "ready",
    path: `/tmp/${id}.bin`,
    ...over,
  };
}

function codexSendInfo(): SendInfo {
  return {
    injectable: true,
    channels: ["headless_codex_queue"],
    visibility: "realtime",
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
      envelopeId: "env-1",
      reasonCode: "ipc_timeout",
    },
  };
}

interface Routes {
  info?: SendInfo;
  /** POST /session-send 行为：缺省立即 delivered；hang = 挂起等 releaseSend。 */
  sendMode?:
    | "delivered"
    | "unknown"
    | "hang"
    | "queued"
    | "refused"
    | "not_sent"
    | "accepted"
    | "unavailable503"
    | "generic503";
  /** GET /codex/action/verify 回执（缺省 unresolved）。 */
  verify?: Record<string, unknown>;
  resume?: Record<string, unknown>;
  hangFirstResume?: boolean;
  queueView?: Record<string, unknown>;
  hangQueue?: boolean;
  hangInfo?: boolean;
}

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;
let sendBodies: Array<Record<string, unknown>>;
let verifyUrls: string[];
let resumeBodies: Array<Record<string, unknown>>;
let hangingResumes: Array<(response: Response) => void>;
let hangingSends: Array<(response: Response) => void>;
let hangingQueueReads: Array<(response: Response) => void>;
let hangingInfoReads: Array<(response: Response) => void>;
let attachOpens: string[];

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

function installFetch() {
  routes = {};
  sendBodies = [];
  verifyUrls = [];
  resumeBodies = [];
  hangingResumes = [];
  hangingSends = [];
  hangingQueueReads = [];
  hangingInfoReads = [];
  attachOpens = [];
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url.includes("/m/api/v1/channel")) {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 长路径先判（前缀包含关系）：verify ⊃ action，send-info ⊃ send
    if (url.includes("/codex/action/verify")) {
      verifyUrls.push(url);
      return json(routes.verify ?? { outcome: "unresolved", stage: "settled" });
    }
    if (url.includes("/codex/action/manual-resume")) {
      resumeBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
      if (routes.hangFirstResume && resumeBodies.length === 1) {
        return new Promise<Response>((resolve) => hangingResumes.push(resolve));
      }
      return json(routes.resume ?? { status: "resumed", successorActionId: "act-succ", send: {} });
    }
    if (url.includes("/codex/queue")) {
      if (routes.hangQueue)
        return new Promise<Response>((resolve) => hangingQueueReads.push(resolve));
      return json(routes.queueView ?? { actions: [], blockedReasonCode: null });
    }
    if (url.includes("/codex/action?")) {
      // 待确认面板的自动只读轮询：如实返回「仍未知」，不冒充送达。
      const actionId = new URL(url, "http://localhost").searchParams.get("action_id");
      return json({ actionId, state: "unknown", position: null, receipt: null });
    }
    if (url.includes("/session-send-info")) {
      if (routes.hangInfo)
        return new Promise<Response>((resolve) => hangingInfoReads.push(resolve));
      return json(routes.info ?? codexSendInfo());
    }
    if (url.includes("/session-approve-options")) {
      return json({
        available: false,
        options: [],
        verifiedWith: "t",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.includes("/session-question")) {
      return json({ available: false, questions: [] });
    }
    if (url.includes("/session-send") && method === "POST") {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      sendBodies.push(body);
      if (routes.sendMode === "hang") {
        return new Promise<Response>((resolve) => {
          hangingSends.push(resolve);
        });
      }
      if (routes.sendMode === "unknown") {
        return json(unknownDelivery(String(body.actionId ?? "")));
      }
      if (routes.sendMode === "accepted") {
        return json({
          status: "desktop_ipc",
          receipt: {
            actionId: body.actionId,
            delivery: "accepted",
            route: "desktop_ipc",
            turnId: null,
            envelopeId: null,
            reasonCode: null,
          },
        });
      }
      if (routes.sendMode === "not_sent") {
        return json({
          status: "desktop_ipc",
          receipt: {
            actionId: body.actionId,
            delivery: "not_sent",
            route: "desktop_ipc",
            turnId: null,
            envelopeId: null,
            reasonCode: "not_sent",
          },
        });
      }
      if (routes.sendMode === "queued") {
        return json({ status: "codex_queued", actionId: body.actionId, position: 1 });
      }
      if (routes.sendMode === "unavailable503") {
        return json({ reasonCode: "capability_unavailable", reason: "能力不可用" }, 503);
      }
      if (routes.sendMode === "generic503") {
        return json({ reason: "服务不可用" }, 503);
      }
      if (routes.sendMode === "refused") {
        return json({ reason: "明确拒绝" }, 400);
      }
      return json({ status: "delivered" });
    }
    if (url.includes("/session-queue")) {
      return json({ hostId: "test-host", items: [] });
    }
    throw new Error(`unexpected fetch: ${url} ${method}`);
  });
  vi.stubGlobal("fetch", fetchMock);
  // 附件上传 XHR 假体：记录 open（断言「重挂不重新上传」），上行立即成功。
  class FakeXHR {
    upload = { onprogress: null as ((e: ProgressEvent) => void) | null };
    onload: ((e: ProgressEvent) => void) | null = null;
    onerror: (() => void) | null = null;
    onabort: (() => void) | null = null;
    status = 0;
    responseText = "";
    open(_method: string, url: string) {
      attachOpens.push(url);
    }
    setRequestHeader() {}
    send() {
      this.respond(200, JSON.stringify({ path: "/tmp/uploaded.bin", size: 1 }));
    }
    abort() {
      this.onabort?.();
    }
    respond(status: number, body: string) {
      this.status = status;
      this.responseText = body;
      this.onload?.(new ProgressEvent("load"));
    }
  }
  vi.stubGlobal("XMLHttpRequest", FakeXHR as unknown as typeof XMLHttpRequest);
}

async function flushAsync() {
  for (let i = 0; i < 10; i += 1) {
    await act(async () => {
      // T05：持久发送槽是 IndexedDB 事务（macrotask 调度）；只等 microtask
      // 不足以让「认领提交 → POST」落地（fake timers 下推进 1ms 排空即时任务）。
      if (vi.isFakeTimers()) await vi.advanceTimersByTimeAsync(1);
      else await new Promise<void>((resolve) => setTimeout(resolve, 0));
    });
  }
}

/** 生产接线的等价 harness：真实 workspace store 按 key 持有草稿/附件/未决身份，
 *  composer 的四个写入口与 SessionDetail 传给它的回调同口径。 */
function SharedWorkspaceComposer({
  store,
  workspaceId,
  sessionId,
  onQueueChanged,
  refreshSendInfoSignal,
}: {
  store: WorkspaceStore;
  workspaceId: string;
  sessionId: string;
  onQueueChanged?: () => void;
  refreshSendInfoSignal?: number;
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
      workspaceSendBinding={workspaceSendBinding}
      onQueueChanged={onQueueChanged}
      refreshSendInfoSignal={refreshSendInfoSignal}
      key={`composer-${sessionId}-${workspaceId}`}
      session={{ id: sessionId, agentType: "codex" }}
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
  onQueueChanged?: () => void
): Promise<ReturnType<typeof render>> {
  const view = render(
    <SharedWorkspaceComposer
      store={store}
      workspaceId={workspaceId}
      sessionId={sessionId}
      onQueueChanged={onQueueChanged}
    />
  );
  await screen.findByTestId("composer-input");
  await flushAsync();
  return view;
}

/** 待确认面板展示的动作短 ID（前 8 位；与 CodexSendFlow 同款）。 */
function panelActionShort(): string {
  const text = screen.getByTestId("codex-recovery-action-id").textContent ?? "";
  const prefix = i18n.t("mobile.codex.composer.recoveryActionRef", { short: "" });
  return text.replace(prefix, "").trim();
}

describe("C07：附件批次跨卸载重挂", () => {
  it("ready A 保留；uploading B 归一为 failed「上传中断」；重挂不重新上传、不发请求", async () => {
    installFetch();
    const store = createWorkspaceStore();
    // 卸载时刻的共享批次：A 已就绪，B 仍在上传（XHR 已随组件卸载消失）。
    store.setAttachments(KEY_A, [
      attachment("att-ready"),
      attachment("att-uploading", {
        name: "uploading.pdf",
        status: "uploading",
        path: undefined,
        loaded: 128,
        total: 1024,
      }),
    ]);

    const view = await mountComposer(store, KEY_A, "sess-a");
    // 重挂：uploading 归一为「上传中断」失败态（不永远转圈）；ready 原样保留
    expect(store.get(KEY_A).attachments).toEqual([
      expect.objectContaining({ id: "att-ready", status: "ready", path: "/tmp/att-ready.bin" }),
      expect.objectContaining({
        id: "att-uploading",
        status: "failed",
        error: i18n.t("mobile.composer.uploadInterrupted"),
      }),
    ]);
    expect(screen.getByTestId("attach-chip-att-ready").textContent).toContain("att-ready.bin");
    expect(screen.getByTestId("attach-chip-att-uploading").textContent).toContain("上传中断");

    // 再卸载 → 重挂：A 仍在，B 保持失败（不会回到上传中，也不会被丢掉）
    view.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    expect(screen.getByTestId("attach-chip-att-ready").textContent).toContain("att-ready.bin");
    expect(screen.getByTestId("attach-chip-att-uploading").textContent).toContain("上传中断");
    expect(store.get(KEY_A).attachments.map((a) => a.id)).toEqual(["att-ready", "att-uploading"]);

    // 重挂只恢复批次：零附件上传、零 session-send
    expect(attachOpens).toHaveLength(0);
    expect(sendBodies).toHaveLength(0);
  });
});

describe("C07：在途锁与待核状态", () => {
  it("HTTP 仍在途时只锁定发送，不展示未知核对或人工继续", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "在途消息");
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const actionId = String(sendBodies[0].actionId);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(screen.queryByTestId("codex-recovery-check")).toBeNull();
    expect(screen.queryByTestId("codex-recovery-resend")).toBeNull();
  });

  it("HTTP 仍在途时重挂仍锁定普通发送，不提前展示未知核对", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "重挂在途消息");
    const first = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const actionId = String(sendBodies[0].actionId);
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(screen.queryByTestId("codex-recovery-check")).toBeNull();
    expect(screen.queryByTestId("codex-recovery-resend")).toBeNull();
  });

  it("在途卸载后原发送期限到期，重挂以同一动作进入待核", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "卸载后的超时消息");
    const first = await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(hangingSends).toHaveLength(1);
    const actionId = String(sendBodies[0].actionId);
    expect(store.get(KEY_A).pendingSend?.phase).toBe("in_flight");
    first.unmount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(store.get(KEY_A).pendingSend?.phase).toBe("unknown");
    vi.useRealTimers();
    await mountComposer(store, KEY_A, "sess-a");
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    expect(new URL(verifyUrls[0], "http://localhost").searchParams.get("action_id")).toBe(actionId);
    expect(sendBodies).toHaveLength(1);
  });

  it("前台发送超时后才显示同一动作的待核面板", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "超时消息");
    await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(hangingSends).toHaveLength(1);
    const actionId = String(sendBodies[0].actionId);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
  });
});

describe("C07：未决 Codex 动作跨卸载重挂", () => {
  it("unknown_delivery 的 pendingSend 存入 store；重挂恢复同一 actionId 的面板，核对沿同一锚", async () => {
    installFetch();
    routes.sendMode = "unknown";
    const store = createWorkspaceStore();
    const first = await mountComposer(store, KEY_A, "sess-a");
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "结果未知的消息" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await flushAsync();

    expect(sendBodies).toHaveLength(1);
    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    // 结果未知绝不提供普通重试（双投窗口）
    expect(screen.queryByTestId("codex-retry-notsent")).toBeNull();

    // 卸载 → 重挂：面板按共享 store 里的同一 actionId 重新挂出
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    expect(screen.queryByTestId("codex-retry-notsent")).toBeNull();

    // 「检查是否送达」沿同一 actionId 发只读核对
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    expect(verifyUrls).toHaveLength(1);
    const verifyUrl = new URL(verifyUrls[0], "http://localhost");
    expect(verifyUrl.pathname).toBe("/m/api/v1/codex/action/verify");
    expect(verifyUrl.searchParams.get("action_id")).toBe(actionId);
  });

  it("C07 修复：存在 pendingSend 时普通发送不建立新动作、不覆盖核对身份", async () => {
    installFetch();
    routes.sendMode = "unknown";
    const store = createWorkspaceStore();
    const first = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.change(screen.getByTestId("composer-input"), {
      target: { value: "结果未知的原稿" },
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await flushAsync();
    const actionId = store.get(KEY_A).pendingSend?.actionId ?? "";
    expect(actionId).not.toBe("");
    const sent = sendBodies.length;

    // 重挂后原稿仍在输入框；普通发送不得重投（否则会覆盖 pendingSend、
    // 后端失去原 actionId 去重）。
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "结果未知的原稿"
    );
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(sent);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
  });

  it("切会话：A 的 pendingSend 留在 store；B（不同 workspaceKey）不显示 A 的面板；切回 A 同一 actionId", async () => {
    installFetch();
    const store = createWorkspaceStore();
    const pending: WorkspacePendingSend = {
      actionId: "act-pending-a",
      pairingEpoch: currentPairingEpoch(),
      payload: "A 的未决载荷",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: 1,
    };
    store.setPendingSend(KEY_A, pending);

    const view = await mountComposer(store, KEY_A, "sess-a");
    expect(panelActionShort()).toBe(pending.actionId.slice(0, 8));

    // 切到 B：同一 store 的另一个 key，不得显示 A 的未决动作
    view.rerender(<SharedWorkspaceComposer store={store} workspaceId={KEY_B} sessionId="sess-b" />);
    await screen.findByTestId("composer-input");
    await flushAsync();
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(store.get(KEY_A).pendingSend).toEqual(pending);
    expect(store.get(KEY_B).pendingSend).toBeNull();

    // 切回 A：仍是同一 pendingSend / 同一 actionId
    view.rerender(<SharedWorkspaceComposer store={store} workspaceId={KEY_A} sessionId="sess-a" />);
    await screen.findByTestId("composer-input");
    await flushAsync();
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(panelActionShort()).toBe(pending.actionId.slice(0, 8));
  });
});

describe("C07：迟到 delivered 只清原版本 / 原批次", () => {
  it("在途新草稿 + 新附件 B：迟到 delivered 保留新稿与 B，只清提交时的 A", async () => {
    installFetch();
    routes.info = { injectable: true, channels: ["tmux"], visibility: "realtime" };
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "提交时文本");
    store.setAttachments(KEY_A, [attachment("att-a")]);
    await mountComposer(store, KEY_A, "sess-a");
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;

    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    expect(String(sendBodies[0].text)).toContain("提交时文本");
    expect(String(sendBodies[0].text)).toContain('<file path="/tmp/att-a.bin">');

    // 等待期间：输入新稿（版本前移）并追加新附件 B
    fireEvent.change(input, { target: { value: "在途新稿" } });
    act(() => {
      store.setAttachments(KEY_A, (prev) => [...prev, attachment("att-b")]);
    });
    expect(store.get(KEY_A).attachments.map((a) => a.id)).toEqual(["att-a", "att-b"]);

    // 迟到的 delivered 回执
    await act(async () => {
      hangingSends[0](json({ status: "delivered" }));
    });
    await flushAsync();

    // 草稿版本已前移 → 不清；附件按提交时冻结的 ID 只清 A
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("在途新稿");
    expect(store.get(KEY_A).draft).toBe("在途新稿");
    expect(store.get(KEY_A).attachments.map((a) => a.id)).toEqual(["att-b"]);
    expect(screen.queryByTestId("attach-chip-att-a")).toBeNull();
    expect(screen.getByTestId("attach-chip-att-b")).toBeTruthy();
    expect(screen.getByTestId("send-receipt-delivered")).toBeTruthy();
  });

  it("同文案不同版本不被误清：改走再改回（版本已前移）→ 迟到 delivered 保留当前稿", async () => {
    installFetch();
    routes.info = { injectable: true, channels: ["tmux"], visibility: "realtime" };
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "同文案");
    await mountComposer(store, KEY_A, "sess-a");
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    const submittedVersion = store.get(KEY_A).draftVersion;

    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));

    // 先改成别的再改回同一文案：文本相同但版本已不是提交版本
    fireEvent.change(input, { target: { value: "临时改动" } });
    fireEvent.change(input, { target: { value: "同文案" } });
    expect(store.get(KEY_A).draftVersion).toBe(submittedVersion + 2);

    await act(async () => {
      hangingSends[0](json({ status: "delivered" }));
    });
    await flushAsync();

    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("同文案");
    expect(store.get(KEY_A).draft).toBe("同文案");
    expect(store.get(KEY_A).draftVersion).toBe(submittedVersion + 2);
  });

  it("C07 修复：重挂后核对确认送达，仍按原提交版本/附件批次收口", async () => {
    installFetch();
    routes.sendMode = "unknown";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "重挂送达稿");
    store.setAttachments(KEY_A, [attachment("att-keep")]);
    const first = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await flushAsync();
    const submittedVersion = store.get(KEY_A).draftVersion;
    const actionId = store.get(KEY_A).pendingSend?.actionId ?? "";
    expect(actionId).not.toBe("");
    expect(store.get(KEY_A).pendingSend?.attachmentIds).toEqual(["att-keep"]);
    expect(screen.getByTestId("attach-chip-att-keep")).toBeTruthy();

    // 卸载 → 重挂：恢复的是原提交版本与附件批次（owner 恢复）
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.change(screen.getByTestId("composer-input"), {
      target: { value: "重挂后的新稿" },
    });
    routes.verify = { outcome: "delivered", stage: "settled", actionId };
    const verifyBefore = verifyUrls.length;
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    expect(verifyUrls.length).toBeGreaterThan(verifyBefore);
    expect(store.get(KEY_A).pendingSend).toBeNull();

    // 新稿（版本已前移）保留；原提交附件批次清掉；未决身份终局收口。
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "重挂后的新稿"
    );
    expect(store.get(KEY_A).draft).toBe("重挂后的新稿");
    expect(store.get(KEY_A).draftVersion).toBeGreaterThan(submittedVersion);
    expect(screen.queryByTestId("attach-chip-att-keep")).toBeNull();
    expect(store.get(KEY_A).pendingSend).toBeNull();
  });
});

describe("C07：确定结果释放工作区锁", () => {
  it.each([
    ["Codex 入队", "queued", "send-receipt-codex-queued"],
    ["确定零写拒绝", "refused", "send-receipt-failed"],
  ] as const)("%s 后可发送新动作", async (_label, mode, receiptId) => {
    installFetch();
    routes.sendMode = mode;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "第一条");
    store.setAttachments(KEY_A, [attachment("first")]);
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId(receiptId);
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    const firstId = String(sendBodies[0].actionId);
    expect(firstId).not.toBe("");
    expect(store.get(KEY_A).pendingSend).toBeNull();
    if (mode === "refused") {
      expect(store.get(KEY_A).draft).toBe("第一条");
      expect(store.get(KEY_A).attachments.map((a) => a.id)).toEqual(["first"]);
    } else {
      expect(store.get(KEY_A).draft).toBe("");
      expect(store.get(KEY_A).attachments).toEqual([]);
    }
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "第二条" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    expect(sendBodies[1].actionId).not.toBe(firstId);
  });
});

describe("C07：迟到回执的所有权", () => {
  it("旧动作迟到送达不清同工作区的后继动作、新稿和新附件", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "原稿");
    store.setAttachments(KEY_A, [attachment("old")]);
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const oldId = String(sendBodies[0].actionId);
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "后继新稿" } });
    const successor: WorkspacePendingSend = {
      actionId: "successor-action",
      pairingEpoch: currentPairingEpoch(),
      payload: "后继新稿",
      draftVersion: store.get(KEY_A).draftVersion,
      attachmentIds: ["new"],
      createdAt: 2,
    };
    act(() => {
      store.setAttachments(KEY_A, (previous) => [...previous, attachment("new")]);
      store.setPendingSend(KEY_A, successor);
    });
    expect(oldId).not.toBe(successor.actionId);
    await act(async () => hangingSends[0](json({ status: "delivered" })));
    await flushAsync();
    expect(store.get(KEY_A).pendingSend).toEqual(successor);
    expect(store.get(KEY_A).draft).toBe("后继新稿");
    expect(store.get(KEY_A).attachments.map((a) => a.id)).toContain("new");
  });

  it("切工作区后旧回执不影响新工作区的真实未决发送和草稿附件", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "A 原稿");
    const view = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    view.rerender(<SharedWorkspaceComposer store={store} workspaceId={KEY_B} sessionId="sess-b" />);
    await flushAsync();
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "B 原稿" } });
    act(() => store.setAttachments(KEY_B, [attachment("b")]));
    routes.sendMode = "unknown";
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    const pendingB = store.get(KEY_B).pendingSend;
    expect(pendingB?.actionId).toBe(sendBodies[1].actionId);
    await act(async () => hangingSends[0](json({ status: "delivered" })));
    await flushAsync();
    expect(store.get(KEY_B).pendingSend).toEqual(pendingB);
    expect(store.get(KEY_B).draft).toBe("B 原稿");
    expect(store.get(KEY_B).attachments.map((a) => a.id)).toEqual(["b"]);
  });

  it("配对代际改变后旧未决仍只读：不授予新 POST，迟到旧回执不清新稿", async () => {
    installFetch();
    routes.sendMode = "hang";
    const oldStore = createWorkspaceStore();
    oldStore.setDraft(KEY_A, "旧配对原稿");
    const view = await mountComposer(oldStore, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const oldActionId = String(sendBodies[0].actionId);
    const newStore = createWorkspaceStore();
    act(() => advancePairingEpoch());
    view.unmount();
    await mountComposer(newStore, KEY_A, "sess-a");
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "新配对草稿" } });
    act(() => newStore.setAttachments(KEY_A, [attachment("new-pair")]));
    routes.sendMode = "unknown";
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    // **T05 / Blocker 1**：pairingEpoch 只是页内计数，不是跨页身份证明。旧未决
    // 动作仍可能已写出 → 只读核对，绝不凭「已换配对」授予第二笔 POST。
    expect(sendBodies).toHaveLength(1);
    expect(newStore.get(KEY_A).pendingSend?.actionId).toBe(oldActionId);
    expect(newStore.get(KEY_A).pendingSend?.phase).toBe("unknown");
    await act(async () => hangingSends[0](json({ status: "delivered" })));
    await flushAsync();
    expect(newStore.get(KEY_A).draft).toBe("新配对草稿");
    expect(newStore.get(KEY_A).attachments.map((a) => a.id)).toEqual(["new-pair"]);
  });
});

describe("C07：重挂面板随工作区动作收敛", () => {
  it.each(["accepted", "queued", "not_sent"] as const)(
    "发送中重挂后，旧闭包收到 %s，结算 A 并关闭 A 的待确认面板",
    async (outcome) => {
      installFetch();
      routes.sendMode = "hang";
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "在途原稿");
      store.setAttachments(KEY_A, [attachment("submitted")]);
      const first = await mountComposer(store, KEY_A, "sess-a");
      vi.useFakeTimers();
      fireEvent.click(screen.getByTestId("composer-send"));
      await flushAsync();
      expect(hangingSends).toHaveLength(1);
      const actionId = String(sendBodies[0].actionId);
      expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(store.get(KEY_A).pendingSend?.phase).toBe("unknown");
      first.unmount();
      vi.useRealTimers();
      await mountComposer(store, KEY_A, "sess-a");
      expect(panelActionShort()).toBe(actionId.slice(0, 8));
      const result =
        outcome === "queued"
          ? { status: "codex_queued", actionId, position: 1 }
          : {
              status: "desktop_ipc",
              receipt: {
                actionId,
                delivery: outcome,
                route: "desktop_ipc",
                turnId: null,
                envelopeId: null,
                reasonCode: null,
              },
            };
      await act(async () => hangingSends[0](json(result)));
      await flushAsync();
      expect(store.get(KEY_A).pendingSend).toBeNull();
      if (outcome === "not_sent") {
        expect(store.get(KEY_A).draft).toBe("在途原稿");
        expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["submitted"]);
      } else {
        expect(store.get(KEY_A).draft).toBe("");
        expect(store.get(KEY_A).attachments).toEqual([]);
      }
      expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    }
  );

  it("重挂后通过核对和重试交接 B，面板随共享动作切到 B", async () => {
    installFetch();
    routes.sendMode = "hang";
    routes.verify = { outcome: "not_delivered", stage: "settled" };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "交接的原稿");
    const first = await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(hangingSends).toHaveLength(1);
    const actionA = String(sendBodies[0].actionId);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(store.get(KEY_A).pendingSend?.phase).toBe("unknown");
    first.unmount();
    vi.useRealTimers();
    await mountComposer(store, KEY_A, "sess-a");
    expect(panelActionShort()).toBe(actionA.slice(0, 8));
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await screen.findByTestId("codex-recovery-retry");
    routes.sendMode = "unknown";
    fireEvent.click(screen.getByTestId("codex-recovery-retry"));
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    await flushAsync();
    const actionB = String(sendBodies[1].actionId);
    expect(actionB).not.toBe(actionA);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionB);
    expect(panelActionShort()).toBe(actionB.slice(0, 8));
    await act(async () =>
      hangingSends[0](json({ status: "codex_queued", actionId: actionA, position: 1 }))
    );
    await flushAsync();
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionB);
    expect(panelActionShort()).toBe(actionB.slice(0, 8));
  });
});

describe("C07：503 的确定性分类", () => {
  it("可信 capability_unavailable 是零写，释放锁并保留稿件附件供再次发送", async () => {
    installFetch();
    routes.sendMode = "unavailable503";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "能力不可用稿");
    store.setAttachments(KEY_A, [attachment("keep")]);
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("能力不可用稿");
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["keep"]);
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    routes.sendMode = "unknown";
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    expect(sendBodies[1].actionId).not.toBe(sendBodies[0].actionId);
  });

  it("普通 503 保持结果未知并阻止普通重投", async () => {
    installFetch();
    routes.sendMode = "generic503";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "普通 503 稿");
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    const actionId = String(sendBodies[0].actionId);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    expect(store.get(KEY_A).draft).toBe("普通 503 稿");
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
  });
});

describe("C07：人工继续与迟到回执", () => {
  async function confirmManualResume() {
    routes.verify = { outcome: "unresolved", stage: "settled" };
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("codex-recovery-resend"));
    await flushAsync();
    expect(resumeBodies).toHaveLength(0);
    fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
    await flushAsync();
    expect(resumeBodies).toHaveLength(1);
  }

  function successorResult(delivery: "unknown_delivery" | "not_sent" | "accepted") {
    return {
      status: "resumed",
      successorActionId: "successor-b-123",
      predecessor: {},
      send: {
        receipt: {
          actionId: "successor-b-123",
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      },
    };
  }

  it("A 迟到 unknown 不覆盖人工继续后的 B 面板", async () => {
    installFetch();
    routes.sendMode = "hang";
    routes.resume = successorResult("unknown_delivery");
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "原动作");
    await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(hangingSends).toHaveLength(1);
    const actionA = String(sendBodies[0].actionId);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(panelActionShort()).toBe(actionA.slice(0, 8));
    await confirmManualResume();
    expect(resumeBodies[0].actionId).toBe(actionA);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe("successor-b-123");
    expect(panelActionShort()).toBe("successo");
    await act(async () => hangingSends[0](json(unknownDelivery(actionA))));
    await flushAsync();
    expect(store.get(KEY_A).pendingSend?.actionId).toBe("successor-b-123");
    expect(panelActionShort()).toBe("successo");
  });

  it.each(["accepted", "unknown"] as const)(
    "人工继续的 B 未送达后重试 %s 回执保留 B 关联",
    async (retryOutcome) => {
      installFetch();
      routes.sendMode = "unknown";
      routes.resume = successorResult("not_sent");
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "未送达原稿");
      await mountComposer(store, KEY_A, "sess-a");
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("codex-recovery-panel");
      const actionA = String(sendBodies[0].actionId);
      await confirmManualResume();
      expect(resumeBodies[0].actionId).toBe(actionA);
      expect(store.get(KEY_A).pendingSend).toBeNull();
      expect(screen.getByTestId("codex-retry-notsent")).toBeTruthy();
      routes.sendMode = retryOutcome;
      fireEvent.click(screen.getByTestId("codex-retry-notsent"));
      await flushAsync();
      expect(sendBodies).toHaveLength(2);
      expect(sendBodies[1].actionId).not.toBe(actionA);
      expect(sendBodies[1].actionId).not.toBe("successor-b-123");
      if (retryOutcome === "accepted") {
        expect(store.get(KEY_A).pendingSend).toBeNull();
        expect(screen.getByTestId("codex-retried-from").textContent).toContain("successo");
      } else {
        expect(store.get(KEY_A).pendingSend?.actionId).toBe(sendBodies[1].actionId);
        expect(screen.getByTestId("codex-recovery-resumed-from").textContent).toContain("successo");
      }
    }
  );

  it("人工继续 accepted 后用户仍可看到已重新发送反馈", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = successorResult("accepted");
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "受理原稿");
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await confirmManualResume();
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("");
    expect(screen.getByText(/已重新发送/)).toBeTruthy();
  });

  it("A 在重挂后收到 not_sent，同文普通发送必须创建新 ID", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "相同原文");
    const first = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const actionA = String(sendBodies[0].actionId);
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a");
    await act(async () =>
      hangingSends[0](
        json({
          status: "desktop_ipc",
          receipt: {
            actionId: actionA,
            delivery: "not_sent",
            route: "desktop_ipc",
            turnId: null,
            envelopeId: null,
            reasonCode: null,
          },
        })
      )
    );
    await flushAsync();
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("相同原文");
    routes.sendMode = "unknown";
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendBodies).toHaveLength(2));
    expect(sendBodies[1].text).toBe(sendBodies[0].text);
    expect(sendBodies[1].actionId).not.toBe(actionA);
  });
});

describe("C07：工作区终态的展示生命周期", () => {
  async function resumeUnknown() {
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    const actionA = String(sendBodies[0].actionId);
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("codex-recovery-resend"));
    fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
    await flushAsync();
    expect(resumeBodies).toHaveLength(1);
    expect(resumeBodies[0].actionId).toBe(actionA);
  }

  it("共享续送终态通知一次后重挂，不重复触发刷新", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = {
      status: "resumed",
      successorActionId: "successor-b",
      predecessor: {},
      send: {
        receipt: {
          actionId: "successor-b",
          delivery: "accepted",
          route: "desktop_ipc",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      },
    };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "续送原稿");
    const onQueueChanged = vi.fn();
    const renderComposer = () => (
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        onQueueChanged={onQueueChanged}
      />
    );
    const first = render(renderComposer());
    await screen.findByTestId("composer-input");
    await flushAsync();
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    onQueueChanged.mockClear();
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("codex-recovery-resend"));
    fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
    await flushAsync();
    expect(store.get(KEY_A).sendOutcome?.actionId).toBe("successor-b");
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
    first.unmount();
    render(renderComposer());
    await screen.findByTestId("composer-input");
    await flushAsync();
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
  });

  it("续送在卸载期间结算，首次重挂仍通知一次刷新", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.hangFirstResume = true;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "卸载时续送");
    const onQueueChanged = vi.fn();
    const renderComposer = () => (
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        onQueueChanged={onQueueChanged}
      />
    );
    const first = render(renderComposer());
    await screen.findByTestId("composer-input");
    await flushAsync();
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    onQueueChanged.mockClear();
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("codex-recovery-resend"));
    fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
    await flushAsync();
    expect(hangingResumes).toHaveLength(1);
    const actionB = String(resumeBodies[0].newActionId);
    first.unmount();
    await act(async () =>
      hangingResumes[0](
        json({
          status: "resumed",
          predecessor: {},
          successorActionId: actionB,
          send: {
            receipt: {
              actionId: actionB,
              delivery: "accepted",
              route: "desktop_ipc",
              turnId: null,
              envelopeId: null,
              reasonCode: null,
            },
          },
        })
      )
    );
    await flushAsync();
    expect(store.get(KEY_A).sendOutcome?.actionId).toBe(actionB);
    expect(onQueueChanged).not.toHaveBeenCalled();
    render(renderComposer());
    await screen.findByTestId("composer-input");
    await flushAsync();
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
  });

  it("挂载 send-info 晚于刷新返回时不得覆盖较新的能力状态", async () => {
    installFetch();
    routes.hangInfo = true;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "能力探测");
    const view = render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={0}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(1);
    view.rerender(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={1}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(2);
    await act(async () => hangingInfoReads[1](json(codexSendInfo())));
    await flushAsync();
    await act(async () =>
      hangingInfoReads[0](json({ ...codexSendInfo(), injectable: false, reason: "过时能力" }))
    );
    await flushAsync();
    expect(screen.getByTestId("composer-send")).not.toBeDisabled();
    expect(screen.queryByText("过时能力")).toBeNull();
  });

  it("较新 send-info 返回 403 后，较旧挂载成功不能恢复发送输入区", async () => {
    installFetch();
    routes.hangInfo = true;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "设备失效前的草稿");
    const view = render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={0}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(1);
    view.rerender(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={1}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(2);
    await act(async () => hangingInfoReads[1](json({ reason: "设备失效" }, 403)));
    await flushAsync();
    await act(async () => hangingInfoReads[0](json(codexSendInfo())));
    await flushAsync();
    expect(screen.queryByTestId("composer-input")).toBeNull();
    expect(screen.queryByTestId("composer-send")).toBeNull();
    expect(store.get(KEY_A).draft).toBe("设备失效前的草稿");
    expect(sendBodies).toHaveLength(0);
  });

  it.each(["403先返回", "200先返回"] as const)(
    "同代先发 403、后发 200：%s 时 403 后都不能恢复输入区",
    async (order) => {
      installFetch();
      routes.hangInfo = true;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "配对失效草稿");
      const view = render(
        <SharedWorkspaceComposer
          store={store}
          workspaceId={KEY_A}
          sessionId="sess-a"
          refreshSendInfoSignal={0}
        />
      );
      await flushAsync();
      expect(hangingInfoReads).toHaveLength(1);
      view.rerender(
        <SharedWorkspaceComposer
          store={store}
          workspaceId={KEY_A}
          sessionId="sess-a"
          refreshSendInfoSignal={1}
        />
      );
      await flushAsync();
      expect(hangingInfoReads).toHaveLength(2);
      if (order === "403先返回") {
        await act(async () => hangingInfoReads[0](json({ reason: "设备失效" }, 403)));
        await flushAsync();
        await act(async () => hangingInfoReads[1](json(codexSendInfo())));
      } else {
        await act(async () => hangingInfoReads[1](json(codexSendInfo())));
        await flushAsync();
        await act(async () => hangingInfoReads[0](json({ reason: "设备失效" }, 403)));
      }
      await flushAsync();
      expect(screen.queryByTestId("composer-input")).toBeNull();
      expect(screen.queryByTestId("composer-send")).toBeNull();
      expect(store.get(KEY_A).draft).toBe("配对失效草稿");
      expect(sendBodies).toHaveLength(0);
      view.rerender(
        <SharedWorkspaceComposer
          store={store}
          workspaceId={KEY_A}
          sessionId="sess-a"
          refreshSendInfoSignal={2}
        />
      );
      await flushAsync();
      expect(hangingInfoReads).toHaveLength(3);
      await act(async () => hangingInfoReads[2](json(codexSendInfo())));
      await flushAsync();
      expect(screen.queryByTestId("composer-input")).toBeNull();
      expect(sendBodies).toHaveLength(0);
    }
  );

  it("刷新 send-info 失败后，挂载读取成功仍显示可发送输入区", async () => {
    installFetch();
    routes.hangInfo = true;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "刷新失败后仍可发送");
    const view = render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={0}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(1);
    view.rerender(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={1}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(2);
    await act(async () => hangingInfoReads[1](json({ reason: "刷新失败" }, 503)));
    await flushAsync();
    await act(async () => hangingInfoReads[0](json(codexSendInfo())));
    await flushAsync();
    expect(screen.getByTestId("composer-input")).toHaveValue("刷新失败后仍可发送");
    expect(screen.getByTestId("composer-send")).not.toBeDisabled();
    expect(hangingInfoReads).toHaveLength(2);
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
  });

  it("挂载读取失败且较新刷新失败时，较早刷新成功仍恢复可发送输入区", async () => {
    installFetch();
    routes.hangInfo = true;
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "刷新成功的草稿");
    const view = render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={0}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(1);
    await act(async () => hangingInfoReads[0](json({ reason: "挂载失败" }, 503)));
    await flushAsync();
    view.rerender(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={1}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(2);
    view.rerender(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={KEY_A}
        sessionId="sess-a"
        refreshSendInfoSignal={2}
      />
    );
    await flushAsync();
    expect(hangingInfoReads).toHaveLength(3);
    await act(async () => hangingInfoReads[2](json({ reason: "较新刷新失败" }, 503)));
    await flushAsync();
    await act(async () => hangingInfoReads[1](json(codexSendInfo())));
    await flushAsync();
    expect(screen.getByTestId("composer-input")).toHaveValue("刷新成功的草稿");
    expect(screen.getByTestId("composer-send")).not.toBeDisabled();
    expect(hangingInfoReads).toHaveLength(3);
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
  });

  it.each(["accepted", "not_sent", "queued"] as const)(
    "人工继续 %s 终态通知队列和 send-info 刷新",
    async (outcome) => {
      installFetch();
      routes.sendMode = "unknown";
      routes.resume = {
        status: "resumed",
        successorActionId: "successor-b",
        predecessor: {},
        send:
          outcome === "queued"
            ? { queued: true, position: 3 }
            : {
                receipt: {
                  actionId: "successor-b",
                  delivery: outcome,
                  route: "desktop_ipc",
                  turnId: null,
                  envelopeId: null,
                  reasonCode: null,
                },
              },
      };
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "需要续送的消息");
      const onQueueChanged = vi.fn();
      render(
        <SharedWorkspaceComposer
          store={store}
          workspaceId={KEY_A}
          sessionId="sess-a"
          onQueueChanged={onQueueChanged}
        />
      );
      await screen.findByTestId("composer-input");
      await flushAsync();
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("codex-recovery-panel");
      onQueueChanged.mockClear();
      fireEvent.click(screen.getByTestId("codex-recovery-check"));
      await flushAsync();
      fireEvent.click(screen.getByTestId("codex-recovery-resend"));
      fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
      await flushAsync();
      expect(resumeBodies).toHaveLength(1);
      expect(store.get(KEY_A).pendingSend).toBeNull();
      expect(store.get(KEY_A).sendOutcome?.actionId).toBe("successor-b");
      expect(onQueueChanged).toHaveBeenCalledTimes(1);
    }
  );

  it("并发队列查询倒序返回时，旧位次不覆盖新位次", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = {
      status: "resumed",
      successorActionId: "successor-b",
      predecessor: {},
      send: { queued: true, position: 3 },
    };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "排队消息");
    await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    await resumeUnknown();
    routes.hangQueue = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6000);
    });
    expect(hangingQueueReads).toHaveLength(2);
    const viewAt = (position: number) => ({
      actions: [
        { actionId: "successor-b", state: "queued", position, receipt: null, stage: "queued" },
      ],
      blockedReasonCode: null,
    });
    await act(async () => hangingQueueReads[1](json(viewAt(1))));
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    await act(async () => hangingQueueReads[0](json(viewAt(2))));
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
  });

  it("旧动作 A 的队列快照迟到，不清除也不改写新动作 B 的 chip", async () => {
    installFetch();
    routes.sendMode = "queued";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "A 稿");
    await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    const actionA = String(sendBodies[0].actionId);

    // A 时代的队列快照先发出、但响应迟到（挂起）。
    routes.hangQueue = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(hangingQueueReads).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });

    // 用户发起新动作 B 并同样入队：chip 与新对账锚都换到 B。
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "B 稿" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    const actionB = String(sendBodies[1].actionId);
    expect(actionB).not.toBe(actionA);
    // 夹具的排队回执位次恒为 1；B 的权威位次在下一轮快照给出（第4位）。
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");

    // B 时代的快照先到：新位次落地。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(hangingQueueReads).toHaveLength(2);
    await act(async () =>
      hangingQueueReads[1](
        json({
          actions: [
            { actionId: actionB, state: "queued", position: 4, receipt: null, stage: "queued" },
          ],
          blockedReasonCode: null,
        })
      )
    );
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第4位");

    // A 时代发出的旧快照最后到达（含 A、不含 B）：整份作废，不得清 B 或写回旧位次。
    await act(async () =>
      hangingQueueReads[0](
        json({
          actions: [
            { actionId: actionA, state: "queued", position: 1, receipt: null, stage: "queued" },
          ],
          blockedReasonCode: null,
        })
      )
    );
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第4位");
    expect(sendBodies).toHaveLength(2);
  });

  it("权威队列更新 B 位次后重挂保留新位次", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = {
      status: "resumed",
      successorActionId: "successor-b",
      predecessor: {},
      send: { queued: true, position: 3 },
    };
    routes.queueView = {
      actions: [
        { actionId: "successor-b", state: "queued", position: 1, receipt: null, stage: "queued" },
      ],
      blockedReasonCode: null,
    };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "队列位次");
    const view = await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    await resumeUnknown();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    view.unmount();
    vi.useRealTimers();
    await mountComposer(store, KEY_A, "sess-a");
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
  });

  it("B 未送达后发起在途 C，旧回执和重试按钮不再显示", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = {
      status: "resumed",
      successorActionId: "successor-b",
      predecessor: {},
      send: {
        receipt: {
          actionId: "successor-b",
          delivery: "not_sent",
          route: "desktop_ipc",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      },
    };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "未送达稿");
    await mountComposer(store, KEY_A, "sess-a");
    await resumeUnknown();
    expect(screen.getByTestId("codex-retry-notsent")).toBeTruthy();
    expect(store.get(KEY_A).pendingSend).toBeNull();
    routes.sendMode = "hang";
    fireEvent.click(screen.getByTestId("codex-retry-notsent"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    expect(sendBodies).toHaveLength(2);
    expect(sendBodies[1].actionId).not.toBe("successor-b");
    expect(store.get(KEY_A).pendingSend).toMatchObject({
      actionId: sendBodies[1].actionId,
      phase: "in_flight",
    });
    expect(screen.queryByTestId("send-receipt-codex-failed")).toBeNull();
    expect(screen.queryByTestId("codex-retry-notsent")).toBeNull();
  });

  it("B 暂时不在 queued 列表不代表终态，同 ID 回队后恢复新位次", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.resume = {
      status: "resumed",
      successorActionId: "successor-b",
      predecessor: {},
      send: { queued: true, position: 3 },
    };
    const queued = (position: number) => ({
      actions: [
        { actionId: "successor-b", state: "queued", position, receipt: null, stage: "queued" },
      ],
      blockedReasonCode: null,
    });
    routes.queueView = queued(3);
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "排队原稿");
    const view = await mountComposer(store, KEY_A, "sess-a");
    vi.useFakeTimers();
    await resumeUnknown();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第3位");
    expect(store.get(KEY_A).sendOutcome?.actionId).toBe("successor-b");

    // list_queued 不含 reserved：空列表不能证明此动作已终结。
    routes.queueView = { actions: [], blockedReasonCode: null };
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flushAsync();
    // chip 保留（动作身份不因队列缺席而终结；位次此时未知）。
    expect(screen.getByTestId("send-receipt-codex-queued")).toBeTruthy();
    expect(store.get(KEY_A).sendOutcome?.actionId).toBe("successor-b");
    expect(sendBodies).toHaveLength(1);
    expect(resumeBodies).toHaveLength(1);

    // 同一动作写前忙回队，下一次权威快照提供新位次。
    routes.queueView = queued(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await flushAsync();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect(store.get(KEY_A).sendOutcome).toMatchObject({ actionId: "successor-b", position: 1 });
    view.unmount();
    vi.useRealTimers();
    await mountComposer(store, KEY_A, "sess-a");
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect(sendBodies).toHaveLength(1);
  });
});

describe("C07：人工继续请求跨重挂收敛", () => {
  async function beginResume() {
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    fireEvent.click(screen.getByTestId("codex-recovery-resend"));
    fireEvent.click(screen.getByTestId("codex-recovery-resend-confirm"));
    await flushAsync();
  }

  function resumeResult(actionId: string, delivery: "accepted" | "not_sent") {
    return {
      status: "resumed",
      predecessor: {},
      successorActionId: actionId,
      send: {
        receipt: {
          actionId,
          delivery,
          route: "desktop_ipc",
          turnId: null,
          envelopeId: null,
          reasonCode: null,
        },
      },
    };
  }

  it.each(["accepted", "not_sent"] as const)(
    "人工继续在途时重挂，迟到 %s 终态在当前工作区呈现",
    async (delivery) => {
      installFetch();
      routes.sendMode = "unknown";
      routes.hangFirstResume = true;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "原发送内容");
      store.setAttachments(KEY_A, [attachment("original")]);
      const first = await mountComposer(store, KEY_A, "sess-a");
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("codex-recovery-panel");
      const actionA = String(sendBodies[0].actionId);
      await beginResume();
      expect(hangingResumes).toHaveLength(1);
      expect(resumeBodies[0].actionId).toBe(actionA);
      const actionB = String(resumeBodies[0].newActionId);
      expect(actionB).not.toBe(actionA);
      first.unmount();
      await mountComposer(store, KEY_A, "sess-a");
      expect(panelActionShort()).toBe(actionA.slice(0, 8));
      await act(async () => hangingResumes[0](json(resumeResult(actionB, delivery))));
      await flushAsync();
      expect(store.get(KEY_A).pendingSend).toBeNull();
      if (delivery === "accepted") {
        expect(store.get(KEY_A).draft).toBe("");
        expect(store.get(KEY_A).attachments).toEqual([]);
        expect(screen.getByText(/已重新发送/)).toBeTruthy();
      } else {
        expect(store.get(KEY_A).draft).toBe("原发送内容");
        expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["original"]);
        expect(screen.getByTestId("codex-retry-notsent")).toBeTruthy();
      }
      expect(sendBodies).toHaveLength(1);
    }
  );

  it.each(["accepted", "not_sent"] as const)(
    "already_resumed 交接 B 后原请求迟到 %s 仍结算同一 B",
    async (delivery) => {
      installFetch();
      routes.sendMode = "unknown";
      routes.hangFirstResume = true;
      const store = createWorkspaceStore();
      store.setDraft(KEY_A, "后继原稿");
      store.setAttachments(KEY_A, [attachment("submitted-b")]);
      const first = await mountComposer(store, KEY_A, "sess-a");
      fireEvent.click(screen.getByTestId("composer-send"));
      await screen.findByTestId("codex-recovery-panel");
      const actionA = String(sendBodies[0].actionId);
      await beginResume();
      expect(hangingResumes).toHaveLength(1);
      const actionB = String(resumeBodies[0].newActionId);
      expect(resumeBodies[0].actionId).toBe(actionA);
      first.unmount();
      await mountComposer(store, KEY_A, "sess-a");
      routes.resume = { status: "already_resumed", predecessor: {}, successorActionId: actionB };
      await beginResume();
      expect(resumeBodies).toHaveLength(2);
      expect(resumeBodies[1].actionId).toBe(actionA);
      expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionB);
      expect(panelActionShort()).toBe(actionB.slice(0, 8));
      await act(async () => hangingResumes[0](json(resumeResult(actionB, delivery))));
      await flushAsync();
      expect(store.get(KEY_A).pendingSend).toBeNull();
      if (delivery === "accepted") {
        expect(store.get(KEY_A).draft).toBe("");
        expect(store.get(KEY_A).attachments).toEqual([]);
        expect(screen.getByText(/已重新发送/)).toBeTruthy();
      } else {
        expect(store.get(KEY_A).draft).toBe("后继原稿");
        expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["submitted-b"]);
        expect(screen.getByTestId("codex-retry-notsent")).toBeTruthy();
      }
      expect(sendBodies).toHaveLength(1);
    }
  );
});

describe("C07：明确未送达的重试归属", () => {
  it("明确未送达后用户可重试并发起新动作", async () => {
    installFetch();
    routes.sendMode = "not_sent";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "原稿");
    await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(screen.getByTestId("composer-send"));
    const retry = await screen.findByTestId("codex-retry-notsent");
    expect(sendBodies).toHaveLength(1);
    expect(store.get(KEY_A).pendingSend).toBeNull();
    routes.sendMode = "unknown";
    fireEvent.click(retry);
    await screen.findByTestId("codex-recovery-panel");
    expect(sendBodies).toHaveLength(2);
    expect(sendBodies[1].actionId).not.toBe(sendBodies[0].actionId);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(sendBodies[1].actionId);
  });

  it("A 明确未送达后 B 建立并结算，旧重试入口消失且不重复发送", async () => {
    installFetch();
    routes.sendMode = "not_sent";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "A 的原稿");
    const viewA = await mountComposer(store, KEY_A, "sess-a");
    fireEvent.click(within(viewA.container).getByTestId("composer-send"));
    expect(await within(viewA.container).findByTestId("codex-retry-notsent")).toBeTruthy();
    const actionA = sendBodies[0].actionId;
    expect(store.get(KEY_A).pendingSend).toBeNull();

    // 两个仍存活的 composer 订阅同一工作区，模拟旧面板延迟点击。
    routes.sendMode = "hang";
    const viewB = render(
      <SharedWorkspaceComposer store={store} workspaceId={KEY_A} sessionId="sess-a" />
    );
    await flushAsync();
    fireEvent.change(within(viewB.container).getByTestId("composer-input"), {
      target: { value: "B 的新稿" },
    });
    fireEvent.click(within(viewB.container).getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    expect(sendBodies).toHaveLength(2);
    expect(sendBodies[1].actionId).not.toBe(actionA);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(sendBodies[1].actionId);
    expect(within(viewA.container).queryByTestId("codex-retry-notsent")).toBeNull();
    await act(async () => hangingSends[0](json({ reason: "明确拒绝" }, 400)));
    await flushAsync();
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("B 的新稿");
    expect(within(viewA.container).queryByTestId("codex-retry-notsent")).toBeNull();
    await flushAsync();
    expect(sendBodies).toHaveLength(2);
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).draft).toBe("B 的新稿");
  });
});

describe("C07：结果未知不释放普通重投", () => {
  it("codexUnknown 保留草稿附件；确认未送达后显式重试原子交接后继动作", async () => {
    installFetch();
    routes.sendMode = "unknown";
    routes.verify = { outcome: "not_delivered", stage: "settled" };
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "未知结果的消息");
    store.setAttachments(KEY_A, [attachment("att-a")]);
    await mountComposer(store, KEY_A, "sess-a");
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;

    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    const firstActionId = String(sendBodies[0].actionId);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(firstActionId);

    // 未知不把草稿/附件当作「未发送」自动放回普通发送路径，也不提供普通重试
    expect(input.value).toBe("未知结果的消息");
    expect(store.get(KEY_A).draft).toBe("未知结果的消息");
    expect(screen.getByTestId("attach-chip-att-a")).toBeTruthy();
    expect(screen.queryByTestId("codex-retry-notsent")).toBeNull();

    // 只读核对确认「未送达」→ 面板才给出「重试」（= 用户显式新动作）
    fireEvent.click(screen.getByTestId("codex-recovery-check"));
    await flushAsync();
    expect(screen.getByTestId("codex-recovery-result").textContent).toContain(
      i18n.t("mobile.codex.composer.recoveryNotDelivered")
    );

    const observedPending: Array<{
      actionId: string;
      phase: WorkspacePendingSend["phase"];
    } | null> = [];
    const unsubscribe = store.subscribe(KEY_A, () => {
      const pending = store.get(KEY_A).pendingSend;
      observedPending.push(pending ? { actionId: pending.actionId, phase: pending.phase } : null);
    });
    fireEvent.click(screen.getByTestId("codex-recovery-retry"));
    await flushAsync();
    expect(sendBodies).toHaveLength(2);
    const secondActionId = String(sendBodies[1].actionId);
    expect(secondActionId).not.toBe(firstActionId);

    // 原动作直接交接后继，后继从在途进入未知，期间没有空锁窗口。
    unsubscribe();
    // **T05 / Blocker 1**：显式重试先按「核对已证未送达」把原动作结算为 not_sent
    // （一次 null 通知 = 槽按原 ID 删除），随后新动作立即接管；不存在未被证据
    // 允许的替换。
    expect(observedPending).toEqual([
      null,
      { actionId: secondActionId, phase: "in_flight" },
      { actionId: secondActionId, phase: "unknown" },
    ]);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(secondActionId);
  });
});

describe("C07：普通 Codex 入队回执跨卸载重挂的工作区收敛", () => {
  /** 记录收到回执期间每次 store 通知里的「未决 / 终态」身份。
   *  入队回执的正确落地是**一次原子收敛**：任一可观察时刻都必须仍锚定同一动作
   *  （pending = A 或 sendOutcome = A），绝不出现两者皆空的空锁窗口。 */
  function recordSettleHistory(store: WorkspaceStore, key: string) {
    const seen: Array<{ pending: string | null; outcome: string | null }> = [];
    const unsubscribe = store.subscribe(key, () => {
      const state = store.get(key);
      seen.push({
        pending: state.pendingSend?.actionId ?? null,
        outcome: state.sendOutcome?.actionId ?? null,
      });
    });
    return { seen, unsubscribe };
  }

  it("发送途中卸载/重挂后的迟到 codex_queued：同一 actionId 原子收敛并显示入队，通知恰好一次", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "入队原稿");
    store.setAttachments(KEY_A, [attachment("queued-submitted")]);
    const onQueueChanged = vi.fn();
    const first = await mountComposer(store, KEY_A, "sess-a", onQueueChanged);

    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    expect(String(sendBodies[0].text)).toContain("入队原稿");
    expect(String(sendBodies[0].text)).toContain('path="/tmp/queued-submitted.bin"');
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);

    // 等待期写新稿、追加新附件，然后卸载（HTTP 仍在途，旧闭包随后才收到回执）
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "等待期新稿" } });
    act(() => {
      store.setAttachments(KEY_A, (prev) => [...prev, attachment("queued-later")]);
    });
    first.unmount();

    const second = await mountComposer(store, KEY_A, "sess-a", onQueueChanged);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(actionId);
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(onQueueChanged).not.toHaveBeenCalled();

    const history = recordSettleHistory(store, KEY_A);
    await act(async () => {
      hangingSends[0](json({ status: "codex_queued", actionId, position: 2 }));
    });
    await flushAsync();
    history.unsubscribe();

    // 工作区终态：同一 actionId 从「未决」收敛为「已入队」，原批次被清
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect.soft(store.get(KEY_A).sendOutcome).toMatchObject({
      originalActionId: actionId,
      actionId,
      queued: true,
      position: 2,
    });
    expect
      .soft(history.seen.filter((entry) => entry.pending === null && entry.outcome === null))
      .toEqual([]);
    // 重挂后的组件直接展示入队状态（不依赖已卸载组件的本地回执槽）
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第2位");
    // 等待期新稿与新附件保留；只清提交时的原稿与原附件
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("等待期新稿");
    expect(store.get(KEY_A).draft).toBe("等待期新稿");
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["queued-later"]);
    expect(screen.queryByTestId("attach-chip-queued-submitted")).toBeNull();
    expect(screen.getByTestId("attach-chip-queued-later")).toBeTruthy();
    expect(onQueueChanged).toHaveBeenCalledTimes(1);

    // 再重挂：入队状态仍在，队列刷新通知不被重复认领
    second.unmount();
    await mountComposer(store, KEY_A, "sess-a", onQueueChanged);
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第2位");
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
  });

  it("超出前台预算后的迟到 codex_queued：仍以同一 actionId 原子收敛为入队，新稿附件与新动作不受影响", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "超时入队原稿");
    store.setAttachments(KEY_A, [attachment("budget-submitted")]);
    const onQueueChanged = vi.fn();
    const first = await mountComposer(store, KEY_A, "sess-a", onQueueChanged);

    vi.useFakeTimers();
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(hangingSends).toHaveLength(1);
    const actionId = String(sendBodies[0].actionId);
    expect(actionId).not.toBe("");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(store.get(KEY_A).pendingSend).toMatchObject({ actionId, phase: "unknown" });
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    vi.useRealTimers();

    // 预算到期后用户写新稿、追加新附件，然后卸载重挂
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "超时后的新稿" } });
    act(() => {
      store.setAttachments(KEY_A, (prev) => [...prev, attachment("budget-later")]);
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await flushAsync();
    expect(sendBodies).toHaveLength(1);
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a", onQueueChanged);
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
    expect(onQueueChanged).not.toHaveBeenCalled();

    const history = recordSettleHistory(store, KEY_A);
    await act(async () => {
      hangingSends[0](json({ status: "codex_queued", actionId, position: 4 }));
    });
    await flushAsync();
    history.unsubscribe();

    // 预算外迟到回执仍把同一动作收敛为工作区终态（未知面板退场）
    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect.soft(store.get(KEY_A).sendOutcome).toMatchObject({
      originalActionId: actionId,
      actionId,
      queued: true,
      position: 4,
    });
    expect
      .soft(history.seen.filter((entry) => entry.pending === null && entry.outcome === null))
      .toEqual([]);
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第4位");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "超时后的新稿"
    );
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["budget-later"]);
    expect(onQueueChanged).toHaveBeenCalledTimes(1);

    // 旧入队终态不阻塞新动作：新发送取新 actionId，新稿/新附件照常提交，
    // 旧入队 chip 让位给新动作自己的未决状态。
    routes.sendMode = "unknown";
    fireEvent.change(screen.getByTestId("composer-input"), { target: { value: "后继动作稿" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");
    await flushAsync();
    expect(sendBodies).toHaveLength(2);
    const nextActionId = String(sendBodies[1].actionId);
    expect(nextActionId).not.toBe(actionId);
    expect(store.get(KEY_A).pendingSend?.actionId).toBe(nextActionId);
    expect(store.get(KEY_A).sendOutcome).toBeNull();
    expect(store.get(KEY_A).draft).toBe("后继动作稿");
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["budget-later"]);
    expect(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
  });

  it("迟到 codex_queued 按提交版本条件清稿：等待期只追加附件 → 正文清空、新附件保留", async () => {
    installFetch();
    routes.sendMode = "hang";
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "只有附件变化的原稿");
    store.setAttachments(KEY_A, [attachment("batch-a")]);
    const onQueueChanged = vi.fn();
    const first = await mountComposer(store, KEY_A, "sess-a", onQueueChanged);

    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(hangingSends).toHaveLength(1));
    const actionId = String(sendBodies[0].actionId);
    // 等待期只追加附件，不改正文（草稿版本保持提交时值）
    act(() => {
      store.setAttachments(KEY_A, (prev) => [...prev, attachment("batch-b")]);
    });
    first.unmount();
    await mountComposer(store, KEY_A, "sess-a", onQueueChanged);
    expect(onQueueChanged).not.toHaveBeenCalled();

    await act(async () => {
      hangingSends[0](json({ status: "codex_queued", actionId, position: 1 }));
    });
    await flushAsync();

    expect(store.get(KEY_A).pendingSend).toBeNull();
    expect(store.get(KEY_A).sendOutcome).toMatchObject({
      originalActionId: actionId,
      actionId,
      queued: true,
      position: 1,
    });
    // 提交版本未被改写 → 原稿清空；提交批次只清 A，等待期追加的 B 保留
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect(store.get(KEY_A).draft).toBe("");
    expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["batch-b"]);
    expect(screen.queryByTestId("attach-chip-batch-a")).toBeNull();
    expect(screen.getByTestId("attach-chip-batch-b")).toBeTruthy();
    expect(screen.getByTestId("send-receipt-codex-queued").textContent).toContain("第1位");
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
  });
});
