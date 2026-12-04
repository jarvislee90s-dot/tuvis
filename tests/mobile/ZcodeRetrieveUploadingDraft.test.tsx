/**
 * 回归：取回排队消息时，上传中的附件也属于当前草稿。
 * ZCode 本地待发「编辑/取回」只在草稿有文字或**就绪**附件时才询问如何处置。
 * 若用户手上只有**上传中**（或失败）附件、正文为空，点「编辑」会跳过确认并直接
 * POST /local-queue/edit；返回后 `applyEditResult(..., false)` 用取回快照覆盖
 * `attachments`，上传中的附件与在途上传被静默丢弃。
 *
 * 期望行为（与本测试断言一致）：
 * 1. 附件在途也属于「草稿非空」：必须先出现确认框，且确认前零 edit POST；
 * 2. 在确认框取消 → 仍零 edit POST / edit/finish，附件保持 uploading 且正文不变。
 *
 * 接缝：ZcodeControlPanel.handleLocalEdit 的草稿/附件冲突预检
 * （src/mobile/ZcodeControlPanel.tsx:1434-1446）与 applyEditResult 的替换分支
 * （:1358-1381）。本文件只走面板公开 DOM，不 mock 组件内部函数。
 */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, expect, it, vi } from "vitest";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import {
  ZCODE_CONNECTION_PATH,
  ZCODE_LOCAL_QUEUE_PATH,
  ZCODE_SESSION_PATH,
  type CapabilityView,
  type ConnectionView,
  type LocalQueueView,
  type SessionView,
} from "@/lib/api/zcodeControl";
import { pinZhNavigator } from "./pinZhNavigator";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";

const SID = "session_0000000000000000000000000000000a";
const GEN = 3;

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());
// C04 / C-1：附件上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
beforeEach(() => installConfirmedTarget({ sessions: [[SID, "zcode"]] }));
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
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
  control: { activeWorks: [] },
  selection: null,
  capabilities: caps(),
  queue: {
    known: true,
    paused: false,
    items: [],
    availability: { known: true, queueEditAllowed: false, sendQueuedNowAllowed: false },
  },
});

const queueWithOneItem = (): LocalQueueView => ({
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

function json(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

/** 最小上传替身：永远不回调 → 附件停在 uploading（与面板既有测试同形）。 */
class PendingUploadXhr {
  onload: ((e: ProgressEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  upload = { onprogress: null as ((e: ProgressEvent) => void) | null };
  open() {}
  setRequestHeader() {}
  send() {
    /* 挂起：模拟上传尚未完成 */
  }
  abort() {
    this.onabort?.();
  }
}

function installServer() {
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      calls.push(url);
      if (url === ZCODE_CONNECTION_PATH) return json(connection());
      if (url.startsWith(`${ZCODE_SESSION_PATH}?`)) return json(session());
      if (url.startsWith(`${ZCODE_LOCAL_QUEUE_PATH}?`)) return json(queueWithOneItem());
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`) {
        return json({
          requestId: "edit-1",
          itemId: "item-1",
          draft: { text: "待发原文", attachments: [] },
          expiresAtMs: Date.now() + 60_000,
        });
      }
      if (url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`) return json({ ok: true });
      // 取回恢复核对（getZcodeQueueRecovery）失败可接受：调用方按 null 处理。
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
  return calls;
}

it("retrieve_with_only_uploading_attachment_must_confirm_and_cancel_makes_no_edit_call", async () => {
  vi.stubGlobal("XMLHttpRequest", PendingUploadXhr);
  const calls = installServer();
  render(<ZcodeControlPanel sessionId={SID} projectPath="/tmp/synthetic-project" />);
  await waitFor(() => expect(screen.getByTestId("zcode-local-item")).toBeVisible());

  // 正文为空；唯一附件仍在上传 → 不算可发送内容，但属于「用户正在组装的草稿」。
  const draft = screen.getByTestId("zcode-draft") as HTMLTextAreaElement;
  expect(draft).toHaveValue("");
  fireEvent.click(screen.getByTestId("zcode-attach"));
  fireEvent.change(screen.getByTestId("zcode-attachment-input"), {
    target: { files: [new File(["binary"], "still-uploading.png", { type: "image/png" })] },
  });
  await waitFor(() =>
    expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("uploading")
  );

  fireEvent.click(
    within(screen.getByTestId("zcode-local-item")).getByRole("button", { name: "编辑" })
  );
  // 给可能的异步 POST 一拍：正确实现此时必须零 edit。
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 30));
  });

  const editPosts = () => calls.filter((url) => url === `${ZCODE_LOCAL_QUEUE_PATH}/edit`);
  expect(editPosts(), "只有上传中附件时也必须先确认，确认前零 edit POST").toHaveLength(0);

  // 必须先出现确认框（不是直接替换草稿的快照冲突框）。
  const preflight = await screen.findByTestId("zcode-edit-preflight-dialog", {}, { timeout: 500 });
  expect(preflight).toBeVisible();
  expect(draft).toHaveValue("");
  expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("uploading");

  // 取消：不撤回、不产生快照、不调用 edit；在途附件与正文保持原样。
  fireEvent.click(screen.getByTestId("zcode-edit-preflight-cancel"));
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  expect(editPosts()).toHaveLength(0);
  expect(calls.filter((url) => url === `${ZCODE_LOCAL_QUEUE_PATH}/edit/finish`)).toHaveLength(0);
  expect(draft).toHaveValue("");
  expect(screen.getByTestId("zcode-attachment").getAttribute("data-status")).toBe("uploading");
});
