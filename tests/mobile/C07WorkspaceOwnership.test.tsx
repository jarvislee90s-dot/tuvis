// C07 工作区所有权的独立回归文件（不修改 C07PendingSend / C07AttachmentUploadLateXhr，
// 避免与并行用例争用同一文件）。
//
// 覆盖三条复审缺口：
// 1. 普通 codex_queued 回执的 actionId 缺失或与请求不一致：服务端契约被破坏，不能把
//    别队位/无锚回执当成本动作入队终态。原工作区动作必须转 unknown（保留核对锚），
//    原稿附件不得丢失，也不得释放为普通重投。
// 2. 共享附件批次的上传进度（loaded/total/rateBps）属于实际状态变化：同 id/status
//    的进度推进必须写回 workspace store 并触发通知，不能被「同值」判定吞掉。
// 3. 受控 XHR 的成功 continuation 与卸载交错：resolve 已入队、但在 continuation
//    落地前卸载时，旧批次的成功不得在重挂后复活，也不得继续启动同批后续文件。
//
// 生产接线与既有 C07 文件同口径：用真实 workspace store + useSyncExternalStore
// 的 React harness 模拟 SessionDetail → MessageComposer / ZcodeControlPanel；
// fetch 按 URL 分路，上传走可控 FakeUploadXhr（不自动完成）。两条上传消费链都
// 覆盖，是因为第三条行为在 MessageComposer 已有所有权守卫、而 ZCode 面板没有。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import type { PendingAttachment } from "@/mobile/attachments";
import {
  rememberConfirmedHostId,
  rememberSessionTool,
  resetConfirmedHostIdForTests,
  type SendInfo,
} from "@/mobile/api";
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
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
});

const KEY_A = "https://test-host|codex:sess-c07-owner";
const SESSION_A = "sess-c07-owner";
const KEY_Z = "https://test-host|zcode:sess-c07-zcode-owner";
const ZCODE_SESSION = "session_0000000000000000000000000000000a";
/** C04 / C-1：附件上传需完整目标身份（主机 + 工具）。本套件测的是工作区所有权，
 *  夹具显式确认一台主机并登记两条会话的工具——产品行为未变（未确认主机时上传
 *  必须 fail-closed，不发裸 session_id 请求）。 */
const TEST_HOST_ID = "c07-owner-test-host";

beforeEach(() => {
  resetConfirmedHostIdForTests();
  rememberConfirmedHostId(TEST_HOST_ID);
  rememberSessionTool({ hostId: TEST_HOST_ID, sessionId: SESSION_A, agentType: "codex" });
  rememberSessionTool({ hostId: TEST_HOST_ID, sessionId: ZCODE_SESSION, agentType: "zcode" });
});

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

function uploading(id: string, over: Partial<PendingAttachment> = {}): PendingAttachment {
  return {
    id,
    name: `${id}.bin`,
    isImage: false,
    status: "uploading",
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

/** 生产 App 的等价接线：store 按 workspaceKey 持有草稿/附件/未决身份。 */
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
      session={{ id: sessionId }}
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
      workspaceSendBinding={workspaceSendBinding}
    />
  );
}

async function flushAsync() {
  for (let i = 0; i < 10; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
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

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

let sendBodies: Array<Record<string, unknown>>;
let hangingSends: Array<(response: Response) => void>;

/** composer 挂载/发送所需端点；POST /session-send 挂起，由用例显式放行。 */
function installFetch() {
  sendBodies = [];
  hangingSends = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.includes("/m/api/v1/channel")) {
        return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      }
      if (url.includes("/codex/action/verify")) {
        return json({ actionId: "act", stage: "settled", outcome: "unresolved" });
      }
      if (url.includes("/codex/queue")) {
        return json({ actions: [], blockedReasonCode: null });
      }
      if (url.includes("/codex/action?")) {
        const actionId = new URL(url, "http://localhost").searchParams.get("action_id");
        // 待确认面板的只读轮询：如实返回「仍未知」，不冒充送达。
        return json({ actionId, state: "unknown", position: null, receipt: null });
      }
      if (url.includes("/session-send-info")) {
        return json(codexSendInfo());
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
      if (url.includes("/session-queue")) {
        return json({ items: [] });
      }
      if (url.includes("/session-send") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        sendBodies.push(body);
        return new Promise<Response>((resolve) => {
          hangingSends.push(resolve);
        });
      }
      throw new Error(`unexpected fetch: ${url} ${method}`);
    })
  );
}

/** ZCode 共享面板的最小 FETCH 路由（connection / session 即可挂载附件入口）。 */
function installZcodeFetch() {
  const flag = { enabled: true, reasonCode: null };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith("/m/api/v1/zcode/connection")) {
        return json({
          state: "paired",
          generation: 3,
          reasonCode: null,
          deviceLabel: "Synthetic Mac",
        });
      }
      if (url.startsWith("/m/api/v1/zcode/session?")) {
        return json({
          sessionId: ZCODE_SESSION,
          generation: 3,
          revision: 12,
          ready: true,
          pending: [],
          control: { activeWorks: [] },
          selection: null,
          capabilities: {
            send: flag,
            singleSelect: flag,
            multiSelect: flag,
            freeText: flag,
            interrupt: flag,
            approvalReply: flag,
            model: flag,
            thoughtLevel: flag,
          },
        });
      }
      throw new Error(`unexpected zcode fetch: ${url}`);
    })
  );
}

/** ZCode 面板的等价共享工作区接线（附件/草稿均由 store 持有）。 */
function SharedZcodePanel({ store }: { store: WorkspaceStore }) {
  const subscribe = useCallback(
    (onChange: () => void) => store.subscribe(KEY_Z, onChange),
    [store]
  );
  const getSnapshot = useCallback(() => store.get(KEY_Z), [store]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  return (
    <ZcodeControlPanel
      sessionId={ZCODE_SESSION}
      projectPath="/tmp/zcode-project"
      attachmentStoreIdentity={store}
      attachments={state.attachments}
      onAttachmentsChange={(value) => store.setAttachments(KEY_Z, value)}
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(KEY_Z, value)}
      onClearSubmittedDraft={(version) => store.clearDraftIfVersion(KEY_Z, version)}
    />
  );
}

/** 受控上传 XHR：open/send 记录，响应与进度由用例显式触发（不自动完成）。 */
class FakeUploadXhr {
  upload = { onprogress: null as ((e: ProgressEvent) => void) | null };
  onload: ((e: ProgressEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  fileName = "";
  aborted = false;

  open() {}
  setRequestHeader() {}
  send(body?: unknown) {
    if (body instanceof File) this.fileName = body.name;
    uploads.push(this);
  }
  abort() {
    this.aborted = true;
    this.onabort?.();
  }
  respond(status: number, body: unknown) {
    this.status = status;
    this.responseText = JSON.stringify(body);
    this.onload?.(new ProgressEvent("load"));
  }
}

let uploads: FakeUploadXhr[] = [];

function installUploadXhr() {
  uploads = [];
  vi.stubGlobal("XMLHttpRequest", FakeUploadXhr as unknown as typeof XMLHttpRequest);
}

function uploadFile(name: string): File {
  return new File([new Uint8Array([1, 2, 3])], name, { type: "application/octet-stream" });
}

/** 待确认面板的动作短 ID（前 8 位；与 C07PendingSend 同款）。 */
function panelActionShort(): string {
  const text = screen.getByTestId("codex-recovery-action-id").textContent ?? "";
  const prefix = i18n.t("mobile.codex.composer.recoveryActionRef", { short: "" });
  return text.replace(prefix, "").trim();
}

/** 建立一个结果已被服务端放行、但尚未结算的工作区动作；返回请求 actionId。 */
async function startHungSend(store: WorkspaceStore): Promise<string> {
  fireEvent.click(screen.getByTestId("composer-send"));
  await waitFor(() => expect(hangingSends).toHaveLength(1));
  const actionId = String(sendBodies[0]?.actionId ?? "");
  expect(actionId).not.toBe("");
  expect(store.get(KEY_A).pendingSend).toMatchObject({ actionId, phase: "in_flight" });
  return actionId;
}

/** 断言畸形 queued 回执没有把原稿/附件带走，也没有触发第二次出站。 */
function expectOriginalDraftAndBatchKept(store: WorkspaceStore) {
  expect(store.get(KEY_A).draft).toBe("待核对原稿");
  expect(store.get(KEY_A).attachments.map((item) => item.id)).toEqual(["att-submitted"]);
  expect(screen.getByTestId("attach-chip-att-submitted")).toBeTruthy();
  expect(sendBodies).toHaveLength(1);
  // 未决身份仍在 → 普通发送入口不得重投
  fireEvent.click(screen.getByTestId("composer-send"));
  expect(sendBodies).toHaveLength(1);
}

describe("C07 普通 codex_queued 回执的 actionId 归属", () => {
  it("回执缺少 actionId：保留原稿与附件、不重投，原工作区动作转 unknown", async () => {
    installFetch();
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "待核对原稿");
    store.setAttachments(KEY_A, [attachment("att-submitted")]);
    await mountComposer(store, KEY_A, SESSION_A);
    const actionId = await startHungSend(store);

    // 服务端契约要求 actionId 回显；缺失 = 无法证明这条回执属于本动作。
    await act(async () => {
      hangingSends[0](json({ status: "codex_queued", position: 3 }));
    });
    await flushAsync();

    // 已成立的保护：原稿与原附件不丢，普通发送入口不重投。
    expectOriginalDraftAndBatchKept(store);
    // 不得冒充已入队（位置 3 不属于本动作）。
    expect(store.get(KEY_A).sendOutcome).toBeNull();
    expect(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
    // 缺失的核对事实必须转 unknown 并保留同一 actionId 的核对锚。
    expect.soft(store.get(KEY_A).pendingSend).toMatchObject({ actionId, phase: "unknown" });
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
  });

  it("回执 actionId 不匹配：不按别队位结算，原动作转 unknown 且不重投", async () => {
    installFetch();
    const store = createWorkspaceStore();
    store.setDraft(KEY_A, "待核对原稿");
    store.setAttachments(KEY_A, [attachment("att-submitted")]);
    await mountComposer(store, KEY_A, SESSION_A);
    const actionId = await startHungSend(store);

    await act(async () => {
      hangingSends[0](json({ status: "codex_queued", actionId: "act-other", position: 1 }));
    });
    await flushAsync();

    expectOriginalDraftAndBatchKept(store);
    // 别的 actionId 的队位不能写进本动作的终态。
    expect(store.get(KEY_A).sendOutcome).toBeNull();
    expect(screen.queryByTestId("send-receipt-codex-queued")).toBeNull();
    expect.soft(store.get(KEY_A).pendingSend).toMatchObject({ actionId, phase: "unknown" });
    expect(screen.getByTestId("codex-recovery-panel")).toBeTruthy();
    expect(panelActionShort()).toBe(actionId.slice(0, 8));
  });
});

describe("C07 共享附件上传进度", () => {
  it("setAttachments 把 loaded/total/rateBps 变化视为实际变化并通知", () => {
    const store = createWorkspaceStore();
    const key = "https://test-host|codex:sess-progress";
    store.setAttachments(key, [uploading("progress", { loaded: 0, total: 1024 })]);
    const versionBefore = store.get(key).attachmentVersion;
    const listener = vi.fn();
    store.subscribe(key, listener);

    store.setAttachments(key, (prev) =>
      prev.map((item) => ({ ...item, loaded: 512, total: 1024, rateBps: 256 }))
    );

    expect(store.get(key).attachments[0]).toMatchObject({
      loaded: 512,
      total: 1024,
      rateBps: 256,
    });
    expect(store.get(key).attachmentVersion).toBe(versionBefore + 1);
    expect(listener).toHaveBeenCalledTimes(1);

    // 字节未前进但速率随样本窗口变化（停滞/降速）也是可见进度事实：同样落库。
    store.setAttachments(key, (prev) => prev.map((item) => ({ ...item, rateBps: 128 })));
    expect(store.get(key).attachments[0]).toMatchObject({
      loaded: 512,
      total: 1024,
      rateBps: 128,
    });
    expect(store.get(key).attachmentVersion).toBe(versionBefore + 2);
    expect(listener).toHaveBeenCalledTimes(2);
  });

  it("上传进度事件经共享 store 更新 loaded/total/rateBps 并保留到 ready", async () => {
    installFetch();
    installUploadXhr();
    const store = createWorkspaceStore();
    await mountComposer(store, KEY_A, SESSION_A);

    let nowMs = 1_000_000;
    vi.spyOn(Date, "now").mockImplementation(() => nowMs);

    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("progress.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    const entryId = store.get(KEY_A).attachments[0]?.id ?? "";
    expect(entryId).not.toBe("");

    // 第一个进度样本：loaded/total 立刻可见；速率尚无时间跨度（如实为 null）。
    await act(async () => {
      uploads[0].upload.onprogress?.({ loaded: 100, total: 1024 } as ProgressEvent);
    });
    expect(store.get(KEY_A).attachments.find((item) => item.id === entryId)).toMatchObject({
      status: "uploading",
      loaded: 100,
      total: 1024,
      rateBps: null,
    });

    // 2 秒后第二个样本：速率 = (612-100)/2 = 256 B/s。
    nowMs = 1_002_000;
    await act(async () => {
      uploads[0].upload.onprogress?.({ loaded: 612, total: 1024 } as ProgressEvent);
    });
    const progressed = store.get(KEY_A).attachments.find((item) => item.id === entryId);
    expect(progressed).toMatchObject({ loaded: 612, total: 1024 });
    expect(progressed?.rateBps).toBeCloseTo(256);

    // 完成态保留已显示的进度事实（不因 status 翻转被清掉）。
    await act(async () => {
      uploads[0].respond(200, { path: "/tmp/progress.bin", size: 1024 });
    });
    await flushAsync();
    expect(store.get(KEY_A).attachments.find((item) => item.id === entryId)).toMatchObject({
      status: "ready",
      path: "/tmp/progress.bin",
      loaded: 612,
      total: 1024,
    });
  });
});

describe("C07 受控 XHR 成功 continuation 与卸载交错", () => {
  it("成功 continuation 在卸载后落地：旧批次不复活、不启动同批后续文件", async () => {
    installFetch();
    installUploadXhr();
    const store = createWorkspaceStore();
    const first = await mountComposer(store, KEY_A, SESSION_A);

    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("old-first.bin"), uploadFile("old-second.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    const oldEntry = store.get(KEY_A).attachments[0];
    expect(oldEntry).toMatchObject({ name: "old-first.bin", status: "uploading" });
    const oldId = oldEntry.id;
    const oldXhr = uploads[0];

    // 交错窗口：onload 已 resolve（continuation 入微任务队列），但在它落地之前
    // 同步卸载。旧组件的上传所有权随清理失效，成功不得写回共享批次。
    oldXhr.respond(200, { path: "/tmp/old-first.bin", size: 3 });
    first.unmount();
    await flushAsync();

    // 同一配对重挂：共享批次的 uploading 归一为「上传中断」。
    await mountComposer(store, KEY_A, SESSION_A);
    await flushAsync();

    const afterRemount = store.get(KEY_A).attachments.find((item) => item.id === oldId);
    expect(afterRemount).toMatchObject({
      status: "failed",
      error: i18n.t("mobile.composer.uploadInterrupted"),
    });
    expect(afterRemount?.path).toBeUndefined();
    // 旧批次仍是用户可见的失败条目，不会被静默丢弃。
    expect(screen.getByTestId(`attach-chip-${oldId}`)).toBeTruthy();

    // 迟到的成功 continuation 不得启动旧批次里的第二个文件。
    expect(uploads).toHaveLength(1);
    expect(uploads.some((xhr) => xhr.fileName === "old-second.bin")).toBe(false);
    expect(store.get(KEY_A).attachments.some((item) => item.name === "old-second.bin")).toBe(false);
  });

  it("ZCode 共享面板：成功 continuation 与卸载交错不得把旧批次复活为 ready", async () => {
    vi.stubGlobal("EventSource", undefined);
    installZcodeFetch();
    installUploadXhr();
    const store = createWorkspaceStore();
    const first = render(<SharedZcodePanel store={store} />);
    await screen.findByTestId("zcode-draft");

    fireEvent.click(screen.getByTestId("zcode-attach"));
    fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
      target: { files: [uploadFile("old-zcode.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    const oldEntry = store.get(KEY_Z).attachments[0];
    expect(oldEntry).toMatchObject({ name: "old-zcode.bin", status: "uploading" });
    const oldId = oldEntry.id;
    const oldXhr = uploads[0];

    // 交错窗口：onload 已 resolve（.then continuation 入微任务队列），但旧面板
    // 在 continuation 落地前同步卸载。卸载会 abort，但 abort 对已 resolve 的
    // promise 是 no-op——成功 continuation 仍会执行。
    oldXhr.respond(200, { path: "/tmp/old-zcode.bin", size: 3 });
    first.unmount();
    await flushAsync();

    // 同一配对重挂：旧批次必须保持「上传中断」，不得被迟到成功复活为 ready。
    render(<SharedZcodePanel store={store} />);
    await screen.findByTestId("zcode-draft");
    await flushAsync();

    const revived = store.get(KEY_Z).attachments.find((item) => item.id === oldId);
    expect(revived).toMatchObject({
      status: "failed",
      error: i18n.t("mobile.composer.uploadInterrupted"),
    });
    expect(revived?.path).toBeUndefined();
    expect(uploads).toHaveLength(1);
  });
});
