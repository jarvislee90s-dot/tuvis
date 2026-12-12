import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type WorkspaceStore,
} from "@/mobile/workspace-state";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import { currentPairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";
import type { PendingAttachment } from "@/mobile/attachments";

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;
const queuePath = "/m/api/v1/zcode/local-queue";
const actionPath = "/m/api/v1/zcode/actions";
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
const json = (value: unknown) =>
  new Response(JSON.stringify(value), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

const KEY = "receipt-edge-workspace";

function Panel({ store }: { store: WorkspaceStore }) {
  const subscribe = useCallback((notify: () => void) => store.subscribe(KEY, notify), [store]);
  const snapshot = useCallback(() => store.get(KEY), [store]);
  const state = useSyncExternalStore(subscribe, snapshot);
  const binding = useMemo(() => bindWorkspaceSend(store, KEY), [store]);
  return (
    <ZcodeControlPanel
      sessionId={SID}
      projectPath="/tmp"
      expectedHostId="receipt-edge-host"
      draftText={state.draft}
      draftVersion={state.draftVersion}
      onDraftTextChange={(value) => store.setDraft(KEY, value)}
      onClearSubmittedDraft={(version) => store.clearDraftIfVersion(KEY, version)}
      attachments={state.attachments}
      attachmentStoreIdentity={store}
      onAttachmentsChange={(value) => store.setAttachments(KEY, value)}
      pendingSend={state.pendingSend}
      workspaceSendBinding={binding}
    />
  );
}

function initialAttachments(): PendingAttachment[] {
  return [
    {
      id: "original",
      name: "original.txt",
      isImage: false,
      status: "ready",
      path: "/tmp/original.txt",
      zcodeOwner: { pairingEpoch: currentPairingEpoch(), sessionId: SID, projectPath: "/tmp" },
    },
  ];
}

function setup(
  running: boolean,
  respond: (url: string, body: Record<string, unknown>) => Response
) {
  const writes: Array<{ url: string; body: Record<string, unknown> }> = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/m/api/v1/zcode/connection")
        return json({ state: "paired", generation: GEN, reasonCode: null, deviceLabel: "test" });
      if (url.startsWith("/m/api/v1/zcode/session?"))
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
        });
      if (url.startsWith(`${queuePath}?`))
        return json({
          sessionId: SID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      if (url.includes("/official-control")) return json({ configState: "missing", url: null });
      if ((url === actionPath || url === `${queuePath}/enqueue`) && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        writes.push({ url, body });
        return respond(url, body);
      }
      throw new Error(`unexpected fetch ${url}`);
    })
  );
  const store = createWorkspaceStore();
  store.setDraft(KEY, "原始草稿");
  store.setAttachments(KEY, initialAttachments());
  render(<Panel store={store} />);
  return { writes, store };
}

async function send() {
  const button = await screen.findByTestId("zcode-send");
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
}

function expectOriginal() {
  expect(screen.getByTestId("zcode-draft")).toHaveValue("原始草稿");
  expect(screen.getByTestId("zcode-attachment")).toHaveAttribute("data-status", "ready");
}

beforeEach(() => {
  vi.stubGlobal("EventSource", undefined);
  installConfirmedTarget({ hostId: "receipt-edge-host", sessions: [[SID, "zcode"]] });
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

describe("ZCode 回执边界", () => {
  it("入队 2xx 非 JSON 后保留 requestId 与原稿附件，只能待核对", async () => {
    const { writes, store } = setup(true, () => new Response("not-json", { status: 200 }));
    await send();
    await waitFor(() =>
      expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
        "data-reason-code",
        "unknown"
      )
    );
    expectOriginal();
    expect(writes).toHaveLength(1);
    expect(writes[0].body.requestId).toEqual(expect.any(String));
    expect(writes[0].body.draft).toMatchObject({
      text: "原始草稿",
      attachments: [{ path: "/tmp/original.txt" }],
    });
    expect(store.get(KEY).pendingSend).toMatchObject({
      actionId: writes[0].body.requestId,
      phase: "unknown",
      zcodeQueue: { sessionId: SID, draft: writes[0].body.draft },
    });
    expect(screen.getByTestId("zcode-send-pending")).toBeVisible();
    expect(screen.getByTestId("zcode-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("zcode-send"));
    expect(writes).toHaveLength(1);
    expectOriginal();
  });

  it("accepted 带 write_unknown 原因码时保留原稿附件并报告未知", async () => {
    const { writes } = setup(false, (_url, body) =>
      json({
        actionId: body.actionId,
        sessionId: SID,
        generation: GEN,
        state: "accepted",
        reasonCode: "write_unknown",
      })
    );
    await send();
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0].body.action).toMatchObject({
      text: expect.stringContaining("/tmp/original.txt"),
    });
    await waitFor(() =>
      expect(screen.getByTestId("zcode-control-reason")).toHaveAttribute(
        "data-reason-code",
        "unknown"
      )
    );
    expectOriginal();
  });

  it("入队 position 超出 u32 时保留原稿附件并报告未知", async () => {
    const { writes } = setup(true, () =>
      json({ itemId: "item", itemVersion: 1, queueVersion: 2, position: 4294967296 })
    );
    await send();
    await waitFor(() => expect(writes).toHaveLength(1));
    await waitFor(() =>
      expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
        "data-reason-code",
        "unknown"
      )
    );
    expectOriginal();
  });
});
