import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativeQueue, { resetQueueControlMemoryForTests } from "@/mobile/OpenCodeNativeQueue";
import {
  addActionAnchor,
  hasUnresolvedAction,
  removeActionAnchor,
  resetActionAnchorMemoryForTests,
  type OpenCodeActionAnchorKind,
} from "@/mobile/opencodeActionAnchors";
import type { LegacyOutboxItem, OutboxItem } from "@/mobile/opencodeNativeApi";
import i18n from "@/i18n";

const CONTROL_KEY = "tuvis.opencodeNative.outboxControl.s";
const CONTROL_IDS_KEY = `${CONTROL_KEY}.ids`;

function simulateF5Refresh(): void {
  cleanup();
  resetQueueControlMemoryForTests();
  resetActionAnchorMemoryForTests();
}

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  sessionStorage.clear();
  resetQueueControlMemoryForTests();
  resetActionAnchorMemoryForTests();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("B9/B10：旧版 queued 跨 F5 刷新可见，撤回取稿恢复原文、清锁且绝不调 rebind_outbox", async () => {
  let legacyItems: LegacyOutboxItem[] = [
    {
      actionId: "leg-queued-1",
      state: "queued",
      operation: "send",
      textSummary: "旧版排队摘要",
      attachmentCount: 0,
      reasonCode: null,
      paused: true,
      isOwner: true,
      ownerRevoked: false,
      canWithdrawToDraft: true,
      canArchiveRevoked: false,
    },
  ];
  const normalItems: OutboxItem[] = [
    {
      actionId: "new-q-1",
      owner: "tuvis",
      state: "queued",
      textSummary: "新版队列项",
      attachmentCount: 0,
      reasonCode: null,
    },
  ];
  const calls: { url: string; method: string; body?: unknown }[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ url, method, body });
      if (method === "POST" && url.endsWith("/opencode/outbox/withdraw-legacy")) {
        legacyItems = [];
        return new Response(
          JSON.stringify({
            actionId: "leg-queued-1",
            state: "not_sent",
            reasonCode: "outbox_retracted",
            draftText: "完整旧版草稿正文内容",
          })
        );
      }
      if (method === "POST" && url.endsWith("/opencode/actions")) {
        return new Response(JSON.stringify({ actionId: body.actionId, state: "settled" }));
      }
      return new Response(
        JSON.stringify({
          sessionId: "s",
          revision: 5,
          paused: false,
          items: normalItems,
          legacyItems,
        })
      );
    })
  );

  // 写入与 leg-queued-1 同 id 的 sessionStorage 锁，模拟 F5 刷新后内存清空但存储保留
  sessionStorage.setItem(CONTROL_KEY, "leg-queued-1");
  sessionStorage.setItem(CONTROL_IDS_KEY, JSON.stringify(["leg-queued-1"]));
  simulateF5Refresh();

  const onRecovered = vi.fn();
  const onResolved = vi.fn();
  render(
    <OpenCodeNativeQueue
      sessionId="s"
      bindingToken="binding-1"
      onLegacyDraftRecovered={onRecovered}
      onLegacyActionResolved={onResolved}
    />
  );

  const section = await screen.findByTestId("native-legacy-outbox");
  const row = within(section).getByTestId("outbox-legacy-leg-queued-1");
  expect(within(row).getByText("已暂停")).toBeInTheDocument();
  expect(screen.getByTestId("outbox-retract-new-q-1")).toBeDisabled();

  fireEvent.click(within(row).getByTestId("outbox-legacy-withdraw-leg-queued-1"));
  await waitFor(() =>
    expect(onRecovered).toHaveBeenCalledWith("leg-queued-1", "完整旧版草稿正文内容")
  );
  expect(onResolved).toHaveBeenCalledWith("leg-queued-1");
  expect(sessionStorage.getItem(CONTROL_KEY)).toBeNull();
  expect(sessionStorage.getItem(CONTROL_IDS_KEY)).toBeNull();

  // 严禁对旧行调用 rebind_outbox
  expect(
    calls.some(
      (c) =>
        c.method === "POST" &&
        c.url.endsWith("/opencode/actions") &&
        (c.body as { operation?: { kind?: string } })?.operation?.kind === "rebind_outbox"
    )
  ).toBe(false);

  // 解锁后下一次正常控制操作成功
  await waitFor(() => expect(screen.getByTestId("outbox-retract-new-q-1")).not.toBeDisabled());
  fireEvent.click(screen.getByTestId("outbox-retract-new-q-1"));
  await waitFor(() =>
    expect(
      calls.some(
        (c) =>
          c.method === "POST" &&
          c.url.endsWith("/opencode/actions") &&
          (c.body as { operation?: { kind?: string } })?.operation?.kind === "retract_outbox"
      )
    ).toBe(true)
  );
});

it("B9/B11：旧孤儿 not_sent、unconfirmed、旧归档入口拒绝与有效设备阻断提示", async () => {
  vi.spyOn(window, "confirm").mockReturnValue(true);
  let legacyItems: LegacyOutboxItem[] = [
    {
      actionId: "leg-orphan",
      state: "not_sent",
      operation: "send",
      textSummary: "",
      attachmentCount: 0,
      reasonCode: null,
      paused: false,
      isOwner: true,
      ownerRevoked: false,
      canWithdrawToDraft: false,
      canArchiveRevoked: false,
    },
    {
      actionId: "leg-unc",
      state: "unconfirmed",
      operation: "send",
      textSummary: "待核对旧项",
      attachmentCount: 0,
      reasonCode: "timeout",
      paused: false,
      isOwner: true,
      ownerRevoked: false,
      canWithdrawToDraft: false,
      canArchiveRevoked: false,
    },
    {
      actionId: "leg-revoked",
      state: "unconfirmed",
      operation: "send",
      textSummary: "",
      attachmentCount: 0,
      reasonCode: "timeout",
      paused: false,
      isOwner: false,
      ownerRevoked: true,
      canWithdrawToDraft: false,
      canArchiveRevoked: true,
    },
    {
      actionId: "leg-other-valid",
      state: "unconfirmed",
      operation: "send",
      textSummary: "",
      attachmentCount: 0,
      reasonCode: "user_abandoned",
      paused: false,
      isOwner: false,
      ownerRevoked: false,
      canWithdrawToDraft: false,
      canArchiveRevoked: false,
    },
  ];
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST") {
        calls.push(url);
        if (url.endsWith("/leg-orphan/abandon-unconfirmed")) {
          legacyItems = legacyItems.filter((i) => i.actionId !== "leg-orphan");
          return new Response(
            JSON.stringify({
              actionId: "leg-orphan",
              state: "not_sent",
              reasonCode: "user_abandoned",
            })
          );
        }
        if (url.endsWith("/leg-unc/abandon-unconfirmed")) {
          legacyItems = legacyItems.map((i) =>
            i.actionId === "leg-unc" ? { ...i, reasonCode: "user_abandoned" } : i
          );
          return new Response(
            JSON.stringify({
              actionId: "leg-unc",
              state: "unconfirmed",
              reasonCode: "user_abandoned",
            })
          );
        }
      }
      return new Response(
        JSON.stringify({
          sessionId: "s",
          revision: 6,
          paused: false,
          items: [],
          legacyItems,
        })
      );
    })
  );

  // 模拟刷新后仍有孤儿控制锁
  sessionStorage.setItem(CONTROL_KEY, "leg-orphan");
  sessionStorage.setItem(CONTROL_IDS_KEY, JSON.stringify(["leg-orphan"]));
  simulateF5Refresh();

  const onResolved = vi.fn();
  render(
    <OpenCodeNativeQueue
      sessionId="s"
      bindingToken="binding-1"
      onLegacyActionResolved={onResolved}
    />
  );

  const orphanRow = await screen.findByTestId("outbox-legacy-leg-orphan");
  fireEvent.click(within(orphanRow).getByTestId("outbox-legacy-cleanup-leg-orphan"));
  await waitFor(() => expect(screen.queryByTestId("outbox-legacy-leg-orphan")).toBeNull());
  expect(sessionStorage.getItem(CONTROL_KEY)).toBeNull();
  expect(onResolved).toHaveBeenCalledWith("leg-orphan");

  const uncRow = screen.getByTestId("outbox-legacy-leg-unc");
  fireEvent.click(within(uncRow).getByTestId("outbox-legacy-abandon-leg-unc"));
  await waitFor(() => expect(screen.queryByTestId("outbox-legacy-leg-unc")).toBeNull());

  const revRow = screen.getByTestId("outbox-legacy-revoked");
  expect(within(revRow).queryByRole("button")).toBeNull();
  expect(revRow).toHaveTextContent("电脑端");
  expect(calls.some((url) => url.endsWith("/archive-revoked"))).toBe(false);

  // 异有效设备不隐藏阻断事实，也不泄露他人正文
  const otherRow = screen.getByTestId("outbox-legacy-other");
  expect(otherRow).toBeInTheDocument();
  expect(otherRow).toHaveTextContent("需由原设备处理");
  expect(calls).toHaveLength(2);
});

it("D25 跨 F5 闭环：404 孤儿控制锚与 rebind 解锁，并核对全部 7 类写操作锁语义", async () => {
  vi.spyOn(window, "confirm").mockReturnValue(true);
  // 先核对 6 类面板锚（send/set_agent/stop/answer/decide/retract）跨 F5 锁定与解锁语义
  const panelKinds: OpenCodeActionAnchorKind[] = [
    "send",
    "set_agent",
    "stop",
    "answer",
    "decide",
    "retract",
  ];
  for (const kind of panelKinds) {
    const id = `anchor-${kind}`;
    expect(
      addActionAnchor("s", {
        actionId: id,
        kind,
        targetId: `target-${kind}`,
        windowIdentity: "win-1",
      })
    ).toBe(true);
  }
  resetActionAnchorMemoryForTests();
  for (const kind of panelKinds) {
    expect(hasUnresolvedAction("s", kind, `target-${kind}`, "binding-1", "win-1")).toBe(true);
    removeActionAnchor("s", `anchor-${kind}`);
    expect(hasUnresolvedAction("s", kind, `target-${kind}`, "binding-1", "win-1")).toBe(false);
  }

  // 第 7 类：rebind / 队列控制锚在 404 孤儿态下跨 F5 显示原因 -> 放弃解锁 -> rebind_outbox 成功
  sessionStorage.setItem(CONTROL_KEY, "ctrl-404");
  sessionStorage.setItem(CONTROL_IDS_KEY, JSON.stringify(["ctrl-404"]));
  simulateF5Refresh();

  const actionsPosted: unknown[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/opencode/actions/ctrl-404")) {
        return new Response(JSON.stringify({ error: "OC_ACTION_NOT_FOUND" }), { status: 404 });
      }
      if (init?.method === "POST" && url.endsWith("/opencode/actions")) {
        const body = JSON.parse(String(init.body));
        actionsPosted.push(body);
        return new Response(JSON.stringify({ actionId: body.actionId, state: "settled" }));
      }
      return new Response(
        JSON.stringify({
          sessionId: "s",
          revision: 7,
          paused: false,
          items: [
            {
              actionId: "q-rebind-1",
              owner: "tuvis",
              state: "queued",
              reasonCode: "OC_BINDING_STALE",
              textSummary: "待重绑项",
              attachmentCount: 0,
            },
          ],
          legacyItems: [],
        })
      );
    })
  );

  render(
    <OpenCodeNativeQueue
      sessionId="s"
      bindingToken="binding-1"
      operationDecisions={{ rebind_outbox: { compatibility: "supported", allowed: true } }}
    />
  );

  const lockBox = await screen.findByTestId("outbox-unknown");
  const rebindBtn = await screen.findByTestId("outbox-rebind-q-rebind-1");
  expect(rebindBtn).toBeDisabled();

  // 手动核对命中 404 -> 同源原因文案清晰说明 404 孤儿锁
  fireEvent.click(within(lockBox).getByText("只读核对"));
  await waitFor(() => expect(screen.getByTestId("outbox-lock-reason")).toHaveTextContent("404"));
  expect(rebindBtn).toBeDisabled();

  // 点击放弃核对 -> 服务端证实孤儿后清除 sessionStorage 锁 -> 下一次 rebind_outbox 成功
  fireEvent.click(screen.getByTestId("outbox-abandon-verification"));
  await waitFor(() => expect(sessionStorage.getItem(CONTROL_KEY)).toBeNull());
  expect(sessionStorage.getItem(CONTROL_IDS_KEY)).toBeNull();
  await waitFor(() => expect(screen.getByTestId("outbox-rebind-q-rebind-1")).not.toBeDisabled());
  fireEvent.click(screen.getByTestId("outbox-rebind-q-rebind-1"));
  await waitFor(() => expect(actionsPosted).toHaveLength(1));
  expect((actionsPosted[0] as { operation?: unknown }).operation).toEqual({
    kind: "rebind_outbox",
    targetActionId: "q-rebind-1",
  });
});

it("FixRound1：含附件旧项提示仅恢复文字、活代际 dispatching 禁归档、anchor 在场时遗留错误仍独立可见", async () => {
  const confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(false);
  const legacyItems: LegacyOutboxItem[] = [
    {
      actionId: "leg-att-1",
      state: "queued",
      operation: "send",
      textSummary: "带附件旧消息",
      attachmentCount: 2,
      reasonCode: null,
      paused: true,
      isOwner: true,
      ownerRevoked: false,
      canWithdrawToDraft: true,
      canArchiveRevoked: false,
    },
    {
      actionId: "leg-live-disp",
      state: "dispatching",
      operation: "send",
      textSummary: "",
      attachmentCount: 0,
      reasonCode: null,
      paused: false,
      isOwner: false,
      ownerRevoked: true,
      liveDispatching: true,
      canWithdrawToDraft: false,
      canArchiveRevoked: false,
    },
  ];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/opencode/outbox/withdraw-legacy")) {
        return new Response(JSON.stringify({ error: "OC_STORE_FAILED" }), { status: 500 });
      }
      return new Response(
        JSON.stringify({
          sessionId: "s",
          revision: 8,
          paused: false,
          items: [],
          legacyItems,
        })
      );
    })
  );

  // 即使控制锚在场，遗留错误也必须独立渲染
  sessionStorage.setItem(CONTROL_KEY, "ctrl-hold");
  sessionStorage.setItem(CONTROL_IDS_KEY, JSON.stringify(["ctrl-hold"]));
  simulateF5Refresh();

  const onPrepare = vi.fn(() => vi.fn());
  const onResolved = vi.fn();
  render(
    <OpenCodeNativeQueue
      sessionId="s"
      bindingToken="binding-1"
      onPrepareLegacyDraft={onPrepare}
      onLegacyActionResolved={onResolved}
    />
  );

  // 附件徽标与活代际 dispatching 禁归档提示
  await screen.findByTestId("outbox-legacy-attachments-leg-att-1");
  expect(screen.queryByTestId("outbox-legacy-archive-leg-live-disp")).toBeNull();
  expect(document.body.innerHTML).not.toContain("leg-live-disp");
  expect(screen.getByTestId("outbox-legacy-live-dispatching")).toHaveTextContent(
    "正在当前进程执行中，无法归档。"
  );

  // 取消附件警告确认时不发起撤回
  fireEvent.click(screen.getByTestId("outbox-legacy-withdraw-leg-att-1"));
  expect(confirmSpy).toHaveBeenCalledWith(expect.stringContaining("附件不会自动恢复"));
  expect(onPrepare).not.toHaveBeenCalled();

  // 确认后撤回失败：即便 anchor !== null，仍独立显示 outbox-legacy-error，且不调 onResolved
  confirmSpy.mockReturnValue(true);
  fireEvent.click(screen.getByTestId("outbox-legacy-withdraw-leg-att-1"));
  await waitFor(() => expect(screen.getByTestId("outbox-legacy-error")).toBeInTheDocument());
  expect(onResolved).not.toHaveBeenCalled();
  expect(legacyItems).toHaveLength(2);
});

it("WP-5 Minor：遗留行 verify 失败时也设置 outbox-legacy-error", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (method === "POST" && url.includes("/verify")) {
        return new Response(JSON.stringify({ error: "OC_READ_BUSY" }), { status: 503 });
      }
      return new Response(
        JSON.stringify({
          sessionId: "s",
          revision: 1,
          paused: false,
          items: [],
          legacyItems: [
            {
              actionId: "leg-verify-fail",
              state: "unconfirmed",
              operation: "send",
              textSummary: "待核对旧项",
              attachmentCount: 0,
              reasonCode: "timeout",
              paused: false,
              isOwner: true,
              ownerRevoked: false,
              canWithdrawToDraft: false,
              canArchiveRevoked: false,
            },
          ],
        })
      );
    })
  );
  render(<OpenCodeNativeQueue sessionId="s" bindingToken="binding-1" />);
  const verifyBtn = await screen.findByTestId("outbox-legacy-verify-leg-verify-fail");
  fireEvent.click(verifyBtn);
  await waitFor(() => expect(screen.getByTestId("outbox-legacy-error")).toBeInTheDocument());
});
