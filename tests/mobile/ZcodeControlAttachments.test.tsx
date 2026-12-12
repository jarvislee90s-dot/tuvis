// 三轮 C：ZCode 面板附件接入行为锁 —— 与 MessageComposer 同一上传管线
// （api.uploadAttachment → /m/api/v1/session-attachment）、同一正文引用约定
// （attachments.attachmentMarkup），发送只走官方 /m/api/v1/zcode/actions。
//
// 契约：
// - 附件钮 `zcode-attach` + 隐藏 input `zcode-attachment-input`；条目
//   `zcode-attachment`（data-status = uploading/ready/failed）+ `zcode-attachment-remove`。
// - send 正文 = `text\n<image|file path>`；仅附件（空文本）也允许发送。
// - 附件闸：有 uploading/failed 条目时点发送 → 零动作 POST + `zcode-attach-notice`
//   可见（不静默丢附件）。
// - send accepted 只清「随本次发送」的条目；unknown/失败保留草稿与全部附件，
//   不自动重传/重发。
// - 切会话清附件并中断在途上传（XHR abort）。
// - 全程零旧 session-send / 零无头通道。

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { setRemotePreferencesScope, updateRemotePreferences } from "@/mobile/remote-preferences";
import { ZCODE_ACTIONS_PATH } from "@/lib/api/zcodeControl";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { pinZhNavigator } from "./pinZhNavigator";

const SID = "session_0000000000000000000000000000000a";
const SID2 = "session_0000000000000000000000000000000b";
const GEN = 3;

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const flag = (enabled: boolean) => ({ enabled, reasonCode: enabled ? null : "needs_evidence" });

function capabilities() {
  return {
    send: flag(true),
    singleSelect: flag(true),
    multiSelect: flag(true),
    freeText: flag(true),
    interrupt: flag(true),
    approvalReply: flag(true),
    model: flag(true),
    thoughtLevel: flag(true),
  };
}

function connection() {
  return {
    state: "paired",
    generation: GEN,
    reasonCode: null,
    deviceLabel: "Synthetic Mac",
  };
}

function sessionView() {
  return {
    sessionId: SID,
    generation: GEN,
    revision: 12,
    ready: true,
    pending: [],
    control: { activeWorks: [] },
    selection: null,
    capabilities: capabilities(),
  };
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

let fetchMock: ReturnType<typeof vi.fn>;

function installFetch(actions: (actionId: string) => Record<string, unknown>) {
  fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.startsWith("/m/api/v1/zcode/connection")) return json(connection());
    if (url.startsWith("/m/api/v1/zcode/session?")) return json(sessionView());
    if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
      const body = JSON.parse(String(init.body)) as {
        actionId: string;
        action: { sessionId: string; generation: number };
      };
      return json({
        sessionId: body.action.sessionId,
        generation: body.action.generation,
        reasonCode: null,
        ...actions(body.actionId),
      });
    }
    throw new Error(`unexpected fetch: ${url}`);
  });
  vi.stubGlobal("fetch", fetchMock);
}

function postedActions(): { actionId: string; action: { kind: string; text?: string } }[] {
  return fetchMock.mock.calls
    .filter(
      ([input, init]) =>
        String(input) === ZCODE_ACTIONS_PATH && (init as RequestInit | undefined)?.method === "POST"
    )
    .map(([, init]) => JSON.parse(String((init as RequestInit).body)))
    .map((body: { actionId: string; action: { kind: string; text?: string } }) => body);
}

const legacySendCalls = () =>
  fetchMock.mock.calls.filter((c: unknown[]) => String(c[0]).includes("/session-send")).length;

// ==== FakeXHR：uploadAttachment 的 XHR 假体（同 MessageComposer.test 模式）====
const attachOpens: string[] = [];
const attachBodies: unknown[] = [];
let attachResponder: ((xhr: FakeXHR) => void) | null = null;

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
  send(_body: unknown) {
    attachBodies.push(_body);
    if (attachResponder) {
      attachResponder(this);
      return;
    }
    this.respond(
      200,
      JSON.stringify({ path: "/tmp/travel/.tuvis-attachments/s-1/a.png", size: 1 })
    );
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

function installXhr() {
  attachOpens.length = 0;
  attachBodies.length = 0;
  attachResponder = null;
  vi.stubGlobal("XMLHttpRequest", FakeXHR as unknown as typeof XMLHttpRequest);
}

function makeFile(name = "shot.png"): File {
  return new File(["binary"], name, { type: "image/png" });
}

async function attachOneFile(responder?: (xhr: FakeXHR) => void) {
  attachResponder = responder ?? null;
  fireEvent.click(screen.getByTestId("zcode-attach"));
  fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
    target: { files: [makeFile()] },
  });
  await waitFor(() => expect(screen.getAllByTestId("zcode-attachment").length).toBeGreaterThan(0));
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  installXhr();
  // C04 / C-1：附件上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
  installConfirmedTarget({
    sessions: [
      [SID, "zcode"],
      [SID2, "zcode"],
    ],
  });
});

afterEach(async () => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  if (i18nLang() !== "zh") await changeLang("zh");
});

import i18n from "@/i18n";
const i18nLang = () => i18n.language;
const changeLang = (lang: string) => i18n.changeLanguage(lang);

const workspaceKey = "c07-zcode-workspace";

function SharedPanel({
  store,
  projectPath = "/tmp/travel",
  attachmentWriter,
}: {
  store: WorkspaceStore;
  projectPath?: string;
  attachmentWriter?: (value: Parameters<WorkspaceStore["setAttachments"]>[1]) => void;
}) {
  const subscribe = useCallback(
    (notify: () => void) => store.subscribe(workspaceKey, notify),
    [store]
  );
  const snapshot = useCallback(() => store.get(workspaceKey), [store]);
  const state = useSyncExternalStore(subscribe, snapshot);
  const workspaceSendBinding = useMemo(() => bindWorkspaceSend(store, workspaceKey), [store]);
  return (
    <ZcodeControlPanel
      sessionId={SID}
      projectPath={projectPath}
      attachments={state.attachments}
      attachmentStoreIdentity={store}
      workspaceSendBinding={workspaceSendBinding}
      onAttachmentsChange={
        attachmentWriter ?? ((value) => store.setAttachments(workspaceKey, value))
      }
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(workspaceKey, value)}
      onClearSubmittedDraft={(version) => store.clearDraftIfVersion(workspaceKey, version)}
    />
  );
}

describe("ZCode 共享上传 lease 回归", () => {
  it("直接替换后旧上传迟到 no_cwd 不禁用附件入口", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const store = createWorkspaceStore();
    render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    let xhr!: FakeXHR;
    await attachOneFile((request) => {
      xhr = request;
    });
    act(() => store.setAttachments(workspaceKey, []));
    await act(async () => xhr.respond(404, JSON.stringify({ error: "no_cwd" })));
    expect(screen.getByTestId("zcode-attach")).toBeEnabled();
  });
  it("并存面板挂载时保留同一 store 的活上传并允许完成", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const store = createWorkspaceStore();
    render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    let xhr!: FakeXHR;
    await attachOneFile((request) => {
      xhr = request;
    });
    const entry = structuredClone(store.get(workspaceKey).attachments[0]);
    expect(entry.status).toBe("uploading");
    render(<SharedPanel store={store} />);
    expect(store.get(workspaceKey).attachments).toEqual([entry]);
    await act(async () => {
      xhr.respond(200, JSON.stringify({ path: "/tmp/done.png", size: 1 }));
    });
    await waitFor(() =>
      expect(store.get(workspaceKey).attachments[0]).toMatchObject({
        status: "ready",
        path: "/tmp/done.png",
      })
    );
  });

  it("另一 store 中复制的无 lease 上传条目挂载时标记失败", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const live = createWorkspaceStore();
    const orphan = createWorkspaceStore();
    render(<SharedPanel store={live} />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile(() => {});
    const entry = structuredClone(live.get(workspaceKey).attachments[0]);
    act(() => orphan.setAttachments(workspaceKey, [entry]));
    render(<SharedPanel store={orphan} />);
    await waitFor(() =>
      expect(orphan.get(workspaceKey).attachments[0]).toMatchObject({
        status: "failed",
        error: i18n.t("mobile.composer.uploadInterrupted"),
      })
    );
    expect(live.get(workspaceKey).attachments[0].status).toBe("uploading");
  });

  it("同 ID 新上传开始后旧 finally 不删除新上传的取消句柄", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const store = createWorkspaceStore();
    render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    const requests: FakeXHR[] = [];
    attachResponder = (xhr) => requests.push(xhr);
    const now = vi.spyOn(Date, "now").mockReturnValue(12345);
    const random = vi.spyOn(Math, "random").mockReturnValue(0.12345);
    fireEvent.click(screen.getByTestId("zcode-attach"));
    fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
      target: { files: [makeFile("old.png")] },
    });
    const old = store.get(workspaceKey).attachments[0];
    bindWorkspaceSend(store, workspaceKey).releaseAttachmentUpload(old.id, old.zcodeUploadAttempt!);
    act(() => store.setAttachments(workspaceKey, []));
    fireEvent.click(screen.getByTestId("zcode-attach"));
    fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
      target: { files: [makeFile("new.png")] },
    });
    now.mockRestore();
    random.mockRestore();
    await waitFor(() => expect(requests).toHaveLength(2));
    expect(store.get(workspaceKey).attachments[0].id).toBe(old.id);
    let aborted = false;
    const abort = requests[1].abort.bind(requests[1]);
    requests[1].abort = () => {
      aborted = true;
      abort();
    };
    await act(async () => {
      requests[0].respond(200, JSON.stringify({ path: "/tmp/old.png", size: 1 }));
    });
    fireEvent.click(screen.getByTestId("zcode-attachment-remove"));
    expect(aborted).toBe(true);
  });

  it.each(["progress", "success", "error"] as const)(
    "同 ID 替换后旧 %s 回调不修改新条目",
    async (event) => {
      installFetch((actionId) => ({ actionId, state: "accepted" }));
      const store = createWorkspaceStore();
      render(<SharedPanel store={store} />);
      await screen.findByTestId("zcode-draft");
      let xhr!: FakeXHR;
      await attachOneFile((request) => {
        xhr = request;
      });
      const old = store.get(workspaceKey).attachments[0];
      const replacement = {
        ...old,
        zcodeUploadAttempt: "replacement-attempt",
        name: "replacement.png",
        loaded: 7,
        total: 10,
      };
      act(() => store.setAttachments(workspaceKey, [replacement]));
      await act(async () => {
        if (event === "progress")
          xhr.upload.onprogress?.(
            new ProgressEvent("progress", { lengthComputable: true, loaded: 2, total: 3 })
          );
        if (event === "success")
          xhr.respond(200, JSON.stringify({ path: "/tmp/old.png", size: 1 }));
        if (event === "error") xhr.onerror?.();
      });
      expect(store.get(workspaceKey).attachments).toEqual([replacement]);
    }
  );
});

describe("C07：ZCode 共享附件跨卸载", () => {
  it("同一目标更换 backing store 时中止上传且只结算原 store", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const originalStore = createWorkspaceStore();
    const nextStore = createWorkspaceStore();
    const view = render(<SharedPanel store={originalStore} />);
    await screen.findByTestId("zcode-draft");
    let xhr!: FakeXHR;
    let aborts = 0;
    await attachOneFile((request) => {
      xhr = request;
      const abort = request.abort.bind(request);
      request.abort = () => {
        aborts++;
        abort();
      };
    });
    const original = originalStore.get(workspaceKey).attachments;
    expect(original[0].status).toBe("uploading");
    nextStore.setAttachments(
      workspaceKey,
      original.map((attachment) => ({ ...attachment }))
    );
    const nextBefore = structuredClone(nextStore.get(workspaceKey).attachments);

    view.rerender(<SharedPanel store={nextStore} />);
    expect(aborts).toBe(1);
    await waitFor(() =>
      expect(originalStore.get(workspaceKey).attachments[0].status).toBe("failed")
    );
    await act(async () => {
      xhr.respond(200, JSON.stringify({ path: "/tmp/late.png", size: 1 }));
    });
    expect(originalStore.get(workspaceKey).attachments[0].status).toBe("failed");
    expect(nextStore.get(workspaceKey).attachments).toEqual(nextBefore);
  });

  it("同一 store 更换 setter 时不中止上传并正常完成", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const store = createWorkspaceStore();
    const firstWriter = vi.fn((value: Parameters<WorkspaceStore["setAttachments"]>[1]) =>
      store.setAttachments(workspaceKey, value)
    );
    const nextWriter = vi.fn((value: Parameters<WorkspaceStore["setAttachments"]>[1]) =>
      store.setAttachments(workspaceKey, value)
    );
    const view = render(<SharedPanel store={store} attachmentWriter={firstWriter} />);
    await screen.findByTestId("zcode-draft");
    let xhr!: FakeXHR;
    let aborts = 0;
    await attachOneFile((request) => {
      xhr = request;
      const abort = request.abort.bind(request);
      request.abort = () => {
        aborts++;
        abort();
      };
    });
    expect(store.get(workspaceKey).attachments[0].status).toBe("uploading");
    view.rerender(<SharedPanel store={store} attachmentWriter={nextWriter} />);
    expect(aborts).toBe(0);
    await act(async () => {
      xhr.respond(200, JSON.stringify({ path: "/tmp/travel/completed.png", size: 1 }));
    });
    await waitFor(() =>
      expect(store.get(workspaceKey).attachments[0]).toMatchObject({
        status: "ready",
        path: "/tmp/travel/completed.png",
      })
    );
    expect(aborts).toBe(0);
  });

  it("在途 XHR 卸载时中断，重挂后晚回执不复活上传", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted" }));
    const store = createWorkspaceStore();
    const view = render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    let xhr!: FakeXHR;
    let aborts = 0;
    await attachOneFile((request) => {
      xhr = request;
      const abort = request.abort.bind(request);
      request.abort = () => {
        aborts++;
        abort();
      };
    });
    expect(store.get(workspaceKey).attachments[0].status).toBe("uploading");
    view.unmount();
    expect(aborts).toBe(1);
    render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    await act(async () => {
      xhr.respond(200, JSON.stringify({ path: "/tmp/late.png", size: 1 }));
    });
    expect(store.get(workspaceKey).attachments.some((a) => a.status === "ready")).toBe(false);
    expect(attachOpens).toHaveLength(1);
  });

  it.each(["send", "enqueue"] as const)("%s 卸载后成功仅清原附件批次", async (mode) => {
    const store = createWorkspaceStore();
    let release!: (response: Response) => void;
    const gate = new Promise<Response>((resolve) => {
      release = resolve;
    });
    let actionId = "";
    const requests: string[] = [];
    fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith("/m/api/v1/zcode/connection")) return json(connection());
      if (url.startsWith("/m/api/v1/zcode/session?"))
        return json({
          ...sessionView(),
          control: {
            activeWorks:
              mode === "enqueue" ? [{ kind: "primaryTurn", foregroundExecutionId: "E1" }] : [],
          },
        });
      if (url.startsWith("/m/api/v1/zcode/local-queue?"))
        return json({
          sessionId: SID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      if (
        (url === ZCODE_ACTIONS_PATH || url === "/m/api/v1/zcode/local-queue/enqueue") &&
        init?.method === "POST"
      ) {
        requests.push(url);
        actionId = (JSON.parse(String(init.body)) as { actionId?: string }).actionId ?? "";
        return gate;
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    const view = render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() => expect(store.get(workspaceKey).attachments[0].status).toBe("ready"));
    const original = store.get(workspaceKey).attachments[0];
    const button = screen.getByTestId("zcode-send");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await waitFor(() => expect(requests).toHaveLength(1));
    expect(requests[0]).toBe(
      mode === "send" ? ZCODE_ACTIONS_PATH : "/m/api/v1/zcode/local-queue/enqueue"
    );
    view.unmount();
    const added = { ...original, id: "new-id", path: "/tmp/new.png" };
    store.setAttachments(workspaceKey, (prev) => [...prev, added]);
    await act(async () => {
      release(
        mode === "send"
          ? json({ actionId, sessionId: SID, generation: GEN, state: "accepted", reasonCode: null })
          : json({ itemId: "item", itemVersion: 1, queueVersion: 2, position: 1 })
      );
      await gate;
    });
    await waitFor(() =>
      expect(store.get(workspaceKey).attachments.map((a) => a.id)).toEqual(["new-id"])
    );
    expect(store.get(workspaceKey).attachments[0].path).toBe("/tmp/new.png");
    expect(requests).toHaveLength(1);
  });
});

describe("ZCode 面板：附件接入（三轮 C）", () => {
  it("二轮 P2-2：延迟 ACK 期间续写草稿 → accepted 只清附件、草稿保留，再发不带旧附件", async () => {
    // actions POST 挂起：回执延迟到续写之后才放行（accepted）。
    let releaseActions: ((actionId: string) => void) | null = null;
    const waiters: string[] = [];
    const deferredBodies: (string | undefined)[] = [];
    installXhr();
    fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith("/m/api/v1/zcode/connection")) return json(connection());
      if (url.startsWith("/m/api/v1/zcode/session?")) return json(sessionView());
      if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { actionId: string };
        deferredBodies.push(init?.body as string | undefined);
        waiters.push(body.actionId);
        return new Promise((resolve) => {
          releaseActions = (id: string) => {
            const idx = waiters.indexOf(id);
            resolve(
              json({
                actionId: id,
                sessionId: SID,
                generation: GEN,
                state: idx === 0 ? "accepted" : "accepted",
                reasonCode: null,
              })
            );
          };
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = (await screen.findByTestId("zcode-draft")) as HTMLTextAreaElement;
    await attachOneFile();

    // 发送「A + 附件」→ 不放行回执。
    fireEvent.change(draft, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(waiters).toHaveLength(1));

    // 等待期间续写 B（草稿已变化）。
    fireEvent.change(draft, { target: { value: "B" } });

    // 放行 accepted：附件（本次提交批次）必须清，草稿 B 保留。
    await act(async () => {
      releaseActions?.(waiters[0]);
    });
    await waitFor(() => expect(screen.queryByTestId("zcode-attachment")).toBeNull());
    expect((screen.getByTestId("zcode-draft") as HTMLTextAreaElement).value).toBe("B");

    // 再发 B：正文恰为 B，不再携带旧附件引用。
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(waiters).toHaveLength(2));
    await act(async () => {
      releaseActions?.(waiters[1]);
    });
    const texts = deferredBodies.map((b) =>
      String((JSON.parse(String(b)) as { action: { text?: string } }).action.text ?? "")
    );
    expect(texts[1]).toBe("B");
    expect(texts[1]).not.toContain("<image path=");
  });

  it("r07_zcode_attachment_batches：只清本批附件，上传中与同名重加的新 ID 均保留", async () => {
    const waiters: string[] = [];
    let releaseActions: ((actionId: string) => void) | null = null;
    installXhr();
    fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith("/m/api/v1/zcode/connection")) return json(connection());
      if (url.startsWith("/m/api/v1/zcode/session?")) return json(sessionView());
      if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { actionId: string };
        waiters.push(body.actionId);
        return new Promise((resolve) => {
          releaseActions = (id: string) =>
            resolve(
              json({
                actionId: id,
                sessionId: SID,
                generation: GEN,
                state: "accepted",
                reasonCode: null,
              })
            );
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = (await screen.findByTestId("zcode-draft")) as HTMLTextAreaElement;
    await attachOneFile();
    fireEvent.change(draft, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(waiters).toHaveLength(1));

    let pendingUpload: FakeXHR | null = null;
    await attachOneFile((xhr) => {
      pendingUpload = xhr;
    });
    expect(
      screen.getAllByTestId("zcode-attachment").some((node) => node.dataset.status === "uploading")
    ).toBe(true);
    await act(async () => releaseActions?.(waiters[0]));
    await waitFor(() => expect(screen.getAllByTestId("zcode-attachment")).toHaveLength(1));
    expect(screen.getByTestId("zcode-attachment").dataset.status).toBe("uploading");

    await act(async () => {
      pendingUpload?.respond(200, JSON.stringify({ path: "/tmp/b.png", size: 1 }));
    });
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment").dataset.status).toBe("ready")
    );
    fireEvent.change(draft, { target: { value: "B" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(waiters).toHaveLength(2));

    fireEvent.click(screen.getByTestId("zcode-attachment-remove"));
    await attachOneFile();
    await act(async () => releaseActions?.(waiters[1]));
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment").dataset.status).toBe("ready")
    );
    expect(screen.getAllByTestId("zcode-attachment")).toHaveLength(1);
    expect(waiters).toHaveLength(2);
  });

  it("二轮 P2-1：离开页面（组件卸载）取消在途上传", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
    const aborted: boolean[] = [];
    const { unmount } = render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile((xhr) => {
      const original = xhr.abort.bind(xhr);
      xhr.abort = () => {
        aborted.push(true);
        original();
      };
      // 挂起：不放行
    });
    expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("uploading");

    // 实际挂载点以会话 id 为 key（SessionDetail）：切会话 = 卸载整个组件，
    // 卸载必须与「换 sessionId prop」同语义——取消在途上传。
    unmount();
    expect(aborted).toHaveLength(1);
  });
});

describe("ZCode 面板：附件接入（三轮 C）", () => {
  it("ready 附件随 send 进正文并按 accepted 清条目；零旧通道", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = (await screen.findByTestId("zcode-draft")) as HTMLTextAreaElement;
    await attachOneFile();

    fireEvent.change(draft, { target: { value: "看这个" } });
    fireEvent.click(screen.getByTestId("zcode-send"));

    await waitFor(() => expect(postedActions()).toHaveLength(1));
    const action = postedActions()[0].action;
    expect(action.kind).toBe("send");
    expect(action.text).toContain("看这个");
    expect(action.text).toContain('<image path="/tmp/travel/.tuvis-attachments/s-1/a.png">');
    // 附件与草稿的清理可能分开渲染，分别等待 accepted 后的结果。
    await waitFor(() => expect(screen.queryByTestId("zcode-attachment")).toBeNull());
    await waitFor(() => expect(screen.getByTestId("zcode-draft").value).toBe(""));
    expect(legacySendCalls()).toBe(0);
    expect(attachOpens[0]).toContain(
      `/m/api/v1/session-attachment?session_id=${SID}&name=shot.png`
    );
  });

  it("上传中点发送 → 零动作 POST + 可见提示；完成后可发送", async () => {
    let release: ((xhr: FakeXHR) => void) | null = null;
    const gate = new Promise<void>((resolve) => {
      release = () => resolve();
    });
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = (await screen.findByTestId("zcode-draft")) as HTMLTextAreaElement;
    await attachOneFile((xhr) => {
      // 挂起上传：测试手动放行
      void gate.then(() => xhr.respond(200, JSON.stringify({ path: "/p/a.png", size: 1 })));
    });

    fireEvent.change(draft, { target: { value: "带附件" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    expect(postedActions()).toHaveLength(0);
    expect(screen.getByTestId("zcode-attach-notice")).toBeVisible();

    // 放行上传 → ready → 再点发送 → 恰一次动作。
    await act(async () => {
      release?.();
    });
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("ready")
    );
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(screen.queryByTestId("zcode-attach-notice")).toBeNull();
  });

  it("失败附件阻止发送并显示原因；移除后恢复；仅附件可发", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile((xhr) => xhr.respond(413, JSON.stringify({ error: "too_large" })));
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("failed")
    );

    // 仅附件（空文本）也会被 failed 条目挡住：零 POST + 提示。
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    expect(postedActions()).toHaveLength(0);
    expect(screen.getByTestId("zcode-attach-notice")).toBeVisible();

    // 移除失败条目 → 仅附件（空文本）发送：正文恰为 markup。
    fireEvent.click(screen.getByTestId("zcode-attachment-remove"));
    await waitFor(() => expect(screen.queryByTestId("zcode-attachment")).toBeNull());
    await attachOneFile();
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("ready")
    );
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action.text).toBe(
      '<image path="/tmp/travel/.tuvis-attachments/s-1/a.png">'
    );
  });

  it("unknown 回执保留草稿与附件（不自动重传/重发）", async () => {
    installFetch((actionId) => ({ actionId, state: "unknown", reasonCode: "unknown" }));
    render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = (await screen.findByTestId("zcode-draft")) as HTMLTextAreaElement;
    await attachOneFile();
    fireEvent.change(draft, { target: { value: "未知也保留" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));

    // 草稿与附件条目都在；不重发（actions 仍只一次）。
    expect((screen.getByTestId("zcode-draft") as HTMLTextAreaElement).value).toBe("未知也保留");
    expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("ready");
    await act(async () => {});
    expect(postedActions()).toHaveLength(1);
  });

  it("切会话清附件并中断在途上传（XHR abort）", async () => {
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
    const aborted: boolean[] = [];
    const hangAndTrack = (xhr: FakeXHR) => {
      const original = xhr.abort.bind(xhr);
      xhr.abort = () => {
        aborted.push(true);
        original();
      };
      // 挂起：不放行
    };
    const { rerender } = render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile(hangAndTrack);
    expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("uploading");

    rerender(<ZcodeControlPanel sessionId={SID2} projectPath="/tmp/travel" />);
    await waitFor(() => expect(screen.queryByTestId("zcode-attachment")).toBeNull());
    expect(aborted).toHaveLength(1);
    expect(attachOpens[0]).toContain(`session_id=${SID}&`);
  });
});

// C11：附件「?」与说明已迁移到首页齿轮的远程设置（常显），ZCode 面板不再挂
// 第二份；浏览器附件偏好关闭时，+ / 选择 / 粘贴都不新增附件，已有批次不动。
describe("ZCode 面板：附件入口目录与粘贴回归", () => {
  beforeEach(() => {
    setRemotePreferencesScope("pending");
    updateRemotePreferences({ attachmentEntry: true });
    installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
  });

  afterEach(() => {
    cleanup();
    setRemotePreferencesScope(null);
  });

  it.each([undefined, null, "", "   "])("项目目录为 %s 时不开放附件入口", async (projectPath) => {
    render(<ZcodeControlPanel sessionId={SID} projectPath={projectPath} />);
    const draft = await screen.findByTestId("zcode-draft");
    expect(screen.queryByTestId("zcode-attachment-input")).toBeNull();
    fireEvent.paste(draft, { clipboardData: { files: [makeFile()] } });
    expect(attachOpens).toHaveLength(0);
  });

  it("服务端 no_cwd 闩锁当前目录并在切换目录后恢复入口", async () => {
    const view = render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
    const draft = await screen.findByTestId("zcode-draft");
    await attachOneFile((xhr) => xhr.respond(404, JSON.stringify({ error: "no_cwd" })));
    await waitFor(() => expect(screen.queryByTestId("zcode-attachment-input")).toBeNull());
    expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "failed");
    fireEvent.paste(draft, { clipboardData: { files: [makeFile()] } });
    expect(attachOpens).toHaveLength(1);
    view.rerender(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/other" />);
    expect(screen.getByTestId("zcode-attachment-input")).toBeInTheDocument();
  });

  it.each(["非共享", "共享"] as const)(
    "%s附件在目录切换后转为 failed，迟到成功不能复活",
    async (mode) => {
      const store = createWorkspaceStore();
      const panel = (projectPath: string) =>
        mode === "共享" ? (
          <SharedPanel store={store} projectPath={projectPath} />
        ) : (
          <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
        );
      let oldXhr!: FakeXHR;
      let aborts = 0;
      const view = render(panel("/tmp/travel"));
      await screen.findByTestId("zcode-draft");
      await attachOneFile((xhr) => {
        oldXhr = xhr;
        const abort = xhr.abort.bind(xhr);
        xhr.abort = () => {
          aborts++;
          abort();
        };
      });
      expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "uploading");
      view.rerender(panel("/tmp/other"));
      await waitFor(() => expect(aborts).toBe(1));
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
      if (mode === "共享") {
        await waitFor(() => expect(store.get(workspaceKey).attachments[0]?.status).toBe("failed"));
      }
      await act(async () => {
        oldXhr.respond(200, JSON.stringify({ path: "/tmp/travel/old.png", size: 1 }));
        await Promise.resolve();
      });
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
      view.rerender(panel("/tmp/travel"));
      await waitFor(() =>
        expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "failed")
      );
    }
  );

  it.each(["非共享", "共享"] as const)(
    "%s附件选择器打开后切换目录，旧选择不能启动上传",
    async (mode) => {
      const store = createWorkspaceStore();
      const panel = (projectPath: string) =>
        mode === "共享" ? (
          <SharedPanel store={store} projectPath={projectPath} />
        ) : (
          <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
        );
      const view = render(panel("/tmp/travel"));
      await screen.findByTestId("zcode-draft");
      const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(() => {});
      fireEvent.click(screen.getByRole("button", { name: "添加附件" }));
      const input = screen.getByTestId("zcode-attachment-input") as HTMLInputElement;
      expect(click).toHaveBeenCalledTimes(1);
      view.rerender(panel("/tmp/other"));
      await act(async () => {
        fireEvent.change(input, { target: { files: [makeFile()] } });
        await Promise.resolve();
      });
      expect(attachOpens).toHaveLength(0);
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
    }
  );

  it.each(["非共享", "共享"] as const)(
    "%s附件选择器打开后目录 A→B→A，旧选择不能启动上传",
    async (mode) => {
      const store = createWorkspaceStore();
      const panel = (projectPath: string) =>
        mode === "共享" ? (
          <SharedPanel store={store} projectPath={projectPath} />
        ) : (
          <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
        );
      const view = render(panel("/tmp/travel"));
      await screen.findByTestId("zcode-draft");
      const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(() => {});
      fireEvent.click(screen.getByRole("button", { name: "添加附件" }));
      const input = screen.getByTestId("zcode-attachment-input") as HTMLInputElement;
      expect(click).toHaveBeenCalledTimes(1);
      view.rerender(panel("/tmp/other"));
      view.rerender(panel("/tmp/travel"));
      await act(async () => {
        fireEvent.change(input, { target: { files: [makeFile()] } });
      });
      expect(attachOpens).toHaveLength(0);
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
    }
  );

  it.each(["非共享", "共享"] as const)(
    "%s重新打开选择器后旧选择迟到不得上传，新选择仍可上传",
    async (mode) => {
      const store = createWorkspaceStore();
      const panel = (projectPath: string) =>
        mode === "共享" ? (
          <SharedPanel store={store} projectPath={projectPath} />
        ) : (
          <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
        );
      const view = render(panel("/tmp/travel"));
      await screen.findByTestId("zcode-draft");
      fireEvent.click(screen.getByTestId("zcode-attach"));
      const oldInput = screen.getByTestId("zcode-attachment-input");
      view.rerender(panel("/tmp/other"));
      view.rerender(panel("/tmp/travel"));
      fireEvent.click(screen.getByTestId("zcode-attach"));
      const newInput = screen.getByTestId("zcode-attachment-input");
      await act(async () => {
        fireEvent.change(oldInput, { target: { files: [makeFile("old.png")] } });
      });
      expect(attachOpens).toHaveLength(0);
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
      await act(async () => {
        fireEvent.change(newInput, { target: { files: [makeFile("new.png")] } });
      });
      await waitFor(() =>
        expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready")
      );
      expect(attachOpens).toHaveLength(1);
      expect(attachOpens[0]).toContain("name=new.png");
    }
  );

  it.each(["非共享", "共享"] as const)("%s就绪附件切换项目后不得发送到新目标", async (mode) => {
    const store = createWorkspaceStore();
    const panel = (projectPath: string) =>
      mode === "共享" ? (
        <SharedPanel store={store} projectPath={projectPath} />
      ) : (
        <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
      );
    const view = render(panel("/tmp/travel"));
    const draft = await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready")
    );
    view.rerender(panel("/tmp/other"));
    fireEvent.change(draft, { target: { value: "新项目消息" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action).toMatchObject({ kind: "send", text: "新项目消息" });
    await waitFor(() => expect(screen.getByTestId("zcode-draft")).toHaveValue(""));
    view.rerender(panel("/tmp/travel"));
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(2));
    expect(postedActions()[1].action.text).toContain("/tmp/travel/.tuvis-attachments/s-1/a.png");
    expect(attachOpens).toHaveLength(1);
  });

  it.each(["非共享", "共享"] as const)("%s就绪附件离开目录 A 后回到 A 可再次发送", async (mode) => {
    const store = createWorkspaceStore();
    const panel = (projectPath: string) =>
      mode === "共享" ? (
        <SharedPanel store={store} projectPath={projectPath} />
      ) : (
        <ZcodeControlPanel sessionId={SID} projectPath={projectPath} />
      );
    const view = render(panel("/tmp/travel"));
    await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready")
    );
    view.rerender(panel("/tmp/other"));
    view.rerender(panel("/tmp/travel"));
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action.text).toContain("/tmp/travel/.tuvis-attachments/s-1/a.png");
    expect(attachOpens).toHaveLength(1);
  });

  it.each(["非共享", "共享"] as const)("%s就绪附件在配对代际变更后不得发送", async (mode) => {
    const store = createWorkspaceStore();
    render(
      mode === "共享" ? (
        <SharedPanel store={store} />
      ) : (
        <ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />
      )
    );
    const draft = await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() =>
      expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready")
    );
    act(() => {
      advancePairingEpoch();
    });
    expect(screen.queryByTestId("zcode-attachment")).toBeNull();
    fireEvent.change(draft, { target: { value: "新配对消息" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action).toMatchObject({ kind: "send", text: "新配对消息" });
  });

  it("共享工作区重挂到 B 后旧附件不得发送，重挂回 A 后可发送", async () => {
    const store = createWorkspaceStore();
    const first = render(<SharedPanel store={store} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() => expect(store.get(workspaceKey).attachments[0]?.status).toBe("ready"));
    first.unmount();

    const second = render(<SharedPanel store={store} projectPath="/tmp/other" />);
    const draft = await screen.findByTestId("zcode-draft");
    fireEvent.change(draft, { target: { value: "新目录消息" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action).toMatchObject({ kind: "send", text: "新目录消息" });
    await waitFor(() => expect(screen.getByTestId("zcode-draft")).toHaveValue(""));
    second.unmount();

    render(<SharedPanel store={store} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(2));
    expect(postedActions()[1].action.text).toContain("/tmp/travel/.tuvis-attachments/s-1/a.png");
    expect(attachOpens).toHaveLength(1);
  });

  it("共享工作区经 B 重挂回 A 后保留原附件并可发送", async () => {
    const store = createWorkspaceStore();
    const first = render(<SharedPanel store={store} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() => expect(store.get(workspaceKey).attachments[0]?.status).toBe("ready"));
    first.unmount();
    const second = render(<SharedPanel store={store} projectPath="/tmp/other" />);
    await screen.findByTestId("zcode-draft");
    second.unmount();
    render(<SharedPanel store={store} projectPath="/tmp/travel" />);
    await screen.findByTestId("zcode-draft");
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action.text).toContain("/tmp/travel/.tuvis-attachments/s-1/a.png");
    expect(attachOpens).toHaveLength(1);
  });

  it("共享工作区配对变更后重挂不得发送旧配对附件", async () => {
    const store = createWorkspaceStore();
    const first = render(<SharedPanel store={store} />);
    await screen.findByTestId("zcode-draft");
    await attachOneFile();
    await waitFor(() => expect(store.get(workspaceKey).attachments[0]?.status).toBe("ready"));
    first.unmount();
    act(() => {
      advancePairingEpoch();
    });
    render(<SharedPanel store={store} />);
    const draft = await screen.findByTestId("zcode-draft");
    expect(screen.queryByTestId("zcode-attachment")).toBeNull();
    fireEvent.change(draft, { target: { value: "新配对消息" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action).toMatchObject({ kind: "send", text: "新配对消息" });
  });

  it("无归属的旧附件不显示且不会随真实消息出站", async () => {
    const store = createWorkspaceStore();
    store.setAttachments(workspaceKey, [
      {
        id: "legacy",
        name: "old.png",
        isImage: true,
        status: "ready",
        path: "/tmp/legacy.png",
      },
    ]);
    render(<SharedPanel store={store} />);
    const draft = await screen.findByTestId("zcode-draft");
    expect(screen.queryByTestId("zcode-attachment")).toBeNull();
    fireEvent.change(draft, { target: { value: "正常消息" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await waitFor(() => expect(postedActions()).toHaveLength(1));
    expect(postedActions()[0].action).toMatchObject({ kind: "send", text: "正常消息" });
    expect(store.get(workspaceKey).attachments[0]?.path).toBe("/tmp/legacy.png");
  });

  it.each(["非共享", "共享"] as const)(
    "%s附件上传时配对代际变化应中止上传并结束 uploading",
    async (mode) => {
      const store = createWorkspaceStore();
      const panel =
        mode === "共享" ? (
          <SharedPanel store={store} />
        ) : (
          <ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />
        );
      let oldXhr!: FakeXHR;
      let aborts = 0;
      render(panel);
      await screen.findByTestId("zcode-draft");
      await attachOneFile((xhr) => {
        oldXhr = xhr;
        const abort = xhr.abort.bind(xhr);
        xhr.abort = () => {
          aborts++;
          abort();
        };
      });
      expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "uploading");
      act(() => {
        advancePairingEpoch();
      });
      await waitFor(() => expect(aborts).toBe(1));
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
      if (mode === "共享") {
        await waitFor(() => expect(store.get(workspaceKey).attachments[0]?.status).toBe("failed"));
      }
      await act(async () => {
        oldXhr.respond(200, JSON.stringify({ path: "/tmp/travel/old.png", size: 1 }));
      });
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();
      if (mode === "共享") {
        expect(store.get(workspaceKey).attachments[0]?.status).toBe("failed");
      }
    }
  );

  it("没有项目目录时文件选择不启动上传", async () => {
    const props = { sessionId: SID, projectPath: null };
    render(<ZcodeControlPanel {...props} />);
    await screen.findByTestId("zcode-draft");
    const input = screen.queryByTestId("zcode-attachment-input");
    await act(async () => {
      if (input) fireEvent.change(input, { target: { files: [makeFile()] } });
      await Promise.resolve();
    });
    expect(attachOpens).toHaveLength(0);
    expect(screen.queryByTestId("zcode-attachment")).toBeNull();
  });

  it("没有项目目录时粘贴图片不启动上传", async () => {
    const props = { sessionId: SID, projectPath: null };
    render(<ZcodeControlPanel {...props} />);
    const draft = await screen.findByTestId("zcode-draft");
    await act(async () => {
      fireEvent.paste(draft, { clipboardData: { files: [makeFile()] } });
      await Promise.resolve();
    });
    expect(attachOpens).toHaveLength(0);
    expect(screen.queryByTestId("zcode-attachment")).toBeNull();
  });

  it("附件偏好关闭时混合图片和文本的粘贴保留默认行为", async () => {
    updateRemotePreferences({ attachmentEntry: false });
    const props = { sessionId: SID, projectPath: "/tmp/project" };
    render(<ZcodeControlPanel {...props} />);
    const draft = await screen.findByTestId("zcode-draft");
    const event = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clipboardData", {
      value: { files: [makeFile()], getData: () => "粘贴文本", types: ["text/plain", "Files"] },
    });
    fireEvent(draft, event);
    expect(event.defaultPrevented).toBe(false);
    expect(attachOpens).toHaveLength(0);
  });

  it.each([
    ["zh", "添加附件"],
    ["en", "Add attachment"],
  ])("有项目目录时 %s 附件按钮按本地化名称可访问且只打开一次文件选择", async (lang, name) => {
    await changeLang(lang);
    const props = { sessionId: SID, projectPath: "/tmp/project" };
    render(<ZcodeControlPanel {...props} />);
    await screen.findByTestId("zcode-draft");
    const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(() => {});
    fireEvent.click(screen.getByRole("button", { name, exact: true }));
    expect(click).toHaveBeenCalledTimes(1);
  });
});

describe("ZCode 面板：C11 附件入口偏好", () => {
  it("问号/说明已移除；偏好关闭不渲染 +，粘贴不新增；重开恢复入口", async () => {
    setRemotePreferencesScope("https://c11-zcode-attach.example");
    try {
      updateRemotePreferences({ attachmentEntry: false });
      installFetch((actionId) => ({ actionId, state: "accepted", reasonCode: null }));
      render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/travel" />);
      const draft = await screen.findByTestId("zcode-draft");

      // 原「?」入口与说明段落整体移除（说明只在远程设置常显）
      expect(screen.queryByTestId("zcode-attach-help")).toBeNull();
      expect(screen.queryByTestId("zcode-attach-hint")).toBeNull();
      // 偏好关闭：+ 与隐藏 file input 都不渲染
      expect(screen.queryByTestId("zcode-attach")).toBeNull();
      expect(screen.queryByTestId("zcode-attachment-input")).toBeNull();

      // 粘贴图片入口同样被拦（零 XHR、零 chip）
      fireEvent.paste(draft, {
        clipboardData: {
          files: [new File(["x"], "clip.png", { type: "image/png" })],
          getData: () => "",
        },
      });
      await act(async () => Promise.resolve());
      expect(attachOpens).toHaveLength(0);
      expect(screen.queryByTestId("zcode-attachment")).toBeNull();

      // 重开开关：入口恢复
      act(() => void updateRemotePreferences({ attachmentEntry: true }));
      expect(screen.getByTestId("zcode-attach")).toBeTruthy();
      expect(screen.getByTestId("zcode-attachment-input")).toBeTruthy();
    } finally {
      cleanup();
      setRemotePreferencesScope(null);
    }
  });
});
