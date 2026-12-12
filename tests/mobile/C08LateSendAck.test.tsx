import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useCallback, useMemo, useSyncExternalStore, type ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
import ZcodeControlPanel from "@/mobile/ZcodeControlPanel";
import MessageComposer, { withAmbiguousBodies } from "@/mobile/MessageComposer";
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

type RecentUserMessage = { id?: string; seq?: number; ts?: number | null; content: string };

function composerWithMessages(
  recentUserMessages: readonly RecentUserMessage[] | undefined,
  options: {
    onRefreshMessages?: () => void;
    attachments?: ComponentProps<typeof MessageComposer>["attachments"];
    attachmentVersion?: number;
    onClearSubmittedAttachments?: (ids: readonly string[]) => void;
    truncated?: boolean;
  } = {}
) {
  const props: ComponentProps<typeof MessageComposer> & {
    recentUserMessages?: readonly RecentUserMessage[];
  } = {
    session: { id: "sess-1" },
    recentUserMessages,
    recentUserMessagesTruncated: options.truncated,
    onClearSubmittedAttachments: options.onClearSubmittedAttachments,
    ...(options.onRefreshMessages ? { onRefreshMessages: options.onRefreshMessages } : {}),
    ...(options.attachments ? { attachments: options.attachments } : {}),
    ...(options.attachmentVersion !== undefined
      ? { attachmentVersion: options.attachmentVersion }
      : {}),
  };
  return <MessageComposer {...props} />;
}

function installSubmittedFetch(
  options: { confirmFloorTs?: number | null; confirmBody?: string } = {}
) {
  const confirmFloorTs = options.confirmFloorTs === undefined ? 0 : options.confirmFloorTs;
  const mock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = new URL(String(input), "http://localhost").pathname;
    if (path.endsWith("/session-send-info"))
      return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
    if (/\/session-send(?:\/guarded)?$/.test(path)) {
      const sent = init?.body ? (JSON.parse(String(init.body)) as { text?: string }) : {};
      const confirmBody = options.confirmBody ?? sent.text ?? "";
      return json({
        status: "submitted",
        confirmFloorTs,
        confirmBody,
        confirmSignatureEnabled: false,
      });
    }
    if (path.endsWith("/session-queue")) return json({ items: [] });
    if (path.endsWith("/session-question") || path.endsWith("/session-approve-options"))
      return json({ available: false, questions: [] });
    if (path.endsWith("/channel"))
      return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    throw new Error(`unexpected ${path}`);
  });
  vi.stubGlobal("fetch", mock);
  return mock;
}

function sendPosts(mock: ReturnType<typeof installSubmittedFetch>): number {
  return mock.mock.calls.filter(([input]) =>
    /\/session-send(?:\/guarded)?$/.test(new URL(String(input), "http://localhost").pathname)
  ).length;
}

describe("B2.4 submitted late reconciliation", () => {
  it.each([
    {
      messages: [
        { ts: 1000, content: "first msg" },
        { ts: null, content: "first msg" },
      ],
    },
    {
      messages: [
        { ts: 1000, content: "first msg" },
        { ts: 2000, content: "first msg" },
        { ts: 2000, content: "other" },
      ],
    },
  ])("同文候选存在缺失或重复时间戳时不清稿", async ({ messages }) => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages(messages));
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
  });

  it("保留未编辑草稿直到 ts 匹配的用户消息晚到后清稿并确认", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    expect(input).toHaveValue("first msg");
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "first msg" }]));
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument();
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("用户编辑新草稿后：旧横幅立即消退、新内容原样保留", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "second draft" } });
    await waitFor(() =>
      expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument()
    );
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "first msg" }]));
    expect(input).toHaveValue("second draft");
  });

  it("Submitted 未决期间发送键禁用（防同一草稿隐式重发），编辑后才放行", async () => {
    const mock = installSubmittedFetch();
    render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    const send = screen.getByTestId("composer-send");
    fireEvent.click(send);
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    expect(send).toBeDisabled();
    const posted = sendPosts(mock);
    fireEvent.click(send);
    expect(sendPosts(mock)).toBe(posted);
    fireEvent.change(input, { target: { value: "second draft" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
  });

  it("Minor：编辑后又改回原文，旧晚到消息不得清稿（版本门）", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "second draft" } });
    fireEvent.change(input, { target: { value: "first msg" } });
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "first msg" }]));
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument();
    expect(screen.getByTestId("composer-send")).toBeEnabled();
  });

  it("Critical 2：floor 之前的同文不认领、包含关系不算命中", async () => {
    installSubmittedFetch({ confirmFloorTs: 500 });
    const view = render(composerWithMessages([{ seq: 0, ts: 500, content: "first msg" }]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // ts=500 不在发送边界之后（终端提交前已有同文）→ 不认领
    view.rerender(composerWithMessages([{ seq: 0, ts: 500, content: "first msg" }]));
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 正文包含关系不算命中
    view.rerender(
      composerWithMessages([
        { seq: 0, ts: 500, content: "first msg" },
        { seq: 1, ts: 1000, content: "prefix first msg suffix" },
      ])
    );
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("页面快照未知（首屏未加载）+ 回执无 floor → 不清稿，保持待核对", async () => {
    installSubmittedFetch({ confirmFloorTs: null });
    // 页面快照未知（首屏未加载）：不得当空快照；且无发送边界 → 永不自动清稿
    const view = render(composerWithMessages(undefined));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "first msg" }]));
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("消息 ts 缺失 → 位置不可比，不清稿", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "second msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages([{ seq: 1, content: "second msg" }]));
    await act(async () => {});
    expect(input).toHaveValue("second msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("同 ts 多条 → 歧义不确认", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages([
        { seq: 1, ts: 1000, content: "first msg" },
        { seq: 2, ts: 1000, content: "other" },
      ])
    );
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("编辑 A→B→A 同文二次提交：归属歧义，不自动清稿并提示", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "alpha" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "beta" } });
    fireEvent.change(input, { target: { value: "alpha" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 第一次 alpha 的落盘晚到：两个未决 alpha 提交 → 歧义
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "alpha" }]));
    await waitFor(() => expect(screen.getByTestId("send-receipt-ambiguous")).toBeInTheDocument());
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
    expect(input).toHaveValue("alpha");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("旧提交不得把新提交的横幅改判为 delivered", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "alpha" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "beta" } });
    await waitFor(() =>
      expect(screen.queryByTestId("send-receipt-submitted")).not.toBeInTheDocument()
    );
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // alpha 落盘晚到：beta 新横幅保持 submitted
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "alpha" }]));
    await act(async () => {});
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
    expect(input).toHaveValue("beta");
  });

  it("Important 3：多行 + Tab + 附件标记按实际注入变换匹配", async () => {
    installSubmittedFetch({
      confirmBody: 'line1\\nline2\\n<file path="/tmp/a"> [mobile iPhone]',
    });
    const view = render(
      composerWithMessages([], {
        attachments: [{ id: "a1", name: "f.txt", isImage: false, status: "ready", path: "/tmp/a" }],
      })
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "line1\nline2\t" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages(
        [
          {
            seq: 1,
            ts: 1000,
            content: 'line1\\nline2\\n<file path="/tmp/a"> [mobile iPhone]',
          },
        ],
        {
          attachments: [
            { id: "a1", name: "f.txt", isImage: false, status: "ready", path: "/tmp/a" },
          ],
        }
      )
    );
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("Critical 2：页面旧 ts=100、终端提交前写 A ts=150、floor=150 → 不清稿", async () => {
    installSubmittedFetch({ confirmFloorTs: 150 });
    const view = render(composerWithMessages([{ seq: 0, ts: 100, content: "old" }]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 终端在提交前已把 A 写入（ts=150），floor 已包含它：ts=150 不是本轮新增
    view.rerender(
      composerWithMessages([
        { seq: 0, ts: 100, content: "old" },
        { seq: 1, ts: 150, content: "A" },
      ])
    );
    await act(async () => {});
    expect(input).toHaveValue("A");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("长历史只截去头部时，完整可见的唯一新消息仍能确认", async () => {
    installSubmittedFetch({ confirmFloorTs: 100, confirmBody: "first msg" });
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    await screen.findByTestId("send-receipt-submitted");
    view.rerender(
      composerWithMessages(
        [
          { ts: 100, content: "old" },
          { ts: 200, content: "first msg" },
        ],
        { truncated: true }
      )
    );
    expect(await screen.findByTestId("send-receipt-delivered")).toBeInTheDocument();
    expect(input).toHaveValue("");
  });

  it("截断尾页内候选时间戳歧义时即使 floor 有效且同文也保留草稿", async () => {
    installSubmittedFetch({ confirmFloorTs: 100, confirmBody: "first msg" });
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages(
        [
          { ts: 200, content: "first msg" },
          { ts: 200, content: "other" },
        ],
        { truncated: true }
      )
    );
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
  });

  it("截断页造成 floor=null 时即使同文出现也保留草稿", async () => {
    installSubmittedFetch({ confirmFloorTs: null, confirmBody: "first msg" });
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages([{ ts: 2000, content: "first msg" }]));
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
  });

  it("回执无 confirmFloorTs（null）→ 不清稿", async () => {
    installSubmittedFetch({ confirmFloorTs: null });
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages([
        { seq: 0, ts: 500, content: "first msg" },
        { seq: 1, ts: 1000, content: "first msg" },
      ])
    );
    await act(async () => {});
    expect(input).toHaveValue("first msg");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("签名关闭：用户原文尾 `[mobile note]` 不被剥（不得认领裸 A 落盘）", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "A [mobile note]" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 裸 A 的落盘不是本次提交（若对用户正文剥签会误清）
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A" }]));
    await act(async () => {});
    expect(input).toHaveValue("A [mobile note]");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 原样落盘（签名关闭）才是本次提交
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A [mobile note]" }]));
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("confirmBody 全等：输入 A 不认领 A [mobile note] 的落盘", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A [mobile note]" }]));
    await act(async () => {});
    expect(input).toHaveValue("A");
    expect(screen.getByTestId("send-receipt-submitted")).toBeInTheDocument();
  });

  it("同页 A 歧义 + B 唯一：B 仍清稿，A 不阻塞", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    // A（p1）→ B 草稿 → A（p2，形成同文歧义）→ B（p3 当前草稿，唯一 B 未决）
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "B" } });
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "B" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages([
        { seq: 1, ts: 1000, content: "A" },
        { seq: 2, ts: 2000, content: "B" },
      ])
    );
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("B 在途时 A 结算：不回滚新提交（B 回执仍成立）", async () => {
    const second = deferred();
    let sendCount = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const path = new URL(String(input), "http://localhost").pathname;
        if (path.endsWith("/session-send-info"))
          return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
        if (/\/session-send(?:\/guarded)?$/.test(path)) {
          sendCount += 1;
          const sent = init?.body ? (JSON.parse(String(init.body)) as { text?: string }) : {};
          const body = sent.text ?? "";
          if (sendCount >= 2) return second.promise;
          return json({ status: "submitted", confirmFloorTs: 0, confirmBody: body });
        }
        if (path.endsWith("/session-queue")) return json({ items: [] });
        if (path.endsWith("/session-question") || path.endsWith("/session-approve-options"))
          return json({ available: false, questions: [] });
        if (path.endsWith("/channel"))
          return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
        throw new Error(`unexpected ${path}`);
      })
    );
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "B" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    // A 落盘晚到（B 的提交仍在途）
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A" }]));
    await act(async () => {});
    second.resolve(json({ status: "submitted", confirmFloorTs: 0, confirmBody: "B" }));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(
      composerWithMessages([
        { seq: 1, ts: 1000, content: "A" },
        { seq: 2, ts: 2000, content: "B" },
      ])
    );
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
  });

  it("附件批次变化（正文未变）→ 只清提交的正文和原附件", async () => {
    installSubmittedFetch();
    const clearIds = vi.fn();
    const initialAttachments = [
      { id: "a1", name: "a.txt", isImage: false, status: "ready" as const, path: "/tmp/a" },
    ];
    const view = render(
      composerWithMessages([], {
        attachments: initialAttachments,
        attachmentVersion: 1,
        onClearSubmittedAttachments: clearIds,
      })
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    // 只新增附件（正文未改）→ 晚到消息匹配可清原正文，保留新增附件
    view.rerender(
      composerWithMessages([{ seq: 1, ts: 1000, content: 'first msg\n<file path="/tmp/a">' }], {
        attachments: [
          ...initialAttachments,
          { id: "a2", name: "b.txt", isImage: false, status: "ready", path: "/tmp/b" },
        ],
        attachmentVersion: 2,
        onClearSubmittedAttachments: clearIds,
      })
    );
    await act(async () => {});
    // 校验实际清理请求只含提交过的附件，父组件尚未回写前两张卡仍在。
    expect(clearIds).toHaveBeenCalledExactlyOnceWith(["a1"]);
    expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument();
    expect(input).toHaveValue("");
    expect(screen.getByText("a.txt")).toBeInTheDocument();
    expect(screen.getByText("b.txt")).toBeInTheDocument();
  });

  it("已结算 A 不会重新进入未决（B 待核对计数保持 1）", async () => {
    installSubmittedFetch();
    const view = render(composerWithMessages([]));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "A" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A" }]));
    await waitFor(() => expect(screen.getByTestId("send-receipt-delivered")).toBeInTheDocument());
    // B 提交后，旧 A 落盘再现不得把 A 加回未决
    fireEvent.change(input, { target: { value: "B" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    const submitted = await screen.findByTestId("send-receipt-submitted");
    expect(submitted).toHaveAttribute("data-pending-count", "1");
    view.rerender(composerWithMessages([{ seq: 1, ts: 1000, content: "A" }]));
    await act(async () => {});
    expect(screen.getByTestId("send-receipt-submitted")).toHaveAttribute("data-pending-count", "1");
    expect(screen.queryByTestId("send-receipt-delivered")).not.toBeInTheDocument();
  });

  it("ambiguousBodies：成员替换必须产生新集合；容量淘汰置 overflow", () => {
    const full = new Set(Array.from({ length: 20 }, (_, i) => `b${i}`));
    const replaced = withAmbiguousBodies(full, ["new"], false);
    expect(replaced.bodies).not.toBe(full);
    expect(replaced.bodies.has("new")).toBe(true);
    expect(replaced.bodies.has("b0")).toBe(false);
    expect(replaced.bodies.has("b1")).toBe(true);
    expect(replaced.bodies.size).toBe(20);
    expect(replaced.overflow).toBe(true);

    const original = new Set(["a"]);
    const unchanged = withAmbiguousBodies(original, ["a"], false);
    expect(unchanged.bodies).toBe(original);
    expect(unchanged.overflow).toBe(false);

    const added = withAmbiguousBodies(original, ["b"], false);
    expect(added.bodies).not.toBe(original);
    expect(added.bodies.has("a")).toBe(true);
    expect(added.bodies.has("b")).toBe(true);
    expect(added.overflow).toBe(false);
  });

  it("Important 5：submitted 后主动请求一次消息刷新（复用宿主读取链）", async () => {
    installSubmittedFetch();
    const refresh = vi.fn();
    render(composerWithMessages([], { onRefreshMessages: refresh }));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "first msg" } });
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByTestId("send-receipt-submitted")).toBeInTheDocument();
    await waitFor(() => expect(refresh).toHaveBeenCalled());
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
