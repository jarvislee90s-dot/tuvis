import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import type { PendingAttachment } from "@/mobile/attachments";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import { MockEventSource } from "./eventSourceMock";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
  type CapabilityView,
  type SessionView,
} from "@/lib/api/zcodeControl";

const SID = "session_0000000000000000000000000000000e";
const GEN = 7;
const flag = { enabled: true, reasonCode: null };
const capabilities: CapabilityView = {
  send: flag,
  singleSelect: flag,
  multiSelect: flag,
  freeText: flag,
  interrupt: flag,
  approvalReply: flag,
  model: flag,
  thoughtLevel: flag,
};
const session: SessionView = {
  sessionId: SID,
  generation: GEN,
  revision: 12,
  ready: true,
  pending: [],
  control: { activeWorks: [] },
  selection: null,
  capabilities,
  queue: { known: true, paused: false, items: [{ inputId: "queue_a", text: "held", position: 0 }] },
  inputRouting: { mode: "choice", reasonCode: "heldQueueDispositionRequired" },
};
const storeA = {};
const storeB = {};

function json(value: unknown) {
  return new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });
}

function installServer() {
  const writes: { url: string; body: unknown }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (method !== "GET") {
        const body = init?.body ? JSON.parse(String(init.body)) : null;
        writes.push({ url, body });
        if (url === ZCODE_ACTIONS_PATH) {
          return json({
            actionId: body.actionId,
            sessionId: SID,
            generation: GEN,
            state: "accepted",
            reasonCode: null,
          });
        }
        return json({});
      }
      if (url === ZCODE_CONNECTION_PATH)
        return json({
          state: "paired",
          generation: GEN,
          reasonCode: null,
          deviceLabel: "Synthetic",
        });
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session);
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
      throw new Error(`unexpected fetch: ${method} ${url}`);
    })
  );
  return writes;
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  window.localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function openChoice() {
  fireEvent.change(await screen.findByTestId("zcode-draft"), { target: { value: "待发送内容" } });
  await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("zcode-send"));
  await screen.findByTestId("zcode-held-queue-dialog");
}

describe("旧确认绑定打开时可见的发送内容与队列", () => {
  it.each(["zcode-held-queue-keep", "zcode-held-queue-clear"])(
    "草稿变化后 %s 不得发送新草稿",
    async (button) => {
      const writes = installServer();
      render(
        <ZcodeControlPanel
          sessionId={SID}
          projectPath="/project/a"
          attachmentStoreIdentity={storeA}
        />
      );
      await openChoice();
      const oldConfirm = screen.getByTestId(button);
      fireEvent.change(screen.getByTestId("zcode-draft"), {
        target: { value: "确认后修改的新草稿" },
      });
      expect(screen.getByTestId("zcode-draft")).toHaveValue("确认后修改的新草稿");
      fireEvent.click(oldConfirm);
      await act(async () => {});
      expect(writes).toEqual([]);
    }
  );

  it.each(["zcode-held-queue-keep", "zcode-held-queue-clear"])(
    "附件变化后 %s 不得发送新附件",
    async (button) => {
      const writes = installServer();
      const newAttachment: PendingAttachment = {
        id: "new-file",
        name: "new.txt",
        isImage: false,
        status: "ready",
        path: "/project/a/new.txt",
        zcodeOwner: {
          pairingEpoch: currentPairingEpoch(),
          sessionId: SID,
          projectPath: "/project/a",
        },
      };
      const panel = (attachments: PendingAttachment[]) => (
        <ZcodeControlPanel
          sessionId={SID}
          projectPath="/project/a"
          attachmentStoreIdentity={storeA}
          attachments={attachments}
          onAttachmentsChange={() => {}}
        />
      );
      const view = render(panel([]));
      await openChoice();
      const oldConfirm = screen.getByTestId(button);
      view.rerender(panel([newAttachment]));
      expect(await screen.findByTestId("zcode-attachment")).toHaveTextContent("new.txt");
      fireEvent.click(oldConfirm);
      await act(async () => {});
      expect(writes).toEqual([]);
    }
  );

  it.each(["zcode-held-queue-keep", "zcode-held-queue-clear"])(
    "可见队列变化后 %s 不得处置新队列",
    async (button) => {
      vi.stubGlobal("EventSource", MockEventSource);
      MockEventSource.reset();
      const writes = installServer();
      render(
        <ZcodeControlPanel
          sessionId={SID}
          projectPath="/project/a"
          attachmentStoreIdentity={storeA}
        />
      );
      await openChoice();
      const oldConfirm = screen.getByTestId(button);
      const next: SessionView = {
        ...session,
        revision: 13,
        queue: {
          known: true,
          paused: false,
          items: [{ inputId: "queue_b", text: "new held item", position: 0 }],
        },
      };
      await act(async () => {
        MockEventSource.latest().emit("session", {
          seq: 13,
          generation: GEN,
          sessionId: SID,
          kind: "session",
          data: next,
        });
      });
      fireEvent.click(screen.getByTestId("zcode-queue-toggle"));
      expect(await screen.findByTestId("zcode-queue-row-queue_b")).toHaveTextContent(
        "new held item"
      );
      fireEvent.click(oldConfirm);
      await act(async () => {});
      expect(writes).toEqual([]);
    }
  );
});

describe("确认期间的代次和异步回执", () => {
  it("草稿 A→B→A 后旧确认不得复活", async () => {
    const writes = installServer();
    render(
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/project/a"
        attachmentStoreIdentity={storeA}
      />
    );
    await openChoice();
    const oldConfirm = screen.getByTestId("zcode-held-queue-clear");
    fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "中途修改" } });
    fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "待发送内容" } });
    fireEvent.click(oldConfirm);
    await act(async () => {});
    expect(writes).toEqual([]);
  });

  it("附件 isImage 变化后旧确认不得使用变化后的附件", async () => {
    const writes = installServer();
    const attachment: PendingAttachment = {
      id: "same",
      name: "same.png",
      isImage: false,
      status: "ready",
      path: "/project/a/same.png",
      zcodeOwner: {
        pairingEpoch: currentPairingEpoch(),
        sessionId: SID,
        projectPath: "/project/a",
      },
    };
    const panel = (isImage: boolean) => (
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/project/a"
        attachmentStoreIdentity={storeA}
        attachments={[{ ...attachment, isImage }]}
        onAttachmentsChange={() => {}}
      />
    );
    const view = render(panel(false));
    await openChoice();
    const oldConfirm = screen.getByTestId("zcode-held-queue-clear");
    view.rerender(panel(true));
    fireEvent.click(oldConfirm);
    await act(async () => {});
    expect(writes).toEqual([]);
  });

  it.each(["running", "local_queue"])("%s 变化后旧确认不得绕过本地待发", async (change) => {
    vi.stubGlobal("EventSource", MockEventSource);
    MockEventSource.reset();
    const writes = installServer();
    render(
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/project/a"
        attachmentStoreIdentity={storeA}
      />
    );
    await openChoice();
    const oldConfirm = screen.getByTestId("zcode-held-queue-clear");
    await act(async () => {
      if (change === "running") {
        const next = {
          ...session,
          revision: 13,
          control: { activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "exec-new" }] },
        };
        MockEventSource.latest().emit("session", {
          seq: 13,
          generation: GEN,
          sessionId: SID,
          kind: "session",
          data: next,
        });
      } else {
        MockEventSource.latest().emit("local_queue", {
          sessionId: SID,
          version: 2,
          autoDrain: true,
          pauseReason: null,
          items: [
            {
              itemId: "local-new",
              itemVersion: 1,
              state: "queued",
              position: 1,
              textPreview: "本地待发",
              hasAttachments: false,
            },
          ],
          recoverableEdits: [],
        });
      }
    });
    if (change === "local_queue")
      expect(await screen.findByTestId("zcode-local-item")).toHaveTextContent("本地待发");
    fireEvent.click(oldConfirm);
    await act(async () => {});
    expect(writes).toEqual([]);
  });

  it("旧 invalid_action 的延迟补拉不得覆盖新确认的草稿快照", async () => {
    const writes: unknown[] = [];
    let sessionReads = 0;
    let releaseRead: ((value: Response) => void) | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === ZCODE_CONNECTION_PATH)
          return json({
            state: "paired",
            generation: GEN,
            reasonCode: null,
            deviceLabel: "Synthetic",
          });
        if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) {
          sessionReads += 1;
          if (sessionReads === 2)
            return await new Promise<Response>((resolve) => {
              releaseRead = resolve;
            });
          return json(session);
        }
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
        if (url === ZCODE_ACTIONS_PATH && init?.method === "POST") {
          writes.push(JSON.parse(String(init.body)));
          return new Response(JSON.stringify({ error: "invalid_action" }), {
            status: 400,
            headers: { "content-type": "application/json" },
          });
        }
        throw new Error(`unexpected fetch: ${url}`);
      })
    );
    render(
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/project/a"
        attachmentStoreIdentity={storeA}
      />
    );
    await openChoice();
    fireEvent.click(screen.getByTestId("zcode-held-queue-keep"));
    await waitFor(() => expect(releaseRead).toBeDefined());
    await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
    fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "新确认草稿" } });
    fireEvent.click(screen.getByTestId("zcode-send"));
    const newConfirm = await screen.findByTestId("zcode-held-queue-clear");
    fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "新确认后的修改" } });
    const refreshed = {
      ...session,
      revision: 13,
      queue: {
        known: true,
        paused: false,
        items: [{ inputId: "queue_b", text: "updated", position: 0 }],
      },
    };
    await act(async () => {
      releaseRead!(json(refreshed));
    });
    fireEvent.click(newConfirm);
    await act(async () => {});
    expect(writes).toHaveLength(1);
  });
});

describe("旧队列处置确认绑定打开时的目标", () => {
  it.each([
    ["目录 A→B", [{ path: "/project/b", store: storeA }]],
    [
      "目录 A→B→A",
      [
        { path: "/project/b", store: storeA },
        { path: "/project/a", store: storeA },
      ],
    ],
    ["附件存储 A→B", [{ path: "/project/a", store: storeB }]],
    [
      "附件存储 A→B→A",
      [
        { path: "/project/a", store: storeB },
        { path: "/project/a", store: storeA },
      ],
    ],
  ])("%s 后旧确认不得写入", async (_name, targets) => {
    const writes = installServer();
    const panel = (path: string, store: object) => (
      <ZcodeControlPanel sessionId={SID} projectPath={path} attachmentStoreIdentity={store} />
    );
    const view = render(panel("/project/a", storeA));
    await openChoice();
    const oldConfirm = screen.getByTestId("zcode-held-queue-clear");
    expect(writes).toEqual([]);
    for (const target of targets) {
      view.rerender(panel(target.path, target.store));
      await act(async () => {});
    }
    // 若弹框已撤销，旧 DOM 按钮也不得保留可触发的操作。
    fireEvent.click(oldConfirm);
    await act(async () => {});
    expect(writes).toEqual([]);
  });

  it.each([
    ["zcode-held-queue-keep", "keepQueueAndSend"],
    ["zcode-held-queue-clear", "clearQueueAndSend"],
  ])("同目标确认 %s 恰好发送一次", async (button, disposition) => {
    const writes = installServer();
    render(
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/project/a"
        attachmentStoreIdentity={storeA}
      />
    );
    await openChoice();
    fireEvent.click(screen.getByTestId(button));
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0]).toMatchObject({
      url: ZCODE_ACTIONS_PATH,
      body: {
        action: {
          kind: "send",
          sessionId: SID,
          generation: GEN,
          heldQueue: { disposition, expectedQueueItemIds: ["queue_a"] },
        },
      },
    });
  });
});
