// C07 RED：unknown 只能按原身份走新 guarded GET；缺席不是原动作未执行的证据。
// expectedHostId 是待实现的面板接线；两种 GET 响应都是本测试提出的接口夹具。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore, type ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import {
  advancePairingEpoch,
  currentPairingEpoch,
  resetPairingEpochForTests,
} from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";

const SID = "session_0000000000000000000000000000000a";
const HOST = "host-c07-original";
const GEN = 3;
const KEY = "https://example.test|host-c07-original|zcode:session";
const ACTION = "/m/api/v1/zcode/actions/verify/guarded";
const QUEUE = "/m/api/v1/zcode/local-queue/operations/guarded";
type Mode = "send" | "enqueue";
const flag = { enabled: true, reasonCode: null };
const capabilities = Object.fromEntries(
  [
    "send",
    "singleSelect",
    "multiSelect",
    "freeText",
    "interrupt",
    "approvalReply",
    "model",
    "thoughtLevel",
    "queueEdit",
    "queueNow",
    "queueResume",
    "mode",
  ].map((key) => [key, flag])
);
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

function Panel({ store }: { store: WorkspaceStore }) {
  const subscribe = useCallback((notify: () => void) => store.subscribe(KEY, notify), [store]);
  const snapshot = useCallback(() => store.get(KEY), [store]);
  const state = useSyncExternalStore(subscribe, snapshot);
  const binding = useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  const props: ComponentProps<typeof ZcodeControlPanel> & { expectedHostId: string } = {
    sessionId: SID,
    projectPath: "/tmp",
    expectedHostId: HOST,
    draftText: state.draft,
    draftVersion: state.draftVersion,
    onDraftTextChange: (value) => store.setDraft(KEY, value),
    onClearSubmittedDraft: (version) => store.clearDraftIfVersion(KEY, version),
    attachments: state.attachments,
    attachmentStoreIdentity: store,
    onAttachmentsChange: (value) => store.setAttachments(KEY, value),
    pendingSend: state.pendingSend,
    workspaceSendBinding: binding,
  };
  return <ZcodeControlPanel {...props} />;
}

function attachment(id: string) {
  return {
    id,
    name: `${id}.txt`,
    isImage: false,
    status: "ready" as const,
    path: `/tmp/${id}.txt`,
    zcodeOwner: { pairingEpoch: currentPairingEpoch(), sessionId: SID, projectPath: "/tmp" },
  };
}

function deferred() {
  let resolve!: (response: Response) => void;
  const promise = new Promise<Response>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

function accepted(mode: Mode, id: string) {
  if (mode === "send")
    return {
      actionId: id,
      sessionId: SID,
      generation: GEN,
      kind: "send",
      state: "accepted",
      reasonCode: null,
    };
  // 提案：入队登记账本返回 requestId + completed + 原入队回执；尚无生产 DTO。
  return {
    requestId: id,
    sessionId: SID,
    kind: "enqueue",
    state: "completed",
    receipt: { itemId: "item-1", itemVersion: 1, queueVersion: 2, position: 1 },
  };
}

async function setup(mode: Mode, response: (id: string) => Response | Promise<Response>) {
  const requests: Array<{ url: URL; method: string; body: string | null }> = [];
  let submittedId = "";
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      const method = init?.method ?? "GET";
      requests.push({ url, method, body: typeof init?.body === "string" ? init.body : null });
      if (url.pathname === "/m/api/v1/zcode/connection")
        return json({ state: "paired", generation: GEN, reasonCode: null, deviceLabel: "fixture" });
      if (url.pathname === "/m/api/v1/zcode/session")
        return json({
          sessionId: SID,
          generation: GEN,
          revision: 1,
          ready: true,
          pending: [],
          control: {
            activeWorks:
              mode === "enqueue" ? [{ kind: "primaryTurn", foregroundExecutionId: "exec" }] : [],
          },
          selection: null,
          capabilities,
        });
      if (url.pathname === "/m/api/v1/zcode/local-queue")
        return json({
          sessionId: SID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      if (url.pathname.includes("official-control"))
        return json({ configState: "missing", url: null });
      if (
        method === "POST" &&
        (url.pathname === "/m/api/v1/zcode/actions" ||
          url.pathname === "/m/api/v1/zcode/local-queue/enqueue")
      ) {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        submittedId = String(mode === "send" ? body.actionId : body.requestId);
        throw new TypeError("synthetic lost response");
      }
      if (url.pathname === ACTION || url.pathname === QUEUE) return response(submittedId);
      throw new Error(`unexpected ${method} ${url.pathname}`);
    })
  );
  const store = createWorkspaceStore();
  store.setDraft(KEY, "原稿");
  store.setAttachments(KEY, [attachment("submitted")]);
  const first = render(<Panel store={store} />);
  const button = await screen.findByTestId("zcode-send");
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  await waitFor(() => expect(store.get(KEY).pendingSend).toMatchObject({ phase: "unknown" }));
  expect(submittedId).not.toBe("");
  first.unmount();
  const initialWrites = requests.filter((request) => request.method !== "GET").length;
  expect(initialWrites).toBe(1);
  render(<Panel store={store} />);
  const guarded = () =>
    requests.filter((request) => request.url.pathname === (mode === "send" ? ACTION : QUEUE));
  const assertQuery = async () => {
    await waitFor(() => expect(guarded().length).toBeGreaterThan(0), { timeout: 700 });
    for (const request of guarded()) {
      expect(request.method).toBe("GET");
      expect(request.url.searchParams.get("expectedHostId")).toBe(HOST);
      expect(request.url.searchParams.get("sessionId")).toBe(SID);
      expect(request.url.searchParams.get(mode === "send" ? "actionId" : "requestId")).toBe(
        submittedId
      );
      if (mode === "send") {
        expect(request.url.searchParams.get("kind")).toBe("send");
        expect(request.url.searchParams.get("generation")).toBe(String(GEN));
      }
    }
    expect(requests.filter((request) => request.method !== "GET")).toHaveLength(initialWrites);
    expect(
      requests.filter(
        (request) => request.url.pathname === "/m/api/v1/zcode/local-queue/operations"
      )
    ).toHaveLength(0);
  };
  return { store, id: submittedId, assertQuery, requests, initialWrites };
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});

describe("C07 guarded 回执原因码", () => {
  it("reserved 后再次按原 ID 核对成功可以结算", async () => {
    let completed = false;
    const f = await setup("send", (id) =>
      json(completed ? accepted("send", id) : { ...accepted("send", id), state: "reserved" })
    );
    await f.assertQuery();
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    completed = true;
    cleanup();
    render(<Panel store={f.store} />);
    await waitFor(() => expect(f.store.get(KEY).pendingSend).toBeNull());
    expect(f.store.get(KEY).draft).toBe("");
    expect(f.requests.filter((request) => request.method !== "GET")).toHaveLength(f.initialWrites);
  });
  it("动作 kind 不匹配时保持锁", async () => {
    const read = deferred();
    const f = await setup("send", () => read.promise);
    await f.assertQuery();
    await act(async () =>
      read.resolve(
        json({
          actionId: f.id,
          sessionId: SID,
          generation: GEN,
          kind: "mode",
          state: "send_failed",
          reasonCode: "no_session",
        })
      )
    );
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
  });

  it("accepted 带可能已写出原因码时保持锁", async () => {
    const read = deferred();
    const f = await setup("send", () => read.promise);
    await f.assertQuery();
    await act(async () =>
      read.resolve(
        json({
          actionId: f.id,
          sessionId: SID,
          generation: GEN,
          kind: "send",
          state: "accepted",
          reasonCode: "write_unknown",
        })
      )
    );
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(f.store.get(KEY).draft).toBe("原稿");
  });

  it("send_failed 缺少原因码时保持锁", async () => {
    const read = deferred();
    const f = await setup("send", () => read.promise);
    await f.assertQuery();
    await act(async () => {
      read.resolve(
        json({
          actionId: f.id,
          sessionId: SID,
          generation: GEN,
          kind: "send",
          state: "send_failed",
        })
      );
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(screen.getByTestId("zcode-send")).toBeDisabled();
  });
});

describe.each(["send", "enqueue"] as const)("C07 %s guarded 原 ID 核对", (mode) => {
  it("unknown 只用原身份 GET，保持锁且不再 POST", async () => {
    const f = await setup(mode, (id) =>
      json(
        mode === "send"
          ? { ...accepted(mode, id), state: "unknown" }
          : { ...accepted(mode, id), state: "unknown", receipt: null }
      )
    );
    await f.assertQuery();
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(f.store.get(KEY).draft).toBe("原稿");
    expect(screen.getByTestId("zcode-send")).toBeDisabled();
  });

  it("原身份受理仅清提交版本及提交附件", async () => {
    const read = deferred();
    const f = await setup(mode, () => read.promise);
    await f.assertQuery();
    act(() => f.store.setAttachments(KEY, (items) => [...items, attachment("later")]));
    await act(async () => read.resolve(json(accepted(mode, f.id))));
    await waitFor(() => expect(f.store.get(KEY).pendingSend).toBeNull());
    expect(f.store.get(KEY).draft).toBe("");
    expect(f.store.get(KEY).attachments.map((item) => item.id)).toEqual(["later"]);
  });

  it("原身份受理不清后来同文案的新版本", async () => {
    const read = deferred();
    const f = await setup(mode, () => read.promise);
    await f.assertQuery();
    act(() => {
      f.store.setDraft(KEY, "中间修改");
      f.store.setDraft(KEY, "原稿");
    });
    await act(async () => read.resolve(json(accepted(mode, f.id))));
    await waitFor(() => expect(f.store.get(KEY).pendingSend).toBeNull());
    expect(f.store.get(KEY).draft).toBe("原稿");
  });

  it.each([
    ["404 未命中", 404],
    ["409 主机变化", 409],
    ["旧宿主 405", 405],
  ] as const)("%s 保持 unknown 且不回退", async (_name, status) => {
    const f = await setup(mode, () => json({ error: "unavailable" }, status));
    await f.assertQuery();
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(f.store.get(KEY).draft).toBe("原稿");
    expect(f.store.get(KEY).attachments.map((item) => item.id)).toEqual(["submitted"]);
  });

  it("错身份的受理回执保持 unknown", async () => {
    const f = await setup(mode, (id) =>
      json({
        ...accepted(mode, id),
        ...(mode === "send" ? { actionId: "other-action" } : { requestId: "other-request" }),
      })
    );
    await f.assertQuery();
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(f.store.get(KEY).draft).toBe("原稿");
  });

  it("换配对后迟到的受理不清新配对草稿或未决身份", async () => {
    const read = deferred();
    const f = await setup(mode, () => read.promise);
    await f.assertQuery();
    act(() => {
      advancePairingEpoch();
      f.store.setDraft(KEY, "新配对草稿");
      f.store.setPendingSend(KEY, {
        actionId: "new-action",
        pairingEpoch: currentPairingEpoch(),
        phase: "unknown",
        payload: "新配对草稿",
        draftVersion: f.store.get(KEY).draftVersion,
        attachmentIds: [],
        createdAt: 2,
      });
    });
    await act(async () => read.resolve(json(accepted(mode, f.id))));
    expect(f.store.get(KEY).pendingSend).toMatchObject({
      actionId: "new-action",
      phase: "unknown",
    });
    expect(f.store.get(KEY).draft).toBe("新配对草稿");
    expect(f.requests.filter((request) => request.method !== "GET")).toHaveLength(f.initialWrites);
  });

  it.each(["send_failed", "rejected"] as const)(
    "%s 确证拒绝/零写时解锁并完整保留原稿与原附件批次",
    async (state) => {
      if (mode !== "send") return;
      const f = await setup(mode, (id) =>
        json({
          ...accepted(mode, id),
          state,
          reasonCode: "no_session",
        })
      );
      await f.assertQuery();
      await waitFor(() => expect(f.store.get(KEY).pendingSend).toBeNull());
      expect(f.store.get(KEY).draft).toBe("原稿");
      expect(f.store.get(KEY).attachments.map((item) => item.id)).toEqual(["submitted"]);
      expect(screen.getByTestId("zcode-send")).toBeEnabled();
      // 只读核对：解锁过程中没有新的写请求。
      expect(f.requests.filter((request) => request.method !== "GET")).toHaveLength(
        f.initialWrites
      );
    }
  );

  it("写出未知（write_unknown）不解锁", async () => {
    if (mode !== "send") return;
    const f = await setup(mode, (id) =>
      json({ ...accepted(mode, id), state: "send_failed", reasonCode: "write_unknown" })
    );
    await f.assertQuery();
    // 等核对请求落地（含两次 await 的响应解析）仍应保持锁。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(f.store.get(KEY).pendingSend).toMatchObject({ actionId: f.id, phase: "unknown" });
    expect(f.store.get(KEY).draft).toBe("原稿");
    expect(screen.getByTestId("zcode-send")).toBeDisabled();
  });

  it("查询确认入队后退役原入队 ID（同挂载）：同文同附件再次提交拿到新 requestId", async () => {
    if (mode !== "enqueue") return;
    // 同挂载：首次入队网络丢失 → pendingSend unknown；核对 GET 确认已完成；
    // 用户再次显式提交同文同附件时 lastEnqueueRef 若仍存活会复用旧 requestId。
    const requests: Array<{ url: URL; method: string; body: string | null }> = [];
    let failFirst = true;
    let submittedId = "";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
        const method = init?.method ?? "GET";
        requests.push({ url, method, body: typeof init?.body === "string" ? init.body : null });
        if (url.pathname === "/m/api/v1/zcode/connection")
          return json({
            state: "paired",
            generation: GEN,
            reasonCode: null,
            deviceLabel: "fixture",
          });
        if (url.pathname === "/m/api/v1/zcode/session")
          return json({
            sessionId: SID,
            generation: GEN,
            revision: 1,
            ready: true,
            pending: [],
            control: { activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "exec" }] },
            selection: null,
            capabilities,
          });
        if (url.pathname === "/m/api/v1/zcode/local-queue")
          return json({
            sessionId: SID,
            version: 1,
            autoDrain: true,
            pauseReason: null,
            items: [],
            recoverableEdits: [],
          });
        if (url.pathname.includes("official-control"))
          return json({ configState: "missing", url: null });
        if (method === "POST" && url.pathname === "/m/api/v1/zcode/local-queue/enqueue") {
          const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
          submittedId = String(body.requestId);
          if (failFirst) {
            failFirst = false;
            throw new TypeError("synthetic lost response");
          }
          return json(accepted(mode, submittedId));
        }
        if (url.pathname === QUEUE) return json(accepted("enqueue", submittedId));
        throw new Error(`unexpected ${method} ${url.pathname}`);
      })
    );
    const store = createWorkspaceStore();
    store.setDraft(KEY, "原稿");
    store.setAttachments(KEY, [attachment("submitted")]);
    render(<Panel store={store} />);
    const button = await screen.findByTestId("zcode-send");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await waitFor(() => expect(store.get(KEY).pendingSend).toBeNull());
    const submittedBeforeResubmit = submittedId;
    // 核对确认后草稿与附件已按原批次清理。
    expect(store.get(KEY).draft).toBe("");
    expect(store.get(KEY).attachments).toEqual([]);

    act(() => {
      store.setDraft(KEY, "原稿");
      store.setAttachments(KEY, [{ ...attachment("resubmitted"), path: "/tmp/submitted.txt" }]);
    });
    await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("zcode-send"));
    const enqueues = () =>
      requests.filter((request) => request.url.pathname === "/m/api/v1/zcode/local-queue/enqueue");
    await waitFor(() => expect(enqueues()).toHaveLength(2));
    const firstId = (JSON.parse(String(enqueues()[0].body)) as { requestId: string }).requestId;
    const secondId = (JSON.parse(String(enqueues()[1].body)) as { requestId: string }).requestId;
    expect(firstId).toBe(submittedBeforeResubmit);
    expect(secondId).not.toBe(firstId);
  });
});
