// 独立回归：MessageComposer 对「异常 codex_queued 回执」的失败安全边界。
//
// 覆盖条件（按组件真实可达路径构造）：
// - 组件未接共享工作区绑定（独立用法，不传 workspaceSendBinding）；
// - send-info 不含 headless_codex_* 通道 → handleSend 不会生成 actionId，
//   请求体确实不带 actionId；
// - 在该前提下，服务端/代理返回 codex_queued，且 actionId 缺失/外来、
//   position 缺失或无效。
//
// 为什么在 fetch 边界注入：当前后端对 Codex APP 强制 actionId
// （缺省 400 action_id_required，见 src-tauri/tests/codex_ipc_remote.rs:1496）
// 且 queued position 由 1 起（router::queued_outcome，缺省 1）。因此这些
// 回执只可能来自异构/旧版/故障服务端或中间代理；组件仍须在自己的网络边界
// fail-safe，不能把不明回执当成功。
//
// 期望（失败即产品缺口，本文件不修改生产代码）：
// - 原稿正文与本次提交的附件保留；
// - 不出现 codex_queued 成功回执（不冒充已入队）；
// - 不自动发起第二次投递。
//
// 同时保留三条对照用例，证明同一 harness 确实走到真实分支：
// - 无绑定 + 已生成 actionId + 回执原样回显 → 正常入队成功；
// - 共享绑定 + 未生成 actionId → 入口守卫拦下异常回执；
// - 共享绑定 + 已生成 actionId + 错配 ID → 转待核对且原稿/附件保留。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import type { SendInfo } from "@/mobile/api";
import type { PendingAttachment } from "@/mobile/attachments";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";

import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// C04 / C-1：发送附属的附件上传需完整目标身份（主机 + 工具）。
beforeEach(() =>
  installConfirmedTarget({
    sessions: [
      ["sess-anomaly", "claude"],
      ["sess-ok", "codex"],
    ],
  })
);

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

/** 非 Codex 通道（无 headless_codex_ 前缀）→ composer 不会生成 actionId。 */
function nonCodexSendInfo(): SendInfo {
  return { injectable: true, channels: ["tmux"], visibility: "realtime" };
}

/** Codex APP 通道（headless_codex_ 前缀）→ composer 会生成 actionId。 */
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

interface Routes {
  info?: SendInfo;
  /** POST /session-send 回执：静态对象，或按本次请求体现算（回显 actionId）。 */
  send?: Record<string, unknown> | ((body: Record<string, unknown>) => Record<string, unknown>);
}

let routes: Routes;
let fetchMock: ReturnType<typeof vi.fn>;
let sendBodies: Array<Record<string, unknown>>;
let attachOpens: string[];

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

function sendCalls(): Array<Array<unknown>> {
  return fetchMock.mock.calls.filter((call: unknown[]) =>
    /\/session-send(?:\/guarded)?$/.test(String(call[0]))
  );
}

function installFetch() {
  routes = {};
  sendBodies = [];
  attachOpens = [];
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    if (url.includes("/m/api/v1/channel")) {
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    }
    // 长路径先判：verify ⊃ action；send-info ⊃ send。
    if (url.includes("/codex/action/verify")) {
      return json({ outcome: "unresolved", stage: "settled" });
    }
    if (url.includes("/codex/action?")) {
      const actionId = new URL(url, "http://localhost").searchParams.get("action_id");
      return json({ actionId, state: "unknown", position: null, receipt: null });
    }
    if (url.includes("/codex/queue")) {
      return json({ actions: [], blockedReasonCode: null });
    }
    if (url.includes("/session-send-info")) {
      return json(routes.info ?? nonCodexSendInfo());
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
      const payload = typeof routes.send === "function" ? routes.send(body) : routes.send;
      return json(payload ?? { status: "delivered" });
    }
    if (url.includes("/session-queue")) {
      return json({ hostId: "test-host", items: [] });
    }
    throw new Error(`unexpected fetch: ${url} ${method}`);
  });
  vi.stubGlobal("fetch", fetchMock);
  // 附件上传 XHR 假体：立即成功，返回请求名对应的落盘路径。
  class FakeXHR {
    upload = { onprogress: null as ((event: ProgressEvent) => void) | null };
    onload: ((event: ProgressEvent) => void) | null = null;
    onerror: (() => void) | null = null;
    onabort: (() => void) | null = null;
    status = 0;
    responseText = "";
    open(_method: string, url: string) {
      attachOpens.push(url);
    }
    setRequestHeader() {}
    send() {
      const name =
        new URL(this._url ?? "http://localhost", "http://localhost").searchParams.get("name") ??
        "attachment.bin";
      this.respond(200, JSON.stringify({ path: `/tmp/${name}`, size: 1 }));
    }
    private _url = "";
    abort() {
      this.onabort?.();
    }
    respond(status: number, body: string) {
      this.status = status;
      this.responseText = body;
      this.onload?.(new ProgressEvent("load"));
    }
  }
  // `open` 里记录 URL，供 send 拼落盘路径。
  const baseOpen = FakeXHR.prototype.open;
  FakeXHR.prototype.open = function (method: string, url: string) {
    (this as unknown as { _url: string })._url = url;
    baseOpen.call(this, method, url);
  };
  vi.stubGlobal("XMLHttpRequest", FakeXHR as unknown as typeof XMLHttpRequest);
}

async function flushAsync() {
  for (let i = 0; i < 10; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

/** 输入正文 + 选一个 ready 附件 + 点击发送，等待本次 HTTP 与 sending 态收尾。 */
async function submitDraftWithAttachment(text: string, fileName: string) {
  const input = (await screen.findByTestId("composer-input")) as HTMLTextAreaElement;
  fireEvent.change(input, { target: { value: text } });
  const file = new File([new Uint8Array([1])], fileName, { type: "application/octet-stream" });
  fireEvent.change(screen.getByTestId("attach-file-input"), { target: { files: [file] } });
  await screen.findByText(fileName);
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(sendCalls()).toHaveLength(1));
  await waitFor(() => expect(screen.queryByTestId("send-receipt-delivering")).toBeNull(), {
    timeout: 3000,
  });
  await flushAsync();
}

/** 异常回执的共同验收：原稿/附件保留、不落成功回执、不自动重投。
 *  全部用 soft 断言：一次运行同时暴露「正文被清」「附件被清」「成功回执冒充」三面。 */
async function expectAnomalyDidNotSucceed(text: string, fileName: string) {
  const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
  expect.soft(input.value).toBe(text);
  const chips = screen.queryAllByTestId(/^attach-chip-/);
  expect.soft(chips).toHaveLength(1);
  expect.soft(chips[0]?.textContent ?? "").toContain(fileName);
  expect.soft(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
  // 不明回执不提供「已入队」位次，也不得自动发起第二次投递。
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  expect.soft(sendCalls()).toHaveLength(1);
  expect.soft(attachOpens.length).toBe(1);
}

describe("MessageComposer：无共享绑定且未生成 actionId 的异常 codex_queued", () => {
  it("缺失 actionId：不得清原稿/附件，也不得显示入队成功", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("缺失 ID 原稿", "missing-id.bin");

    // 前置条件自证：本次请求确实没有 actionId（否则测试走到了另一分支）。
    const body = sendBodies[0]!;
    expect(body.actionId).toBeUndefined();
    expect(String(body.text)).toContain("缺失 ID 原稿");
    expect(String(body.text)).toContain('<file path="/tmp/missing-id.bin">');

    await expectAnomalyDidNotSucceed("缺失 ID 原稿", "missing-id.bin");
  });

  it("错配 actionId：不得把外来动作当成本次投递", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign", position: 1 };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("错配 ID 原稿", "mismatch-id.bin");

    const body = sendBodies[0]!;
    expect(body.actionId).toBeUndefined();
    await expectAnomalyDidNotSucceed("错配 ID 原稿", "mismatch-id.bin");
  });

  it("无效 position（负数）：不得渲染可信位次或按成功清理", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign", position: -1 };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("无效位次原稿", "invalid-position.bin");

    const body = sendBodies[0]!;
    expect(body.actionId).toBeUndefined();
    await expectAnomalyDidNotSucceed("无效位次原稿", "invalid-position.bin");
    expect(screen.queryByText(/第-1位/)).toBeNull();
  });

  it("无效 position（缺失字段）：不得按成功清理", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign" };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("缺失位次原稿", "missing-position.bin");

    const body = sendBodies[0]!;
    expect(body.actionId).toBeUndefined();
    await expectAnomalyDidNotSucceed("缺失位次原稿", "missing-position.bin");
  });
});

describe("MessageComposer：无共享绑定但已生成 actionId 的异常 codex_queued（扩展边界）", () => {
  it("回执缺失 actionId：不得清原稿/附件，也不得显示入队成功", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("已生成但回执缺失", "generated-missing.bin");

    const body = sendBodies[0]!;
    expect(typeof body.actionId).toBe("string");
    expect(String(body.actionId)).not.toBe("");
    await expectAnomalyDidNotSucceed("已生成但回执缺失", "generated-missing.bin");
  });

  it("回执错配 actionId：不得把外来动作当成本次投递", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign", position: 1 };
    render(<MessageComposer session={{ id: "sess-anomaly" }} />);
    await submitDraftWithAttachment("已生成但回执错配", "generated-mismatch.bin");

    const body = sendBodies[0]!;
    expect(typeof body.actionId).toBe("string");
    expect(String(body.actionId)).not.toBe("");
    await expectAnomalyDidNotSucceed("已生成但回执错配", "generated-mismatch.bin");
  });
});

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
      workspaceSendBinding={workspaceSendBinding}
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

describe("MessageComposer：正常路径与共享绑定守卫对照", () => {
  it("对照：无绑定但已生成 actionId 且回执原样回显 → 正常入队成功路径可达", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = (body) => ({
      status: "codex_queued",
      actionId: body.actionId,
      position: 2,
    });
    const onQueueChanged = vi.fn();
    render(<MessageComposer session={{ id: "sess-ok" }} onQueueChanged={onQueueChanged} />);
    await submitDraftWithAttachment("正常入队原稿", "queued-ok.bin");

    const body = sendBodies[0]!;
    expect(typeof body.actionId).toBe("string");
    expect(String(body.actionId)).not.toBe("");
    const receipt = screen.getByTestId("send-receipt-codex-queued");
    expect(receipt.textContent).toContain("第2位");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect(screen.queryAllByTestId(/^attach-chip-/)).toHaveLength(0);
    expect(onQueueChanged).toHaveBeenCalledTimes(1);
  });

  it("对照：共享绑定 + 未生成 actionId → 入口守卫拦下异常回执，不清共享原稿/附件", async () => {
    installFetch();
    routes.info = nonCodexSendInfo();
    routes.send = { status: "codex_queued", position: 1 };
    const store = createWorkspaceStore();
    const workspaceId = "https://test-host|codex:sess-shared-guard";
    store.setDraft(workspaceId, "共享守卫原稿");
    store.setAttachments(workspaceId, [attachment("shared-guard")]);

    render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={workspaceId}
        sessionId="sess-shared-guard"
      />
    );
    await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(sendCalls()).toHaveLength(1));
    await waitFor(() => expect(screen.queryByTestId("send-receipt-delivering")).toBeNull(), {
      timeout: 3000,
    });
    await flushAsync();

    expect(store.get(workspaceId).draft).toBe("共享守卫原稿");
    expect(store.get(workspaceId).attachments.map((item) => item.id)).toEqual(["shared-guard"]);
    expect(store.get(workspaceId).pendingSend).toBeNull();
    expect(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
    expect(sendCalls()).toHaveLength(1);
    expect(sendBodies[0]!.actionId).toBeUndefined();
  });

  it("对照：共享绑定 + 已生成 actionId + 错配回执 → 转待核对，原稿/附件保留", async () => {
    installFetch();
    routes.info = codexSendInfo();
    routes.send = { status: "codex_queued", actionId: "act-foreign", position: 1 };
    const store = createWorkspaceStore();
    const workspaceId = "https://test-host|codex:sess-shared-mismatch";
    store.setDraft(workspaceId, "共享待核对原稿");
    store.setAttachments(workspaceId, [attachment("shared-mismatch")]);

    render(
      <SharedWorkspaceComposer
        store={store}
        workspaceId={workspaceId}
        sessionId="sess-shared-mismatch"
      />
    );
    await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("codex-recovery-panel");

    const actionId = String(sendBodies[0]!.actionId);
    expect(actionId).not.toBe("");
    expect(store.get(workspaceId).pendingSend).toMatchObject({
      actionId,
      phase: "unknown",
    });
    expect(store.get(workspaceId).draft).toBe("共享待核对原稿");
    expect(store.get(workspaceId).attachments.map((item) => item.id)).toEqual(["shared-mismatch"]);
    expect(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
    expect(sendCalls()).toHaveLength(1);
  });
});
