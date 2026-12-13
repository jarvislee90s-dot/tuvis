import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
  type CapabilityView,
  type QueueOperationView,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { pinZhNavigator } from "./pinZhNavigator";

const SID = "session_0000000000000000000000000000000a";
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
  queueEdit: flag,
  queueNow: flag,
  queueResume: flag,
};
const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function prioritize(operation: QueueOperationView, running = true) {
  const session: SessionView = {
    sessionId: SID,
    generation: 3,
    revision: 1,
    ready: true,
    pending: [],
    selection: null,
    control: { activeWorks: running ? [{ kind: "primaryTurn", foregroundExecutionId: "E1" }] : [] },
    capabilities,
    queue: {
      known: true,
      paused: false,
      items: [],
      availability: { known: true, queueEditAllowed: false, sendQueuedNowAllowed: false },
    },
  };
  const posts: Record<string, unknown>[] = [];
  vi.stubGlobal("EventSource", undefined);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH)
        return json({ state: "paired", generation: 3, reasonCode: null, deviceLabel: "Synthetic" });
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session);
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`))
        return json({
          sessionId: SID,
          version: 2,
          autoDrain: true,
          pauseReason: null,
          items: [
            {
              itemId: "item-1",
              itemVersion: 1,
              state: "queued",
              position: 1,
              textPreview: "待发原文",
              hasAttachments: false,
            },
          ],
          recoverableEdits: [],
        });
      if (url.includes("/recovery?"))
        return json({
          priority: [],
          manualStopRequestId: null,
          dispatchActionId: null,
          unconfirmedActionId: null,
        });
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`) {
        posts.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
        return json(operation);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  render(<ZcodeControlPanel sessionId={SID} />);
  const item = await screen.findByTestId("zcode-local-item");
  const button = within(item).getByRole("button", { name: "立即发送" });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  if (running) fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject({
    itemId: "item-1",
    confirmStop: running,
    expectedExecutionId: running ? "E1" : null,
  });
  return operation.state === "failed"
    ? await screen.findByTestId("zcode-local-queue-error")
    : await screen.findByTestId("zcode-local-queue-notice");
}

const unknown = (extra: Partial<QueueOperationView> = {}): QueueOperationView => ({
  requestId: "priority",
  state: "unknown",
  receipt: null,
  ...extra,
});
const sendReceipt = {
  actionId: "send-1",
  sessionId: SID,
  generation: 3,
  state: "unknown" as const,
  reasonCode: "not_ready",
};

describe("C01 插队回执的中文反馈", () => {
  it("停止写前失败时显示失败原因，不称停止待确认", async () => {
    const error = await prioritize({
      requestId: "priority",
      state: "failed",
      receipt: null,
      stopFailure: { phase: "before_write", code: "not_ready" },
    });
    expect(error).toHaveTextContent(/未就绪|尚未就绪/);
    expect(error).not.toHaveTextContent("停止结果待确认");
  });

  // service 的 mark_priority_send_unwritten_unknown 在停止确认后写入此 unknown，
  // finish_priority_safe 则对停止写前失败写同一 stopFailure，但 state 为 failed。
  it("停止已确认但发送前零写时，不称停止待确认", async () => {
    const notice = await prioritize(
      unknown({ stopFailure: { phase: "before_write", code: "not_ready" } })
    );
    expect(notice).toHaveTextContent("未发送");
    expect(notice).not.toHaveTextContent("停止结果待确认");
  });

  // 无附加回执的 unknown 也可能来自停止确认后、发送前的重新校验失败；
  // 此夹具本身无法证明停止是否确认。
  it("停止回执未确认时，报告停止待确认", async () => {
    const notice = await prioritize(unknown());
    expect(notice).toHaveTextContent("停止结果待确认");
    expect(notice).toHaveTextContent("未发送");
  });

  it("停止写出情况未知时，报告停止待确认", async () => {
    const notice = await prioritize(
      unknown({ stopFailure: { phase: "may_have_written", code: "not_ready" } })
    );
    expect(notice).toHaveTextContent("停止结果待确认");
    expect(notice).toHaveTextContent("未发送");
  });

  it.each(["发送已写但丢失确认", "发送写出情况未知"])(
    "停止成功后%s时，不声称停止待确认或未发送",
    async () => {
      const notice = await prioritize(unknown({ receipt: sendReceipt }));
      expect(notice).toHaveTextContent(/待确认|待核对/);
      expect(notice).not.toHaveTextContent("停止结果待确认");
      expect(notice).not.toHaveTextContent("未发送");
    }
  );

  it("空闲直接发送结果未知时，不声称停止待确认或未发送", async () => {
    const notice = await prioritize(unknown({ receipt: sendReceipt }), false);
    expect(notice).toHaveTextContent(/待确认|待核对/);
    expect(notice).not.toHaveTextContent("停止结果待确认");
    expect(notice).not.toHaveTextContent("未发送");
  });
});
