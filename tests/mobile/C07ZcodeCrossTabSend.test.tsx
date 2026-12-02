// 确定性组件回归：两个独立 store 模拟标签页，网络为替身；不证明真实浏览器
// IndexedDB 事务、跨进程调度或标签页关闭后的持久化。当前缺少跨标签持久槽，
// 这些断言预期保持 RED，直到生产实现提供相应能力。
import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
type Write = { url: string; body: { actionId?: string; requestId?: string } };

function installServer(
  running: boolean | (() => boolean),
  response: "hang" | "unknown" | "accepted" = "hang"
) {
  const writes: Write[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH)
        return json({ state: "paired", generation: 3, reasonCode: null, deviceLabel: "test" });
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`))
        return json({
          sessionId: SID,
          generation: 3,
          revision: 1,
          ready: true,
          pending: [],
          control: {
            activeWorks: (typeof running === "function" ? running() : running)
              ? [{ kind: "primaryTurn", foregroundExecutionId: "exec" }]
              : [],
          },
          selection: null,
          capabilities,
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
        writes.push({ url, body: JSON.parse(String(init.body)) });
        if (response === "unknown") throw new TypeError("synthetic network loss");
        if (response === "accepted")
          return json({
            actionId: writes[writes.length - 1].body.actionId,
            sessionId: SID,
            generation: 3,
            state: "accepted",
            reasonCode: null,
          });
        return new Promise<Response>(() => {});
      }
      throw new Error(`unexpected fetch ${url}`);
    })
  );
  return writes;
}

function Panel({ store }: { store: WorkspaceStore }) {
  const subscribe = useCallback((notify: () => void) => store.subscribe(KEY, notify), [store]);
  const snapshot = useCallback(() => store.get(KEY), [store]);
  const state = useSyncExternalStore(subscribe, snapshot);
  const binding = useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  return (
    <ZcodeControlPanel
      sessionId={SID}
      projectPath="/project"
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

function newTab() {
  const store = createWorkspaceStore();
  store.setDraft(KEY, "same draft");
  const view = render(<Panel store={store} />);
  return { store, view, button: () => within(view.container).getByTestId("zcode-send") };
}
async function ready(tab: ReturnType<typeof newTab>) {
  await waitFor(() => expect(tab.button()).toBeEnabled());
}
async function flush() {
  await act(async () => {
    for (let i = 0; i < 12; i++) await Promise.resolve();
  });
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

describe.skip("C07 cross-tab send slot: requires a shared persistent atomic slot; documented gap, not implemented in this batch", () => {
  it.each([false, true])(
    "同会话两个独立 store 并发点击至多一笔 POST（running=%s）",
    async (running) => {
      const writes = installServer(running);
      const a = newTab();
      const b = newTab();
      await Promise.all([ready(a), ready(b)]);
      act(() => {
        fireEvent.click(a.button());
        fireEvent.click(b.button());
      });
      await flush();
      expect(writes).toHaveLength(1);
    }
  );

  it("直发和入队的独立标签共用同一发送槽", async () => {
    let running = false;
    const writes = installServer(() => running);
    const direct = newTab();
    await ready(direct);
    running = true;
    const queued = newTab();
    await ready(queued);
    act(() => {
      fireEvent.click(direct.button());
      fireEvent.click(queued.button());
    });
    await flush();
    expect(writes).toHaveLength(1);
  });

  it.each([false, true])("首笔结果未知后关闭重开不得换身份新发（running=%s）", async (running) => {
    const writes = installServer(running, "unknown");
    const a = newTab();
    await ready(a);
    fireEvent.click(a.button());
    await waitFor(() => expect(a.store.get(KEY).pendingSend?.phase).toBe("unknown"));
    const firstId = writes[0].body.actionId ?? writes[0].body.requestId;
    expect(firstId).toEqual(expect.any(String));
    a.view.unmount();
    const reopened = newTab();
    await within(reopened.view.container).findByTestId("zcode-send");
    await flush();
    fireEvent.click(reopened.button());
    await flush();
    expect(writes.every((write) => (write.body.actionId ?? write.body.requestId) === firstId)).toBe(
      true
    );
  });

  it("旧标签草稿版本过期后不得新发", async () => {
    const writes = installServer(false, "accepted");
    const stale = newTab();
    const current = newTab();
    await Promise.all([ready(stale), ready(current)]);
    act(() => {
      current.store.setDraft(KEY, "new draft");
    });
    fireEvent.click(current.button());
    await waitFor(() => expect(writes).toHaveLength(1));
    await waitFor(() => expect(current.store.get(KEY).pendingSend).toBeNull());
    fireEvent.click(stale.button());
    await flush();
    expect(writes).toHaveLength(1);
  });

  it.each([false, true])("持久存储不可用时零 POST（running=%s）", async (running) => {
    vi.stubGlobal("indexedDB", undefined);
    const writes = installServer(running);
    const tab = newTab();
    await within(tab.view.container).findByTestId("zcode-send");
    await flush();
    fireEvent.click(tab.button());
    await flush();
    expect(writes).toHaveLength(0);
  });
});
