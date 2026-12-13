// 确定性组件回归：两个独立 store 模拟标签页，网络为替身。
//
// C-5 之后这些断言验的是**生产实现的跨标签持久原子槽**：两个 store 共享同一份
// 同源 localStorage，认领在单段同步 read-compare-write 内完成，因此并发点击只有
// 一方能 POST。本文件不证明真实浏览器多进程调度或标签页关闭后的持久化（见报告
// 的未验证范围）。
//
// jsdom 没有 IndexedDB；生产以「IndexedDB 存在」作为受支持持久环境的判据，
// 故夹具需补一个实现（`fake-indexeddb`），否则所有用例都会被判成
// storage_unavailable。下面的「持久存储不可用」用例再显式 stub 掉它。
import "fake-indexeddb/auto";
import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import { currentPairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  reopenPersistentSendSlotForTests,
  workspaceKey,
  type WorkspaceSendBinding,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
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

/** 只读核对 GET（按原 ID）；与 writes 分开计数，POST 计数据此独立断言。 */
let verifyReads: string[] = [];

function installServer(
  running: boolean | (() => boolean),
  response: "hang" | "unknown" | "accepted" = "hang"
) {
  const writes: Write[] = [];
  verifyReads = [];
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
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}/recovery`))
        return json({
          priority: [],
          manualStopRequestId: null,
          dispatchActionId: null,
          unconfirmedActionId: null,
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
      // 原 ID 只读核对：404 不是终态证据（保持 unknown），且绝不产生 POST。
      if (url.startsWith(`${ZCODE_ACTIONS_PATH}/verify/guarded`)) {
        verifyReads.push(new URL(url, "http://localhost").searchParams.get("actionId") ?? "");
        return json({ error: "no_session" }, 404);
      }
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}/operations/guarded`)) {
        verifyReads.push(new URL(url, "http://localhost").searchParams.get("requestId") ?? "");
        return json({ error: "no_session" }, 404);
      }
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
      expectedHostId="host"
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
  // T05：持久槽是 IndexedDB 事务（fake-indexeddb 用 macrotask 调度），只等
  // microtask 不足以让「认领提交 → POST」落地；这里排空真实 macrotask 队列。
  await act(async () => {
    for (let i = 0; i < 12; i++) await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  // 生产形态：配对主机已确认（控制面 host binding 门与写请求目标证明同源）。
  installConfirmedTarget({ hostId: "host", sessions: [[SID, "zcode"]] });
  // 每个用例 = 一个干净的浏览器配置：跨标签持久槽是**同源共享**的，用例之间若
  // 不清会互相冒充「该目标已有未决原动作」（上一个用例的 in-flight 记录）。
  window.localStorage.clear();
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
  window.localStorage.clear();
  resetPairingEpochForTests();
  resetSessionOptionOperationsForTests();
});

describe("C07 cross-tab send slot: two tabs share one persistent atomic claim (C-5)", () => {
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

  it("结算后刷新，重新输入较短的草稿也能显式直发", async () => {
    const writes = installServer(false, "accepted");
    const first = newTab();
    await ready(first);
    act(() => {
      first.store.setDraft(KEY, "longer draft");
      first.store.setDraft(KEY, "longer draft again");
    });
    fireEvent.click(first.button());
    await waitFor(() => expect(writes).toHaveLength(1));
    await waitFor(() => expect(first.store.get(KEY).pendingSend).toBeNull());
    await flush();
    first.view.unmount();

    const reopened = newTab();
    await ready(reopened);
    expect(writes).toHaveLength(1);
    fireEvent.click(reopened.button());
    await waitFor(() => expect(writes).toHaveLength(2));
    expect(writes[1].body.actionId).not.toBe(writes[0].body.actionId);
  });

  it("旧标签即使版本较高，结算前的草稿也不能越过新页面的墓碑", async () => {
    const writes = installServer(false, "accepted");
    const stale = newTab();
    const current = newTab();
    await Promise.all([ready(stale), ready(current)]);
    act(() => {
      stale.store.setDraft(KEY, "older unsent draft");
    });
    fireEvent.click(current.button());
    await waitFor(() => expect(writes).toHaveLength(1));
    await flush();
    fireEvent.click(stale.button());
    await flush();
    expect(writes).toHaveLength(1);
    expect(stale.store.get(KEY).draft).toBe("older unsent draft");
    act(() => {
      stale.store.setDraft(KEY, "edited after settlement");
    });
    fireEvent.click(stale.button());
    await waitFor(() => expect(writes).toHaveLength(2));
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

  it("ACK 丢失后的刷新与只读核对阶段新增 POST 为 0（全部按原 ID 核对）", async () => {
    const writes = installServer(true, "unknown");
    const a = newTab();
    await ready(a);
    fireEvent.click(a.button());
    await waitFor(() => expect(writes).toHaveLength(1));
    const firstId = writes[0].body.actionId ?? writes[0].body.requestId;
    expect(firstId).toEqual(expect.any(String));
    await waitFor(() => expect(a.store.get(KEY).pendingSend?.phase).toBe("unknown"));
    a.view.unmount();

    // 刷新（新实例读同一持久槽）：恢复的是**同一个**原动作，发送保持禁用。
    const reopened = newTab();
    await within(reopened.view.container).findByTestId("zcode-send");
    await waitFor(() => expect(reopened.store.get(KEY).pendingSend?.actionId).toBe(firstId));
    expect(reopened.button()).toBeDisabled();
    fireEvent.click(reopened.button());
    await flush();
    expect(writes).toHaveLength(1);

    // 手动再核对：只读 GET 按原 ID；404 非终态证据 → 仍锁、零 POST。
    fireEvent.click(within(reopened.view.container).getByTestId("zcode-send-recheck"));
    await flush();
    expect(verifyReads.length).toBeGreaterThan(0);
    expect(verifyReads.every((actionId) => actionId === firstId)).toBe(true);
    expect(writes).toHaveLength(1);
    expect(reopened.store.get(KEY).pendingSend).toMatchObject({
      actionId: firstId,
      phase: "unknown",
    });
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

  it.each([false, true])(
    "localStorage 不可用只降级提示缓存，槽仍由固定库权威授予写权（running=%s）",
    async (running) => {
      // T05：槽库固定且不依赖 localStorage；提示缓存写不进去只意味着「下次挂载
      // 少一次恢复机会」，认领仍必须走 IndexedDB 事务并正常得到写权。
      vi.stubGlobal("localStorage", undefined);
      const writes = installServer(running);
      const tab = newTab();
      await within(tab.view.container).findByTestId("zcode-send");
      await flush();
      fireEvent.click(tab.button());
      await flush();
      expect(writes).toHaveLength(1);
    }
  );

  it("时间过去不能替换未决原动作（已移除 24h 陈旧接管）", async () => {
    installServer(false);
    const pendingA = {
      actionId: "act-timeout-a",
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight" as const,
      payload: "同一内容",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
      zcodeVerify: { expectedHostId: "host", sessionId: SID, generation: 3, mode: "send" as const },
      target: { hostId: "host", sessionId: SID, generation: 3 },
    };
    const tabA = createWorkspaceStore();
    expect((await bindWorkspaceSend(tabA, KEY).claimPersistent(pendingA)).kind).toBe("ok");
    // 48 小时后另一个处理者：未决原动作仍可能已写出 → 只能只读核对，绝不接管。
    const later = Date.now() + 48 * 60 * 60 * 1000;
    const clock = vi.spyOn(Date, "now").mockReturnValue(later);
    try {
      const tabB = createWorkspaceStore();
      const result = await bindWorkspaceSend(tabB, KEY).claimPersistent({
        ...pendingA,
        actionId: "act-timeout-b",
        claimedAt: Date.now(),
      });
      expect(result.kind).toBe("pending_original");
      if (result.kind === "pending_original")
        expect(result.record.actionId).toBe(pendingA.actionId);
    } finally {
      clock.mockRestore();
    }
  });
});

// ============================================================
// T05 返修 3：迁移完整性、目标证明、结算归属、后继替换
// ============================================================
function PanelWithKey({
  store,
  storeKey,
  expectedHostId,
  claimGate,
}: {
  store: WorkspaceStore;
  storeKey: string;
  /** 缺省 = 无显式宿主来源（走工作区分区/已确认主机回退）。 */
  expectedHostId?: string;
  /** 测试用：让持久认领挂起，模拟「认领期间主机确认变化」。 */
  claimGate?: Promise<void>;
}) {
  const subscribe = useCallback(
    (notify: () => void) => store.subscribe(storeKey, notify),
    [store, storeKey]
  );
  const snapshot = useCallback(() => store.get(storeKey), [store, storeKey]);
  const state = useSyncExternalStore(subscribe, snapshot);
  const realBinding = useMemo(() => bindWorkspaceSend(store, storeKey), [store, storeKey]);
  const binding = useMemo<WorkspaceSendBinding>(() => {
    if (claimGate === undefined) return realBinding;
    return {
      ...realBinding,
      claimPersistent: async (pending) => {
        await claimGate;
        return realBinding.claimPersistent(pending);
      },
    };
  }, [realBinding, claimGate]);
  return (
    <ZcodeControlPanel
      sessionId={SID}
      projectPath="/project"
      {...(expectedHostId !== undefined ? { expectedHostId } : {})}
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(storeKey, value)}
      onClearSubmittedDraft={(version) => store.clearDraftIfVersion(storeKey, version)}
      attachments={state.attachments}
      attachmentStoreIdentity={store}
      onAttachmentsChange={(value) => store.setAttachments(storeKey, value)}
      pendingSend={state.pendingSend}
      sendOutcome={state.sendOutcome}
      onPendingSendChange={(pending) => store.setPendingSend(storeKey, pending)}
      workspaceSendBinding={binding}
    />
  );
}

describe("C07 槽的持久性证据（T05 返修 3）", () => {
  const LEGACY_DB = "tuvis-mobile-send-slot-legacy-t05";

  async function seedLegacySlot(record: Record<string, unknown>): Promise<void> {
    await new Promise<void>((resolve) => {
      const open = indexedDB.open(LEGACY_DB);
      open.onupgradeneeded = () => {
        if (!open.result.objectStoreNames.contains("slots"))
          open.result.createObjectStore("slots", { keyPath: "key" });
      };
      open.onerror = () => resolve();
      open.onsuccess = () => {
        const db = open.result;
        const tx = db.transaction("slots", "readwrite");
        tx.objectStore("slots").put(record);
        tx.oncomplete = () => {
          db.close();
          resolve();
        };
        tx.onabort = () => {
          db.close();
          resolve();
        };
      };
    });
  }

  async function dropLegacyDb(): Promise<void> {
    await new Promise<void>((resolve) => {
      const request = indexedDB.deleteDatabase(LEGACY_DB);
      request.onsuccess = request.onerror = request.onblocked = () => resolve();
    });
  }

  afterEach(async () => {
    await dropLegacyDb();
  });

  /** 旧未决记录（上一版按安装身份分库的形态；target/verify 可缺省）。 */
  function legacyRecord(actionId: string) {
    return {
      key: KEY,
      actionId,
      mode: "send",
      pairingEpoch: 0,
      draftVersion: 1,
      attachmentIds: [],
      payload: `${actionId.length}:1`,
      // 上一版 ZCode 认领的形态：核对身份齐全（孤儿恢复后能按原 ID GET）。
      target: { hostId: "host", sessionId: SID, generation: 3 },
      verify: { hostId: "host", sessionId: SID, generation: 3, mode: "send" },
      phase: "in_flight",
      claimant: "legacy-page",
      claimedAt: 1,
      pageStartedAt: 1,
      settledAt: 0,
    };
  }

  function pendingFor(actionId: string, payload = "payload") {
    return {
      actionId,
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight" as const,
      payload,
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
      // 与 KEY 的主机分区（"host"）/会话一致；直发带 generation + 核对身份。
      zcodeVerify: { expectedHostId: "host", sessionId: SID, generation: 3, mode: "send" as const },
      target: { hostId: "host", sessionId: SID, generation: 3 },
    };
  }

  it("旧库迁移无法证明完整（枚举失败）时零 POST", async () => {
    const spy = vi.spyOn(indexedDB, "databases").mockRejectedValue(new Error("enum failed"));
    try {
      const writes = installServer(false);
      const tab = newTab();
      await within(tab.view.container).findByTestId("zcode-send");
      await flush();
      fireEvent.click(tab.button());
      await flush();
      // 迁移未证明完整 = 不按空槽放行：认领被拒、零 POST、界面有原因。
      expect(writes).toHaveLength(0);
      expect(within(tab.view.container).getByTestId("zcode-send-slot-error")).toBeVisible();
    } finally {
      spy.mockRestore();
    }
  });

  it("空槽 + 未证目标（unconfirmed 分区）不授予写权：零 POST", async () => {
    const unconfirmedKey = workspaceKey("https://example.test|unconfirmed", {
      agentType: "zcode",
      id: SID,
    });
    const writes = installServer(false);
    const store = createWorkspaceStore();
    store.setDraft(unconfirmedKey, "unproven target");
    const view = render(<PanelWithKey store={store} storeKey={unconfirmedKey} />);
    const button = await within(view.container).findByTestId("zcode-send");
    await flush();
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await flush();
    expect(writes).toHaveLength(0);
    expect(within(view.container).getByTestId("zcode-send-slot-error")).toBeVisible();
  });

  it("分区 A / 已确认 B / 无显式 host：冻结分区绑定，写资格门拒绝 → 零 POST", async () => {
    // 第九修复审 Blocker 1 的直接回归：历史实现里写资格门按「已确认 B」授权、
    // 直发槽记录却按「分区 A」冻结，同一次发送出现两份主机身份。
    installConfirmedTarget({ hostId: "hostB", sessions: [[SID, "zcode"]] });
    const partitionKey = workspaceKey("https://example.test|hostA", {
      agentType: "zcode",
      id: SID,
    });
    const writes = installServer(false);
    const store = createWorkspaceStore();
    store.setDraft(partitionKey, "cross-host draft");
    const view = render(<PanelWithKey store={store} storeKey={partitionKey} />);
    const button = await within(view.container).findByTestId("zcode-send");
    await flush();
    // 冻结 hostA ≠ 当前已确认 hostB：无证不写，发送保持不可用。
    expect(button).toBeDisabled();
    fireEvent.click(button);
    await flush();
    expect(writes).toHaveLength(0);
    // 也不得留下「按 A 认领」的槽记录：那会把未发生的写挂到另一台主机名下。
    expect(await store.peekPersistentSend(partitionKey)).toBeNull();
  });

  it("显式 expectedHostId 优先：显式 A / 已确认 B → 零 POST（不静默改用 B）", async () => {
    installConfirmedTarget({ hostId: "hostB", sessions: [[SID, "zcode"]] });
    const partitionKey = workspaceKey("https://example.test|hostA", {
      agentType: "zcode",
      id: SID,
    });
    const writes = installServer(false);
    const store = createWorkspaceStore();
    store.setDraft(partitionKey, "explicit host draft");
    const view = render(
      <PanelWithKey store={store} storeKey={partitionKey} expectedHostId="hostA" />
    );
    const button = await within(view.container).findByTestId("zcode-send");
    await flush();
    expect(button).toBeDisabled();
    fireEvent.click(button);
    await flush();
    expect(writes).toHaveLength(0);
    expect(await store.peekPersistentSend(partitionKey)).toBeNull();
  });

  it("无显式 host 且分区 = 已确认主机：同一份绑定放行并只 POST 一次（记录 host 一致）", async () => {
    // 基线对照：去掉显式 expectedHostId，host 只由工作区分区提供；分区与已确认
    // 一致时写资格门必须放行，且槽记录冻结的 host 与分区一致。
    installConfirmedTarget({ hostId: "host", sessions: [[SID, "zcode"]] });
    const writes = installServer(false);
    const store = createWorkspaceStore();
    store.setDraft(KEY, "partition-bound draft");
    const view = render(<PanelWithKey store={store} storeKey={KEY} />);
    const button = await within(view.container).findByTestId("zcode-send");
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await flush();
    expect(writes).toHaveLength(1);
    expect(await store.peekPersistentSend(KEY)).toMatchObject({
      target: { hostId: "host", sessionId: SID },
      verify: { hostId: "host", sessionId: SID, mode: "send" },
    });
  });

  it("入队认领挂起期间主机确认失效：冻结绑定复核拒绝 → 零 POST、零写结算、草稿保留", async () => {
    // 第十修复审：入队不经过 hook 的写资格门；若只在认领后查配对代际，
    // 认领期间主机确认被切走仍会 POST。这里让 claim 挂起后切主机再放行。
    installConfirmedTarget({ hostId: "host", sessions: [[SID, "zcode"]] });
    const writes = installServer(true, "hang");
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const store = createWorkspaceStore();
    store.setDraft(KEY, "enqueue draft");
    const view = render(<PanelWithKey store={store} storeKey={KEY} claimGate={gate} />);
    const button = await within(view.container).findByTestId("zcode-send");
    await waitFor(() => expect(button).toBeEnabled());
    // 确认走的是入队分支（运行中会话 → outbox/enqueue），不是直发。
    expect(within(view.container).getByTestId("zcode-control-panel")).toHaveAttribute(
      "data-send-path",
      "enqueue"
    );
    fireEvent.click(button);
    await flush();
    // 认领还没返回：尚未写出任何 POST，也还没有提交槽记录。
    expect(writes).toHaveLength(0);
    // 认领期间主机确认切到另一台。
    installConfirmedTarget({ hostId: "hostB", sessions: [[SID, "zcode"]] });
    release();
    await flush();
    expect(writes).toHaveLength(0);
    await waitFor(() => expect(store.get(KEY).pendingSend).toBeNull());
    // 本次按「确证零写」结算：槽删除、草稿原样保留。
    expect(store.get(KEY).draft).toBe("enqueue draft");
    await waitFor(async () => expect(await store.peekPersistentSend(KEY)).toBeNull());
    expect(within(view.container).getByTestId("zcode-local-queue-error")).toHaveAttribute(
      "data-reason-code",
      "not_ready"
    );
  });

  it("旧库未决归并后结算删除，新页面重开不复活（零 POST 依据）", async () => {
    await seedLegacySlot(legacyRecord("legacy-a"));
    const storeA = createWorkspaceStore();
    const bindingA = bindWorkspaceSend(storeA, KEY);
    // 首次认领触发打开固定库 + 迁移：旧未决被导入 → 本次认领只读。
    const first = await bindingA.claimPersistent(pendingFor("new-b"));
    expect(first.kind).toBe("pending_original");
    if (first.kind === "pending_original") expect(first.record.actionId).toBe("legacy-a");
    // 旧动作被明确拒绝（确证零写）→ 删除记录。
    expect(bindingA.settle(currentPairingEpoch(), "legacy-a", "not_sent")).toBe(true);
    await bindingA.releasePersistent(currentPairingEpoch(), "legacy-a", "not_sent");
    expect(await storeA.peekPersistentSend(KEY)).toBeNull();
    // 「新页面」：同一库、新 JS 上下文（迁移会重跑，但日志证明已完成）。
    await reopenPersistentSendSlotForTests();
    const storeB = createWorkspaceStore();
    const bindingB = bindWorkspaceSend(storeB, KEY);
    expect(await storeB.peekPersistentSend(KEY)).toBeNull();
    const second = await bindingB.claimPersistent(pendingFor("new-c"));
    expect(second.kind).toBe("ok");
  });

  it("旧库未决归并后写墓碑，新页面看到的仍是已结算事实（不重导入成未决）", async () => {
    await seedLegacySlot(legacyRecord("legacy-d"));
    const storeA = createWorkspaceStore();
    const bindingA = bindWorkspaceSend(storeA, KEY);
    const first = await bindingA.claimPersistent(pendingFor("new-e"));
    expect(first.kind).toBe("pending_original");
    expect(bindingA.settle(currentPairingEpoch(), "legacy-d", "confirmed")).toBe(true);
    expect(await storeA.peekPersistentSend(KEY)).toMatchObject({
      actionId: "legacy-d",
      phase: "settled",
    });
    await reopenPersistentSendSlotForTests();
    const storeB = createWorkspaceStore();
    expect(await storeB.peekPersistentSend(KEY)).toMatchObject({
      actionId: "legacy-d",
      phase: "settled",
    });
    // hydrate 不因旧库重跑而恢复未决。
    expect(await storeB.hydratePersistentSend(KEY)).toBeNull();
  });

  it("跨页恢复的未决只结算槽：同版号新稿与附件不被误清", async () => {
    const storeA = createWorkspaceStore();
    const bindingA = bindWorkspaceSend(storeA, KEY);
    storeA.setDraft(KEY, "orig");
    const claimed = await bindingA.claimPersistent(pendingFor("owner-a", "orig"));
    expect(claimed.kind).toBe("ok");
    // 另一页（新 store）恢复同一个原动作。
    const storeB = createWorkspaceStore();
    const bindingB = bindWorkspaceSend(storeB, KEY);
    const restored = await bindingB.claimPersistent(pendingFor("owner-b"));
    expect(restored.kind).toBe("pending_original");
    act(() => {
      storeB.setDraft(KEY, "B 新稿");
      storeB.setAttachments(KEY, [
        {
          id: "att-b",
          name: "att-b.bin",
          isImage: false,
          status: "ready",
          path: "/tmp/att-b.bin",
        },
      ]);
    });
    // B 页结算原动作：只结算槽，不得按原版本/原批次清 B 页的稿。
    expect(bindingB.settle(currentPairingEpoch(), "owner-a", "confirmed")).toBe(true);
    expect(storeB.get(KEY).draft).toBe("B 新稿");
    expect(storeB.get(KEY).attachments.map((item) => item.id)).toEqual(["att-b"]);
    // 原页（真正所有者）结算仍按原规则清稿。
    expect(bindingA.settle(currentPairingEpoch(), "owner-a", "confirmed")).toBe(true);
    expect(storeA.get(KEY).draft).toBe("");
  });

  it("后继替换：原 ID 失配不改槽；成功时原子提交完整核对身份", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const claimed = await binding.claimPersistent({
      ...pendingFor("rep-a"),
      zcodeVerify: { expectedHostId: "host", sessionId: SID, generation: 3, mode: "send" },
      target: { hostId: "host", sessionId: SID, generation: 3 },
    });
    expect(claimed.kind).toBe("ok");
    const mismatch = await binding.replacePersistentAction(currentPairingEpoch(), "rep-x", {
      actionId: "rep-b",
      target: { hostId: "host", sessionId: SID, generation: 3 },
      verify: { hostId: "host", sessionId: SID, generation: 3, mode: "send" },
    });
    expect(mismatch).toBe("mismatch");
    expect((await store.peekPersistentSend(KEY))?.actionId).toBe("rep-a");
    const replaced = await binding.replacePersistentAction(currentPairingEpoch(), "rep-a", {
      actionId: "rep-b",
      target: { hostId: "host", sessionId: SID, generation: 4 },
      verify: { hostId: "host", sessionId: SID, generation: 4, mode: "send" },
    });
    expect(replaced).toBe("replaced");
    expect(await store.peekPersistentSend(KEY)).toMatchObject({
      actionId: "rep-b",
      phase: "in_flight",
      target: { generation: 4 },
      verify: { generation: 4 },
    });
  });

  it("直发通道缺少冻结 generation 时不授予写权", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const result = await binding.claimPersistent({
      ...pendingFor("no-gen"),
      zcodeVerify: { expectedHostId: "h", sessionId: SID, mode: "send" },
      target: { hostId: "h", sessionId: SID, generation: null },
    });
    expect(result.kind).toBe("rejected");
  });

  it("两个旧库同目标冲突：B 进入只读核对（零 POST），A、B 都收敛后才解锁", async () => {
    const LEGACY_DB_2 = "tuvis-mobile-send-slot-legacy-t05b";
    const seed = (dbName: string, actionId: string) =>
      new Promise<void>((resolve) => {
        const open = indexedDB.open(dbName);
        open.onupgradeneeded = () => {
          if (!open.result.objectStoreNames.contains("slots"))
            open.result.createObjectStore("slots", { keyPath: "key" });
        };
        open.onerror = () => resolve();
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("slots", "readwrite");
          tx.objectStore("slots").put(legacyRecord(actionId));
          tx.oncomplete = () => {
            db.close();
            resolve();
          };
          tx.onabort = () => {
            db.close();
            resolve();
          };
        };
      });
    await seed(LEGACY_DB, "legacy-a");
    await seed(LEGACY_DB_2, "legacy-b");
    try {
      const storeA = createWorkspaceStore();
      const bindingA = bindWorkspaceSend(storeA, KEY);
      // 迁移冲突的旧动作优先进入只读核对（零 POST）：先拿到 B。
      const first = await bindingA.claimPersistent(pendingFor("new-conflict"));
      expect(first.kind).toBe("pending_original");
      if (first.kind === "pending_original") expect(first.record.actionId).toBe("legacy-b");
      // B 收敛后，槽里先导入的 A 仍是未决 → 继续只读核对 A。
      expect(await bindingA.releasePersistent(currentPairingEpoch(), "legacy-b", "not_sent")).toBe(
        true
      );
      const second = await bindingA.claimPersistent(pendingFor("new-conflict-2"));
      expect(second.kind).toBe("pending_original");
      if (second.kind === "pending_original") expect(second.record.actionId).toBe("legacy-a");
      expect(await bindingA.releasePersistent(currentPairingEpoch(), "legacy-a", "not_sent")).toBe(
        true
      );
      // A、B 都收敛 → 键解锁。
      await reopenPersistentSendSlotForTests();
      const storeClean = createWorkspaceStore();
      const bindingClean = bindWorkspaceSend(storeClean, KEY);
      const third = await bindingClean.claimPersistent(pendingFor("new-clean"));
      expect(third.kind).toBe("ok");
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_DB_2);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("空槽 + 缺主机（scope 无主机、无 verify）：不授予写权", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, "plain-key-without-host");
    const result = await binding.claimPersistent({
      actionId: "no-host",
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight",
      payload: "no host",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
      target: { hostId: null, sessionId: SID, generation: null },
    });
    expect(result.kind).toBe("rejected");
  });

  it("空槽 + 缺整份 verify（zcode 直发带代际）：不授予写权", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const result = await binding.claimPersistent({
      actionId: "no-verify",
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight",
      payload: "no verify",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
      target: { hostId: "host", sessionId: SID, generation: 3 },
    });
    expect(result.kind).toBe("rejected");
  });

  it("后继转移继承草稿归属：后继受理仍按原批次清稿", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    store.setDraft(KEY, "原稿");
    const claimed = await binding.claimPersistent({
      ...pendingFor("own-a", "原稿"),
      zcodeVerify: { expectedHostId: "host", sessionId: SID, generation: 3, mode: "send" },
      target: { hostId: "host", sessionId: SID, generation: 3 },
    });
    expect(claimed.kind).toBe("ok");
    const moved = binding.transfer(currentPairingEpoch(), "own-a", {
      actionId: "own-b",
      pairingEpoch: currentPairingEpoch(),
      phase: "unknown",
      resumedFrom: "own-a",
      payload: "原稿",
      draftVersion: store.get(KEY).draftVersion,
      attachmentIds: [],
      createdAt: Date.now(),
    });
    expect(moved).toBe(true);
    expect(
      binding.settleSuccessor({
        pairingEpoch: currentPairingEpoch(),
        originalActionId: "own-a",
        actionId: "own-b",
        receipt: {
          actionId: "own-b",
          sessionId: SID,
          generation: 3,
          kind: "send",
          state: "accepted",
          delivery: "accepted",
          reasonCode: null,
        } as never,
        queued: false,
      })
    ).toBe(true);
    expect(store.get(KEY).draft).toBe("");
  });

  it("standalone（local 键）ZCode 无核对身份：不授予写权", async () => {
    const localKey = workspaceKey("local", { agentType: "zcode", id: SID });
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, localKey);
    const result = await binding.claimPersistent({
      actionId: "local-zcode",
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight",
      payload: "local",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
    });
    expect(result.kind).toBe("rejected");
  });

  it("冻结主机与键内主机分区不一致：不授予写权", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const result = await binding.claimPersistent({
      actionId: "host-mismatch",
      pairingEpoch: currentPairingEpoch(),
      phase: "in_flight",
      payload: "mismatch",
      draftVersion: 1,
      attachmentIds: [],
      createdAt: Date.now(),
      zcodeVerify: { expectedHostId: "other-host", sessionId: SID, generation: 3, mode: "send" },
      target: { hostId: "other-host", sessionId: SID, generation: 3 },
    });
    expect(result.kind).toBe("rejected");
  });

  it("旧库 A 受理留墓碑后，B 进入只读核对（零 POST），B 收敛后才解锁", async () => {
    const LEGACY_DB_2 = "tuvis-mobile-send-slot-legacy-t05c";
    const seed = (dbName: string, actionId: string) =>
      new Promise<void>((resolve) => {
        const open = indexedDB.open(dbName);
        open.onupgradeneeded = () => {
          if (!open.result.objectStoreNames.contains("slots"))
            open.result.createObjectStore("slots", { keyPath: "key" });
        };
        open.onerror = () => resolve();
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("slots", "readwrite");
          tx.objectStore("slots").put(legacyRecord(actionId));
          tx.oncomplete = () => {
            db.close();
            resolve();
          };
          tx.onabort = () => {
            db.close();
            resolve();
          };
        };
      });
    await seed(LEGACY_DB, "legacy-a");
    await seed(LEGACY_DB_2, "legacy-b");
    try {
      const storeA = createWorkspaceStore();
      const bindingA = bindWorkspaceSend(storeA, KEY);
      // 先让导入的 A 进入已受理终态（同 ID 墓碑）。B 是不同 ID 的旧动作，仍在
      // orphans 里等只读核对。
      expect(await bindingA.releasePersistent(currentPairingEpoch(), "legacy-a", "confirmed")).toBe(
        true
      );
      expect(await storeA.peekPersistentSend(KEY)).toMatchObject({
        actionId: "legacy-a",
        phase: "settled",
      });
      await reopenPersistentSendSlotForTests();
      const storeB = createWorkspaceStore();
      const bindingB = bindWorkspaceSend(storeB, KEY);
      // 新页面挂载：A 的墓碑保留，同时把 B 恢复成待核对（只读、零 POST）。
      expect(await storeB.hydratePersistentSend(KEY)).toMatchObject({ actionId: "legacy-b" });
      const guarded = await bindingB.claimPersistent(pendingFor("new-b"));
      expect(guarded.kind).toBe("pending_original");
      if (guarded.kind === "pending_original") {
        expect(guarded.record.actionId).toBe("legacy-b");
        expect(guarded.record.verify).toMatchObject({ mode: "send", generation: 3 });
      }
      // B 收敛（宿主终态核对后按原 ID 结算）→ 该键解锁。
      expect(bindingB.settle(currentPairingEpoch(), "legacy-b", "confirmed")).toBe(true);
      expect(storeB.get(KEY).pendingSend).toBeNull();
      await bindingB.releasePersistent(currentPairingEpoch(), "legacy-b", "confirmed");
      // 孤儿已删除、槽里只剩 A 的墓碑：hydrate 无未决可恢复。
      expect(await storeB.hydratePersistentSend(KEY)).toBeNull();
      expect(storeB.get(KEY).pendingSend).toBeNull();
      const unlocked = await bindingB.claimPersistent(pendingFor("new-after-b", "next"));
      expect(unlocked.kind).toBe("ok");
      expect(await storeB.peekPersistentSend(KEY)).toMatchObject({ actionId: "new-after-b" });
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_DB_2);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("持久 A→B→B 终态：重开不恢复未决，只留 B 墓碑", async () => {
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const claimed = await binding.claimPersistent(pendingFor("chain-a"));
    expect(claimed.kind).toBe("ok");
    const replaced = await binding.replacePersistentAction(currentPairingEpoch(), "chain-a", {
      actionId: "chain-b",
      target: { hostId: "host", sessionId: SID, generation: 4 },
      verify: { hostId: "host", sessionId: SID, generation: 4, mode: "send" },
    });
    expect(replaced).toBe("replaced");
    expect(
      binding.transfer(currentPairingEpoch(), "chain-a", {
        actionId: "chain-b",
        pairingEpoch: currentPairingEpoch(),
        phase: "unknown",
        resumedFrom: "chain-a",
        payload: "payload",
        draftVersion: store.get(KEY).draftVersion,
        attachmentIds: [],
        createdAt: Date.now(),
      })
    ).toBe(true);
    expect(
      binding.settleSuccessor({
        pairingEpoch: currentPairingEpoch(),
        originalActionId: "chain-a",
        actionId: "chain-b",
        receipt: {
          actionId: "chain-b",
          sessionId: SID,
          generation: 4,
          kind: "send",
          state: "accepted",
          delivery: "accepted",
          reasonCode: null,
        } as never,
        queued: false,
      })
    ).toBe(true);
    // 持久身份已替换为 B：终态按 B 结算，重开只看到 B 的墓碑。
    expect(await store.peekPersistentSend(KEY)).toMatchObject({
      actionId: "chain-b",
      phase: "settled",
    });
    await reopenPersistentSendSlotForTests();
    const reopened = createWorkspaceStore();
    expect(await reopened.hydratePersistentSend(KEY)).toBeNull();
    expect(await reopened.peekPersistentSend(KEY)).toMatchObject({
      actionId: "chain-b",
      phase: "settled",
    });
  });

  it("页面能核对迁移冲突的 B：A 墓碑保留、B 按原 ID 收敛后解锁（零 POST）", async () => {
    const LEGACY_DB_2 = "tuvis-mobile-send-slot-legacy-t05d";
    const seed = (dbName: string, actionId: string) =>
      new Promise<void>((resolve) => {
        const open = indexedDB.open(dbName);
        open.onupgradeneeded = () => {
          if (!open.result.objectStoreNames.contains("slots"))
            open.result.createObjectStore("slots", { keyPath: "key" });
        };
        open.onerror = () => resolve();
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("slots", "readwrite");
          tx.objectStore("slots").put(legacyRecord(actionId));
          tx.oncomplete = () => {
            db.close();
            resolve();
          };
          tx.onabort = () => {
            db.close();
            resolve();
          };
        };
      });
    await seed(LEGACY_DB, "legacy-a");
    await seed(LEGACY_DB_2, "legacy-b");
    const posts: string[] = [];
    const verifyIds: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
        const method = init?.method ?? "GET";
        if (url.pathname === ZCODE_CONNECTION_PATH)
          return json({ state: "paired", generation: 3, reasonCode: null, deviceLabel: "t" });
        if (url.pathname === ZCODE_SESSION_PATH)
          return json({
            sessionId: SID,
            generation: 3,
            revision: 1,
            ready: true,
            pending: [],
            control: { activeWorks: [] },
            selection: null,
            capabilities: {
              send: { enabled: true, reasonCode: null },
              singleSelect: { enabled: true, reasonCode: null },
              multiSelect: { enabled: true, reasonCode: null },
              freeText: { enabled: true, reasonCode: null },
              interrupt: { enabled: true, reasonCode: null },
              approvalReply: { enabled: true, reasonCode: null },
              model: { enabled: true, reasonCode: null },
              thoughtLevel: { enabled: true, reasonCode: null },
              queueEdit: { enabled: true, reasonCode: null },
              queueNow: { enabled: true, reasonCode: null },
              queueResume: { enabled: true, reasonCode: null },
              mode: { enabled: true, reasonCode: null },
            },
          });
        if (url.pathname === ZCODE_LOCAL_QUEUE_PATH)
          return json({
            sessionId: SID,
            version: 1,
            autoDrain: true,
            pauseReason: null,
            items: [],
            recoverableEdits: [],
          });
        if (url.pathname.includes("/official-control"))
          return json({ configState: "missing", url: null });
        if (method === "POST" && url.pathname === ZCODE_ACTIONS_PATH) {
          posts.push(String(JSON.parse(String(init?.body ?? "{}")).actionId));
          throw new TypeError("synthetic network loss");
        }
        if (url.pathname === `${ZCODE_ACTIONS_PATH}/verify/guarded`) {
          const actionId = url.searchParams.get("actionId") ?? "";
          verifyIds.push(actionId);
          // 宿主对 B 有终态（accepted）；A 不在本页核对。
          return json(
            actionId === "legacy-b"
              ? {
                  actionId,
                  sessionId: SID,
                  generation: 3,
                  kind: "send",
                  state: "accepted",
                  reasonCode: null,
                }
              : { error: "no_session" },
            200
          );
        }
        throw new Error(`unexpected fetch ${method} ${url.pathname}`);
      })
    );
    try {
      // 先用一个前页把 A 结算成墓碑（同 ID）。
      const storeA = createWorkspaceStore();
      const bindingA = bindWorkspaceSend(storeA, KEY);
      expect(await bindingA.releasePersistent(currentPairingEpoch(), "legacy-a", "confirmed")).toBe(
        true
      );
      // 页面挂载：hydrate 恢复 B（只读），自动核对 GET 到宿主终态 → 结算 B。
      const storePage = createWorkspaceStore();
      render(<Panel store={storePage} />);
      await waitFor(() => expect(verifyIds).toContain("legacy-b"));
      await waitFor(() => expect(storePage.get(KEY).pendingSend).toBeNull());
      // 全程零 POST；B 收敛后该键解锁（A 的墓碑仍在）。
      expect(posts).toHaveLength(0);
      expect(await storePage.peekPersistentSend(KEY)).toMatchObject({
        actionId: "legacy-a",
        phase: "settled",
      });
      const binding = bindWorkspaceSend(storePage, KEY);
      expect((await binding.claimPersistent(pendingFor("page-after-b"))).kind).toBe("ok");
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_DB_2);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("B 确实存在但孤儿读失败：发送入口零 POST（不按空槽放行）", async () => {
    const LEGACY_DB_2 = "tuvis-mobile-send-slot-legacy-t05e";
    const seed = (dbName: string, actionId: string) =>
      new Promise<void>((resolve) => {
        const open = indexedDB.open(dbName);
        open.onupgradeneeded = () => {
          if (!open.result.objectStoreNames.contains("slots"))
            open.result.createObjectStore("slots", { keyPath: "key" });
        };
        open.onerror = () => resolve();
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("slots", "readwrite");
          tx.objectStore("slots").put(legacyRecord(actionId));
          tx.oncomplete = () => {
            db.close();
            resolve();
          };
          tx.onabort = () => {
            db.close();
            resolve();
          };
        };
      });
    await seed(LEGACY_DB, "legacy-a");
    await seed(LEGACY_DB_2, "legacy-b");
    const writes = installServer(false);
    try {
      // 先把 A 结算成墓碑（否则新认领本就会被 A 的未决挡住，测不出「读失败被
      // 当空槽」这一层）。
      const setupStore = createWorkspaceStore();
      const setupBinding = bindWorkspaceSend(setupStore, KEY);
      expect(
        await setupBinding.releasePersistent(currentPairingEpoch(), "legacy-a", "confirmed")
      ).toBe(true);
      // 孤儿读取失败：A 墓碑 + 未核对的 B 仍在，但读不到 → 必须拒绝（零 POST）。
      const getAll = IDBIndex.prototype.getAll;
      const spy = vi.spyOn(IDBIndex.prototype, "getAll").mockImplementation(function (
        this: IDBIndex,
        ...args: unknown[]
      ) {
        if (this.objectStore.name === "orphans") throw new Error("synthetic orphan read failure");
        return getAll.apply(this, args as never);
      });
      try {
        const tab = newTab();
        await within(tab.view.container).findByTestId("zcode-send");
        await flush();
        fireEvent.click(tab.button());
        await flush();
        expect(writes).toHaveLength(0);
        expect(within(tab.view.container).getByTestId("zcode-send-slot-error")).toBeVisible();
      } finally {
        spy.mockRestore();
      }
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_DB_2);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("三个旧库 A/B/C 依次只读核对（期间零新写），全部收敛后解锁", async () => {
    const LEGACY_B = "tuvis-mobile-send-slot-legacy-t05f";
    const LEGACY_C = "tuvis-mobile-send-slot-legacy-t05g";
    const seed = (dbName: string, actionId: string) =>
      new Promise<void>((resolve) => {
        const open = indexedDB.open(dbName);
        open.onupgradeneeded = () => {
          if (!open.result.objectStoreNames.contains("slots"))
            open.result.createObjectStore("slots", { keyPath: "key" });
        };
        open.onerror = () => resolve();
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("slots", "readwrite");
          tx.objectStore("slots").put(legacyRecord(actionId));
          tx.oncomplete = () => {
            db.close();
            resolve();
          };
          tx.onabort = () => {
            db.close();
            resolve();
          };
        };
      });
    await seed(LEGACY_DB, "legacy-a");
    await seed(LEGACY_B, "legacy-b");
    await seed(LEGACY_C, "legacy-c");
    try {
      const store = createWorkspaceStore();
      const binding = bindWorkspaceSend(store, KEY);
      // A 在正式槽、B/C 在孤儿：认领必须依次只读核对，期间一次都不许写。
      const first = await binding.claimPersistent(pendingFor("new-1"));
      expect(first.kind).toBe("pending_original");
      if (first.kind === "pending_original") expect(first.record.actionId).toBe("legacy-b");
      expect(binding.settle(currentPairingEpoch(), "legacy-b", "not_sent")).toBe(true);
      await binding.releasePersistent(currentPairingEpoch(), "legacy-b", "not_sent");
      // **结算 B → 重开页面 → 自动恢复下一条**（提示不能被外层提前清掉）：
      // 该目标仍有 A/C 未决，hydrate 必须返回其中一条而不是 null。
      await reopenPersistentSendSlotForTests();
      const store2 = createWorkspaceStore();
      const hydrated2 = await store2.hydratePersistentSend(KEY);
      expect(hydrated2).not.toBeNull();
      expect(["legacy-a", "legacy-c"]).toContain(hydrated2?.actionId);
      const binding2 = bindWorkspaceSend(store2, KEY);
      const second = await binding2.claimPersistent(pendingFor("new-2"));
      expect(second.kind).toBe("pending_original");
      const secondId = second.kind === "pending_original" ? second.record.actionId : "";
      expect(["legacy-a", "legacy-c"]).toContain(secondId);
      expect(binding2.settle(currentPairingEpoch(), secondId, "not_sent")).toBe(true);
      await binding2.releasePersistent(currentPairingEpoch(), secondId, "not_sent");
      // 再重开：剩下的最后一条仍会自动恢复。
      await reopenPersistentSendSlotForTests();
      const store3 = createWorkspaceStore();
      const hydrated3 = await store3.hydratePersistentSend(KEY);
      expect(hydrated3).not.toBeNull();
      expect(hydrated3?.actionId).not.toBe(secondId);
      const binding3 = bindWorkspaceSend(store3, KEY);
      const third = await binding3.claimPersistent(pendingFor("new-3"));
      expect(third.kind).toBe("pending_original");
      const thirdId = third.kind === "pending_original" ? third.record.actionId : "";
      expect(thirdId).not.toBe(secondId);
      expect(binding3.settle(currentPairingEpoch(), thirdId, "not_sent")).toBe(true);
      await binding3.releasePersistent(currentPairingEpoch(), thirdId, "not_sent");
      // 三个旧动作全部收敛 → 新认领才放行。
      const unlocked = await binding3.claimPersistent(pendingFor("new-4"));
      expect(unlocked.kind).toBe("ok");
    } finally {
      for (const name of [LEGACY_B, LEGACY_C]) {
        await new Promise<void>((resolve) => {
          const request = indexedDB.deleteDatabase(name);
          request.onsuccess = request.onerror = request.onblocked = () => resolve();
        });
      }
    }
  });

  /** 直接读固定库的 v4 店（升级结果取证：孤儿键形态 + 迁移日志是否保留）。 */
  async function readFixedDatabaseStores(): Promise<{
    orphanIds: string[];
    journals: Array<{ id: string; status: string }>;
  }> {
    const db = await new Promise<IDBDatabase>((resolve, reject) => {
      const open = indexedDB.open("tuvis-mobile-send-slot");
      open.onsuccess = () => resolve(open.result);
      open.onerror = () => reject(open.error);
    });
    try {
      const readStore = (name: string) =>
        new Promise<unknown[]>((resolve, reject) => {
          const tx = db.transaction(name, "readonly");
          const request = tx.objectStore(name).getAll();
          request.onsuccess = () => resolve(request.result as unknown[]);
          request.onerror = () => reject(request.error);
        });
      const [orphans, meta] = await Promise.all([readStore("orphans"), readStore("meta")]);
      return {
        orphanIds: orphans
          .map((entry) => (entry as { id?: unknown }).id)
          .filter((id): id is string => typeof id === "string")
          .sort(),
        journals: meta
          .map((entry) => entry as { id?: unknown; status?: unknown })
          .filter(
            (entry): entry is { id: string; status: string } =>
              typeof entry.id === "string" &&
              entry.id.startsWith("migration:") &&
              typeof entry.status === "string"
          )
          .map((entry) => ({ id: entry.id, status: entry.status })),
      };
    } finally {
      db.close();
    }
  }

  async function seedV3Database(
    fixedName: string,
    options: {
      slots: Record<string, unknown>[];
      orphans: Record<string, unknown>[];
      journalNames: string[];
      mergedIds: string[];
    }
  ): Promise<void> {
    await new Promise<void>((resolve) => {
      const open = indexedDB.open(fixedName, 3);
      open.onupgradeneeded = () => {
        const db = open.result;
        if (!db.objectStoreNames.contains("slots"))
          db.createObjectStore("slots", { keyPath: "key" });
        if (!db.objectStoreNames.contains("meta")) db.createObjectStore("meta", { keyPath: "id" });
        if (!db.objectStoreNames.contains("orphans"))
          db.createObjectStore("orphans", { keyPath: "key" });
      };
      open.onerror = () => resolve();
      open.onsuccess = () => {
        const db = open.result;
        const tx = db.transaction(["slots", "meta", "orphans"], "readwrite");
        for (const record of options.slots) tx.objectStore("slots").put(record);
        for (const record of options.orphans) tx.objectStore("orphans").put(record);
        for (const legacyName of options.journalNames) {
          tx.objectStore("meta").put({
            id: `migration:v1:${legacyName}`,
            status: "complete",
            mergedIds: [...options.mergedIds],
            pending: [],
            at: 1,
          });
        }
        tx.oncomplete = () => {
          db.close();
          resolve();
        };
        tx.onabort = () => {
          db.close();
          resolve();
        };
      };
    });
  }

  it("v3→v4 升级：现存孤儿搬到 id 主键店、迁移日志保留（结算后重开不重导入）", async () => {
    const LEGACY_B = "tuvis-mobile-send-slot-legacy-t05h";
    const FIXED = "tuvis-mobile-send-slot";
    await seedLegacySlot(legacyRecord("legacy-a"));
    await new Promise<void>((resolve) => {
      const open = indexedDB.open(LEGACY_B);
      open.onupgradeneeded = () => {
        if (!open.result.objectStoreNames.contains("slots"))
          open.result.createObjectStore("slots", { keyPath: "key" });
      };
      open.onerror = () => resolve();
      open.onsuccess = () => {
        const db = open.result;
        const tx = db.transaction("slots", "readwrite");
        tx.objectStore("slots").put(legacyRecord("legacy-b"));
        tx.oncomplete = () => {
          db.close();
          resolve();
        };
        tx.onabort = () => {
          db.close();
          resolve();
        };
      };
    });
    // v3 形态：固定库里有 A 墓碑、B 孤儿（旧 keyPath "key"）、两份 complete 日志。
    await seedV3Database(FIXED, {
      slots: [
        { ...legacyRecord("legacy-a"), phase: "settled", claimant: "", settledAt: Date.now() },
      ],
      orphans: [{ ...legacyRecord("legacy-b"), phase: "unknown" }],
      journalNames: [LEGACY_DB, LEGACY_B],
      mergedIds: ["legacy-a", "legacy-b"],
    });
    const writes = installServer(false);
    try {
      // 首次访问触发 v4 升级：B 必须原样出现在新主键孤儿里（不是靠旧库重新归并），
      // 日志不得清空（清空会让已结算删除的 B 在下次重开时复活）。
      const store = createWorkspaceStore();
      const binding = bindWorkspaceSend(store, KEY);
      const claim = await binding.claimPersistent(pendingFor("post-upgrade"));
      expect(claim.kind).toBe("pending_original");
      if (claim.kind === "pending_original") expect(claim.record.actionId).toBe("legacy-b");
      expect(await store.peekPersistentSend(KEY)).toMatchObject({
        actionId: "legacy-a",
        phase: "settled",
      });
      const upgraded = await readFixedDatabaseStores();
      expect(upgraded.orphanIds).toEqual([`${KEY}\u0000legacy-b`]);
      expect(upgraded.journals).toEqual(
        expect.arrayContaining([
          { id: `migration:v1:${LEGACY_DB}`, status: "complete" },
          { id: `migration:v1:${LEGACY_B}`, status: "complete" },
        ])
      );
      // 结算 B（确证零写）→ 删除孤儿 → 重开页面：日志仍在 ⇒ 旧库不再重导入。
      expect(await binding.releasePersistent(currentPairingEpoch(), "legacy-b", "not_sent")).toBe(
        true
      );
      // 槽里只剩 A 的墓碑（B 是孤儿，已删除）；重开页面不得把 B 从旧库再导入。
      expect(await store.peekPersistentSend(KEY)).toMatchObject({
        actionId: "legacy-a",
        phase: "settled",
      });
      await reopenPersistentSendSlotForTests();
      const pageStore = createWorkspaceStore();
      const pageBinding = bindWorkspaceSend(pageStore, KEY);
      expect(await pageStore.hydratePersistentSend(KEY)).toBeNull();
      const next = await pageBinding.claimPersistent(pendingFor("after-b"));
      expect(next.kind).not.toBe("pending_original");
      const afterReopen = await readFixedDatabaseStores();
      expect(afterReopen.orphanIds).toEqual([]);
      expect(afterReopen.journals).toEqual(
        expect.arrayContaining([
          { id: `migration:v1:${LEGACY_DB}`, status: "complete" },
          { id: `migration:v1:${LEGACY_B}`, status: "complete" },
        ])
      );
      expect(writes).toHaveLength(0);
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_B);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("v3→v4 升级：v3 中已结算并删除的 B 不被旧库重导入（不复活）", async () => {
    const LEGACY_B = "tuvis-mobile-send-slot-legacy-t05i";
    const FIXED = "tuvis-mobile-send-slot";
    // 旧库里 B 仍是未决形态（v3 时被归并过、随后在固定库结算并删除）。
    await new Promise<void>((resolve) => {
      const open = indexedDB.open(LEGACY_B);
      open.onupgradeneeded = () => open.result.createObjectStore("slots", { keyPath: "key" });
      open.onerror = () => resolve();
      open.onsuccess = () => {
        const db = open.result;
        const tx = db.transaction("slots", "readwrite");
        tx.objectStore("slots").put(legacyRecord("legacy-b"));
        tx.oncomplete = () => {
          db.close();
          resolve();
        };
        tx.onabort = () => {
          db.close();
          resolve();
        };
      };
    });
    // v3 固定库：只有 A 墓碑，没有 B 孤儿；日志证明 B 已归并（随后被结算删除）。
    await seedV3Database(FIXED, {
      slots: [
        { ...legacyRecord("legacy-a"), phase: "settled", claimant: "", settledAt: Date.now() },
      ],
      orphans: [],
      journalNames: [LEGACY_B],
      mergedIds: ["legacy-a", "legacy-b"],
    });
    try {
      const store = createWorkspaceStore();
      const binding = bindWorkspaceSend(store, KEY);
      // 升级保留日志 ⇒ 本次打开不再归并旧库：B 不得以任何形式出现。
      expect(await store.hydratePersistentSend(KEY)).toBeNull();
      const claim = await binding.claimPersistent(pendingFor("post-upgrade"));
      expect(claim.kind).toBe("ok");
      expect(await store.peekPersistentSend(KEY)).toMatchObject({ actionId: "post-upgrade" });
    } finally {
      await new Promise<void>((resolve) => {
        const request = indexedDB.deleteDatabase(LEGACY_B);
        request.onsuccess = request.onerror = request.onblocked = () => resolve();
      });
    }
  });

  it("结算事务回滚时不清恢复提示：刷新仍能恢复未决动作", async () => {
    const hintKey = `tuvis.mobile.slot.hint.v1:${encodeURIComponent(KEY)}`;
    const store = createWorkspaceStore();
    const binding = bindWorkspaceSend(store, KEY);
    const claim = await binding.claimPersistent(pendingFor("rollback-a"));
    expect(claim.kind).toBe("ok");
    expect(window.localStorage.getItem(hintKey)).toBe("1");
    // 强制结算事务在写墓碑时 abort（模拟配额/底层写失败）。
    const originalPut = IDBObjectStore.prototype.put;
    const spy = vi.spyOn(IDBObjectStore.prototype, "put").mockImplementation(function (
      this: IDBObjectStore,
      ...args: unknown[]
    ) {
      if (this.name === "slots") {
        this.transaction.abort();
        return { onsuccess: null, onerror: null } as unknown as IDBRequest;
      }
      return originalPut.apply(this, args as [unknown, IDBValidKey]);
    });
    try {
      const released = await binding.releasePersistent(
        currentPairingEpoch(),
        "rollback-a",
        "confirmed"
      );
      await flush();
      expect(released).toBe(false);
      // 回滚 ⇒ 提示保留、记录仍未决（下次挂载会重新读权威槽）。
      expect(window.localStorage.getItem(hintKey)).toBe("1");
      expect(await store.peekPersistentSend(KEY)).toMatchObject({
        actionId: "rollback-a",
        phase: "in_flight",
      });
    } finally {
      spy.mockRestore();
    }
    // 正常提交后才清提示。
    expect(await binding.releasePersistent(currentPairingEpoch(), "rollback-a", "confirmed")).toBe(
      true
    );
    expect(window.localStorage.getItem(hintKey)).toBeNull();
    expect(await store.peekPersistentSend(KEY)).toMatchObject({
      actionId: "rollback-a",
      phase: "settled",
    });
  });
});
