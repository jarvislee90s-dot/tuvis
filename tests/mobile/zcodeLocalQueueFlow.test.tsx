import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, afterAll, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  ZCODE_ACTIONS_PATH,
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
  type CapabilityView,
  type ConnectionView,
  type EditResult,
  type LocalQueueView,
  type PendingView,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;
let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const flag = (enabled: boolean) => ({ enabled, reasonCode: enabled ? null : "needs_evidence" });
const caps = (): CapabilityView => ({
  send: flag(true),
  singleSelect: flag(true),
  multiSelect: flag(true),
  freeText: flag(true),
  interrupt: flag(true),
  approvalReply: flag(true),
  model: flag(true),
  thoughtLevel: flag(true),
  queueEdit: flag(false),
  queueNow: flag(false),
  queueResume: flag(false),
});
const connection = (): ConnectionView => ({
  state: "paired",
  generation: GEN,
  reasonCode: null,
  deviceLabel: "Synthetic",
});
const session = (): SessionView => ({
  sessionId: SID,
  generation: GEN,
  revision: 1,
  ready: true,
  pending: [],
  control: { activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "E1" }] },
  selection: null,
  capabilities: caps(),
  queue: {
    known: true,
    paused: false,
    items: [],
    availability: { known: true, queueEditAllowed: false, sendQueuedNowAllowed: false },
  },
});
const emptyQueue = (): LocalQueueView => ({
  sessionId: SID,
  version: 1,
  autoDrain: true,
  pauseReason: null,
  items: [],
  recoverableEdits: [],
});
const queued = (): LocalQueueView => ({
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
      textPreview: "忙时消息",
      hasAttachments: false,
    },
  ],
  recoverableEdits: [],
});

function json(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

it("enqueue_during_running_is_visible_before_host_finishes", async () => {
  let queue = emptyQueue();
  const calls: { url: string; body?: string }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: init?.body === undefined ? undefined : String(init.body) });
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`) {
        queue = queued();
        return json({ itemId: "item-1", itemVersion: 1, queueVersion: 2, position: 1 });
      }
      if (
        url === `${ZCODE_LOCAL_QUEUE_PATH}/resume` ||
        url === `${ZCODE_LOCAL_QUEUE_PATH}/retract`
      ) {
        return json(queue);
      }
      if (url === ZCODE_ACTIONS_PATH)
        throw new Error("busy send must not use the direct action path");
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 50));
  });
  await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
  fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "忙时消息" } });
  await act(async () => {
    screen.getByTestId("zcode-send").click();
  });

  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  const enqueue = calls.find((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`);
  expect(enqueue).toBeDefined();
  expect(JSON.parse(enqueue!.body!)).toMatchObject({
    sessionId: SID,
    draft: { text: "忙时消息", attachments: [] },
  });
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

const queuedItem = (overrides: Partial<LocalQueueView["items"][number]> = {}) => ({
  itemId: "item-1",
  itemVersion: 1,
  state: "queued" as const,
  position: 1,
  textPreview: "待发原文",
  hasAttachments: false,
  ...overrides,
});

function queueWith(overrides: Partial<LocalQueueView> = {}): LocalQueueView {
  return {
    sessionId: SID,
    version: 2,
    autoDrain: true,
    pauseReason: null,
    items: [queuedItem()],
    recoverableEdits: [],
    ...overrides,
  };
}

function installQueueServer(options: {
  initial?: LocalQueueView;
  session?: SessionView;
  onEdit?: () => EditResult;
}) {
  let queue = options.initial ?? queueWith();
  const calls: { url: string; body?: string }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: init?.body === undefined ? undefined : String(init.body) });
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(options.session ?? session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`) {
        return json({ requestId: "priority", state: "completed", receipt: null });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`) {
        return json(
          options.onEdit?.() ?? {
            requestId: "edit-1",
            itemId: "item-1",
            draft: { text: "待发原文", attachments: [] },
            expiresAtMs: Date.now() + 60_000,
          }
        );
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/retract`) {
        queue = queueWith({ items: [], version: 3 });
        return json(queue);
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`) {
        queue = queueWith({ autoDrain: true, pauseReason: null, version: 4 });
        return json(queue);
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`) return json({ ok: true });
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return { calls, getQueue: () => queue };
}

it("local_queue_prioritize_and_retract_only_use_local_api", async () => {
  const { calls } = installQueueServer({});
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  const row = screen.getByTestId("zcode-local-item");
  fireEvent.click(within(row).getByRole("button", { name: "立即发送" }));
  expect(screen.getByTestId("zcode-priority-dialog")).toBeVisible();
  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() =>
    expect(
      calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)
    ).toHaveLength(1)
  );
  const priority = calls.find((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`);
  expect(JSON.parse(priority!.body!)).toMatchObject({
    itemId: "item-1",
    expectedVersion: 1,
    confirmStop: true,
    expectedExecutionId: "E1",
  });
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);

  fireEvent.click(
    within(screen.getByTestId("zcode-local-item")).getByRole("button", { name: "撤回" })
  );
  await waitFor(() =>
    expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/retract`)).toHaveLength(1)
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("edit_preflight_cancel_keeps_queue_item_and_creates_no_snapshot", async () => {
  const { calls } = installQueueServer({});
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  const row = screen.getByTestId("zcode-local-item");
  const draft = screen.getByTestId("zcode-draft") as HTMLTextAreaElement;
  fireEvent.change(draft, { target: { value: "续写内容" } });
  fireEvent.click(within(row).getByRole("button", { name: "修改" }));
  await waitFor(() => expect(screen.getByTestId("zcode-edit-preflight-dialog")).toBeVisible());
  expect(draft).toHaveValue("续写内容");
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`)).toHaveLength(0);
  fireEvent.click(screen.getByTestId("zcode-edit-preflight-cancel"));
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`)).toHaveLength(0);
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`)).toHaveLength(
    0
  );
  expect(draft).toHaveValue("续写内容");
});

it("request_time_conflict_cancel_does_not_delete_recovery_snapshot", async () => {
  let release!: (response: Response) => void;
  const gate = new Promise<Response>((resolve) => {
    release = resolve;
  });
  let queue = queueWith();
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      const url = String(input);
      calls.push(url);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`) {
        await gate;
        return json({
          requestId: "edit-late",
          itemId: "item-1",
          draft: { text: "原待发", attachments: [] },
          expiresAtMs: Date.now() + 60_000,
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`) {
        queue = queueWith({ recoverableEdits: [], version: 3 });
        return json({ ok: true });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/retract`) {
        queue = queueWith({ items: [], version: 3 });
        return json(queue);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  fireEvent.click(
    within(screen.getByTestId("zcode-local-item")).getByRole("button", { name: "修改" })
  );
  await waitFor(() => expect(calls).toContain(`${ZCODE_LOCAL_QUEUE_PATH}/edit`));
  fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "等待时续写" } });
  await act(async () => {
    release(
      json({
        requestId: "edit-late",
        itemId: "item-1",
        draft: { text: "原待发", attachments: [] },
        expiresAtMs: Date.now() + 60_000,
      })
    );
    await Promise.resolve();
  });
  await waitFor(() => expect(screen.getByTestId("zcode-edit-conflict-dialog")).toBeVisible());
  fireEvent.click(screen.getByTestId("zcode-edit-conflict-cancel"));
  await act(async () => {});
  expect(calls.filter((url) => url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`)).toHaveLength(0);
  expect(screen.getByTestId("zcode-draft")).toHaveValue("等待时续写");
});

it("resume_uses_current_local_queue_version", async () => {
  const { calls } = installQueueServer({
    initial: queueWith({ autoDrain: false, pauseReason: "manual_stop", version: 7 }),
  });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-queue-resume")).toBeVisible());
  fireEvent.click(screen.getByTestId("zcode-local-queue-resume"));
  await waitFor(() =>
    expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`)).toHaveLength(1)
  );
  const resume = calls.find((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`);
  expect(JSON.parse(resume!.body!)).toMatchObject({
    sessionId: SID,
    expectedQueueVersion: 7,
  });
});

it("continued_draft_survives_enqueue_ack", async () => {
  let release!: (response: Response) => void;
  const gate = new Promise<Response>((resolve) => {
    release = resolve;
  });
  let queue = emptyQueue();
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`) {
        await gate;
        queue = queued();
        return json({ itemId: "item-1", itemVersion: 1, queueVersion: 2, position: 1 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
  const draft = screen.getByTestId("zcode-draft") as HTMLTextAreaElement;
  fireEvent.change(draft, { target: { value: "第一次内容" } });
  fireEvent.click(screen.getByTestId("zcode-send"));
  await waitFor(() => expect(draft).toHaveValue("第一次内容"));
  fireEvent.change(draft, { target: { value: "回执期间续写" } });
  await act(async () => {
    release(json({ itemId: "item-1", itemVersion: 1, queueVersion: 2, position: 1 }));
    await Promise.resolve();
  });
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(draft).toHaveValue("回执期间续写");
});

it("unknown_enqueue_blocks_resend_and_shows_review", async () => {
  let attempts = 0;
  const queue = emptyQueue();
  const bodies: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/enqueue`) {
        attempts += 1;
        bodies.push(String(init?.body));
        throw new TypeError("synthetic network down");
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-send")).toBeEnabled());
  const draft = screen.getByTestId("zcode-draft") as HTMLTextAreaElement;
  fireEvent.change(draft, { target: { value: "重试同一条" } });
  fireEvent.click(screen.getByTestId("zcode-send"));
  await waitFor(() => expect(attempts).toBe(1));
  await waitFor(() => expect(screen.getByTestId("zcode-send-pending")).toBeVisible());
  expect(draft).toHaveValue("重试同一条");
  const first = JSON.parse(bodies[0]) as { requestId: string };
  expect(first.requestId).toEqual(expect.any(String));
  expect(screen.getByTestId("zcode-send")).toBeDisabled();
  fireEvent.click(screen.getByTestId("zcode-send"));
  await act(async () => {});
  expect(attempts).toBe(1);
  expect(draft).toHaveValue("重试同一条");
});

it("unknown_recovery_buttons_review_each_barrier_without_resend", async () => {
  let queue = queueWith({
    items: [
      {
        itemId: "unknown-1",
        itemVersion: 2,
        state: "unknown",
        position: 1,
        textPreview: "待核对",
        hasAttachments: false,
      },
    ],
    version: 8,
  });
  const recovery = {
    priority: [{ requestId: "priority-1", itemId: "unknown-1" }],
    manualStopRequestId: "stop-1",
    dispatchActionId: "dispatch-1",
    unconfirmedActionId: "restart-1",
  };
  const acks: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery?sessionId=${SID}`) return json(recovery);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery/ack`) {
        acks.push(JSON.parse(String(init?.body)));
        queue = queueWith({
          autoDrain: false,
          pauseReason: "unknown_reviewed",
          version: 9,
          items: queue.items,
        });
        return json({ ok: true });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-recovery")).toBeVisible(), {
    timeout: 3000,
  });
  expect(screen.getByTestId("zcode-recovery-priority")).toBeEnabled();
  expect(screen.getByTestId("zcode-recovery-manual-stop")).toBeEnabled();
  expect(screen.getByTestId("zcode-recovery-dispatch")).toBeEnabled();
  expect(screen.getByTestId("zcode-recovery-unconfirmed")).toBeEnabled();

  fireEvent.click(screen.getByTestId("zcode-recovery-priority"));
  await waitFor(() => expect(acks).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId("zcode-local-queue-resume")).toBeVisible());
  fireEvent.click(screen.getByTestId("zcode-recovery-manual-stop"));
  await waitFor(() => expect(acks).toHaveLength(2));
  fireEvent.click(screen.getByTestId("zcode-recovery-dispatch"));
  await waitFor(() => expect(acks).toHaveLength(3));
  fireEvent.click(screen.getByTestId("zcode-recovery-unconfirmed"));
  await waitFor(() => expect(acks).toHaveLength(4));

  expect(acks).toEqual([
    expect.objectContaining({ kind: "priority_stop", subjectId: "priority-1" }),
    expect.objectContaining({ kind: "manual_stop", subjectId: "stop-1" }),
    expect.objectContaining({ kind: "dispatch", subjectId: "dispatch-1" }),
    expect.objectContaining({ kind: "unconfirmed", subjectId: "restart-1" }),
  ]);
  expect(
    (fetch as unknown as ReturnType<typeof vi.fn>).mock.calls.filter(
      ([input]) => String(input) === ZCODE_ACTIONS_PATH
    )
  ).toHaveLength(0);
});

it("replace_during_edit_waits_for_a_stable_draft_and_reasks", async () => {
  let release!: (response: Response) => void;
  const gate = new Promise<Response>((resolve) => {
    release = resolve;
  });
  let queue = queueWith();
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      const url = String(input);
      calls.push(url);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`) {
        await gate;
        return json({
          requestId: "edit-replace",
          itemId: "item-1",
          draft: { text: "取回原文", attachments: [] },
          expiresAtMs: Date.now() + 60_000,
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`) {
        queue = queueWith({ recoverableEdits: [], version: 3 });
        return json({ ok: true });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "已有草稿" } });
  fireEvent.click(
    within(screen.getByTestId("zcode-local-item")).getByRole("button", { name: "修改" })
  );
  await waitFor(() => expect(screen.getByTestId("zcode-edit-preflight-dialog")).toBeVisible());
  fireEvent.click(screen.getByTestId("zcode-edit-preflight-replace"));
  await waitFor(() => expect(calls).toContain(`${ZCODE_LOCAL_QUEUE_PATH}/edit`));

  // 用户确认“替换”后、回执到达前继续输入：回执不得覆盖新草稿。
  fireEvent.change(screen.getByTestId("zcode-draft"), { target: { value: "替换期间的新草稿" } });
  await act(async () => {
    release(
      json({
        requestId: "edit-replace",
        itemId: "item-1",
        draft: { text: "取回原文", attachments: [] },
        expiresAtMs: Date.now() + 60_000,
      })
    );
    await Promise.resolve();
  });
  await waitFor(() => expect(screen.getByTestId("zcode-edit-conflict-dialog")).toBeVisible());
  expect(screen.getByTestId("zcode-draft")).toHaveValue("替换期间的新草稿");

  fireEvent.click(screen.getByTestId("zcode-edit-conflict-cancel"));
  await act(async () => {});
  expect(calls.filter((url) => url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`)).toHaveLength(0);
});

it("restart_unconfirmed_requires_review_and_confirm_continues_once", async () => {
  let queue = queueWith({ autoDrain: false, pauseReason: "unconfirmed", version: 8 });
  let reviewPending = true;
  const acks: unknown[] = [];
  const resumes: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery?sessionId=${SID}`) {
        return json({
          priority: [],
          manualStopRequestId: null,
          dispatchActionId: null,
          unconfirmedActionId: reviewPending ? "restart-1" : null,
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery/ack`) {
        acks.push(JSON.parse(String(init?.body)));
        reviewPending = false;
        // 核对只清屏障：版本推进，但仍保持暂停，等待显式 resume。
        queue = queueWith({ autoDrain: false, pauseReason: "unconfirmed", version: 9 });
        return json({ ok: true });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`) {
        resumes.push(JSON.parse(String(init?.body)));
        queue = queueWith({ autoDrain: true, pauseReason: null, version: 10 });
        return json(queue);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-recovery")).toBeVisible(), {
    timeout: 3000,
  });
  // 未核对时：继续队列/插队都禁用，且给出明确原因（不是只灰掉）。
  expect(screen.getByTestId("zcode-local-queue-resume")).toBeDisabled();
  const review = screen.getByTestId("zcode-local-queue-review-required");
  expect(review).toHaveAttribute("data-reason-code", "queue_review_required");
  expect(review.textContent ?? "").toMatch(/核对/);
  const row = screen.getByTestId("zcode-local-item");
  expect(within(row).getByRole("button", { name: "立即发送" })).toBeDisabled();

  // 确认并继续：只 ack 一次 + resume 一次（用核对后的最新队列版本）。
  fireEvent.click(screen.getByTestId("zcode-recovery-unconfirmed"));
  await waitFor(() => expect(resumes).toHaveLength(1), { timeout: 3000 });
  expect(acks).toEqual([expect.objectContaining({ kind: "unconfirmed", subjectId: "restart-1" })]);
  expect(resumes).toEqual([expect.objectContaining({ expectedQueueVersion: 9 })]);
  await waitFor(() =>
    expect(screen.getByTestId("zcode-local-queue")).toHaveAttribute("data-auto-drain", "true")
  );
  expect(acks).toHaveLength(1);
  expect(resumes).toHaveLength(1);
});

it("F05 修复轮 2：恢复自动继续的第一次读取迟到 → 换配对后不再发 resume POST", async () => {
  resetPairingEpochForTests();
  let queue = queueWith({ autoDrain: false, pauseReason: "unconfirmed", version: 8 });
  let ackDone = false;
  let queueReadHang = false;
  let releaseQueueRead: (() => void) | null = null;
  const resumes: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) {
        if (queueReadHang) {
          queueReadHang = false;
          return await new Promise<Response>((resolve) => {
            releaseQueueRead = () => resolve(json(queue));
          });
        }
        return json(queue);
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery?sessionId=${SID}`) {
        return json({
          priority: [],
          manualStopRequestId: null,
          dispatchActionId: null,
          unconfirmedActionId: ackDone ? null : "restart-1",
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery/ack`) {
        ackDone = true;
        queueReadHang = true;
        queue = queueWith({ autoDrain: false, pauseReason: "unknown_reviewed", version: 9 });
        return json({ ok: true });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`) {
        resumes.push(JSON.parse(String(init?.body)));
        return json(queue);
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-recovery")).toBeVisible(), {
    timeout: 3000,
  });
  fireEvent.click(screen.getByTestId("zcode-recovery-unconfirmed"));
  await waitFor(() => expect(releaseQueueRead).not.toBeNull(), { timeout: 3000 });

  // ack 后的第一次队列读在途时进入 B 配对代际；释放后不得继续读/自动 resume
  advancePairingEpoch();
  await act(async () => {
    releaseQueueRead!();
    await Promise.resolve();
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 100));
  });
  expect(resumes).toHaveLength(0);
});

it("confirm_keeps_reviewed_state_and_shows_reason_when_resume_is_rejected", async () => {
  let queue = queueWith({ autoDrain: false, pauseReason: "unconfirmed", version: 8 });
  let reviewPending = true;
  const acks: unknown[] = [];
  const resumes: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery?sessionId=${SID}`) {
        return json({
          priority: [],
          manualStopRequestId: null,
          dispatchActionId: null,
          unconfirmedActionId: reviewPending ? "restart-1" : null,
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/recovery/ack`) {
        acks.push(JSON.parse(String(init?.body)));
        reviewPending = false;
        queue = queueWith({ autoDrain: false, pauseReason: "unknown_reviewed", version: 9 });
        return json({ ok: true });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/resume`) {
        resumes.push(JSON.parse(String(init?.body)));
        // 仍有别的未核对屏障：宿主拒绝，UI 必须如实显示且不伪造已恢复。
        return new Response(JSON.stringify({ error: "queue_review_required" }), {
          status: 409,
          headers: { "content-type": "application/json" },
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-recovery")).toBeVisible(), {
    timeout: 3000,
  });
  fireEvent.click(screen.getByTestId("zcode-recovery-unconfirmed"));
  await waitFor(() => expect(resumes).toHaveLength(1), { timeout: 3000 });
  expect(acks).toHaveLength(1);
  // 已确认状态保留（提示“已核对”），失败原因可见，且不自动重试。
  expect(screen.getByTestId("zcode-local-queue-notice")).toHaveAttribute(
    "data-state",
    "recovery_reviewed"
  );
  expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
    "data-reason-code",
    "queue_review_required"
  );
  await act(async () => {});
  expect(acks).toHaveLength(1);
  expect(resumes).toHaveLength(1);
});

// ==== T13-Z / D24：插队入口的宿主证据门、逐项归属与两条队列身份分离 ====

const sessionWith = (overrides: Partial<SessionView> = {}): SessionView => ({
  ...session(),
  ...overrides,
});

const twoQueued = (): LocalQueueView =>
  queueWith({
    version: 3,
    items: [queuedItem(), queuedItem({ itemId: "item-2", position: 2, textPreview: "第二条" })],
  });

it("jump_body_names_only_the_selected_item_and_uses_the_local_endpoint", async () => {
  const { calls } = installQueueServer({ initial: twoQueued() });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getAllByTestId("zcode-local-item")).toHaveLength(2));
  const rows = screen.getAllByTestId("zcode-local-item");
  fireEvent.click(within(rows[1]).getByRole("button", { name: "立即发送" }));
  expect(screen.getByTestId("zcode-priority-dialog")).toBeVisible();
  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() =>
    expect(
      calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)
    ).toHaveLength(1)
  );
  const posts = calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`);
  expect(posts).toHaveLength(1);
  const body = JSON.parse(posts[0].body!) as Record<string, unknown>;
  expect(body).toMatchObject({
    itemId: "item-2",
    expectedVersion: 1,
    confirmStop: true,
    expectedExecutionId: "E1",
  });
  // 绝不携带第二条/整队列：一次插队只对应所选条目。
  expect(JSON.stringify(body)).not.toContain("item-1");
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("jump_with_multiple_running_turns_is_disabled_with_zero_post", async () => {
  const ambiguous = sessionWith({
    control: {
      // 唯一 primaryTurn + 另一个活动工作：仍是多活动回合，停止目标不唯一，
      // 面板必须与 Rust `works.len() == 1` 同口径地拒绝插队。
      activeWorks: [
        { kind: "primaryTurn", foregroundExecutionId: "E1" },
        { kind: "subAgent", foregroundExecutionId: "E2" },
      ],
    },
  });
  const { calls } = installQueueServer({ session: ambiguous });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  const panel = screen.getByTestId("zcode-local-queue");
  expect(panel.getAttribute("data-jump-path")).toBe("unsupported");
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpTargetAmbiguous")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("jump_is_disabled_when_host_interrupt_capability_is_not_confirmed", async () => {
  const closed = sessionWith({
    capabilities: { ...session().capabilities, interrupt: flag(false) },
  });
  const { calls } = installQueueServer({ session: closed });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
    "unsupported"
  );
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpInterruptUnavailable")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("idle_jump_is_disabled_when_host_send_capability_is_not_confirmed", async () => {
  const closed = sessionWith({
    control: { activeWorks: [] },
    capabilities: { ...session().capabilities, send: flag(false) },
  });
  const { calls } = installQueueServer({ session: closed });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
    "unsupported"
  );
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpSendUnavailable")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("jump_is_disabled_when_running_but_host_send_capability_is_not_confirmed", async () => {
  // 终止后仍要发送所选项：send 未开闸时 stop 路径也不得给入口。
  const closed = sessionWith({
    control: { activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "E1" }] },
    capabilities: { ...session().capabilities, send: flag(false), interrupt: flag(true) },
  });
  const { calls } = installQueueServer({ session: closed });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
    "unsupported"
  );
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpSendUnavailable")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("jump_is_disabled_when_control_is_not_loaded", async () => {
  // control=null 不是“空闲”：无法判断当前回合，必须与 service 一样拒绝。
  const noControl = sessionWith({ control: null });
  const { calls } = installQueueServer({ session: noControl });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
    "unsupported"
  );
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpControlUnavailable")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("jump_is_disabled_while_a_pending_question_or_approval_exists", async () => {
  const pending: PendingView = {
    interactionId: "pi-approval",
    kind: "permission",
    anchorRowId: null,
    toolCallId: null,
    createdAt: null,
    summary: "synthetic approval",
    toolName: "Bash",
    schemaInteraction: null,
    sensitive: false,
    autoResolution: false,
    autoResolutionState: null,
    questions: [],
    options: [],
    detail: null,
    detailTruncated: false,
  };
  const gated = sessionWith({ pending: [pending] });
  const { calls } = installQueueServer({ session: gated });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
    "unsupported"
  );
  expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toHaveTextContent(
    i18n.t("mobile.zcodeControl.localQueueJumpPending")
  );
  const steer = within(screen.getByTestId("zcode-local-item")).getByRole("button", {
    name: "立即发送",
  });
  expect(steer).toBeDisabled();
  fireEvent.click(steer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    0
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

it("late_prioritize_receipt_stays_with_the_clicked_item_and_never_repeats", async () => {
  let release!: (response: Response) => void;
  const gate = new Promise<Response>((resolve) => {
    release = resolve;
  });
  const queue = twoQueued();
  const calls: { url: string; body?: string }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: init?.body === undefined ? undefined : String(init.body) });
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`) {
        await gate;
        return json({ requestId: "priority", state: "completed", receipt: null });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );

  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getAllByTestId("zcode-local-item")).toHaveLength(2));
  const rows = screen.getAllByTestId("zcode-local-item");
  fireEvent.click(within(rows[1]).getByRole("button", { name: "立即发送" }));
  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() =>
    expect(
      calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)
    ).toHaveLength(1)
  );
  // 在途单写槽：另一条的插队入口禁用，点击不得产生第二个 POST。
  const otherSteer = within(rows[0]).getByRole("button", { name: "立即发送" });
  expect(otherSteer).toBeDisabled();
  fireEvent.click(otherSteer);
  await act(async () => {});
  expect(calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)).toHaveLength(
    1
  );

  // 迟到回执只落在所点条目：提示“已处理所选待发项”，不重发、不串到另一条。
  await act(async () => {
    release(json({ requestId: "priority", state: "completed", receipt: null }));
    await Promise.resolve();
  });
  await waitFor(() =>
    expect(screen.getByTestId("zcode-local-queue-notice").getAttribute("data-state")).toBe(
      "priority_done"
    )
  );
  const posts = calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`);
  expect(posts).toHaveLength(1);
  expect((JSON.parse(posts[0].body!) as { itemId: string }).itemId).toBe("item-2");
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
});

// ==== F02：插队确认必须绑定打开弹框时的回合 ====
// 缺陷：确认时若从新鲜会话视图重新挑「当前唯一 primaryTurn」，A 结束、B 开始后会把
// 停止/发送改绑到 B。打开弹框即一次性绑定 executionId，确认只认同一个执行 ID。

function installSwitchableSessionQueueServer(sessionNow: () => SessionView) {
  const queue = queueWith();
  const calls: { url: string; body?: string }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: init?.body === undefined ? undefined : String(init.body) });
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(sessionNow());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queue);
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`) {
        return json({ requestId: "priority", state: "completed", receipt: null });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return {
    calls,
    getQueue: () => queue,
    priorityPosts: () =>
      calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`),
  };
}

/** 打开插队确认弹框：返回后 `priorityPrompt` 已绑定打开时刻的唯一 primaryTurn。 */
async function openPriorityDialog(): Promise<HTMLElement> {
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  fireEvent.click(
    within(screen.getByTestId("zcode-local-item")).getByRole("button", { name: "立即发送" })
  );
  return screen.getByTestId("zcode-priority-dialog");
}

/** 同代次 SSE 会话帧：把面板的新鲜视图换成 `next`（弹框保持打开）。 */
async function pushSessionFrame(next: SessionView): Promise<void> {
  await act(async () => {
    MockEventSource.latest().emit("session", {
      seq: next.revision ?? 0,
      generation: GEN,
      sessionId: SID,
      kind: "session",
      data: next,
    });
    await Promise.resolve();
  });
}

it("priority_confirm_never_rebinds_to_a_new_turn_after_the_target_ended", async () => {
  vi.stubGlobal("EventSource", MockEventSource);
  MockEventSource.reset();
  let current = sessionWith({ revision: 1 });
  const server = installSwitchableSessionQueueServer(() => current);
  render(<ZcodeControlPanel sessionId={SID} />);
  expect(await openPriorityDialog()).toBeVisible();

  // 打开时目标 = A（E1）；弹框未关，宿主先结束 A 再开始 B（新的唯一 primaryTurn）。
  current = sessionWith({
    revision: 2,
    control: { activeWorks: [{ kind: "primaryTurn", foregroundExecutionId: "E2" }] },
  });
  await pushSessionFrame(current);

  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await act(async () => {});

  // 绝不把停止/发送改绑到确认时新出现的 B：零 prioritize POST。
  expect(server.priorityPosts()).toHaveLength(0);
  expect(server.calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
  expect(screen.queryByTestId("zcode-priority-dialog")).toBeNull();
  const error = screen.getByTestId("zcode-local-queue-error");
  expect(error).toHaveAttribute("data-reason-code", "stop_target_changed");
  expect(error).toHaveTextContent(i18n.t("mobile.zcodeControl.reasonStopTargetChanged"));
  // 队列项保留（没有发出任何队列动作）。
  expect(screen.getByTestId("zcode-local-item")).toBeVisible();
  expect(server.getQueue().items.map((item) => item.itemId)).toEqual(["item-1"]);
});

it("priority_confirm_rejects_when_the_bound_turn_disappeared", async () => {
  vi.stubGlobal("EventSource", MockEventSource);
  MockEventSource.reset();
  let current = sessionWith({ revision: 1 });
  const server = installSwitchableSessionQueueServer(() => current);
  render(<ZcodeControlPanel sessionId={SID} />);
  expect(await openPriorityDialog()).toBeVisible();

  // A 结束且没有新的回合：打开时绑定的执行 ID 已不在视图里。
  current = sessionWith({ revision: 2, control: { activeWorks: [] } });
  await pushSessionFrame(current);

  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await act(async () => {});

  expect(server.priorityPosts()).toHaveLength(0);
  expect(server.calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
  expect(screen.queryByTestId("zcode-priority-dialog")).toBeNull();
  expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
    "data-reason-code",
    "stop_target_changed"
  );
  expect(screen.getByTestId("zcode-local-item")).toBeVisible();
  expect(server.getQueue().items.map((item) => item.itemId)).toEqual(["item-1"]);
});

it("priority_confirm_rejects_when_multiple_primary_turns_are_present", async () => {
  vi.stubGlobal("EventSource", MockEventSource);
  MockEventSource.reset();
  let current = sessionWith({ revision: 1 });
  const server = installSwitchableSessionQueueServer(() => current);
  render(<ZcodeControlPanel sessionId={SID} />);
  expect(await openPriorityDialog()).toBeVisible();

  // 打开后出现两个 primaryTurn：停止目标不再唯一（即使其中一个仍是 E1）。
  current = sessionWith({
    revision: 2,
    control: {
      activeWorks: [
        { kind: "primaryTurn", foregroundExecutionId: "E1" },
        { kind: "primaryTurn", foregroundExecutionId: "E9" },
      ],
    },
  });
  await pushSessionFrame(current);

  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await act(async () => {});

  expect(server.priorityPosts()).toHaveLength(0);
  expect(server.calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
  expect(screen.queryByTestId("zcode-priority-dialog")).toBeNull();
  expect(screen.getByTestId("zcode-local-queue-error")).toHaveAttribute(
    "data-reason-code",
    "target_ambiguous"
  );
  expect(screen.getByTestId("zcode-local-item")).toBeVisible();
  expect(server.getQueue().items.map((item) => item.itemId)).toEqual(["item-1"]);
});

it("priority_confirm_posts_once_for_the_turn_bound_at_open", async () => {
  vi.stubGlobal("EventSource", MockEventSource);
  MockEventSource.reset();
  let current = sessionWith({ revision: 1 });
  const server = installSwitchableSessionQueueServer(() => current);
  render(<ZcodeControlPanel sessionId={SID} />);
  expect(await openPriorityDialog()).toBeVisible();

  // 弹框打开期间视图正常刷新（同一回合 E1，仅 revision 前进）：不得改绑、不得重复。
  current = sessionWith({ revision: 2 });
  await pushSessionFrame(current);

  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() => expect(server.priorityPosts()).toHaveLength(1));

  const body = JSON.parse(server.priorityPosts()[0].body!) as Record<string, unknown>;
  expect(body).toMatchObject({
    itemId: "item-1",
    expectedVersion: 1,
    confirmStop: true,
    expectedExecutionId: "E1",
  });
  expect(server.priorityPosts()).toHaveLength(1);
  expect(server.calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
  expect(screen.queryByTestId("zcode-priority-dialog")).toBeNull();
});

it("local_and_host_queues_render_and_act_separately", async () => {
  const hostQueue = {
    known: true,
    paused: false,
    items: [
      {
        inputId: "h1",
        text: "宿主队列",
        position: 0,
        kind: "sendText",
        dispatchState: "queued",
        hasAttachments: false,
      },
    ],
    availability: { known: true, queueEditAllowed: true, sendQueuedNowAllowed: false },
  };
  const withHost = sessionWith({
    queue: hostQueue,
    capabilities: { ...session().capabilities, queueEdit: flag(true) },
  });
  const { calls } = installQueueServer({
    session: withHost,
    initial: queueWith({ items: [queuedItem({ textPreview: "本地待发" })] }),
  });
  render(<ZcodeControlPanel sessionId={SID} />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());
  fireEvent.click(screen.getByTestId("zcode-queue-toggle"));
  await waitFor(() => expect(screen.getByTestId("zcode-queue-row-h1")).toBeVisible());
  // 身份分离：本机条目只出现在 Tuvis 待发面板，宿主条目只出现在官方队列面板。
  const localPanel = screen.getByTestId("zcode-local-queue");
  expect(within(localPanel).getByText("本地待发")).toBeVisible();
  expect(within(localPanel).queryByText("宿主队列")).toBeNull();
  const hostPanel = screen.getByTestId("zcode-queue");
  expect(within(hostPanel).getByText("宿主队列")).toBeVisible();
  expect(within(hostPanel).queryByText("本地待发")).toBeNull();
  // 本地插队只走本地端点，不借官方 /actions；宿主队列的撤回入口不出现第二条同项操作。
  fireEvent.click(within(localPanel).getByRole("button", { name: "立即发送" }));
  fireEvent.click(screen.getByTestId("zcode-priority-confirm"));
  await waitFor(() =>
    expect(
      calls.filter((call) => call.url === `${ZCODE_LOCAL_QUEUE_PATH}/prioritize`)
    ).toHaveLength(1)
  );
  expect(calls.filter((call) => call.url === ZCODE_ACTIONS_PATH)).toHaveLength(0);
  expect(within(hostPanel).getByTestId("zcode-queue-delete-h1")).toBeVisible();
});
