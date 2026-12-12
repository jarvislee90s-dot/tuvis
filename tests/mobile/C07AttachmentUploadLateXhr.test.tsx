// C07 附件上传的迟到 XHR 回归（独立文件，避免与 C07PendingSend.test.tsx 争用）。
//
// 生产接线：App 按当前 workspaceKey 绑定 store 写入口 → SessionDetail → MessageComposer。
// 本文件用等价的 React harness（真实 workspace store + useSyncExternalStore）走同一条链。
//
// 场景：首个附件上传在途时 composer 卸载 → 重挂（同配对）或切换配对后在新工作区挂载。
// 重挂会把共享批次里的 uploading 归一为「上传中断」，但原组件的 `addFiles` 异步循环
// 仍持有旧闭包，原 XHR 也可能在重挂后才返回。回归断言（不依赖具体修复实现）：
// - 迟到成功不得把「上传中断」复活为 ready；
// - 迟到成功不得继续旧批次的 for 循环、启动同批后续文件；
// - 迟到回执不得清掉重挂/新配对后新增的在途附件；
// - 切换配对时旧代际回执不得写旧批次或新配对工作区。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";

import i18n from "@/i18n";
import {
  rememberConfirmedHostId,
  rememberSessionTool,
  resetConfirmedHostIdForTests,
} from "@/mobile/api";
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
  resetConfirmedHostIdForTests();
});

const KEY_A = "https://test-host|codex:sess-c07-attach";
const SESSION_A = "sess-c07-attach";
const SESSION_NEW_PAIR = "sess-c07-attach-new-pair";
/** C04 / C-1：附件上传需完整目标身份（主机 + 工具）。本套件测的是「晚到 XHR 的
 *  归属」，夹具显式确认一台主机并登记会话工具——产品行为未变（未确认主机时
 *  上传必须 fail-closed）。 */
const TEST_HOST_ID = "c07-attach-test-host";

/** 共享工作区 harness：与 SessionDetail 传给 MessageComposer 的四个写入口同口径。 */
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

/** 仅覆盖 composer 挂载所需端点；附件上传走 FakeUploadXhr。 */
function installFetch(queued = false) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.includes("/m/api/v1/channel")) {
        return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      }
      if (url.includes("/session-send-info")) {
        return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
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
      if (url.includes("/session-queue/retract")) return json({ ok: true });
      if (url.includes("/session-queue")) {
        return json({
          hostId: TEST_HOST_ID,
          items: queued ? [{ id: 7, content: "队列原稿", enqueuedAt: 1000, position: 1 }] : [],
        });
      }
      if (url.includes("/codex/queue")) {
        return json({ actions: [], blockedReasonCode: null });
      }
      throw new Error(`unexpected fetch: ${url} ${method}`);
    })
  );
}

/** 受控上传 XHR：open/send 记录，响应与失败由用例显式触发（不自动完成）。 */
class FakeUploadXhr {
  upload = { onprogress: null as ((e: ProgressEvent) => void) | null };
  onload: ((e: ProgressEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  url = "";
  fileName = "";
  aborted = false;

  open(_method: string, url: string) {
    this.url = url;
  }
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

/** C04 / C-1 夹具：附件上传的目标 = (已确认主机, 会话工具, 会话)。本文件只测
 *  「晚到 XHR 归属」，不测身份派生——显式登记后走生产派生路径（与 App 的
 *  /host + /sessions 快照同口径）。 */
beforeEach(() => {
  resetConfirmedHostIdForTests();
  rememberConfirmedHostId(TEST_HOST_ID);
  for (const sessionId of [SESSION_A, SESSION_NEW_PAIR]) {
    rememberSessionTool({ hostId: TEST_HOST_ID, sessionId, agentType: "codex" });
  }
});

function installUploadXhr() {
  uploads = [];
  vi.stubGlobal("XMLHttpRequest", FakeUploadXhr as unknown as typeof XMLHttpRequest);
}

function uploadFile(name: string): File {
  return new File([new Uint8Array([1, 2, 3])], name, { type: "application/octet-stream" });
}

/**
 * 首个附件在途 → 卸载 → 同配对重挂。重挂后共享批次应被归一为「上传中断」；
 * 返回原 XHR 供用例模拟迟到回执。
 */
async function remountWhileFirstUploadInFlight() {
  installFetch();
  installUploadXhr();
  const store = createWorkspaceStore();
  const first = await mountComposer(store, KEY_A, SESSION_A);

  fireEvent.change(screen.getByTestId("attach-file-input"), {
    target: { files: [uploadFile("old-first.bin"), uploadFile("old-second.bin")] },
  });
  await waitFor(() => expect(uploads).toHaveLength(1));
  const started = store.get(KEY_A).attachments;
  expect(started).toHaveLength(1);
  expect(started[0]).toMatchObject({ name: "old-first.bin", status: "uploading" });
  const oldId = started[0].id;
  const oldXhr = uploads[0];

  first.unmount();
  await mountComposer(store, KEY_A, SESSION_A);
  expect(store.get(KEY_A).attachments.find((item) => item.id === oldId)).toMatchObject({
    status: "failed",
    error: i18n.t("mobile.composer.uploadInterrupted"),
  });

  return { store, oldId, oldXhr };
}

describe("C07 多文件替换", () => {
  it("确认替换草稿后不上传旧批次的后续文件", async () => {
    installFetch(true);
    installUploadXhr();
    const store = createWorkspaceStore();
    await mountComposer(store, KEY_A, SESSION_A);
    await screen.findByTestId("queue-edit");
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("old-first.bin"), uploadFile("old-second.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    fireEvent.click(screen.getByTestId("queue-edit"));
    fireEvent.click(await screen.findByTestId("queue-recall-confirm-yes"));
    await waitFor(() => expect(screen.getByTestId("composer-input")).toHaveValue("队列原稿"));
    await flushAsync();
    expect(uploads).toHaveLength(1);
    expect(store.get(KEY_A).attachments).toHaveLength(0);
  });
});

describe("C07 附件上传：同配对卸载/重挂后的迟到 XHR", () => {
  it("迟到成功不把「上传中断」复活为 ready", async () => {
    const { store, oldId, oldXhr } = await remountWhileFirstUploadInFlight();

    await act(async () => {
      oldXhr.respond(200, { path: "/tmp/old-first.bin", size: 3 });
    });
    await flushAsync();

    const entry = store.get(KEY_A).attachments.find((item) => item.id === oldId);
    expect(entry).toBeTruthy();
    expect(entry?.status).toBe("failed");
    expect(entry?.error).toBe(i18n.t("mobile.composer.uploadInterrupted"));
    expect(entry?.path).toBeUndefined();
    // 旧批次仍是用户可见的失败条目，不会被静默丢弃
    expect(screen.getByTestId(`attach-chip-${oldId}`)).toBeTruthy();
  });

  it("迟到成功不启动同批后续文件", async () => {
    const { store, oldXhr } = await remountWhileFirstUploadInFlight();
    const openedBeforeLate = uploads.length;

    await act(async () => {
      oldXhr.respond(200, { path: "/tmp/old-first.bin", size: 3 });
    });
    await flushAsync();

    expect(uploads).toHaveLength(openedBeforeLate);
    expect(uploads.some((xhr) => xhr.fileName === "old-second.bin")).toBe(false);
    expect(store.get(KEY_A).attachments.some((item) => item.name === "old-second.bin")).toBe(false);
  });

  it("迟到回执不清重挂后同名重传的在途附件，且新附件仍可完成", async () => {
    const { store, oldId, oldXhr } = await remountWhileFirstUploadInFlight();

    // 用户重挂后重新添加同名文件：新条目 id 不同，旧 XHR 迟到回执不得按名字误伤它。
    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("old-first.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(2));
    const newEntry = store
      .get(KEY_A)
      .attachments.find((item) => item.id !== oldId && item.name === "old-first.bin");
    expect(newEntry).toMatchObject({ status: "uploading" });
    const newId = newEntry!.id;

    await act(async () => {
      oldXhr.respond(200, { path: "/tmp/old-first.bin", size: 3 });
    });
    await flushAsync();

    expect(store.get(KEY_A).attachments.find((item) => item.id === newId)).toMatchObject({
      status: "uploading",
    });
    expect(screen.getByTestId(`attach-chip-${newId}`)).toBeTruthy();

    const newXhr = uploads[1];
    expect(newXhr.fileName).toBe("old-first.bin");
    await act(async () => {
      newXhr.respond(200, { path: "/tmp/retried-old-first.bin", size: 3 });
    });
    await flushAsync();
    expect(store.get(KEY_A).attachments.find((item) => item.id === newId)).toMatchObject({
      status: "ready",
      path: "/tmp/retried-old-first.bin",
    });
  });
});

describe("C07 附件上传：切换配对后的迟到 XHR", () => {
  it("旧代际迟到成功不复活旧批次、不启动后续文件、不清新配对附件", async () => {
    installFetch();
    installUploadXhr();
    const oldStore = createWorkspaceStore();
    const first = await mountComposer(oldStore, KEY_A, SESSION_A);

    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("old-first.bin"), uploadFile("old-second.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    const oldEntry = oldStore.get(KEY_A).attachments[0];
    expect(oldEntry).toMatchObject({ name: "old-first.bin", status: "uploading" });
    const oldId = oldEntry.id;
    const oldXhr = uploads[0];

    // 卸载后同配对重挂一次：批次被明确归一为「上传中断」（迟到的就是这份批次）。
    first.unmount();
    const remounted = await mountComposer(oldStore, KEY_A, SESSION_A);
    expect(oldStore.get(KEY_A).attachments.find((item) => item.id === oldId)).toMatchObject({
      status: "failed",
      error: i18n.t("mobile.composer.uploadInterrupted"),
    });
    remounted.unmount();

    // 切换配对：生产 App 会推进 pairing epoch 并换新的 workspace store；
    // 旧组件闭包只持有旧 store，旧 XHR 属于旧代际。
    act(() => {
      advancePairingEpoch();
    });
    const newStore = createWorkspaceStore();
    await mountComposer(newStore, KEY_A, SESSION_NEW_PAIR);

    fireEvent.change(screen.getByTestId("attach-file-input"), {
      target: { files: [uploadFile("new-pair.bin")] },
    });
    await waitFor(() => expect(uploads).toHaveLength(2));
    const newEntry = newStore.get(KEY_A).attachments.find((item) => item.name === "new-pair.bin");
    expect(newEntry).toMatchObject({ status: "uploading" });
    const newId = newEntry!.id;
    const openedBeforeLate = uploads.length;

    await act(async () => {
      oldXhr.respond(200, { path: "/tmp/old-first.bin", size: 3 });
    });
    await flushAsync();

    // 旧批次保持「上传中断」，不因迟到成功复活
    expect(oldStore.get(KEY_A).attachments.find((item) => item.id === oldId)).toMatchObject({
      status: "failed",
      error: i18n.t("mobile.composer.uploadInterrupted"),
    });
    // 旧代际的 for 循环不得启动同批第二个文件
    expect(uploads).toHaveLength(openedBeforeLate);
    expect(uploads.some((xhr) => xhr.fileName === "old-second.bin")).toBe(false);
    // 新配对的在途附件不被旧回执清掉
    expect(newStore.get(KEY_A).attachments.find((item) => item.id === newId)).toMatchObject({
      status: "uploading",
    });
    expect(screen.getByTestId(`attach-chip-${newId}`)).toBeTruthy();
  });
});
