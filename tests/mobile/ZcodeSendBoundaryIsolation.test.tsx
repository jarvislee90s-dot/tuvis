import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  workspaceKey,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
} from "@/lib/api/zcodeControl";

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;
const KEY = workspaceKey("https://example.test|host", { agentType: "zcode", id: SID });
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
  ].map((name) => [name, flag])
);
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });

type Write = {
  url: string;
  body: {
    requestId?: string;
    actionId?: string;
    action?: { heldQueue?: { disposition?: string } };
  };
};
function server(
  running: boolean,
  respond: (write: Write, index: number) => Response | Promise<Response>
) {
  const writes: Write[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH)
        return json({ state: "paired", generation: GEN, reasonCode: null, deviceLabel: "test" });
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`))
        return json({
          sessionId: SID,
          generation: GEN,
          revision: 1,
          ready: true,
          pending: [],
          control: {
            activeWorks: running ? [{ kind: "primaryTurn", foregroundExecutionId: "exec" }] : [],
          },
          selection: null,
          capabilities,
          ...(!running
            ? {
                queue: {
                  known: true,
                  paused: false,
                  items: [{ inputId: "held", text: "held", position: 0 }],
                },
                inputRouting: { mode: "choice", reasonCode: "heldQueueDispositionRequired" },
              }
            : {}),
        });
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`))
        return json({
          sessionId: SID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      if (url.includes("/official-control")) return json({ configState: "missing", url: null });
      if (
        init?.method === "POST" &&
        (url === ZCODE_ACTIONS_PATH || url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`)
      ) {
        const write = { url, body: JSON.parse(String(init.body)) };
        writes.push(write);
        return respond(write, writes.length);
      }
      throw new Error(`unexpected fetch ${url}`);
    })
  );
  return writes;
}

function Panel({
  store,
  projectPath,
  expectedHostId,
}: {
  store: WorkspaceStore;
  projectPath: string;
  expectedHostId?: string;
}) {
  const subscribe = useCallback((notify: () => void) => store.subscribe(KEY, notify), [store]);
  const getSnapshot = useCallback(() => store.get(KEY), [store]);
  const state = useSyncExternalStore(subscribe, getSnapshot);
  const binding = useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  return (
    <ZcodeControlPanel
      sessionId={SID}
      projectPath={projectPath}
      {...(expectedHostId === undefined ? {} : { expectedHostId })}
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(KEY, value)}
      onClearSubmittedDraft={(version) => store.clearDraftIfVersion(KEY, version)}
      attachments={state.attachments}
      attachmentStoreIdentity={store}
      onAttachmentsChange={(value) => store.setAttachments(KEY, value)}
      pendingSend={state.pendingSend}
      sendOutcome={state.sendOutcome}
      onPendingSendChange={(pending) => store.setPendingSend(KEY, pending)}
      workspaceSendBinding={binding}
    />
  );
}

async function send() {
  const button = await screen.findByTestId("zcode-send");
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  installConfirmedTarget({ hostId: "host", sessions: [[SID, "zcode"]] });
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});

describe("ZCode 发送身份与队列策略边界", () => {
  it("未知入队保持原 ID 和锁，点击发送或重新挂载均不得重投", async () => {
    const writes = server(true, () => {
      throw new TypeError("network lost");
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY, "原始内容");
    const view = render(<Panel store={store} projectPath="/project/a" />);
    await send();
    await waitFor(() => expect(store.get(KEY).pendingSend?.phase).toBe("unknown"));
    const id = writes[0].body.requestId;
    expect(id).toEqual(expect.any(String));
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    view.unmount();
    render(<Panel store={store} projectPath="/project/a" />);
    fireEvent.click(await screen.findByTestId("zcode-send"));
    await act(async () => {});
    expect(writes).toHaveLength(1);
    expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" });
    expect(store.get(KEY).draft).toBe("原始内容");
  });

  /**
   * **T05 补四条防御性覆盖（本文件两条）**：未知入队的原 ID 只读查询返回
   * 404 / 409 都不是「未执行/已执行」的证据 → 保留 unknown、原 ID 与锁，
   * 查询前后均无第二次入队 POST。
   */
  it.each([
    ["404", 404, "no_session"],
    ["409", 409, "not_ready"],
  ])("未知入队的原 ID 只读查询返回 %s 时保留身份与锁且零重投", async (_label, status, code) => {
    const HOST = "host"; // 与 KEY 的主机分区一致（认领会比对两者）
    const posts: Array<Record<string, unknown>> = [];
    const guardedReads: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
        const method = init?.method ?? "GET";
        if (url.pathname === "/m/api/v1/zcode/connection")
          return json({ state: "paired", generation: GEN, reasonCode: null, deviceLabel: "test" });
        if (url.pathname === "/m/api/v1/zcode/session")
          return json({
            sessionId: SID,
            generation: GEN,
            revision: 1,
            ready: true,
            pending: [],
            control: {
              activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "exec" }],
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
        if (method === "POST" && url.pathname === "/m/api/v1/zcode/local-queue/enqueue") {
          posts.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
          // 结果未知：原入队可能已登记；只能按原 requestId 只读核对。
          throw new TypeError("network lost");
        }
        if (method === "GET" && url.pathname === "/m/api/v1/zcode/local-queue/operations/guarded") {
          guardedReads.push(url.searchParams.get("requestId") ?? "");
          return json({ error: code }, status);
        }
        throw new Error(`unexpected fetch: ${method} ${url.pathname}`);
      })
    );
    const store = createWorkspaceStore();
    store.setDraft(KEY, "未知入队原稿");
    render(<Panel store={store} projectPath="/project/a" expectedHostId={HOST} />);
    await send();
    await waitFor(() => expect(posts).toHaveLength(1));
    const id = String(posts[0].requestId);
    expect(id).not.toBe("");
    await waitFor(() => expect(store.get(KEY).pendingSend?.phase).toBe("unknown"));
    // 只读核对按原 requestId 发生（不是缺席就放行）。
    await waitFor(() => expect(guardedReads.length).toBeGreaterThan(0));
    expect(guardedReads.every((requestId) => requestId === id)).toBe(true);
    // 404/409 均非终态证据：身份、锁与原稿保留，零重投。
    expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" });
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    expect(posts).toHaveLength(1);
    expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" });
    expect(store.get(KEY).draft).toBe("未知入队原稿");
  });

  it.each([
    ["代理非 JSON 4xx", () => new Response("proxy error", { status: 404 })],
    ["未知冻结码", () => json({ error: "future_unknown_code" }, 409)],
  ])("首次入队收到%s时保留 unknown、原 ID 和锁且零重投", async (_name, response) => {
    const writes = server(true, () => response());
    const store = createWorkspaceStore();
    store.setDraft(KEY, "原始内容");
    render(<Panel store={store} projectPath="/project/a" />);
    await send();
    await waitFor(() => expect(writes).toHaveLength(1));
    const id = writes[0].body.requestId;
    expect(id).toEqual(expect.any(String));
    await waitFor(() =>
      expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" })
    );
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    expect(writes).toHaveLength(1);
    expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" });
    expect(store.get(KEY).draft).toBe("原始内容");
  });

  it("未知入队后同会话目录 A 切到 B 不得把相同正文重试到 B", async () => {
    const writes = server(true, () => {
      throw new TypeError("network lost");
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY, "相同正文");
    const view = render(<Panel store={store} projectPath="/project/a" />);
    await send();
    await waitFor(() => expect(store.get(KEY).pendingSend?.phase).toBe("unknown"));
    const id = writes[0].body.requestId;
    view.rerender(<Panel store={store} projectPath="/project/b" />);
    await act(async () => {});
    fireEvent.click(screen.getByTestId("zcode-send"));
    await act(async () => {});
    expect(writes).toHaveLength(1);
    expect(store.get(KEY).pendingSend).toMatchObject({ actionId: id, phase: "unknown" });
    expect(store.get(KEY).draft).toBe("相同正文");
  });

  it("直发 409 queue_refresh_required 保稿并解锁以允许选择新队列策略", async () => {
    const writes = server(false, (write, index) =>
      index === 1
        ? json({ error: "queue_refresh_required" }, 409)
        : json({
            actionId: write.body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "accepted",
            reasonCode: null,
          })
    );
    const store = createWorkspaceStore();
    store.setDraft(KEY, "待发送内容");
    render(<Panel store={store} projectPath="/project/a" />);
    await send();
    fireEvent.click(await screen.findByTestId("zcode-held-queue-keep"));
    await waitFor(() => expect(writes).toHaveLength(1));
    await waitFor(() => expect(store.get(KEY).pendingSend).toBeNull());
    expect(store.get(KEY).draft).toBe("待发送内容");
    await send();
    fireEvent.click(await screen.findByTestId("zcode-held-queue-clear"));
    await waitFor(() => expect(writes).toHaveLength(2));
    expect(writes[1].body.actionId).not.toBe(writes[0].body.actionId);
    expect(writes[1].body.action?.heldQueue?.disposition).toBe("clearQueueAndSend");
  });
});
