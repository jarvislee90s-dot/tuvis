import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore, type ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import MessageComposer from "@/mobile/MessageComposer";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";

const SID = "session_0000000000000000000000000000000a";
const HOST = "host-c07-original";
const GEN = 3;
const KEY = `https://example.test|host-c07-original|zcode:${SID}`;
const ACTION = "/m/api/v1/zcode/actions/verify/guarded";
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

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  installConfirmedTarget({
    hostId: "host-c07-original",
    sessions: [
      [SID, "zcode"],
      ["sess-1", "claude"],
    ],
  });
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

type RecentUserMessage = { id?: string; seq?: number; content: string };

function composerWithMessages(recentUserMessages: readonly RecentUserMessage[]) {
  const props: ComponentProps<typeof MessageComposer> & {
    recentUserMessages: readonly RecentUserMessage[];
  } = {
    session: { id: "sess-1" },
    recentUserMessages,
  };
  return <MessageComposer {...props} />;
}

function installSubmittedFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const path = new URL(String(input), "http://localhost").pathname;
      if (path.endsWith("/session-send-info"))
        return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
      if (/\/session-send(?:\/guarded)?$/.test(path)) return json({ status: "submitted" });
      if (path.endsWith("/session-queue")) return json({ items: [] });
      if (path.endsWith("/session-question") || path.endsWith("/session-approve-options"))
        return json({ available: false, questions: [] });
      if (path.endsWith("/channel"))
        return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      throw new Error(`unexpected ${path}`);
    })
  );
}

describe("B2.4 submitted late reconciliation", () => {
  it("保留未编辑草稿直到匹配用户消息晚到后清稿并确认", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    expect(input).toHaveValue("first msg");
    view.rerender(composerWithMessages([{ seq: 1, content: "first msg" }]));
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument();
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("用户编辑新草稿后晚到确认消退旧提示并保留新内容", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "second draft" } });
    view.rerender(composerWithMessages([{ seq: 1, content: "first msg" }]));
    await waitFor(() =>
      expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument()
    );
    expect(input).toHaveValue("second draft");
  });
});

describe("C08 delayed send acknowledgement", () => {
  it.each(["accepted", "lost"] as const)("12 秒后 %s 仍按原 ID 结算", async (outcome) => {
    const post = deferred();
    let actionId = "";
    const verifies: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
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
            control: { activeWorks: [] },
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
        if (url.pathname === "/m/api/v1/zcode/actions" && init?.method === "POST") {
          actionId = JSON.parse(String(init.body)).actionId;
          return post.promise;
        }
        if (url.pathname === ACTION) {
          verifies.push(url.searchParams.get("actionId") ?? "");
          return json(accepted("send", actionId));
        }
        throw new Error(`unexpected ${url.pathname}`);
      })
    );
    const store = createWorkspaceStore();
    store.setDraft(KEY, "原稿");
    render(<Panel store={store} />);
    const button = await screen.findByTestId("zcode-send");
    await waitFor(() => expect(button).toBeEnabled());
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      fireEvent.click(button);
      await waitFor(() => expect(actionId).not.toBe(""));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(12_000);
      });
      expect(store.get(KEY).pendingSend).toMatchObject({ actionId });
      await act(async () => {
        post.resolve(
          outcome === "accepted"
            ? json(accepted("send", actionId))
            : new Response("lost", { status: 503 })
        );
      });
      if (outcome === "lost") {
        await waitFor(() => expect(verifies).toContain(actionId));
      }
      await waitFor(() => expect(store.get(KEY).pendingSend).toBeNull());
      expect(store.get(KEY).draft).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });
});
