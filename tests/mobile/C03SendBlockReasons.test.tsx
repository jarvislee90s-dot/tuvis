import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  type SendSlotClaimResult,
} from "@/mobile/workspace-state";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { resetSessionOptionOperationsForTests } from "@/mobile/session-option-operations";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

const SID = "session_0000000000000000000000000000000c";
const HOST = "host-c03-blocks";
const KEY = `https://example.test|${HOST}|zcode:${SID}`;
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
  ].map((key) => [key, { enabled: true, reasonCode: null }])
);

function json(body: unknown) {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

function installReads(writes: Array<{ method: string; path: string }>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      const method = init?.method ?? "GET";
      if (method !== "GET") writes.push({ method, path: url.pathname });
      if (url.pathname === "/m/api/v1/zcode/connection") {
        return json({ state: "paired", generation: 4, reasonCode: null, deviceLabel: "fixture" });
      }
      if (url.pathname === "/m/api/v1/zcode/session") {
        return json({
          sessionId: SID,
          generation: 4,
          revision: 1,
          ready: true,
          pending: [],
          control: { activeWorks: [] },
          selection: null,
          capabilities,
        });
      }
      if (url.pathname === "/m/api/v1/zcode/local-queue") {
        return json({
          sessionId: SID,
          version: 1,
          autoDrain: true,
          pauseReason: null,
          items: [],
          recoverableEdits: [],
        });
      }
      if (url.pathname.includes("official-control"))
        return json({ configState: "missing", url: null });
      throw new Error(`unexpected ${method} ${url.pathname}`);
    })
  );
}

async function renderClaim(kind: "pending_original" | "slot_busy" | "stale_view") {
  const writes: Array<{ method: string; path: string }> = [];
  installReads(writes);
  const store = createWorkspaceStore();
  store.setDraft(KEY, "保留原稿");
  function Panel() {
    const subscribe = useCallback((notify: () => void) => store.subscribe(KEY, notify), [store]);
    const snapshot = useCallback(() => store.get(KEY), [store]);
    const state = useSyncExternalStore(subscribe, snapshot);
    const base = useMemo(() => bindWorkspaceSend(store, KEY), [store]);
    const binding = useMemo(
      () => ({
        ...base,
        claimPersistent: vi.fn(async () => ({ kind, record: {} }) as SendSlotClaimResult),
      }),
      [base]
    );
    return (
      <ZcodeControlPanel
        sessionId={SID}
        projectPath="/tmp"
        expectedHostId={HOST}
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

  render(<Panel />);
  const send = await screen.findByTestId("zcode-send");
  await waitFor(() => expect(send).toBeEnabled());
  fireEvent.click(send);
  await waitFor(() =>
    expect(screen.getByTestId("zcode-send-slot-busy").getAttribute("data-block-reason")).toBe(kind)
  );
  return { store, writes };
}

beforeEach(() => {
  installConfirmedTarget({ hostId: HOST, sessions: [[SID, "zcode"]] });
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

describe("C3 输入区三类发送阻断分别呈现", () => {
  it("pending_original：只提示原动作待核对，不把另一页占用混成同一原因", async () => {
    const { store, writes } = await renderClaim("pending_original");
    expect(screen.getByTestId("zcode-send-slot-busy").textContent).toContain("原动作可能已写");
    expect(screen.getByTestId("zcode-send-slot-busy").textContent).toContain("核对原动作");
    expect(store.get(KEY).draft).toBe("保留原稿");
    expect(writes).toHaveLength(0);
  });

  it("slot_busy：明确另一页面正在发送，不提供虚假的原动作查询", async () => {
    const { store, writes } = await renderClaim("slot_busy");
    expect(screen.getByTestId("zcode-send-slot-busy").textContent).toContain("另一页面正在发送");
    expect(screen.queryByTestId("zcode-send-recheck")).toBeNull();
    expect(store.get(KEY).draft).toBe("保留原稿");
    expect(writes).toHaveLength(0);
  });

  it("stale_view：要求只读刷新，不提示可重试或自动重投", async () => {
    const { store, writes } = await renderClaim("stale_view");
    expect(screen.getByTestId("zcode-send-slot-busy").textContent).toContain("本页状态已过期");
    expect(screen.getByTestId("zcode-send-slot-busy").textContent).toContain("只读刷新");
    expect(screen.queryByTestId("zcode-send-recheck")).toBeNull();
    expect(store.get(KEY).draft).toBe("保留原稿");
    expect(writes).toHaveLength(0);
  });
});
