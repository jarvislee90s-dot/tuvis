import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import React, { useState } from "react";
import { hash } from "fast-sha256";
import MessageComposer, { uiaRecoveryKey } from "@/mobile/MessageComposer";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

const actionId = "a1111111-1111-4111-8111-111111111111";
const actionTicket = "synthetic-ticket-for-action-a";
const session = { id: "thread-a", agentType: "codex", form: "app" };
const uiaInfo = {
  injectable: true,
  visibility: "after_refresh",
  channels: ["desktop_uia"],
  route: "desktop_uia",
  textOnly: true,
  attachmentUploadOnly: false,
  attachmentUnavailableReasonCode: "uia_text_only",
  actionId,
  actionTicket,
  ticketExpiresInMs: 60000,
  pairingScope: "synthetic-pairing-a",
  hostId: "synthetic-host-a",
};
const observed = { status: "desktop_uia_observed", route: "desktop_uia", actionId };
const observedView = {
  actionId,
  state: "settled",
  stage: "settled",
  position: null,
  receipt: {
    actionId,
    route: "desktop_uia",
    delivery: "accepted",
    reasonCode: "desktop_uia_observed",
    turnId: null,
    envelopeId: null,
  },
};
let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function setup(
  options: {
    pending?: boolean;
    noTicket?: boolean;
    manualChecks?: boolean;
    checkView?: Record<string, unknown>;
  } = {}
) {
  let info: Record<string, unknown> = options.noTicket
    ? { ...uiaInfo, actionTicket: undefined }
    : { ...uiaInfo };
  let resolvePost: ((response: Response) => void) | undefined;
  let rejectPost: ((error: Error) => void) | undefined;
  let discoverAction = false;
  const bodies: Record<string, unknown>[] = [];
  const requests: string[] = [];
  const checks: Array<{ resolve: (response: Response) => void; reject: (error: Error) => void }> =
    [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    requests.push(url);
    if (url.includes("/session-send-info")) return Response.json(info);
    if (url.includes("/codex/action?")) {
      const requested = new URL(url, "http://localhost").searchParams.get("action_id");
      if (requested === null && discoverAction)
        return Response.json({
          actionId,
          state: "unknown",
          status: "desktop_uia_maybe_submitted",
          route: "desktop_uia",
          position: null,
          receipt: null,
          uiaDiscovered: true,
        });
      if (requested !== actionId) return new Response(null, { status: 404 });
      if (options.manualChecks)
        return new Promise<Response>((resolve, reject) => {
          checks.push({ resolve, reject });
        });
      return Response.json(options.checkView ?? observedView);
    }
    if (url.endsWith("/session-send")) {
      const body = JSON.parse(String(init?.body));
      bodies.push(body);
      if (
        body.actionId !== actionId ||
        body.actionTicket !== actionTicket ||
        body.codexRoute !== "desktop_uia"
      ) {
        return Response.json({ error: "uia_ticket_missing_or_mismatched" }, { status: 403 });
      }
      if (options.pending)
        return new Promise<Response>((resolve, reject) => {
          resolvePost = resolve;
          rejectPost = reject;
        });
      if (options.noTicket) return Response.json({ error: "uia_ticket_missing" }, { status: 403 });
      return Response.json(observed);
    }
    if (url.includes("/session-approve-options"))
      return Response.json({ available: false, options: [] });
    if (url.includes("/session-question"))
      return Response.json({ available: false, questions: [] });
    if (url.includes("/channel"))
      return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    return Response.json({ items: [] });
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    bodies,
    requests,
    checks,
    setDiscovery: (enabled: boolean) => {
      discoverAction = enabled;
    },
    setInfo: (next: Record<string, unknown>) => {
      info = next;
    },
    resolvePost: (body: Record<string, unknown> = observed) => resolvePost?.(Response.json(body)),
    rejectPost: () => rejectPost?.(new TypeError("synthetic connection loss")),
  };
}

// send-info 会扣除请求耗时，剩余票期不能与服务端静态夹具逐毫秒相等。
function sendInfoExpected(info: Record<string, unknown>) {
  const expected = JSON.parse(JSON.stringify(info));
  if (typeof expected.ticketExpiresInMs === "number") {
    expected.ticketExpiresInMs = expect.any(Number);
  }
  return expect.objectContaining(expected);
}

async function submit(text = "原始提交") {
  const input = await screen.findByTestId("composer-input");
  fireEvent.change(input, { target: { value: text } });
  await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("composer-send"));
  return input;
}

describe("T2 UIA 真实字段与恢复", () => {
  it("A 重挂恢复旧 X 时共享 Y 不顶掉 X，按序核对且不再 POST", async () => {
    const yId = "b2222222-2222-4222-8222-222222222222";
    const yTicket = "synthetic-ticket-y";
    let info: Record<string, unknown> = { ...uiaInfo };
    const posts: Record<string, unknown>[] = [];
    const checks: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/session-send-info")) return Response.json(info);
        if (url.includes("/codex/action?")) {
          const id = new URL(url, "http://localhost").searchParams.get("action_id");
          if (!id) return new Response(null, { status: 404 });
          checks.push(id);
          return Response.json({
            ...observedView,
            actionId: id,
            receipt: { ...observedView.receipt, actionId: id },
          });
        }
        if (url.endsWith("/session-send")) {
          const body = JSON.parse(String(init?.body));
          posts.push(body);
          if (
            body.codexRoute !== "desktop_uia" ||
            !(
              (body.actionId === actionId && body.actionTicket === actionTicket) ||
              (body.actionId === yId && body.actionTicket === yTicket)
            )
          )
            return Response.json({ error: "ticket_mismatch" }, { status: 403 });
          return Response.json({
            status: "desktop_uia_maybe_submitted",
            route: "desktop_uia",
            actionId: body.actionId,
          });
        }
        if (url.includes("/channel"))
          return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
        return Response.json({ items: [], available: false, questions: [] });
      })
    );
    const onDraftA = vi.fn();
    const a = render(
      <MessageComposer
        session={session}
        draftText="X 原稿"
        draftTextRevision={5}
        draftHostEpoch="tab-A"
        onDraftTextChange={onDraftA}
      />
    );
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(posts).toHaveLength(1));
    await within(a.container).findByRole("button", { name: "只读核对，不重新发送" });
    a.unmount();
    const b = render(<MessageComposer session={session} draftHostEpoch="tab-B" />);
    fireEvent.click(
      await within(b.container).findByRole("button", { name: "只读核对，不重新发送" })
    );
    await waitFor(() => expect(checks).toEqual([actionId]));
    info = { ...uiaInfo, actionId: yId, actionTicket: yTicket };
    const bInput = within(b.container).getByTestId("composer-input");
    fireEvent.change(bInput, { target: { value: "Y 的新稿" } });
    // B 结案后换发新票；用刷新信号使产品实际接收 Y 的资格。
    b.rerender(
      <MessageComposer session={session} draftHostEpoch="tab-B" refreshSendInfoSignal={1} />
    );
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1]).toMatchObject({
      actionId: yId,
      actionTicket: yTicket,
      codexRoute: "desktop_uia",
    });
    const a2 = render(
      <MessageComposer
        session={session}
        draftText="X 原稿"
        draftTextRevision={5}
        draftHostEpoch="tab-A"
        onDraftTextChange={onDraftA}
      />
    );
    const checkA = await within(a2.container).findByRole("button", {
      name: "只读核对，不重新发送",
    });
    fireEvent.click(checkA);
    await waitFor(() => expect(checks).toEqual([actionId, actionId]));
    await waitFor(() => expect(onDraftA).toHaveBeenCalledWith("", 5));
    fireEvent.click(
      await within(a2.container).findByRole("button", { name: "只读核对，不重新发送" })
    );
    await waitFor(() => expect(checks).toEqual([actionId, actionId, yId]));
    expect(posts).toHaveLength(2);
  });
  it.each([
    ["原挂载", "storage"],
    ["原挂载", "资格刷新"],
    ["owner 槽恢复", "storage"],
    ["owner 槽恢复", "资格刷新"],
  ] as const)(
    "%s的 X 结案后通过%s发现 Y，迟到 X GET 和 POST 不覆盖 Y 或新稿",
    async (origin, signal) => {
      const yId = "b2222222-2222-4222-8222-222222222222";
      let info: Record<string, unknown> = { ...uiaInfo };
      const posts: string[] = [];
      const checks: string[] = [];
      const actionRequests: Array<{ id: string | null; method: string }> = [];
      let releaseXPost!: (response: Response) => void;
      let releaseXGet!: (response: Response) => void;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          if (url.includes("/session-send-info")) return Response.json(info);
          if (url.includes("/codex/action?")) {
            const id = new URL(url, "http://localhost").searchParams.get("action_id");
            actionRequests.push({ id, method: init?.method ?? "GET" });
            if (!id)
              return posts.includes(yId)
                ? Response.json({
                    actionId: yId,
                    state: "unknown",
                    status: "desktop_uia_maybe_submitted",
                    route: "desktop_uia",
                    position: null,
                    receipt: null,
                    uiaDiscovered: true,
                  })
                : new Response(null, { status: 404 });
            checks.push(id);
            if (id === actionId && checks.filter((item) => item === actionId).length === 1)
              return new Promise<Response>((resolve) => {
                releaseXGet = resolve;
              });
            return Response.json(
              id === actionId
                ? observedView
                : {
                    actionId: yId,
                    state: "unknown",
                    status: "desktop_uia_maybe_submitted",
                    route: "desktop_uia",
                    position: null,
                    receipt: null,
                  }
            );
          }
          if (url.endsWith("/session-send")) {
            const id = JSON.parse(String(init?.body)).actionId as string;
            posts.push(id);
            if (id === actionId)
              return new Promise<Response>((resolve) => {
                releaseXPost = resolve;
              });
            return Response.json({
              status: "desktop_uia_maybe_submitted",
              route: "desktop_uia",
              actionId: id,
            });
          }
          return Response.json({ items: [], available: false, questions: [] });
        })
      );
      let a = render(
        <MessageComposer session={session} draftHostEpoch="tab-A" refreshSendInfoSignal={0} />
      );
      let inputA = await within(a.container).findByTestId("composer-input");
      fireEvent.change(inputA, { target: { value: "X 原稿" } });
      await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
      fireEvent.click(within(a.container).getByTestId("composer-send"));
      await waitFor(() => expect(posts).toEqual([actionId]));
      if (origin === "owner 槽恢复") {
        expect(localStorage.getItem(`${uiaRecoveryKey(session, uiaInfo)}:owner:tab-A`)).toContain(
          actionId
        );
        a.unmount();
        a = render(
          <MessageComposer session={session} draftHostEpoch="tab-A" refreshSendInfoSignal={0} />
        );
        inputA = await within(a.container).findByTestId("composer-input");
      }
      const checkX = await within(a.container).findByRole("button", {
        name: "只读核对，不重新发送",
      });
      fireEvent.click(checkX);
      await waitFor(() => expect(checks).toEqual([actionId]));
      fireEvent.click(checkX);
      await waitFor(() => expect(checks).toEqual([actionId, actionId]));
      await waitFor(() =>
        expect(
          within(a.container).queryByRole("button", { name: "只读核对，不重新发送" })
        ).toBeNull()
      );
      fireEvent.change(inputA, { target: { value: "A 新稿" } });
      info = { ...uiaInfo, actionId: yId, actionTicket: "ticket-y" };
      const b = render(<MessageComposer session={session} draftHostEpoch="tab-B" />);
      const inputB = await within(b.container).findByTestId("composer-input");
      fireEvent.change(inputB, { target: { value: "Y 原稿" } });
      await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
      fireEvent.click(within(b.container).getByTestId("composer-send"));
      await waitFor(() => expect(posts).toEqual([actionId, yId]));
      await within(b.container).findByRole("button", { name: "只读核对，不重新发送" });
      if (signal === "storage") {
        const key = uiaRecoveryKey(session, uiaInfo);
        act(() =>
          window.dispatchEvent(
            new StorageEvent("storage", { key, newValue: localStorage.getItem(key) })
          )
        );
      } else {
        info = {
          injectable: false,
          route: "desktop_uia",
          reasonCode: "uia_action_unresolved",
          pairingScope: uiaInfo.pairingScope,
          hostId: uiaInfo.hostId,
        };
        a.rerender(
          <MessageComposer session={session} draftHostEpoch="tab-A" refreshSendInfoSignal={1} />
        );
      }
      await within(a.container).findByRole("button", { name: "只读核对，不重新发送" });
      const key = uiaRecoveryKey(session, uiaInfo);
      const assertYIntact = () => {
        expect(localStorage.getItem(key)).toContain(yId);
        expect(inputA).toHaveValue("A 新稿");
        expect(
          within(a.container).getByRole("button", { name: "只读核对，不重新发送" })
        ).toBeVisible();
        expect(posts).toEqual([actionId, yId]);
      };
      assertYIntact();
      await act(async () => releaseXGet(Response.json(observedView)));
      assertYIntact();
      await act(async () => releaseXPost(Response.json(observed)));
      assertYIntact();
      const beforeYCheck = actionRequests.length;
      fireEvent.click(within(a.container).getByRole("button", { name: "只读核对，不重新发送" }));
      await waitFor(() => expect(checks).toEqual([actionId, actionId, yId]));
      expect(actionRequests.slice(beforeYCheck)).toEqual([{ id: yId, method: "GET" }]);
      assertYIntact();
    }
  );

  it("标签 A 已打开时标签 B 新建未决动作，A 刷新资格后无需重挂即可发现并只读核对", async () => {
    const io = setup({ pending: true });
    const readyA = vi.fn();
    const a = render(
      <MessageComposer session={session} refreshSendInfoSignal={0} onSendInfo={readyA} />
    );
    const inputA = await within(a.container).findByTestId("composer-input");
    await waitFor(() => expect(readyA).toHaveBeenCalledWith(sendInfoExpected(uiaInfo)));
    expect(within(a.container).queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    const b = render(<MessageComposer session={session} />);
    const inputB = await within(b.container).findByTestId("composer-input");
    fireEvent.change(inputB, { target: { value: "B 标签发出的消息" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    await act(async () => {
      io.resolvePost({ status: "desktop_uia_maybe_submitted", actionId, route: "desktop_uia" });
    });
    expect(
      await within(b.container).findByRole("button", { name: "只读核对，不重新发送" })
    ).toBeVisible();
    io.setDiscovery(true);
    const unresolved = {
      injectable: false,
      route: "desktop_uia",
      reasonCode: "uia_action_unresolved",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    };
    io.setInfo(unresolved);
    a.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} onSendInfo={readyA} />);
    await waitFor(() => expect(readyA).toHaveBeenCalledWith(expect.objectContaining(unresolved)));
    expect(within(a.container).getByTestId("composer-input")).toBe(inputA);
    const check = await within(a.container).findByRole("button", { name: "只读核对，不重新发送" });
    fireEvent.click(check);
    await waitFor(() =>
      expect(within(a.container).getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(
      io.requests.some((url) => url.includes("/codex/action?") && url.includes(actionId))
    ).toBe(true);
    expect(io.bodies).toHaveLength(1);
  });
  it("按领票响应的原动作和票据向原 App 线程显式提交", async () => {
    const { bodies } = setup();
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toMatchObject({
      sessionId: session.id,
      text: "原始提交",
      actionId,
      actionTicket,
      codexRoute: "desktop_uia",
    });
    await screen.findByTestId("send-receipt-desktop-uia");
    expect(input).toHaveValue("");
  });

  it("缺少票据不能显示成功或清除草稿", async () => {
    const io = setup({ noTicket: true });
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "原始提交" } });
    await waitFor(() =>
      expect(io.requests.some((url) => url.includes("/session-send-info"))).toBe(true)
    );
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(screen.queryByTestId("send-receipt-delivering")).toBeNull());
    expect(screen.queryByTestId("send-receipt-desktop-uia")).toBeNull();
    expect(input).toHaveValue("原始提交");
  });

  it.each(["迟到回执", "迟到断网"] as const)("GET 先结案后%s不重新锁定或清除新稿", async (late) => {
    const io = setup({ pending: true });
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    expect(io.bodies[0]).toMatchObject({ actionId, actionTicket, codexRoute: "desktop_uia" });
    fireEvent.change(input, { target: { value: "未提交的新稿" } });
    // GET 终态后下一次 send-info 签发新的动作及票据，旧票不可再用。
    io.setInfo({
      ...uiaInfo,
      actionId: "b2222222-2222-4222-8222-222222222222",
      actionTicket: "synthetic-ticket-for-action-b",
    });
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(input).toHaveValue("未提交的新稿");
    await act(async () => {
      if (late === "迟到回执") io.resolvePost();
      else io.rejectPost();
    });
    expect(input).toHaveValue("未提交的新稿");
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(io.bodies).toHaveLength(1);
    expect(
      io.requests.some((url) => url.includes("/codex/action?") && url.includes(actionId))
    ).toBe(true);
  });

  it("UIA 切换 IPC 后仍可核对原 UIA 动作", async () => {
    const io = setup({ pending: true });
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    io.setInfo({
      injectable: true,
      channels: ["desktop_ipc"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    expect(io.bodies).toHaveLength(1);
  });

  it.each([
    [
      "当前 IPC 成功响应缺少范围",
      {
        injectable: true,
        channels: ["headless_codex_queue", "headless_codex_exec"],
        visibility: "realtime",
        route: "desktop_ipc",
      },
    ],
    ["UIA 响应缺少 pairingScope", { ...uiaInfo, pairingScope: undefined }],
    ["UIA 响应缺少 hostId", { ...uiaInfo, hostId: undefined }],
  ])("%s时不丢失原 UIA 动作", async (_name, nextInfo) => {
    const io = setup({ pending: true });
    const onSendInfo = vi.fn();
    const view = render(
      <MessageComposer session={session} refreshSendInfoSignal={0} onSendInfo={onSendInfo} />
    );
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    io.setInfo(nextInfo);
    view.rerender(
      <MessageComposer session={session} refreshSendInfoSignal={1} onSendInfo={onSendInfo} />
    );
    await waitFor(() => expect(onSendInfo).toHaveBeenCalledWith(sendInfoExpected(nextInfo)));
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(
      io.requests.some((url) => url.includes("/codex/action?") && url.includes(actionId))
    ).toBe(true);
    expect(io.bodies).toHaveLength(1);
  });

  it.each([
    ["宿主冲突且配对范围缺失", { ...uiaInfo, pairingScope: undefined, hostId: "synthetic-host-b" }],
    [
      "配对范围冲突且宿主缺失",
      { ...uiaInfo, pairingScope: "synthetic-pairing-b", hostId: undefined },
    ],
  ])("%s时不得沿用旧动作", async (_label, changed) => {
    const io = setup({ pending: true });
    const received = vi.fn();
    const view = render(
      <MessageComposer session={session} refreshSendInfoSignal={0} onSendInfo={received} />
    );
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    const before = io.requests.filter(
      (url) => url.includes("/codex/action?") && url.includes(actionId)
    ).length;
    io.setInfo(changed);
    view.rerender(
      <MessageComposer session={session} refreshSendInfoSignal={1} onSendInfo={received} />
    );
    await waitFor(() => expect(received).toHaveBeenCalledWith(sendInfoExpected(changed)));
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    expect(
      io.requests.filter((url) => url.includes("/codex/action?") && url.includes(actionId))
    ).toHaveLength(before);
    expect(io.bodies).toHaveLength(1);
  });

  it("旧宿主 POST 在途时切换宿主，迟到回执不锁定或清除新宿主草稿", async () => {
    const io = setup({ pending: true });
    const received = vi.fn();
    const view = render(
      <MessageComposer session={session} refreshSendInfoSignal={0} onSendInfo={received} />
    );
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    const other = {
      ...uiaInfo,
      hostId: "synthetic-host-b",
      actionId: "b2222222-2222-4222-8222-222222222222",
      actionTicket: "synthetic-ticket-for-action-b",
    };
    io.setInfo(other);
    view.rerender(
      <MessageComposer session={session} refreshSendInfoSignal={1} onSendInfo={received} />
    );
    await waitFor(() => expect(received).toHaveBeenCalledWith(sendInfoExpected(other)));
    fireEvent.change(input, { target: { value: "新宿主草稿" } });
    await act(async () => {
      io.resolvePost();
    });
    expect(input).toHaveValue("新宿主草稿");
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    expect(screen.queryByTestId("send-receipt-desktop-uia")).toBeNull();
    expect(screen.getByTestId("composer-send")).toBeEnabled();
    expect(io.bodies).toHaveLength(1);
  });

  it.each(["迟到在途", "迟到断网"] as const)("GET 已知置前和导航后%s不丢失事实", async (late) => {
    const io = setup({
      pending: true,
      checkView: {
        actionId,
        state: "unknown",
        position: null,
        status: "desktop_uia_maybe_submitted",
        reasonCode: "uia_delivery_unconfirmed",
        receipt: null,
        uiaForegroundMayHaveOccurred: true,
        uiaNavigationMayHaveOccurred: true,
      },
    });
    render(<MessageComposer session={session} />);
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    const receipt = await screen.findByTestId("send-receipt-desktop-uia");
    await waitFor(() => expect(receipt).toHaveTextContent("曾尝试将 Codex 置前"));
    expect(receipt).toHaveTextContent("桌面可能已切换到目标会话");
    await act(async () => {
      if (late === "迟到断网") io.rejectPost();
      else io.resolvePost({ status: "desktop_uia_in_progress", route: "desktop_uia", actionId });
    });
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent("曾尝试将 Codex 置前");
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent(
      "桌面可能已切换到目标会话"
    );
    expect(io.bodies).toHaveLength(1);
  });

  it("同动作同级 GET 分别观察到置前和导航时两项事实均保留", async () => {
    const io = setup({ pending: true, manualChecks: true });
    render(<MessageComposer session={session} />);
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    const check = await screen.findByRole("button", { name: "只读核对，不重新发送" });
    fireEvent.click(check);
    await waitFor(() => expect(io.checks).toHaveLength(1));
    await act(async () => {
      io.checks[0].resolve(
        Response.json({
          actionId,
          state: "unknown",
          status: "desktop_uia_maybe_submitted",
          position: null,
          receipt: null,
          uiaForegroundMayHaveOccurred: true,
          uiaNavigationMayHaveOccurred: false,
        })
      );
    });
    expect(await screen.findByTestId("send-receipt-desktop-uia")).toHaveTextContent(
      "曾尝试将 Codex 置前"
    );
    fireEvent.click(screen.getByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() => expect(io.checks).toHaveLength(2));
    await act(async () => {
      io.checks[1].resolve(
        Response.json({
          actionId,
          state: "unknown",
          status: "desktop_uia_maybe_submitted",
          position: null,
          receipt: null,
          uiaForegroundMayHaveOccurred: false,
          uiaNavigationMayHaveOccurred: true,
        })
      );
    });
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent(
        "桌面可能已切换到目标会话"
      )
    );
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent("曾尝试将 Codex 置前");
    expect(io.bodies).toHaveLength(1);
  });

  it("GET 已提示可能提交后，迟到 POST in_progress 不降低证据提示", async () => {
    const io = setup({
      pending: true,
      checkView: {
        actionId,
        state: "unknown",
        position: null,
        status: "desktop_uia_maybe_submitted",
        reasonCode: "uia_delivery_unconfirmed",
        receipt: null,
      },
    });
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "maybeSubmitted"
      )
    );
    await act(async () => {
      io.resolvePost({ status: "desktop_uia_in_progress", route: "desktop_uia", actionId });
    });
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "maybeSubmitted"
    );
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent("可能已发送");
    expect(input).toHaveValue("原始提交");
    expect(screen.getByRole("button", { name: "只读核对，不重新发送" })).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it("并发核对先得到终态、后一个 GET 断网时保持终态和新稿", async () => {
    const io = setup({ pending: true, manualChecks: true });
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    fireEvent.change(input, { target: { value: "并发核对期间的新稿" } });
    const check = await screen.findByRole("button", { name: "只读核对，不重新发送" });
    fireEvent.click(check);
    fireEvent.click(check);
    await waitFor(() => expect(io.checks).toHaveLength(2));
    io.setInfo({
      ...uiaInfo,
      actionId: "b2222222-2222-4222-8222-222222222222",
      actionTicket: "synthetic-ticket-for-action-b",
    });
    await act(async () => {
      io.checks[0].resolve(Response.json(observedView));
    });
    expect(await screen.findByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "observed"
    );
    await act(async () => {
      io.checks[1].reject(new TypeError("synthetic check network loss"));
    });
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "observed"
    );
    expect(input).toHaveValue("并发核对期间的新稿");
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    expect(io.bodies).toHaveLength(1);
  });

  it("GET 返回 maybe_submitted 更新提示并继续保留原动作", async () => {
    const io = setup({
      pending: true,
      checkView: {
        actionId,
        state: "unknown",
        stage: "settled",
        position: null,
        status: "desktop_uia_maybe_submitted",
        reasonCode: "uia_delivery_unconfirmed",
        receipt: null,
      },
    });
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    expect(await screen.findByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "maybeSubmitted"
    );
    expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveTextContent("可能已发送");
    expect(input).toHaveValue("原始提交");
    expect(screen.getByRole("button", { name: "只读核对，不重新发送" })).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it("GET 已证未提交同时显示具体拒绝原因和可能置前事实", async () => {
    const io = setup({
      pending: true,
      checkView: {
        actionId,
        state: "settled",
        stage: "settled",
        position: null,
        status: "desktop_uia_not_touched",
        reasonCode: "uia_draft_present",
        uiaForegroundMayHaveOccurred: true,
        uiaEditorMayHoldDraft: false,
        receipt: { ...observedView.receipt, delivery: "not_sent", reasonCode: "uia_draft_present" },
      },
    });
    render(<MessageComposer session={session} />);
    const input = await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    const receipt = await screen.findByTestId("send-receipt-desktop-uia");
    await waitFor(() => expect(receipt).toHaveTextContent("桌面输入框已有草稿"));
    expect(receipt).toHaveTextContent("置前");
    expect(input).toHaveValue("原始提交");
    expect(io.bodies).toHaveLength(1);
  });

  it.each([
    ["重新配对", { pairingScope: "synthetic-pairing-b" }],
    ["更换宿主", { hostId: "synthetic-host-b" }],
  ])("%s后同线程不继承旧动作，回到原范围仍可只读核对", async (_label, changed) => {
    const io = setup({ pending: true });
    const first = render(<MessageComposer session={session} />);
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    expect(await screen.findByRole("button", { name: "只读核对，不重新发送" })).toBeVisible();
    first.unmount();

    io.setInfo({ ...uiaInfo, ...changed });
    const received = vi.fn();
    const next = render(<MessageComposer session={session} onSendInfo={received} />);
    await waitFor(() => expect(received).toHaveBeenCalledWith(sendInfoExpected(changed)));
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    expect(screen.queryByTestId("codex-recovery-panel")).toBeNull();
    // 新范围允许无动作 ID 的发现请求，但不得查询原范围动作。
    expect(
      io.requests.filter((url) => url.includes("/codex/action?") && url.includes(actionId))
    ).toHaveLength(0);
    next.unmount();

    io.setInfo({ ...uiaInfo });
    render(<MessageComposer session={session} />);
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(io.bodies).toHaveLength(1);
  });

  it("切卡后旧线程动作不锁新卡，返回原卡仍可核对", async () => {
    const io = setup({ pending: true });
    const view = render(<MessageComposer key="a" session={session} />);
    await submit();
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    view.rerender(<MessageComposer key="b" session={{ ...session, id: "thread-b" }} />);
    const newInput = await screen.findByTestId("composer-input");
    fireEvent.change(newInput, { target: { value: "B 卡草稿" } });
    expect(screen.queryByRole("button", { name: "只读核对，不重新发送" })).toBeNull();
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    view.rerender(<MessageComposer key="a" session={session} />);
    fireEvent.click(await screen.findByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(screen.getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    expect(io.bodies).toHaveLength(1);
  });

  it("已有附件在 UIA 文本模式下保留并提示，不上传也不发送", async () => {
    const io = setup();
    const open = vi.spyOn(XMLHttpRequest.prototype, "open");
    const attachment = {
      id: "existing",
      name: "existing.png",
      isImage: true,
      status: "ready" as const,
      attachmentId: "synthetic-attachment",
    };
    const updateAttachments = vi.fn();
    render(
      <MessageComposer
        session={session}
        attachments={[attachment]}
        onAttachmentsChange={updateAttachments}
      />
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "有附件的草稿" } });
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    expect(screen.getByTestId("attach-chip-existing")).toHaveTextContent("existing.png");
    expect(document.getElementById("composer-attachment-unavailable")).toBeVisible();
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(screen.getByTestId("attach-chip-existing")).toHaveTextContent("existing.png");
    expect(input).toHaveValue("有附件的草稿");
    expect(updateAttachments).not.toHaveBeenCalled();
    expect(io.bodies).toHaveLength(0);
    expect(
      open.mock.calls.filter(([, url]) => String(url).includes("/session-attachment"))
    ).toHaveLength(0);
  });

  it("文本通道对选择文件和粘贴图片均不发起上传", async () => {
    setup();
    const open = vi.spyOn(XMLHttpRequest.prototype, "open");
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    const file = new File(["synthetic"], "image.png", { type: "image/png" });
    fireEvent.change(screen.getByTestId("attach-file-input"), { target: { files: [file] } });
    fireEvent.paste(input, { clipboardData: { files: [file] } });
    expect(
      open.mock.calls.filter(([, url]) => String(url).includes("/session-attachment"))
    ).toHaveLength(0);
  });
});

const detailSession: Session = {
  id: session.id,
  agentType: "codex",
  projectName: "synthetic-project",
  projectPath: "/synthetic/project",
  title: "合成线程 A",
  gitBranch: null,
  githubUrl: null,
  status: "idle",
  lastMessage: null,
  lastMessageRole: null,
  lastActivityAt: "2026-12-02T00:00:00Z",
  pid: 1,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "app",
  jumpSupported: false,
  unread: false,
};

function staleProjection() {
  return {
    threadId: session.id,
    revision: 4,
    stale: true,
    availability: "compat_only",
    capabilities: {
      send: false,
      state: true,
      command: false,
      permissions: false,
      blockingInput: false,
    },
    runtimeStatus: "idle",
    contentState: "ready",
    messages: [
      {
        id: "ipc-old",
        text: "旧 IPC 正文",
        role: "assistant",
        kind: "agentMessage",
        ts: null,
        turnId: "old-turn",
      },
    ],
    truncated: false,
    pending: [],
  };
}

function setupDetail(options: { holdInfo?: boolean; holdPost?: boolean } = {}) {
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  let submitted = false;
  let formalMessages: Array<{
    seq: number;
    kind: string;
    content: string;
    turnId?: string;
    ts?: number | null;
    blocks?: Array<{ kind: string; turnId: string }>;
  }> = [
    { seq: 1, kind: "user", content: "正式历史中的新用户消息", turnId: "turn-new" },
    { seq: 2, kind: "assistant", content: "正式历史中的新回复", turnId: "turn-new" },
  ];
  let info: Record<string, unknown> = { ...uiaInfo };
  let releaseInfo: (() => void) | undefined;
  let releasePost: (() => void) | undefined;
  const bodies: Record<string, unknown>[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/session-send-info")) {
      if (options.holdInfo)
        return new Promise<Response>((resolve) => {
          releaseInfo = () => {
            options.holdInfo = false;
            resolve(Response.json(info));
          };
        });
      return Response.json(info);
    }
    if (url.endsWith("/session-send")) {
      const body = JSON.parse(String(init?.body));
      bodies.push(body);
      if (
        body.sessionId !== session.id ||
        body.actionId !== actionId ||
        body.actionTicket !== actionTicket ||
        body.codexRoute !== "desktop_uia"
      ) {
        return Response.json({ error: "uia_ticket_missing_or_mismatched" }, { status: 403 });
      }
      if (options.holdPost)
        return new Promise<Response>((resolve) => {
          releasePost = () => {
            submitted = true;
            resolve(Response.json(observed));
          };
        });
      submitted = true;
      return Response.json(observed);
    }
    if (url.includes("/session-messages"))
      return Response.json({
        messages: submitted
          ? formalMessages
          : [{ seq: 0, kind: "assistant", content: "旧正式历史" }],
        truncated: false,
        codexSavedSource: "rollout",
      });
    if (url.includes("/codex/thread/events")) return new Response("");
    if (url.includes("/codex/thread")) return Response.json(staleProjection());
    if (url.includes("/codex/queue"))
      return Response.json({ actions: [], blockedReasonCode: null });
    if (url.includes("/session-approve-options"))
      return Response.json({ available: false, options: [] });
    if (url.includes("/session-question"))
      return Response.json({ available: false, questions: [] });
    if (url.includes("/session-files")) return Response.json({ files: [], truncated: false });
    if (url.includes("/session-subagents")) return Response.json({ subagents: [] });
    if (url.includes("/channel"))
      return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    return Response.json({ items: [] });
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    bodies,
    fetchMock,
    setFormalMessages: (messages: typeof formalMessages) => {
      formalMessages = messages;
    },
    setInfo: (next: Record<string, unknown>) => {
      info = next;
    },
    holdInfo: () => {
      options.holdInfo = true;
    },
    releaseInfo: () => releaseInfo?.(),
    releasePost: () => releasePost?.(),
  };
}

describe("T2 原卡与正式历史", () => {
  it("跨标签迟结案 X 不覆盖 Y，IPC 覆盖两条消息后才切源", async () => {
    MockEventSource.reset();
    vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
    const yId = "b2222222-2222-4222-8222-222222222222";
    const yTicket = "synthetic-ticket-for-y";
    let info: Record<string, unknown> = { ...uiaInfo };
    let releaseX!: (r: Response) => void;
    let xChecks = 0;
    let ySent = false;
    const posts: Record<string, unknown>[] = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/session-send-info")) return Response.json(info);
      if (url.includes("/codex/action?")) {
        const requested = new URL(url, "http://localhost").searchParams.get("action_id");
        if (requested !== actionId) return new Response(null, { status: 404 });
        xChecks += 1;
        if (xChecks === 1)
          return new Promise<Response>((resolve) => {
            releaseX = resolve;
          });
        return Response.json(observedView);
      }
      if (url.endsWith("/session-send")) {
        const body = JSON.parse(String(init?.body));
        posts.push(body);
        if (
          body.actionId === actionId &&
          body.actionTicket === actionTicket &&
          body.codexRoute === "desktop_uia"
        )
          return Response.json({
            status: "desktop_uia_maybe_submitted",
            route: "desktop_uia",
            actionId,
          });
        if (
          body.actionId === yId &&
          body.actionTicket === yTicket &&
          body.codexRoute === "desktop_uia"
        ) {
          ySent = true;
          return Response.json({
            status: "desktop_uia_observed",
            route: "desktop_uia",
            actionId: yId,
          });
        }
        return Response.json({ error: "ticket_mismatch" }, { status: 403 });
      }
      if (url.includes("/session-messages"))
        return Response.json({
          messages: ySent
            ? [
                { seq: 1, kind: "user", content: "X 的正式问题", turnId: "turn-x" },
                { seq: 2, kind: "assistant", content: "X 的正式回复", turnId: "turn-x" },
                { seq: 3, kind: "user", content: "Y 的正式问题", turnId: "turn-y" },
                { seq: 4, kind: "assistant", content: "Y 的正式回复", turnId: "turn-y" },
              ]
            : [{ seq: 0, kind: "assistant", content: "旧正式历史" }],
          truncated: false,
          codexSavedSource: "rollout",
        });
      if (url.includes("/codex/thread/events")) return new Response("");
      if (url.includes("/codex/thread")) return Response.json(staleProjection());
      if (url.includes("/codex/queue"))
        return Response.json({ actions: [], blockedReasonCode: null });
      if (url.includes("/session-files")) return Response.json({ files: [], truncated: false });
      if (url.includes("/session-subagents")) return Response.json({ subagents: [] });
      if (url.includes("/channel"))
        return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      return Response.json({ items: [], available: false });
    });
    vi.stubGlobal("fetch", fetchMock);
    const b = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const esB = await waitFor(() => MockEventSource.latest());
    act(() => esB.emit("snapshot", staleProjection()));
    const bInput = await within(b.container).findByTestId("composer-input");
    fireEvent.change(bInput, { target: { value: "X 的正式问题" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await within(b.container).findByTestId("send-receipt-desktop-uia");
    const a = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const esA = await waitFor(() => {
      const value = MockEventSource.latest();
      expect(value).not.toBe(esB);
      return value;
    });
    act(() => esA.emit("snapshot", staleProjection()));
    fireEvent.click(
      await within(a.container).findByRole("button", { name: "只读核对，不重新发送" })
    );
    await waitFor(() => expect(xChecks).toBe(1));
    info = { ...uiaInfo, actionId: yId, actionTicket: yTicket };
    fireEvent.click(within(b.container).getByRole("button", { name: "只读核对，不重新发送" }));
    await waitFor(() =>
      expect(within(b.container).getByTestId("send-receipt-desktop-uia")).toHaveAttribute(
        "data-variant",
        "observed"
      )
    );
    fireEvent.change(bInput, { target: { value: "Y 的正式问题" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1]).toMatchObject({
      actionId: yId,
      actionTicket: yTicket,
      codexRoute: "desktop_uia",
    });
    expect(await within(b.container).findByText("Y 的正式回复")).toBeVisible();
    await act(async () => {
      releaseX(Response.json(observedView));
    });
    expect(await within(a.container).findByText("Y 的正式回复")).toBeVisible();
    info = {
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    };
    const ipcX = [
      {
        id: "ux",
        text: "X 的正式问题",
        role: "user",
        kind: "userMessage",
        ts: null,
        turnId: "turn-x",
      },
      {
        id: "ax",
        text: "X 的正式回复",
        role: "assistant",
        kind: "agentMessage",
        ts: null,
        turnId: "turn-x",
      },
    ];
    act(() =>
      esA.emit("state", {
        ...staleProjection(),
        revision: 50,
        stale: false,
        availability: "controllable",
        messages: ipcX,
      })
    );
    // 资格确已切到 IPC，再断言 Y 的保护；否则仍处 UIA 路由会假通过。
    await waitFor(() =>
      expect(within(a.container).queryByTestId("codex-uia-send-note")).toBeNull()
    );
    expect(within(a.container).getByTestId("codex-history-source")).toHaveAttribute(
      "data-source",
      "rollout"
    );
    expect(within(a.container).getByText("Y 的正式问题")).toBeVisible();
    expect(within(a.container).getByText("Y 的正式回复")).toBeVisible();
    const fullIpc = [
      ...ipcX,
      {
        id: "uy",
        text: "Y 的正式问题",
        role: "user",
        kind: "userMessage",
        ts: null,
        turnId: "turn-y",
      },
      {
        id: "ay",
        text: "Y 的正式回复",
        role: "assistant",
        kind: "agentMessage",
        ts: null,
        turnId: "turn-y",
      },
    ];
    const marker = `${uiaRecoveryKey(session, uiaInfo)}:observed:${yId}`;
    const markerBeforeDelete = localStorage.getItem(marker);
    expect(markerBeforeDelete).not.toBeNull();
    act(() =>
      esB.emit("state", {
        ...staleProjection(),
        revision: 50,
        stale: false,
        availability: "controllable",
        messages: fullIpc,
      })
    );
    await waitFor(() =>
      expect(within(b.container).getByTestId("codex-history-source")).toHaveAttribute(
        "data-source",
        "ipc"
      )
    );
    await waitFor(() => expect(localStorage.getItem(marker)).toBeNull());
    // jsdom 同窗口组件不自动收到其他标签页的 storage 事件。
    act(() =>
      window.dispatchEvent(
        new StorageEvent("storage", { key: marker, oldValue: markerBeforeDelete, newValue: null })
      )
    );
    expect(within(a.container).getByTestId("codex-history-source")).toHaveAttribute(
      "data-source",
      "rollout"
    );
    expect(within(a.container).getByText("Y 的正式问题")).toBeVisible();
    expect(within(a.container).getByText("Y 的正式回复")).toBeVisible();
    act(() =>
      esA.emit("state", {
        ...staleProjection(),
        revision: 51,
        stale: false,
        availability: "controllable",
        messages: [
          ...ipcX,
          {
            id: "uy",
            text: "Y 的正式问题",
            role: "user",
            kind: "userMessage",
            ts: null,
            turnId: "turn-y",
          },
          {
            id: "ay",
            text: "Y 的正式回复",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            turnId: "turn-y",
          },
        ],
      })
    );
    await waitFor(() =>
      expect(within(a.container).getByTestId("codex-history-source")).toHaveAttribute(
        "data-source",
        "ipc"
      )
    );
    expect(posts).toHaveLength(2);
  });
  it("完整 P0/H0 后 H1 暂存 A，再在 H0 部分范围写 B，H1 的 A 不被覆盖", async () => {
    const io = setupDetail();
    io.setInfo({ ...uiaInfo, pairingScope: "pair-P0", hostId: "host-H0" });
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveTextContent("可尝试发送纯文本")
    );
    const input = await screen.findByTestId("composer-input");
    async function partial(hostId: string, reasonCode: string, revision: number) {
      io.setInfo({ ...uiaInfo, injectable: false, pairingScope: undefined, hostId, reasonCode });
      act(() => es.emit("state", { ...staleProjection(), revision }));
      await waitFor(() =>
        expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute("data-reason", reasonCode)
      );
    }
    await partial("host-H1", "uia_thread_state_unknown", 31);
    fireEvent.change(input, { target: { value: "H1 私有草稿 A" } });
    await partial("host-H0", "uia_draft_present", 32);
    fireEvent.change(input, { target: { value: "H0 部分范围草稿 B" } });
    await partial("host-H1", "uia_thread_state_unknown", 33);
    expect(input).toHaveValue("H1 私有草稿 A");
    expect(io.bodies).toHaveLength(0);
  });

  it("H1 部分稿 A 与 P2 部分稿 B 不能凭共同匹配自动合并到 P2/H1", async () => {
    const io = setupDetail();
    io.setInfo({
      ...uiaInfo,
      injectable: false,
      pairingScope: undefined,
      hostId: "host-H1",
      reasonCode: "uia_thread_state_unknown",
    });
    let savedDrafts: Record<string, { text: string; revision: number }> = {};
    function Host() {
      const [drafts, setDrafts] = useState<Record<string, { text: string; revision: number }>>({});
      savedDrafts = drafts;
      return (
        <SessionDetail
          session={detailSession}
          onBack={() => {}}
          composerDrafts={drafts}
          onComposerDraftsChange={setDrafts}
        />
      );
    }
    render(<Host />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute(
        "data-reason",
        "uia_thread_state_unknown"
      )
    );
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "仅 H1 已知的草稿 A" } });
    io.setInfo({
      ...uiaInfo,
      injectable: false,
      pairingScope: "pair-P2",
      hostId: undefined,
      reasonCode: "uia_draft_present",
    });
    act(() => es.emit("state", { ...staleProjection(), revision: 41 }));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute(
        "data-reason",
        "uia_draft_present"
      )
    );
    fireEvent.change(input, { target: { value: "仅 P2 已知的草稿 B" } });
    io.setInfo({ ...uiaInfo, pairingScope: "pair-P2", hostId: "host-H1" });
    act(() => es.emit("state", { ...staleProjection(), revision: 42 }));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveTextContent("可尝试发送纯文本")
    );
    expect(input).toHaveValue("");
    expect(screen.queryByTestId("composer-swap-alternate-draft")).toBeNull();
    // 两份未核实的候选继续存放在父级草稿集中，且是不同条目。
    await waitFor(() => {
      const values = Object.values(savedDrafts).map((draft) => draft.text);
      expect(values.filter((text) => text === "仅 H1 已知的草稿 A")).toHaveLength(1);
      expect(values.filter((text) => text === "仅 P2 已知的草稿 B")).toHaveLength(1);
    });
    fireEvent.change(input, { target: { value: "完整范围独立草稿 C" } });
    io.setInfo({
      ...uiaInfo,
      injectable: false,
      pairingScope: undefined,
      hostId: "host-H1",
      reasonCode: "uia_thread_state_unknown",
    });
    act(() => es.emit("state", { ...staleProjection(), revision: 43 }));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute(
        "data-reason",
        "uia_thread_state_unknown"
      )
    );
    await waitFor(() => expect(input).toHaveValue("仅 H1 已知的草稿 A"));
    io.setInfo({
      ...uiaInfo,
      injectable: false,
      pairingScope: "pair-P2",
      hostId: undefined,
      reasonCode: "uia_draft_present",
    });
    act(() => es.emit("state", { ...staleProjection(), revision: 44 }));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute(
        "data-reason",
        "uia_draft_present"
      )
    );
    await waitFor(() => expect(input).toHaveValue("仅 P2 已知的草稿 B"));
    io.setInfo({ ...uiaInfo, pairingScope: "pair-P2", hostId: "host-H1" });
    act(() => es.emit("state", { ...staleProjection(), revision: 45 }));
    await waitFor(() =>
      expect(screen.getByTestId("codex-uia-send-note")).toHaveTextContent("可尝试发送纯文本")
    );
    await waitFor(() => expect(input).toHaveValue("完整范围独立草稿 C"));
    expect(screen.queryByTestId("composer-swap-alternate-draft")).toBeNull();
    expect(io.bodies).toHaveLength(0);
  });
  it.each([
    ["host", "app", false],
    ["host", "app", true],
    ["host", "cli", false],
    ["host", "cli", true],
    ["pair", "app", false],
    ["pair", "app", true],
    ["pair", "cli", false],
    ["pair", "cli", true],
  ] as const)(
    "首次仅知 %s，%s 显式清空=%s 的稿不得迁到冲突范围",
    async (known, targetForm, cleared) => {
      const io = setupDetail();
      io.setInfo(
        known === "host"
          ? { ...uiaInfo, pairingScope: undefined, hostId: "host-H1" }
          : { ...uiaInfo, pairingScope: "pair-P1", hostId: undefined }
      );
      const app = detailSession;
      const cli = { ...detailSession, form: "cli" as const };
      const view = render(<SessionDetail session={app} onBack={() => {}} />);
      const input = await screen.findByTestId("composer-input");
      await screen.findByTestId("codex-uia-send-note");
      // 另一形态保留非空哨兵，证明显式空稿没有在恢复时被继承覆盖。
      if (targetForm === "app") {
        view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
        fireEvent.change(input, { target: { value: "H1 CLI 哨兵" } });
        view.rerender(<SessionDetail session={app} onBack={() => {}} />);
      } else {
        fireEvent.change(input, { target: { value: "H1 App 哨兵" } });
        view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
      }
      fireEvent.change(input, { target: { value: "H1 的原稿 A" } });
      if (cleared) fireEvent.change(input, { target: { value: "" } });
      expect(input).toHaveValue(cleared ? "" : "H1 的原稿 A");
      if (targetForm === "cli") view.rerender(<SessionDetail session={app} onBack={() => {}} />);
      const count = () =>
        io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info"))
          .length;
      const beforeH2 = count();
      io.setInfo({ ...uiaInfo, pairingScope: "pair-P2", hostId: "host-H2" });
      const es = await waitFor(() => MockEventSource.latest());
      act(() => es.emit("state", { ...staleProjection(), revision: 20 }));
      await waitFor(() => expect(count()).toBeGreaterThan(beforeH2));
      await waitFor(() =>
        expect(screen.getByTestId("codex-uia-send-note")).toHaveTextContent("可尝试发送纯文本")
      );
      if (targetForm === "cli") view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
      await waitFor(() => expect(input).toHaveValue(""));
      fireEvent.change(input, { target: { value: "H2 独立的新稿" } });
      if (targetForm === "cli") view.rerender(<SessionDetail session={app} onBack={() => {}} />);
      const beforeH1 = count();
      io.setInfo({
        ...uiaInfo,
        injectable: false,
        reasonCode: "uia_thread_state_unknown",
        pairingScope: known === "host" ? "pair-P2" : "pair-P1",
        hostId: known === "host" ? "host-H1" : "host-H2",
      });
      const returnEs = await waitFor(() => MockEventSource.latest());
      act(() => returnEs.emit("state", { ...staleProjection(), revision: 21 }));
      await waitFor(() => expect(count()).toBeGreaterThan(beforeH1));
      await waitFor(() =>
        expect(screen.getByTestId("codex-uia-send-note")).toHaveAttribute(
          "data-reason",
          "uia_thread_state_unknown"
        )
      );
      if (targetForm === "cli") view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
      await waitFor(() => expect(input).toHaveValue(cleared ? "" : "H1 的原稿 A"));
      view.rerender(<SessionDetail session={targetForm === "app" ? cli : app} onBack={() => {}} />);
      expect(input).toHaveValue(targetForm === "app" ? "H1 CLI 哨兵" : "H1 App 哨兵");
      expect(io.bodies).toHaveLength(0);
    }
  );

  it.each([
    ["host", "app", false],
    ["host", "app", true],
    ["host", "cli", false],
    ["host", "cli", true],
    ["pair", "app", false],
    ["pair", "app", true],
    ["pair", "cli", false],
    ["pair", "cli", true],
  ] as const)(
    "首次仅知 %s，补全匹配范围后迁移 %s 显式清空=%s 的稿",
    async (known, targetForm, cleared) => {
      const io = setupDetail();
      io.setInfo(
        known === "host"
          ? { ...uiaInfo, pairingScope: undefined, hostId: "host-H1" }
          : { ...uiaInfo, pairingScope: "pair-P1", hostId: undefined }
      );
      const app = detailSession;
      const cli = { ...detailSession, form: "cli" as const };
      const view = render(<SessionDetail session={app} onBack={() => {}} />);
      const input = await screen.findByTestId("composer-input");
      await screen.findByTestId("codex-uia-send-note");
      if (targetForm === "app") {
        view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
        fireEvent.change(input, { target: { value: "H1 CLI 哨兵" } });
        view.rerender(<SessionDetail session={app} onBack={() => {}} />);
      } else {
        fireEvent.change(input, { target: { value: "H1 App 哨兵" } });
        view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
      }
      fireEvent.change(input, { target: { value: "H1 的原稿 A" } });
      if (cleared) fireEvent.change(input, { target: { value: "" } });
      if (targetForm === "cli") view.rerender(<SessionDetail session={app} onBack={() => {}} />);
      const before = io.fetchMock.mock.calls.filter(([url]) =>
        String(url).includes("/session-send-info")
      ).length;
      io.setInfo({
        ...uiaInfo,
        pairingScope: known === "host" ? "pair-P2" : "pair-P1",
        hostId: known === "host" ? "host-H1" : "host-H2",
      });
      const es = await waitFor(() => MockEventSource.latest());
      act(() => es.emit("state", { ...staleProjection(), revision: 22 }));
      await waitFor(() =>
        expect(
          io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info"))
            .length
        ).toBeGreaterThan(before)
      );
      if (targetForm === "cli") view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
      await waitFor(() => expect(input).toHaveValue(cleared ? "" : "H1 的原稿 A"));
      view.rerender(<SessionDetail session={targetForm === "app" ? cli : app} onBack={() => {}} />);
      expect(input).toHaveValue(targetForm === "app" ? "H1 CLI 哨兵" : "H1 App 哨兵");
      expect(io.bodies).toHaveLength(0);
    }
  );
  it.each([
    ["app", "cli"],
    ["cli", "app"],
  ] as const)("%s→%s 首次沿用原稿，编辑后两形态保留各自版本", async (from, to) => {
    setupDetail();
    const first = { ...detailSession, form: from };
    const second = { ...detailSession, form: to };
    const view = render(<SessionDetail session={first} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "来源稿 A" } });
    expect(input).toHaveValue("来源稿 A");
    view.rerender(<SessionDetail session={second} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toBe(input);
    expect(input).toHaveValue("来源稿 A");
    fireEvent.change(input, { target: { value: "目标稿 B" } });
    view.rerender(<SessionDetail session={first} onBack={() => {}} />);
    expect(input).toHaveValue("来源稿 A");
    view.rerender(<SessionDetail session={second} onBack={() => {}} />);
    expect(input).toHaveValue("目标稿 B");
  });

  it("目标形态主动清空后切换不会复活来源稿", async () => {
    setupDetail();
    const cli = { ...detailSession, form: "cli" as const };
    const view = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-uia-send-note");
    fireEvent.change(input, { target: { value: "来源稿 A" } });
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(input).toHaveValue("来源稿 A");
    fireEvent.change(input, { target: { value: "" } });
    view.rerender(<SessionDetail session={detailSession} onBack={() => {}} />);
    expect(input).toHaveValue("来源稿 A");
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(input).toHaveValue("");
  });

  it.each([true, false])("来源动作成功时目标稿已编辑=%s，按版本保留或同步清空", async (edited) => {
    const io = setupDetail({ holdPost: true });
    const cli = { ...detailSession, form: "cli" as const };
    const view = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-uia-send-note");
    fireEvent.change(input, { target: { value: "原动作正文" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(input).toHaveValue("原动作正文");
    if (edited) {
      fireEvent.change(input, { target: { value: "临时修改" } });
      fireEvent.change(input, { target: { value: "原动作正文" } });
    }
    await act(async () => {
      io.releasePost();
    });
    await waitFor(() => expect(input).toHaveValue(edited ? "原动作正文" : ""));
    expect(io.bodies).toHaveLength(1);
  });

  it.each([false, true])("同范围重进 CLI，显式清空=%s 时恢复来源稿或空稿", async (cleared) => {
    setupDetail();
    function Host() {
      const [open, setOpen] = useState(true);
      const [form, setForm] = useState<"app" | "cli">("app");
      const [drafts, setDrafts] = useState<Record<string, { text: string; revision: number }>>({});
      return (
        <>
          <button onClick={() => setOpen((old) => !old)}>切换详情</button>
          <button onClick={() => setForm((old) => (old === "app" ? "cli" : "app"))}>
            切换形态
          </button>
          {open && (
            <SessionDetail
              session={{ ...detailSession, form }}
              onBack={() => {}}
              composerDrafts={drafts}
              onComposerDraftsChange={setDrafts}
            />
          )}
        </>
      );
    }
    render(<Host />);
    await screen.findByTestId("codex-uia-send-note");
    let input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "App 来源草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "切换形态" }));
    expect(input).toHaveValue("App 来源草稿");
    if (cleared) fireEvent.change(input, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "切换详情" }));
    fireEvent.click(screen.getByRole("button", { name: "切换详情" }));
    input = await screen.findByTestId("composer-input");
    await waitFor(() => expect(input).toHaveValue(cleared ? "" : "App 来源草稿"));
    fireEvent.click(screen.getByRole("button", { name: "切换形态" }));
    await waitFor(() => expect(input).toHaveValue("App 来源草稿"));
  });

  it("部分范围暂存时 App 与 CLI 分别输入，范围补全后两份稿均保留", async () => {
    const io = setupDetail();
    io.setInfo({ ...uiaInfo, pairingScope: undefined });
    const cli = { ...detailSession, form: "cli" as const };
    const view = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    const input = await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-uia-send-note");
    fireEvent.change(input, { target: { value: "App 暂存稿" } });
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toBe(input);
    fireEvent.change(input, { target: { value: "CLI 暂存稿" } });
    view.rerender(<SessionDetail session={detailSession} onBack={() => {}} />);
    expect(input).toHaveValue("App 暂存稿");
    const before = io.fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/session-send-info")
    ).length;
    io.setInfo({ ...uiaInfo });
    const current = await waitFor(() => MockEventSource.latest());
    act(() => current.emit("state", { ...staleProjection(), revision: 8 }));
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await waitFor(() => expect(input).toHaveValue("App 暂存稿"));
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(input).toHaveValue("CLI 暂存稿");
    expect(io.bodies).toHaveLength(0);
  });

  it("部分范围明确冲突时新输入不能覆盖原范围草稿", async () => {
    const io = setupDetail();
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    await screen.findByTestId("codex-uia-send-note");
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "宿主 A 的原稿" } });
    expect(input).toHaveValue("宿主 A 的原稿");
    const count = () =>
      io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length;
    const before = count();
    io.setInfo({ ...uiaInfo, pairingScope: undefined, hostId: "synthetic-host-b" });
    act(() => es.emit("state", { ...staleProjection(), revision: 5 }));
    await waitFor(() => expect(count()).toBeGreaterThan(before));
    fireEvent.change(input, { target: { value: "冲突范围输入的新稿" } });
    const beforeReturn = count();
    io.setInfo({ ...uiaInfo });
    act(() => es.emit("state", { ...staleProjection(), revision: 6 }));
    await waitFor(() => expect(count()).toBeGreaterThan(beforeReturn));
    await waitFor(() => expect(input).toHaveValue("宿主 A 的原稿"));
    expect(io.bodies).toHaveLength(0);
  });

  it("同范围已有 A 稿，重进卡资格前写 B：B 保持可见且 A 可取回，不误发 A", async () => {
    const io = setupDetail();
    function Host() {
      const [open, setOpen] = useState(true);
      const [drafts, setDrafts] = useState<Record<string, { text: string; revision: number }>>({});
      return (
        <>
          <button onClick={() => setOpen((old) => !old)}>切换详情</button>
          {open && (
            <SessionDetail
              session={detailSession}
              onBack={() => {}}
              composerDrafts={drafts}
              onComposerDraftsChange={setDrafts}
            />
          )}
        </>
      );
    }
    render(<Host />);
    let input = await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-uia-send-note");
    fireEvent.change(input, { target: { value: "已保存的 A 草稿" } });
    await waitFor(() => expect(input).toHaveValue("已保存的 A 草稿"));
    fireEvent.click(screen.getByRole("button", { name: "切换详情" }));
    io.holdInfo();
    fireEvent.click(screen.getByRole("button", { name: "切换详情" }));
    input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "重新进入时写的 B 草稿" } });
    await act(async () => {
      io.releaseInfo();
    });
    await waitFor(() => expect(input).toHaveValue("重新进入时写的 B 草稿"));
    expect(io.bodies).toHaveLength(0);
    // 冲突需有可操作的取回入口，不能静默覆盖其中一份。
    fireEvent.click(await screen.findByRole("button", { name: "切换到另一份保留草稿" }));
    expect(input).toHaveValue("已保存的 A 草稿");
    fireEvent.click(screen.getByRole("button", { name: "切换到另一份保留草稿" }));
    expect(input).toHaveValue("重新进入时写的 B 草稿");
    expect(io.bodies).toHaveLength(0);
  });

  it("首次资格返回前输入的 App 草稿在资格绑定后保留", async () => {
    const io = setupDetail({ holdInfo: true });
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.some(([url]) => String(url).includes("/session-send-info"))
      ).toBe(true)
    );
    fireEvent.change(input, { target: { value: "资格到达前写下的草稿" } });
    expect(input).toHaveValue("资格到达前写下的草稿");
    await act(async () => {
      io.releaseInfo();
    });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    expect(input).toHaveValue("资格到达前写下的草稿");
    expect(io.bodies).toHaveLength(0);
  });

  it("App→CLI→App 后原 POST observed 回执仍按原动作结算", async () => {
    const io = setupDetail({ holdPost: true });
    const cli = { ...detailSession, form: "cli" as const };
    const view = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    await screen.findByTestId("codex-uia-send-note");
    fireEvent.change(input, { target: { value: "正式历史中的新用户消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    expect(io.bodies[0]).toMatchObject({
      sessionId: session.id,
      actionId,
      actionTicket,
      codexRoute: "desktop_uia",
    });
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toBe(input);
    view.rerender(<SessionDetail session={detailSession} onBack={() => {}} />);
    expect(screen.getByTestId("composer-input")).toBe(input);
    await act(async () => {
      io.releasePost();
    });
    expect(await screen.findByTestId("send-receipt-desktop-uia")).toHaveAttribute(
      "data-variant",
      "observed"
    );
    expect(input).toHaveValue("");
    expect(await screen.findByText("正式历史中的新用户消息")).toBeVisible();
    expect(await screen.findByText("正式历史中的新回复")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it("App 发送挂起时切到同 ID CLI，迟到回执不清 CLI 稿且返回 App 后原动作可收敛", async () => {
    const io = setupDetail({ holdPost: true });
    const view = render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "App 原提交" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    expect(io.bodies[0]).toMatchObject({
      sessionId: session.id,
      actionId,
      actionTicket,
      codexRoute: "desktop_uia",
    });
    const cli = { ...detailSession, form: "cli" as const };
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    const cliInput = await screen.findByTestId("composer-input");
    expect(cliInput).toBe(input);
    fireEvent.change(cliInput, { target: { value: "CLI 独立草稿" } });
    await act(async () => {
      io.releasePost();
    });
    expect(cliInput).toHaveValue("CLI 独立草稿");
    expect(screen.queryByTestId("send-receipt-desktop-uia")).toBeNull();
    view.rerender(<SessionDetail session={detailSession} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toBe(input);
    expect(await screen.findByText("正式历史中的新用户消息")).toBeVisible();
    expect(await screen.findByText("正式历史中的新回复")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it("同 ID 从 CLI 变 App 不重挂输入框，并保留未发送草稿", async () => {
    const io = setupDetail();
    const cli = { ...detailSession, form: "cli" as const };
    const view = render(<SessionDetail session={cli} onBack={() => {}} />);
    const input = await screen.findByTestId("composer-input");
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.some(([url]) => String(url).includes("/session-send-info"))
      ).toBe(true)
    );
    fireEvent.change(input, { target: { value: "形态切换前的草稿" } });
    expect(input).toHaveValue("形态切换前的草稿");
    view.rerender(<SessionDetail session={detailSession} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toBe(input);
    expect(input).toHaveValue("形态切换前的草稿");
    view.rerender(<SessionDetail session={cli} onBack={() => {}} />);
    expect(await screen.findByTestId("composer-input")).toBe(input);
    await waitFor(() => expect(input).toHaveValue("形态切换前的草稿"));
  });

  it("observed 后旧 IPC 正文在场时原卡显示正式用户消息和回复", async () => {
    const io = setupDetail();
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    // UIA 资格可能已令正式历史优先；陈旧 IPC 正文仍存在于上面的投影帧。
    expect(await screen.findByText("旧正式历史")).toBeVisible();
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正式历史中的新用户消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(io.bodies).toHaveLength(1));
    expect(io.bodies[0]).toMatchObject({
      sessionId: session.id,
      actionId,
      actionTicket,
      codexRoute: "desktop_uia",
    });
    expect(await screen.findByText("正式历史中的新用户消息")).toBeVisible();
    expect(await screen.findByText("正式历史中的新回复")).toBeVisible();
    expect(screen.queryByText("旧 IPC 正文")).toBeNull();
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "rollout");
    expect(io.bodies).toHaveLength(1);
  });

  it("observed 后 IPC 恢复并推送新鲜投影，正式历史仍保留用户消息和回复", async () => {
    const io = setupDetail();
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正式历史中的新用户消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByText("正式历史中的新回复")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
    const before = io.fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/session-send-info")
    ).length;
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    act(() =>
      es.emit("state", {
        ...staleProjection(),
        revision: 5,
        stale: false,
        availability: "controllable",
        messages: [
          {
            id: "ipc-new",
            text: "新鲜 IPC 但尚未包含新消息",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            turnId: "ipc-turn",
          },
        ],
      })
    );
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length
      ).toBeGreaterThan(before)
    );
    expect(screen.getByText("正式历史中的新用户消息")).toBeVisible();
    expect(screen.getByText("正式历史中的新回复")).toBeVisible();
    expect(screen.queryByText("新鲜 IPC 但尚未包含新消息")).toBeNull();
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "rollout");
    // 只有新鲜 IPC 完整覆盖刚观察到的一问一答后才可以换源。
    act(() =>
      es.emit("state", {
        ...staleProjection(),
        revision: 6,
        stale: false,
        availability: "controllable",
        messages: [
          {
            id: "user-new",
            text: "正式历史中的新用户消息",
            role: "user",
            kind: "userMessage",
            ts: null,
            turnId: "turn-new",
          },
          {
            id: "reply-new",
            text: "正式历史中的新回复",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            turnId: "turn-new",
          },
        ],
      })
    );
    await waitFor(() =>
      expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "ipc")
    );
    expect(screen.getByText("正式历史中的新用户消息")).toBeVisible();
    expect(screen.getByText("正式历史中的新回复")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it.each([
    { name: "双方无身份", formal: {}, projected: {}, source: "rollout" },
    {
      name: "双方回合冲突",
      formal: { turnId: "turn-y" },
      projected: { turnId: "turn-old" },
      source: "rollout",
    },
    {
      name: "正式 turn 块匹配 IPC 回合",
      formal: { blocks: [{ kind: "turn", turnId: "turn-y" }] },
      projected: { turnId: "turn-y" },
      source: "ipc",
    },
    { name: "逐位置时间戳匹配", formal: { ts: 12345 }, projected: { ts: 12345 }, source: "ipc" },
  ])("正式历史与 IPC $name 时选择 $source", async ({ formal, projected, source }) => {
    const io = setupDetail();
    io.setFormalMessages([
      { seq: 1, kind: "user", content: "同一句", ts: null, ...formal },
      { seq: 2, kind: "assistant", content: "同一回复", ts: null, ...formal },
    ]);
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    fireEvent.change(await screen.findByTestId("composer-input"), { target: { value: "同一句" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByText("同一回复")).toBeVisible();
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    const before = io.fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/session-send-info")
    ).length;
    act(() =>
      es.emit("state", {
        ...staleProjection(),
        revision: 20,
        stale: false,
        availability: "controllable",
        messages: [
          { id: "u", text: "同一句", role: "user", kind: "userMessage", ts: null, ...projected },
          {
            id: "a",
            text: "同一回复",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            ...projected,
          },
        ],
      })
    );
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await waitFor(() =>
      expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", source)
    );
    expect(screen.getByText("同一句")).toBeVisible();
    expect(screen.getByText("同一回复")).toBeVisible();
  });

  it("IPC 正文相同但用户与回复 turnId 不符时不能接管正式历史", async () => {
    const io = setupDetail();
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正式历史中的新用户消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByText("正式历史中的新回复")).toBeVisible();
    const count = () =>
      io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length;
    const before = count();
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    act(() =>
      es.emit("state", {
        ...staleProjection(),
        revision: 10,
        stale: false,
        availability: "controllable",
        messages: [
          {
            id: "u1",
            text: "正式历史中的新用户消息",
            role: "user",
            kind: "userMessage",
            ts: null,
            turnId: "turn-u1",
          },
          {
            id: "a-other",
            text: "正式历史中的新回复",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            turnId: "turn-other",
          },
        ],
      })
    );
    await waitFor(() => expect(count()).toBeGreaterThan(before));
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "rollout");
    expect(screen.getByText("正式历史中的新用户消息")).toBeVisible();
    expect(screen.getByText("正式历史中的新回复")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });

  it("正式历史 U1、U2、A2 时，IPC 不能把 A2 当成 U1 的回复", async () => {
    const io = setupDetail();
    io.setFormalMessages([
      { seq: 1, kind: "user", content: "正式历史中的新用户消息" },
      { seq: 2, kind: "user", content: "第二条用户消息 U2" },
      { seq: 3, kind: "assistant", content: "仅回复 U2 的 A2" },
    ]);
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "正式历史中的新用户消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(await screen.findByText("仅回复 U2 的 A2")).toBeVisible();
    const before = io.fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/session-send-info")
    ).length;
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    act(() =>
      es.emit("state", {
        ...staleProjection(),
        revision: 9,
        stale: false,
        availability: "controllable",
        messages: [
          {
            id: "u1",
            text: "正式历史中的新用户消息",
            role: "user",
            kind: "userMessage",
            ts: null,
            turnId: "turn-u1",
          },
          {
            id: "u2",
            text: "第二条用户消息 U2",
            role: "user",
            kind: "userMessage",
            ts: null,
            turnId: "turn-u2",
          },
          {
            id: "a2",
            text: "仅回复 U2 的 A2",
            role: "assistant",
            kind: "agentMessage",
            ts: null,
            turnId: "turn-u2",
          },
        ],
      })
    );
    await waitFor(() =>
      expect(
        io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length
      ).toBeGreaterThan(before)
    );
    expect(screen.getByTestId("codex-history-source")).toHaveAttribute("data-source", "rollout");
    expect(screen.getByText("正式历史中的新用户消息")).toBeVisible();
    expect(screen.getByText("第二条用户消息 U2")).toBeVisible();
    expect(screen.getByText("仅回复 U2 的 A2")).toBeVisible();
    expect(io.bodies).toHaveLength(1);
  });
});

describe("W4 选票", () => {
  it("10 秒轮询与恢复可见补刷均保留已选票", async () => {
    const io = setupDetail();
    const firstId = "a7777777-7777-4777-8777-777777777777";
    const laterId = "b8888888-8888-4888-8888-888888888888";
    io.setInfo({ ...uiaInfo, actionId: firstId, actionTicket: "ticket-poll-first" });
    const intervals = vi.spyOn(window, "setInterval");
    let visibility: DocumentVisibilityState = "visible";
    vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
    render(<SessionDetail session={detailSession} onBack={() => {}} />);
    const es = await waitFor(() => MockEventSource.latest());
    act(() => es.emit("snapshot", staleProjection()));
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "轮询期间的草稿" } });
    const select = await screen.findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(select).toBeEnabled());
    fireEvent.click(select);
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(firstId);
    io.setInfo({ ...uiaInfo, actionId: laterId, actionTicket: "ticket-poll-later" });
    const countInfo = () =>
      io.fetchMock.mock.calls.filter(([url]) => String(url).includes("/session-send-info")).length;
    const beforePoll = countInfo();
    const tick = intervals.mock.calls.find(([, delay]) => delay === 10_000)?.[0];
    expect(typeof tick).toBe("function");
    act(() => (tick as () => void)());
    await waitFor(() => expect(countInfo()).toBeGreaterThan(beforePoll));
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(firstId);
    const beforeVisible = countInfo();
    act(() => {
      visibility = "hidden";
      document.dispatchEvent(new Event("visibilitychange"));
      visibility = "visible";
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await waitFor(() => expect(countInfo()).toBeGreaterThan(beforeVisible));
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(firstId);
    expect(input).toHaveValue("轮询期间的草稿");
    expect(io.bodies).toHaveLength(0);
  });

  it("两个挂载实例各保留自己的选票和草稿", async () => {
    const io = setup();
    const firstId = "c3333333-3333-4333-8333-333333333333";
    const secondId = "d4444444-4444-4444-8444-444444444444";
    io.setInfo({ ...uiaInfo, actionId: firstId, actionTicket: "ticket-first" });
    const a = render(<MessageComposer session={session} draftHostEpoch="tab-a" />);
    const inputA = await within(a.container).findByTestId("composer-input");
    fireEvent.change(inputA, { target: { value: "第一份草稿" } });
    const selectA = await within(a.container).findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(selectA).toBeEnabled());
    fireEvent.click(selectA);
    expect(within(a.container).getByTestId("composer-w4-selection")).toHaveTextContent(firstId);
    io.setInfo({ ...uiaInfo, actionId: secondId, actionTicket: "ticket-second" });
    const b = render(<MessageComposer session={session} draftHostEpoch="tab-b" />);
    const inputB = await within(b.container).findByTestId("composer-input");
    fireEvent.change(inputB, { target: { value: "第二份草稿" } });
    const selectB = await within(b.container).findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(selectB).toBeEnabled());
    fireEvent.click(selectB);
    expect(within(b.container).getByTestId("composer-w4-selection")).toHaveTextContent(secondId);
    fireEvent.change(inputA, { target: { value: "第一份草稿已修改" } });
    await waitFor(() =>
      expect(within(a.container).getByTestId("composer-w4-selection")).toHaveTextContent(
        "本轮选票已放弃"
      )
    );
    expect(within(b.container).getByTestId("composer-w4-selection")).toHaveTextContent(secondId);
    expect(inputB).toHaveValue("第二份草稿");
    expect(io.bodies).toHaveLength(0);
    expect(io.requests.filter((url) => url.endsWith("/session-send"))).toHaveLength(0);
  });

  it("选票过期后保留草稿且不自动发送或换票", async () => {
    const io = setup();
    const expiryId = "e5555555-5555-4555-8555-555555555555";
    io.setInfo({
      ...uiaInfo,
      actionId: expiryId,
      actionTicket: "ticket-expiry",
      ticketExpiresInMs: 1500,
    });
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "过期时保留的草稿" } });
    const select = await screen.findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(select).toBeEnabled());
    fireEvent.click(select);
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(expiryId);
    const requestsBefore = io.requests.filter((url) => url.includes("/session-send-info")).length;
    await waitFor(
      () => expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent("本轮选票已放弃"),
      { timeout: 4000 }
    );
    expect(input).toHaveValue("过期时保留的草稿");
    expect(io.requests.filter((url) => url.includes("/session-send-info"))).toHaveLength(
      requestsBefore
    );
    expect(io.bodies).toHaveLength(0);
  });

  it("切换目标后放弃旧选票且不自动发送", async () => {
    const io = setup();
    const targetId = "f6666666-6666-4666-8666-666666666666";
    io.setInfo({ ...uiaInfo, actionId: targetId, actionTicket: "ticket-target" });
    const view = render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "切换前草稿" } });
    const select = await screen.findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(select).toBeEnabled());
    fireEvent.click(select);
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(targetId);
    view.rerender(<MessageComposer session={{ ...session, id: "thread-other" }} />);
    await waitFor(() =>
      expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent("本轮选票已放弃")
    );
    expect(io.bodies).toHaveLength(0);
    expect(io.requests.filter((url) => url.endsWith("/session-send"))).toHaveLength(0);
  });

  it("刷新资格不替换已选票，改稿后本地放弃且不发送", async () => {
    const io = setup();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "选定的正文" } });
    const select = await screen.findByRole("button", { name: "选定本轮 W4 动作" });
    await waitFor(() => expect(select).toBeEnabled());
    fireEvent.click(select);
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(actionId);
    io.setInfo({
      ...uiaInfo,
      actionId: "b2222222-2222-4222-8222-222222222222",
      actionTicket: "synthetic-ticket-b",
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );
    expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent(actionId);
    fireEvent.change(input, { target: { value: "修改后的正文" } });
    await waitFor(() =>
      expect(screen.getByTestId("composer-w4-selection")).toHaveTextContent("本轮选票已放弃")
    );
    expect(io.bodies).toHaveLength(0);
    expect(input).toHaveValue("修改后的正文");
  });
});

/* ===== P1-1（T6 准入修复批次）· W4 原票与原草稿绑定 =====
 *
 * 期望行为（docs/engineering/decisions/2026-12-08-codex-uia-t6-repair-plan.md §2 P1-1）：
 * 1) 选定 W4 动作时，**网络前同步**写入按「配对 / 宿主 / 线程 / 草稿代际」分区的原动作
 *    恢复锚（原文动作 ID、原票、payloadDigest、draftRevision、expiresAt），锚不随
 *    `send-info.route` 重算；
 * 2) 选中后先以 `/session-send` 的 `w4Purpose.op="bind"` 只登记元数据（不带明文正文）；
 * 3) 仅原挂载、原代际/修订/摘要、原票和有效 W4 资格均匹配时才允许
 *    `w4Purpose.op="verify_refusal"` 显式验拒 POST；
 * 4) 等待期间换 IPC / NQ / 路由消失 / 过期 / 宿主换代 / 重挂 / 双标签 / 改稿复原 /
 *    晚到回执 / 404 no_action 时：按钮与发送处理器一律不产生普通新 POST、不生成新
 *    actionId、不领替代票、不清稿；只允许用原票走既有动作 GET 核对。
 *
 * 这些用例直接驱动发送处理器（按钮与等效快捷键共用的入口），不只断言按钮禁用。
 */
/** W4 原动作恢复锚的持久契约（本批 RED 约定，实现须满足）：
 *  - 分区字段：`pairingScope / hostId / threadId`（加上手机生成的草稿代际），
 *    即「按配对/宿主/线程/草稿代际分区」；
 *  - 值含 `actionId / actionTicket / payloadDigest / draftRevision / draftGeneration /
 *    expiresAt`；
 *  - 只在选定动作时写入，**不随 `send-info.route` 重算**。
 *  只按值形状 + 分区字段扫描，不钉死键名拼法。 */
function isW4AnchorValue(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== "object") return false;
  const entry = value as Record<string, unknown>;
  return (
    typeof entry.actionId === "string" &&
    entry.actionId !== "" &&
    typeof entry.actionTicket === "string" &&
    typeof entry.payloadDigest === "string" &&
    typeof entry.draftGeneration === "string" &&
    entry.draftGeneration !== "" &&
    typeof entry.draftRevision === "number" &&
    typeof entry.expiresAt === "number"
  );
}

function parseW4AnchorPayload(raw: string | null): unknown {
  try {
    return JSON.parse(raw ?? "null") as unknown;
  } catch {
    return null;
  }
}

function allW4AnchorEntries(): W4AnchorEntry[] {
  const entries: W4AnchorEntry[] = [];
  for (let index = 0; index < localStorage.length; index += 1) {
    const key = localStorage.key(index);
    if (!key) continue;
    const parsed = parseW4AnchorPayload(localStorage.getItem(key));
    if (!isW4AnchorValue(parsed)) continue;
    entries.push({ key, value: parsed });
  }
  return entries;
}

/** 本用例配对分区（配对 + 宿主 + 线程）下的全部锚。 */
function w4AnchorEntries(): W4AnchorEntry[] {
  return allW4AnchorEntries().filter(
    (entry) =>
      entry.value.pairingScope === uiaInfo.pairingScope &&
      entry.value.hostId === uiaInfo.hostId &&
      entry.value.threadId === session.id
  );
}

function w4AnchorFor(actionIdValue: string): W4AnchorEntry | null {
  return w4AnchorEntries().find((entry) => entry.value.actionId === actionIdValue) ?? null;
}

function expectW4Anchor(actionIdValue: string, ticketValue: string, text: string): W4AnchorEntry {
  const anchor = w4AnchorFor(actionIdValue);
  expect(
    anchor,
    "选定 W4 动作后必须先写入按配对/宿主/线程/草稿代际分区的原动作恢复锚"
  ).not.toBeNull();
  expect(anchor!.value.actionTicket).toBe(ticketValue);
  expect(
    anchor!.value.payloadDigest,
    "payloadDigest 必须是实际 UTF-8 正文的 SHA-256（不 hash trim 后文本）"
  ).toBe(sha256Hex(text));
  expect(typeof anchor!.value.draftRevision).toBe("number");
  expect(typeof anchor!.value.expiresAt).toBe("number");
  expect(anchor!.value.expiresAt as number).toBeGreaterThan(Date.now());
  return anchor!;
}

function w4SendInfo(
  actionIdValue: string,
  ticketValue: string,
  overrides: Record<string, unknown> = {}
): Record<string, unknown> {
  return {
    injectable: true,
    visibility: "after_refresh",
    channels: ["desktop_uia"],
    route: "desktop_uia",
    textOnly: true,
    attachmentUploadOnly: false,
    attachmentUnavailableReasonCode: "uia_text_only",
    actionId: actionIdValue,
    actionTicket: ticketValue,
    ticketExpiresInMs: 60000,
    pairingScope: "synthetic-pairing-a",
    hostId: "synthetic-host-a",
    ...overrides,
  };
}

function sha256Hex(value: string): string {
  return Array.from(hash(new TextEncoder().encode(value)), (byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
}

interface W4AnchorEntry {
  key: string;
  value: Record<string, unknown>;
}

function expectW4Partition(anchor: W4AnchorEntry, text: string): void {
  const { pairingScope, hostId } = uiaInfo;
  expect(anchor.value.pairingScope).toBe(pairingScope);
  expect(anchor.value.hostId).toBe(hostId);
  expect(anchor.value.threadId).toBe(session.id);
  expect(typeof anchor.value.draftGeneration).toBe("string");
  expect(anchor.value.draftGeneration).not.toBe("");
  expect(anchor.value.payloadDigest).toBe(sha256Hex(text));
}

function purposeOf(body: Record<string, unknown>): Record<string, unknown> | undefined {
  const purpose = body.w4Purpose;
  return purpose && typeof purpose === "object" ? (purpose as Record<string, unknown>) : undefined;
}
function postActionId(body: Record<string, unknown>): string | undefined {
  return (body.actionId ?? purposeOf(body)?.actionId) as string | undefined;
}
function draftRevisionOf(body: Record<string, unknown>): unknown {
  return purposeOf(body)?.draftRevision ?? body.draftRevision;
}
function draftGenerationOf(body: Record<string, unknown>): unknown {
  return purposeOf(body)?.draftGeneration ?? body.draftGeneration;
}
function bindPostsOf(posts: Record<string, unknown>[]): Record<string, unknown>[] {
  return posts.filter((body) => purposeOf(body)?.op === "bind");
}
function verifyPostsOf(posts: Record<string, unknown>[]): Record<string, unknown>[] {
  return posts.filter((body) => purposeOf(body)?.op === "verify_refusal");
}
function plainPostsOf(posts: Record<string, unknown>[]): Record<string, unknown>[] {
  return posts.filter((body) => purposeOf(body) === undefined);
}

function setupW4Repair(
  options: {
    holdBind?: boolean;
    checkStatus?: number;
    actionIdValue?: string;
    ticketValue?: string;
    /** `nextPair()` 的简写别名（id ⇄ actionIdValue、ticket ⇄ ticketValue）。 */
    id?: string;
    ticket?: string;
    infoOverrides?: Record<string, unknown>;
    /** bind 直接失败（网络异常）：回执缺失，verify 必须为零。 */
    failBind?: boolean;
    /** bind 永不回包：回执缺失（有界等待后仍不得 verify）。 */
    holdBindForever?: boolean;
    /** 探测卡片在场时挂起（用于在探测窗口内让另一标签落锚）。 */
    holdApproveProbe?: boolean;
    /** bind 回执是否原样回带 `bindRequestId`（缺失/不等一律不接受）。 */
    echoBindRequestId?: boolean;
    /** bind 回执回带的 requestId 覆写（模拟失配回包）。 */
    echoBindRequestIdOverride?: string;
    /** bind 挂起时长（毫秒）；用于制造客户端 5s 超时后的迟到回包。 */
    bindDelayMs?: number;
  } = {}
) {
  const issuedId = options.actionIdValue ?? options.id ?? "e7777777-7777-4777-8777-777777777777";
  const issuedTicket = options.ticketValue ?? options.ticket ?? "synthetic-w4-p1-1-ticket";
  let info: Record<string, unknown> = w4SendInfo(issuedId, issuedTicket, options.infoOverrides);
  let holdBind = options.holdBind === true;
  let releaseBind: (() => void) | undefined;
  let holdApprove = options.holdApproveProbe === true;
  let releaseApprove: (() => void) | undefined;
  const requests: string[] = [];
  const posts: Record<string, unknown>[] = [];
  const actionRequests: Array<{
    actionId: string | null;
    actionTicket: string | null;
    url: string;
  }> = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    requests.push(url);
    const parsed = new URL(url, "http://localhost");
    if (parsed.pathname.endsWith("/session-send-info")) return Response.json(info);
    if (parsed.pathname.endsWith("/codex/action")) {
      const actionIdParam = parsed.searchParams.get("action_id");
      const ticketParam =
        parsed.searchParams.get("action_ticket") ?? parsed.searchParams.get("uia_action_ticket");
      actionRequests.push({ actionId: actionIdParam, actionTicket: ticketParam, url });
      // 无 action_id = 线程发现（NQ/服务端占障扫描）：本夹具线程无占障动作。
      if (actionIdParam === null) return new Response(null, { status: 404 });
      if (options.checkStatus !== undefined && options.checkStatus !== 200)
        return new Response(null, { status: options.checkStatus });
      return Response.json({
        actionId: actionIdParam,
        state: "unknown",
        status: "desktop_uia_maybe_submitted",
        reasonCode: "uia_delivery_unconfirmed",
        route: "desktop_uia",
        position: null,
        receipt: null,
      });
    }
    if (parsed.pathname.endsWith("/session-send")) {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      posts.push({ ...body, __url: url, __method: init?.method ?? "POST" });
      const purpose = purposeOf(body);
      if (purpose?.op === "bind") {
        if (options.failBind) throw new TypeError("synthetic bind network loss");
        if (options.holdBindForever)
          await new Promise<void>(() => {
            /* 永不回包：模拟回执丢失（有界等待后必须只核对、零验拒）。 */
          });
        if (holdBind)
          await new Promise<void>((resolve) => {
            releaseBind = resolve;
          });
        if (options.bindDelayMs) await new Promise((r) => setTimeout(r, options.bindDelayMs));
        const requestId = purpose.bindRequestId;
        return Response.json({
          status: "w4_purpose_bound",
          purposeRevision: 1,
          ...(typeof options.echoBindRequestIdOverride === "string"
            ? { bindRequestId: options.echoBindRequestIdOverride }
            : options.echoBindRequestId === false
              ? {}
              : typeof requestId === "string"
                ? { bindRequestId: requestId }
                : {}),
        });
      }
      if (purpose?.op === "verify_refusal") {
        const id = String(body.actionId ?? purpose.actionId ?? "");
        return Response.json({
          status: "desktop_uia_not_touched",
          route: "desktop_uia",
          actionId: id,
          reasonCode: "uia_draft_present",
          uiaEditorMayHoldDraft: false,
          uiaForegroundMayHaveOccurred: false,
          uiaNavigationMayHaveOccurred: false,
          receipt: {
            actionId: id,
            route: "desktop_uia",
            delivery: "not_sent",
            reasonCode: "uia_draft_present",
            turnId: null,
            envelopeId: null,
          },
        });
      }
      // 普通消息 POST（IPC / NQ / UIA 新动作）在本批保护下都不应出现：计为失败。
      return Response.json({ error: "unexpected_plain_post" }, { status: 500 });
    }
    if (parsed.pathname.endsWith("/session-approve-options")) {
      if (holdApprove)
        return new Promise<Response>((resolve) => {
          releaseApprove = () => {
            holdApprove = false;
            resolve(Response.json({ available: false, options: [] }));
          };
        });
      return Response.json({ available: false, options: [] });
    }
    if (parsed.pathname.endsWith("/session-question"))
      return Response.json({ available: false, questions: [] });
    if (parsed.pathname.endsWith("/channel"))
      return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    return Response.json({ items: [] });
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    issuedId,
    issuedTicket,
    requests,
    posts,
    actionRequests,
    fetchMock,
    setInfo: (next: Record<string, unknown>) => {
      info = next;
    },
    releaseBind: () => {
      holdBind = false;
      releaseBind?.();
    },
    releaseApproveProbe: () => releaseApprove?.(),
  };
}

async function selectW4(container: HTMLElement, timeout = 2000): Promise<void> {
  const select = await within(container).findByRole(
    "button",
    { name: "选定本轮 W4 动作" },
    { timeout }
  );
  await waitFor(() => expect(select).toBeEnabled());
  fireEvent.click(select);
}

async function findW4Check(container: HTMLElement): Promise<HTMLElement> {
  return within(container).findByRole(
    "button",
    { name: "只读核对，不重新发送" },
    { timeout: 1500 }
  );
}

/** 真实 UI 路径：断言主发送按钮可用并按普通点击发送（**不**绕过 disabled）。 */
async function clickEnabledSend(container: HTMLElement): Promise<HTMLButtonElement> {
  const button = within(container).getByTestId("composer-send") as HTMLButtonElement;
  await waitFor(() => expect(button).toBeEnabled());
  expect(button.onclick ?? true).toBeTruthy();
  fireEvent.click(button);
  return button;
}

/** 真实 UI 路径：W4 核对按钮的显式点击（验拒入口的另一形态）。 */
async function clickW4Check(container: HTMLElement): Promise<HTMLElement> {
  const button = within(container).getByTestId("composer-uia-check") as HTMLElement;
  await waitFor(() => expect(button).toBeVisible());
  fireEvent.click(button);
  return button;
}

/** 直接驱动发送处理器（按钮点击与等效快捷键共用同一入口，绕过 disabled 状态）。 */
async function invokeComposerSend(container: HTMLElement): Promise<void> {
  const button = within(container).getByTestId("composer-send") as HTMLButtonElement;
  const propsKey = Object.keys(button).find((key) => key.startsWith("__reactProps$"));
  expect(propsKey, "发送按钮缺少 React onClick 处理器").toBeTruthy();
  const props = (button as unknown as Record<string, { onClick?: () => unknown }>)[propsKey!];
  expect(typeof props.onClick).toBe("function");
  await act(async () => {
    await props.onClick?.();
  });
  await act(async () => {});
}

async function typeDraft(container: HTMLElement, value: string): Promise<HTMLTextAreaElement> {
  const input = (await within(container).findByTestId("composer-input")) as HTMLTextAreaElement;
  fireEvent.change(input, { target: { value } });
  return input;
}

describe("P1-1 W4 原票与原草稿绑定", () => {
  const draftText = "W4 原稿：只允许验拒发";
  /** `w4PageAbandoned` 是**模块级**集合：同文件里复用同一 actionId 会被前一条用例
   *  的清理污染（导致后续选定被拒）。每条用例必须使用独立票对。 */
  let ticketSeq = 0;
  function nextPair(): { id: string; ticket: string; replacementId: string } {
    ticketSeq += 1;
    const suffix = String(10000000 + ticketSeq).padStart(8, "0");
    return {
      id: `${suffix}-7777-4777-8777-${suffix}`,
      ticket: `synthetic-w4-p1-1-ticket-${ticketSeq}`,
      replacementId: `${suffix}-8888-4888-8888-${suffix}`,
    };
  }

  it("选定后先写原动作恢复锚并按配对/宿主/线程/草稿代际分区，再以 bind 只登记元数据", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ holdBind: true, ...pair });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    // 1) 锚必须在 bind 网络前已落盘（网络前同步写）。
    const anchor = expectW4Anchor(pair.id, pair.ticket, draftText);
    expectW4Partition(anchor, draftText);
    const anchorBeforeBind = localStorage.getItem(anchor.key);

    // 2) 选中动作即登记用途（bind），且不带明文正文。
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    const bind = bindPostsOf(io.posts)[0];
    expect(bind.actionId).toBe(pair.id);
    expect(bind.actionTicket).toBe(pair.ticket);
    expect(draftRevisionOf(bind)).toBe(anchor.value.draftRevision);
    expect(draftGenerationOf(bind)).toBe(anchor.value.draftGeneration);
    expect(purposeOf(bind)).toMatchObject({
      op: "bind",
      hostId: "synthetic-host-a",
      threadId: session.id,
    });
    expect(purposeOf(bind)?.payloadDigest).toBe(sha256Hex(draftText));
    expect(JSON.stringify(bind)).not.toContain(draftText);

    // 3) 绑定期内锚不被改写、不重算。
    await act(async () => io.releaseBind());
    expect(localStorage.getItem(anchor.key)).toBe(anchorBeforeBind);
    expect(allW4AnchorEntries()).toHaveLength(1);
    expect(input).toHaveValue(draftText);
  });

  it("等待中 send-info 切已准入 IPC 后再次点击发送处理器不产生普通 POST，也不生成新 actionId", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );

    // 直接驱动发送处理器（绕过按钮 disabled）——必须 0 普通 POST。
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts), "切 IPC 后不得把原选定稿当新动作走 IPC 普通 POST").toHaveLength(
      0
    );
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);

    // 原票仍只走既有动作 GET（且带原票）。
    const check = await findW4Check(view.container);
    fireEvent.click(check);
    const actionGets = () => io.actionRequests.filter((entry) => entry.actionId !== null);
    await waitFor(() => expect(actionGets()).toHaveLength(1));
    expect(actionGets()[0]).toMatchObject({ actionId: pair.id, actionTicket: pair.ticket });
  });

  it("切已准入原生队列后发送处理器同样零普通 POST、零新 id", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    io.setInfo({
      injectable: true,
      route: "desktop_native_queue",
      channels: ["desktop_native_queue"],
      visibility: "after_refresh",
      textOnly: true,
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
      hostGenerationDigest: "c".repeat(64),
      actionId: pair.replacementId,
      actionTicket: "synthetic-nq-replacement-ticket",
      ticketExpiresInMs: 60000,
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );

    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts), "切 NQ 后不得把原选定稿当 NQ 新动作 POST").toHaveLength(0);
    expect(io.posts.some((body) => postActionId(body) === pair.replacementId)).toBe(false);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("路由消失（injectable=false 无 UIA 票）后发送处理器零普通 POST、原锚仍在", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    io.setInfo({
      injectable: false,
      route: "desktop_uia",
      reasonCode: "uia_action_unresolved",
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );

    await invokeComposerSend(view.container);
    expectW4Anchor(pair.id, pair.ticket, draftText);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(io.posts.some((body) => purposeOf(body)?.op === "verify_refusal")).toBe(false);
    expect(input).toHaveValue(draftText);
  });

  it("刷新/重挂后恢复原锚，只允许原票核对，不得把同稿再当新动作 POST", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    first.unmount();

    const second = render(
      <MessageComposer session={session} draftHostEpoch="tab-B" draftText={draftText} />
    );
    expectW4Anchor(pair.id, pair.ticket, draftText);
    await invokeComposerSend(second.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(io.posts.some((body) => purposeOf(body)?.op === "verify_refusal")).toBe(false);
    const check = await findW4Check(second.container);
    expect(check).toBeVisible();

    fireEvent.click(check);
    const actionGets = () => io.actionRequests.filter((entry) => entry.actionId !== null);
    await waitFor(() => expect(actionGets()).toHaveLength(1));
    expect(actionGets()[0].actionId).toBe(pair.id);
    expect(actionGets()[0].actionTicket).toBe(pair.ticket);
  });

  it("宿主换代后发送处理器零普通 POST，且不沿用旧锚发起新动作", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    io.setInfo(
      w4SendInfo(pair.replacementId, "synthetic-host-b-ticket", { hostId: "synthetic-host-b" })
    );
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );

    await invokeComposerSend(view.container);
    expectW4Anchor(pair.id, pair.ticket, draftText);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(io.posts.some((body) => postActionId(body) === pair.replacementId)).toBe(false);
    expect(input).toHaveValue(draftText);
  });

  it("双标签：A 选定后 B 标签挂载同线程不产生新 POST，A 仍按原票核对", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    const inputA = await typeDraft(first.container, draftText);
    await selectW4(first.container);

    const second = render(
      <MessageComposer session={session} draftHostEpoch="tab-B" draftText={draftText} />
    );
    // A 的发送处理器：不得再用原票走普通 UIA POST（选定稿只能显式验拒）。
    await invokeComposerSend(first.container);
    expect(plainPostsOf(io.posts), "原挂载再次点击不得把选定稿当普通 UIA POST").toHaveLength(0);
    expect(inputA).toHaveValue(draftText);
    await invokeComposerSend(second.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("改稿后复原（同字节）不得复活原选票或再次 bind/verify", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    fireEvent.change(input, { target: { value: `${draftText}（编辑）` } });
    fireEvent.change(input, { target: { value: draftText } });
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts), "改稿复原不得把原选定稿当普通 UIA POST 派发").toHaveLength(0);
    expect(io.posts.some((body) => purposeOf(body)?.op === "verify_refusal")).toBe(false);
    expectW4Anchor(pair.id, pair.ticket, draftText);
    expect(input).toHaveValue(draftText);
  });

  it("原票 GET 404 no_action 不解锁、不领替代票、不清稿", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ ...pair, checkStatus: 404 });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    expectW4Anchor(pair.id, pair.ticket, draftText);
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(io.posts.some((body) => purposeOf(body)?.op === "verify_refusal")).toBe(false);
    expect(input).toHaveValue(draftText);

    const actionGets = () => io.actionRequests.filter((entry) => entry.actionId !== null);
    fireEvent.click(await findW4Check(view.container));
    await waitFor(() => expect(actionGets()).toHaveLength(1));
    expect(actionGets()[0]).toMatchObject({ actionId: pair.id, actionTicket: pair.ticket });
  });

  it("bind 等待期间改稿：晚到回执不清新稿，也不产生普通 POST", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ holdBind: true, ...pair });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    fireEvent.change(input, { target: { value: "bind 等待期间的新稿" } });
    await act(async () => io.releaseBind());
    expect(input).toHaveValue("bind 等待期间的新稿");
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts), "bind 等待期改稿后不得把新稿当普通 UIA POST 派发").toHaveLength(
      0
    );
    expect(input).toHaveValue("bind 等待期间的新稿");
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("选定后签发的新票在等待中过期：发送处理器零普通 POST，原锚仍在、正文保留", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    // 资格刷新带回一张剩余期极短的新票；过期后不得把原稿当新动作派发。
    io.setInfo(
      w4SendInfo(pair.replacementId, "synthetic-expiring-ticket", { ticketExpiresInMs: 1 })
    );
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 25));
    });

    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts), "过期后不得把原选定稿当普通 UIA/新票 POST").toHaveLength(0);
    expect(io.posts.some((body) => postActionId(body) === pair.replacementId)).toBe(false);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("冷重挂（send-info 无分区字段）仍从持久锚恢复保护，普通发送零 POST", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    first.unmount();

    // 冷挂载：新挂载从未见过带分区字段的 send-info（直接回 IPC 且不带
    // pairingScope/hostId），且没有任何组件内 selection——只能靠持久锚自证。
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
    });
    const second = render(
      <MessageComposer session={session} draftHostEpoch="tab-B" draftText={draftText} />
    );
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-input")).toBeTruthy()
    );
    // 用直接发送处理器绕过 disabled：保护必须来自持久锚而不是按钮态。
    await invokeComposerSend(second.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expectW4Anchor(pair.id, pair.ticket, draftText);
    const input = within(second.container).getByTestId("composer-input");
    expect(input).toHaveValue(draftText);
  });

  it("send-info 切到无分区字段的 IPC 后仍按已认证配对记忆复读原锚，零普通 POST", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));

    // 已认证配对记忆：切 IPC 且响应**完全不带** pairingScope/hostId。
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
    });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        io.requests.filter((url) => url.includes("/session-send-info")).length
      ).toBeGreaterThan(1)
    );
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("异步卡片探测等待期间另一标签落锚：本页实际 POST 前同步复读，零普通 POST", async () => {
    // 本挂载资格是普通 IPC（会走发送前卡片探测）；探测挂起期间另一标签写入原稿
    // 锚（该挂载从未见过配对分区，只能靠锚自证）→ 释放探测后实际 POST 前必须
    // 同步复读并零 POST。
    const pair = nextPair();
    const io = setupW4Repair({ holdApproveProbe: true });
    io.setInfo({
      injectable: true,
      channels: ["headless_codex_queue", "headless_codex_exec"],
      visibility: "realtime",
      route: "desktop_ipc",
    });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await waitFor(() => expect(within(view.container).getByTestId("composer-input")).toBeTruthy());
    const sendPromise = invokeComposerSend(view.container);
    // 等本次发送触发的探测挂起（挂载探测可能已打第一拍）。
    await waitFor(
      () =>
        expect(
          io.requests.filter((url) => url.includes("/session-approve-options")).length
        ).toBeGreaterThanOrEqual(2),
      { timeout: 4000 }
    );
    const otherAnchor = {
      pairingScope: uiaInfo.pairingScope,
      hostId: uiaInfo.hostId,
      threadId: session.id,
      draftGeneration: "probe-window-generation",
      actionId: pair.id,
      actionTicket: pair.ticket,
      payloadDigest: sha256Hex(input.value),
      draftRevision: 0,
      expiresAt: Date.now() + 60_000,
      createdAt: Date.now(),
    };
    act(() =>
      localStorage.setItem(
        `tuvis:w4-anchor:v1:${JSON.stringify([
          uiaInfo.pairingScope,
          uiaInfo.hostId,
          session.id,
          "probe-window-generation",
        ])}`,
        JSON.stringify(otherAnchor)
      )
    );
    await act(async () => io.releaseApproveProbe());
    await sendPromise;
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  });

  it("bind 回执缺失（网络失败）时不得 verify_refusal，只保留原票核对", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ ...pair, failBind: true });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    // bind 已失败：状态机停在 binding。
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "binding"
      )
    );
    await invokeComposerSend(view.container);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("bind 永不回包（回执丢失）时有界等待后仍不 verify_refusal", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ ...pair, holdBindForever: true });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await invokeComposerSend(view.container);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  }, 15_000);

  it("明确弃稿入口结束原代际并清稿，随后普通发送不再被原锚拦截", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    // 选定按钮本身**不再**是弃稿：点它会先弃稿（新入口），但必须先确认锚仍在。
    expect(w4AnchorFor(pair.id)).not.toBeNull();
    fireEvent.click(within(view.container).getByTestId("composer-w4-discard"));
    await waitFor(() => expect(input).toHaveValue(""));
    expect(w4AnchorFor(pair.id)).toBeNull();
    expect(within(view.container).getByTestId("composer-w4-discarded-notice")).toBeVisible();
    // 弃稿后普通发送路径恢复可达：新正文走既有 UIA 普通 POST（旧锚不复活、
    // 不携带已弃的原票）。
    await typeDraft(view.container, "弃稿后的新正文");
    await waitFor(() => expect(within(view.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(view.container).getByTestId("composer-send"));
    await waitFor(() => expect(plainPostsOf(io.posts)).toHaveLength(1));
    const plain = plainPostsOf(io.posts)[0];
    // 普通发送：不带 w4Purpose（不是用途分支），不用已弃的原票做验拒。
    expect(purposeOf(plain)).toBeUndefined();
    expect(String(plain.text)).toBe("弃稿后的新正文");
    expect(w4AnchorFor(pair.id)).toBeNull();
  });

  it("存储不可读（坏锚值）时按不可确认处理：普通发送零 POST、原值不被清除", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    // 在选定前就写入一条同前缀坏值（模拟被写坏的保护记录）。
    const corruptKey = `tuvis:w4-anchor:v1:${JSON.stringify([
      uiaInfo.pairingScope,
      uiaInfo.hostId,
      session.id,
      "corrupt-generation",
    ])}`;
    act(() => localStorage.setItem(corruptKey, "{not-json"));
    await waitFor(() => expect(within(view.container).getByTestId("composer-input")).toBeTruthy());
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    // 坏值不被任何清理路径顺手删除（不可确认 ≠ 无锚）。
    expect(localStorage.getItem(corruptKey)).toBe("{not-json");
  });

  it("弃稿后旧代际不复活：重挂与延迟 storage 事件都不得恢复原锚或拦截新发送", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(first.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    const oldKey = w4AnchorFor(pair.id)?.key as string;
    fireEvent.click(within(first.container).getByTestId("composer-w4-discard"));
    await waitFor(() => expect(w4AnchorFor(pair.id)).toBeNull());
    first.unmount();

    // 旧代际的延迟 storage 通知（例如另一标签刚读到删除前的值）不得复活原锚。
    act(() =>
      window.dispatchEvent(
        new StorageEvent("storage", { key: oldKey, oldValue: "{}", newValue: null })
      )
    );
    const second = render(
      <MessageComposer session={session} draftHostEpoch="tab-B" draftText="弃稿后新稿" />
    );
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-input")).toBeTruthy()
    );
    expect(w4AnchorFor(pair.id)).toBeNull();
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-send")).toBeEnabled()
    );
    fireEvent.click(within(second.container).getByTestId("composer-send"));
    await waitFor(() => expect(plainPostsOf(io.posts)).toHaveLength(1));
    expect(purposeOf(plainPostsOf(io.posts)[0])).toBeUndefined();
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(w4AnchorFor(pair.id)).toBeNull();
  });

  it("受控草稿（父层持有正文）的明确弃稿也能清空原稿并删锚", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const drafts: { text: string; revision: number } = { text: draftText, revision: 7 };
    function Host() {
      const [draft, setDraft] = useState(drafts);
      return (
        <MessageComposer
          session={session}
          draftText={draft.text}
          draftTextRevision={draft.revision}
          onDraftTextChange={(value, expectedRevision) => {
            if (expectedRevision !== undefined && expectedRevision !== draft.revision) return;
            setDraft({
              text: typeof value === "function" ? value(draft.text) : value,
              revision: draft.revision + 1,
            });
          }}
        />
      );
    }
    const view = render(<Host />);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    fireEvent.click(within(view.container).getByTestId("composer-w4-discard"));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-input")).toHaveValue("")
    );
    expect(w4AnchorFor(pair.id)).toBeNull();
    expect(within(view.container).getByTestId("composer-w4-discarded-notice")).toBeVisible();
  });

  it("bind 回执原样回带 requestId 后 verify 恰好一次（缺回显不再接受）", async () => {
    for (const echo of [true]) {
      localStorage.clear();
      const pair = nextPair();
      const io = setupW4Repair({ ...pair, echoBindRequestId: echo });
      const view = render(<MessageComposer session={session} />);
      await typeDraft(view.container, draftText);
      await selectW4(view.container);
      await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
      await waitFor(() =>
        expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
          "data-state",
          "bound"
        )
      );
      await invokeComposerSend(view.container);
      await waitFor(() => expect(verifyPostsOf(io.posts)).toHaveLength(1));
      expect(verifyPostsOf(io.posts)[0].actionId).toBe(pair.id);
      expect(plainPostsOf(io.posts)).toHaveLength(0);
      view.unmount();
    }
  });

  it("按钮已渲染为验拒时另一标签在点击前删锚：零普通 POST、零验拒、保稿", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    const send = within(view.container).getByTestId("composer-send") as HTMLButtonElement;
    await waitFor(() => expect(send).toBeEnabled());

    // 另一标签在点击前删掉锚（render 快照仍是「可验拒」）。
    const key = w4AnchorFor(pair.id)?.key as string;
    act(() => localStorage.removeItem(key));

    fireEvent.click(send);
    await act(async () => {});
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  });

  it("按钮已渲染为验拒时另一标签把锚换成新代际：仍零普通 POST、零验拒、保稿", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    const send = within(view.container).getByTestId("composer-send") as HTMLButtonElement;
    await waitFor(() => expect(send).toBeEnabled());

    const replaced = nextPair();
    act(() =>
      localStorage.setItem(
        `tuvis:w4-anchor:v1:${JSON.stringify([
          uiaInfo.pairingScope,
          uiaInfo.hostId,
          session.id,
          "replaced-generation",
        ])}`,
        JSON.stringify({
          pairingScope: uiaInfo.pairingScope,
          hostId: uiaInfo.hostId,
          threadId: session.id,
          draftGeneration: "replaced-generation",
          actionId: replaced.id,
          actionTicket: replaced.ticket,
          payloadDigest: sha256Hex(draftText),
          draftRevision: 0,
          expiresAt: Date.now() + 60_000,
          createdAt: Date.now() + 5,
        })
      )
    );
    fireEvent.click(send);
    await act(async () => {});
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    // 新代际的锚没有被本次动作删除/接管。
    expect(w4AnchorFor(replaced.id)).not.toBeNull();
  });

  it("bind 超时后迟到成功回包不得恢复验拒资格（不可逆仅核对）", async () => {
    const pair = nextPair();
    const io = setupW4Repair({
      ...pair,
      holdBind: true,
      bindDelayMs: 6000,
      echoBindRequestId: true,
    });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    // bind 未确认时按钮按设计禁用；直接驱动同一发送处理器，验证内部有界等待
    // 5s 超时后进入不可逆「仅核对」。
    await invokeComposerSend(view.container);
    // 释放 bind，让迟到回包在超时后落地。
    await act(async () => io.releaseBind());
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 300));
    });
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  }, 20_000);

  it("bind 成功回包缺少 bindRequestId 时不视为已确认：零验拒", async () => {
    const pair = nextPair();
    const io = setupW4Repair({ ...pair, echoBindRequestId: false });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "binding"
      )
    );
    await invokeComposerSend(view.container);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  }, 15_000);

  it("bind 回包 bindRequestId 不匹配时不视为已确认：零验拒", async () => {
    const pair = nextPair();
    const io = setupW4Repair({
      ...pair,
      echoBindRequestIdOverride: "another-request-id",
    });
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "binding"
      )
    );
    await invokeComposerSend(view.container);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  }, 15_000);

  it("已有锚时再选定：旧锚不被覆盖，新代际独立并存", async () => {
    const existing = nextPair();
    const io = setupW4Repair(existing);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    const existingKey = w4AnchorFor(existing.id)?.key as string;
    const existingRaw = localStorage.getItem(existingKey);
    first.unmount();

    // 另一挂载（无本地 selection，只有持久锚）用新票再选定：允许，且旧锚原样保留。
    const fresh = nextPair();
    io.setInfo(w4SendInfo(fresh.id, fresh.ticket));
    const second = render(<MessageComposer session={session} draftHostEpoch="tab-B" />);
    await waitFor(
      () =>
        expect(
          io.requests.filter((url) => url.includes("/session-send-info")).length
        ).toBeGreaterThan(1),
      { timeout: 4000 }
    );
    const input = await waitFor(() => within(second.container).findByTestId("composer-input"));
    fireEvent.change(input, { target: { value: "新代际正文" } });
    // 旧锚仍在保护：普通发送必须保持禁用。
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-send")).toBeDisabled()
    );
    await selectW4(second.container);
    await act(async () => {});
    expect(localStorage.getItem(existingKey)).toBe(existingRaw);
    expect(w4AnchorFor(existing.id)).not.toBeNull();
    expect(w4AnchorFor(fresh.id)).not.toBeNull();
  }, 15_000);

  it("恢复态（只有持久锚）可明确结束该代际：删锚并清稿，普通发送恢复", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    first.unmount();

    // 恢复态用受控草稿，才能验证"弃稿同时清空输入框"的端到端行为。
    let recoveredDraft = { text: draftText, revision: 3 };
    function Recovered() {
      const [draft, setDraft] = React.useState(recoveredDraft);
      return (
        <MessageComposer
          session={session}
          draftHostEpoch="tab-B"
          draftText={draft.text}
          draftTextRevision={draft.revision}
          onDraftTextChange={(value, expectedRevision) => {
            if (expectedRevision !== undefined && expectedRevision !== draft.revision) return;
            setDraft((current) => ({
              text: typeof value === "function" ? value(current.text) : value,
              revision: current.revision + 1,
            }));
            recoveredDraft = {
              text: typeof value === "function" ? value(draft.text) : value,
              revision: draft.revision + 1,
            };
          }}
        />
      );
    }
    const second = render(<Recovered />);
    const end = await within(second.container).findByTestId("composer-w4-end-generation");
    fireEvent.click(end);
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-input")).toHaveValue("")
    );
    expect(w4AnchorFor(pair.id)).toBeNull();
    expect(w4AnchorEntries()).toHaveLength(0);
    // 普通发送恢复可达（新正文，非验拒）。
    await typeDraft(second.container, "恢复后的新正文");
    await waitFor(() =>
      expect(within(second.container).getByTestId("composer-send")).toBeEnabled()
    );
    fireEvent.click(within(second.container).getByTestId("composer-send"));
    await waitFor(() => expect(plainPostsOf(io.posts)).toHaveLength(1));
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
  }, 15_000);

  it("旧代际弃稿不得删除新代际的锚", async () => {
    const older = nextPair();
    const io = setupW4Repair(older);
    const first = render(<MessageComposer session={session} draftHostEpoch="tab-A" />);
    await typeDraft(first.container, draftText);
    await selectW4(first.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    const olderKey = w4AnchorFor(older.id)?.key as string;
    expect(localStorage.getItem(olderKey)).not.toBeNull();

    // 另一标签写入更新的代际（同分区）。
    const newer = nextPair();
    act(() =>
      localStorage.setItem(
        `tuvis:w4-anchor:v1:${JSON.stringify([
          uiaInfo.pairingScope,
          uiaInfo.hostId,
          session.id,
          "newer-generation",
        ])}`,
        JSON.stringify({
          pairingScope: uiaInfo.pairingScope,
          hostId: uiaInfo.hostId,
          threadId: session.id,
          draftGeneration: "newer-generation",
          actionId: newer.id,
          actionTicket: newer.ticket,
          payloadDigest: sha256Hex(draftText),
          draftRevision: 0,
          expiresAt: Date.now() + 60_000,
          createdAt: Date.now() + 50,
        })
      )
    );
    // 旧挂载弃稿：只能删自己代际。
    fireEvent.click(within(first.container).getByTestId("composer-w4-discard"));
    await act(async () => {});
    expect(w4AnchorFor(newer.id)).not.toBeNull();
    expect(localStorage.getItem(olderKey)).toBeNull();
  });

  it("空白锚值（键存在但为空）按不可确认处理：普通发送零 POST", async () => {
    const io = setupW4Repair({});
    const emptyKey = `tuvis:w4-anchor:v1:${JSON.stringify([
      uiaInfo.pairingScope,
      uiaInfo.hostId,
      session.id,
      "blank-generation",
    ])}`;
    localStorage.setItem(emptyKey, "");
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await waitFor(() => expect(within(view.container).getByTestId("composer-input")).toBeTruthy());
    await invokeComposerSend(view.container);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expect(localStorage.getItem(emptyKey)).toBe("");
  });

  it("真实发送按钮在完整资格匹配时可用，点击发出恰好一次 verify_refusal（不绕过 disabled）", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );

    // 真实 UI：按钮必须 enabled（此前任何 W4 锚状态都 disabled = 真机不可达）。
    await clickEnabledSend(view.container);
    await waitFor(() => expect(verifyPostsOf(io.posts)).toHaveLength(1));
    const verify = verifyPostsOf(io.posts)[0];
    expect(verify.actionId).toBe(pair.id);
    expect(verify.actionTicket).toBe(pair.ticket);
    expect(purposeOf(verify)?.payloadDigest).toBe(sha256Hex(draftText));
    expect(JSON.stringify(verify)).not.toContain(draftText);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);

    // 验拒后入口关闭（最多一次）：按钮回到禁用，二次真实点击零新增 POST。
    await waitFor(() => expect(within(view.container).getByTestId("composer-send")).toBeDisabled());
    fireEvent.click(within(view.container).getByTestId("composer-send"));
    await act(async () => {});
    expect(verifyPostsOf(io.posts)).toHaveLength(1);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  });

  it("W4 核对按钮在完整资格匹配时走 GET→verify_refusal（显式按钮形态，恰好一次）", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );

    await clickW4Check(view.container);
    await waitFor(() => expect(verifyPostsOf(io.posts)).toHaveLength(1));
    const actionGets = () => io.actionRequests.filter((entry) => entry.actionId !== null);
    expect(actionGets()[0]).toMatchObject({ actionId: pair.id, actionTicket: pair.ticket });
    expect(verifyPostsOf(io.posts)[0].actionId).toBe(pair.id);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("资格不匹配（改稿后还原）时真实按钮保持禁用：零普通 POST、零验拒、保稿", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);
    await waitFor(() => expect(bindPostsOf(io.posts)).toHaveLength(1));
    await waitFor(() =>
      expect(within(view.container).getByTestId("composer-w4-bound-state")).toHaveAttribute(
        "data-state",
        "bound"
      )
    );
    fireEvent.change(input, { target: { value: `${draftText}（编辑）` } });
    fireEvent.change(input, { target: { value: draftText } });

    await waitFor(() => expect(within(view.container).getByTestId("composer-send")).toBeDisabled());
    fireEvent.click(within(view.container).getByTestId("composer-send"));
    await act(async () => {});
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(verifyPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
    expectW4Anchor(pair.id, pair.ticket, draftText);
  });

  it("仅原挂载/原代际/原修订/原票都匹配时才允许一次 verify_refusal；随后不重复", async () => {
    const pair = nextPair();
    const io = setupW4Repair(pair);
    const view = render(<MessageComposer session={session} />);
    const input = await typeDraft(view.container, draftText);
    await selectW4(view.container);

    await invokeComposerSend(view.container);
    await waitFor(() =>
      expect(io.posts.some((body) => purposeOf(body)?.op === "verify_refusal")).toBe(true)
    );
    const verify = verifyPostsOf(io.posts)[0];
    expect(verify.actionId).toBe(pair.id);
    expect(verify.actionTicket).toBe(pair.ticket);
    expect(purposeOf(verify)?.payloadDigest).toBe(sha256Hex(draftText));
    expect(JSON.stringify(verify)).not.toContain(draftText);
    expect(plainPostsOf(io.posts)).toHaveLength(0);

    // 同上一次点击（按钮与等效快捷键共用入口）：不得二次 verify、不得改走普通 POST。
    await invokeComposerSend(view.container);
    expect(verifyPostsOf(io.posts)).toHaveLength(1);
    expect(plainPostsOf(io.posts)).toHaveLength(0);
    expect(input).toHaveValue(draftText);
  });
});
