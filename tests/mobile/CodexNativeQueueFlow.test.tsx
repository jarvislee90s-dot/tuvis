import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { useState } from "react";
import MessageComposer from "@/mobile/MessageComposer";
import CodexQueuePanel from "@/mobile/CodexQueuePanel";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { DEFAULT_TEST_HOST_ID, installConfirmedTarget } from "./support/confirmedTarget";
import { pinZhNavigator } from "./pinZhNavigator";

const actionId = "a1111111-1111-4111-8111-111111111111";
const ticket = "a".repeat(64);
const text = "本轮精确用户消息";
const reply = "本轮对应正式助手回复";
const route = "desktop_native_queue";
const session: Session = {
  id: "A",
  agentType: "codex",
  projectName: "A",
  projectPath: "/tmp/a",
  title: "A 卡",
  gitBranch: null,
  githubUrl: null,
  status: "idle",
  lastMessage: null,
  lastMessageRole: null,
  lastActivityAt: "2026-12-06T00:00:00Z",
  pid: 1,
  cpuUsage: 0,
  activeSubagentCount: 0,
  form: "app",
  jumpSupported: false,
  unread: false,
};
const info = {
  injectable: true,
  route,
  channels: [route],
  visibility: "after_refresh",
  textOnly: true,
  attachmentUploadOnly: false,
  attachmentUnavailableReasonCode: "nq_text_only",
  actionId,
  actionTicket: ticket,
  hostGenerationDigest: "b".repeat(64),
  pairingScope: "c".repeat(64),
  hostId: "local",
  ticketExpiresInMs: 120000,
};
type Phase = "queued" | "observed" | "replied" | "not_sent" | "unknown";
function projection(phase: Phase) {
  const phaseName = {
    queued: "queued_waiting",
    observed: "observed_in_thread",
    replied: "replied_completed",
    not_sent: "not_sent",
    unknown: "unknown",
  }[phase];
  const state = phase === "unknown" ? "unknown" : phase === "not_sent" ? "rejected" : "accepted";
  const reasonCode = `nq_${phaseName}`;
  return {
    status: `desktop_native_queue_${phase}`,
    route,
    actionId,
    phase: phaseName,
    state,
    reasonCode,
    cliQueueId: phase === "unknown" || phase === "not_sent" ? null : "qmsg_1",
    mightHaveSubmitted: phase !== "not_sent",
    draftMayBeKept: phase !== "replied",
    needsDesktopConfirmation: phase === "unknown",
    position: null,
    receipt: {
      actionId,
      route,
      delivery: phase === "unknown" ? "unknown_delivery" : state,
      reasonCode,
      turnId: phase === "replied" ? "turn-new" : null,
      envelopeId: "qmsg_1",
    },
  };
}
function message(seq: number, role: "user" | "assistant", content: string, turnId = "turn-new") {
  return { seq, role, kind: role, content, turnId, ts: null, collapsed: false };
}
let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
  installConfirmedTarget({ sessions: [["A", "codex"]] });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function setup(initial: Phase = "queued", pending = false, manualChecks = false) {
  let current: Phase = initial;
  let messages: ReturnType<typeof message>[] = [];
  let otherMessages: ReturnType<typeof message>[] = [];
  let discovery = false;
  let holdDiscovery = false;
  const discoveryPending: Array<(response: Response) => void> = [];
  const discoverySignals: Array<AbortSignal | null | undefined> = [];
  const checksPending: Array<(response: Response) => void> = [];
  const checkSignals: Array<AbortSignal | null | undefined> = [];
  let holdChecks = manualChecks;
  let ipcProjection: Record<string, unknown> | null = null;
  let releasePost: ((response: Response) => void) | undefined;
  const pendingPosts: Array<(response: Response) => void> = [];
  let infoValue: Record<string, unknown> = { ...info };
  let postResponse: Response | null = null;
  let checkResponse: Record<string, unknown> | null = null;
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const parsed = new URL(url, "http://localhost");
    if (parsed.pathname.endsWith("/session-send-info")) return Response.json(infoValue);
    if (parsed.pathname.endsWith("/codex/action")) {
      if (!parsed.searchParams.has("action_id")) {
        discoverySignals.push(init?.signal);
        if (holdDiscovery)
          return new Promise<Response>((resolve) => discoveryPending.push(resolve));
        return discovery ? Response.json(projection(current)) : new Response(null, { status: 404 });
      }
      checkSignals.push(init?.signal);
      if (holdChecks)
        return new Promise<Response>((resolve) => {
          checksPending.push(resolve);
        });
      return Response.json(checkResponse ?? projection(current));
    }
    if (url === "/m/api/v1/session-send" || url === "/m/api/v1/session-send/guarded") {
      if (postResponse) return postResponse.clone();
      if (pending)
        return new Promise<Response>((resolve) => {
          releasePost = resolve;
          pendingPosts.push(resolve);
        });
      const sentId = JSON.parse(String(init?.body)).actionId as string;
      const result = projection(initial);
      return Response.json({
        ...result,
        actionId: sentId,
        receipt: { ...result.receipt, actionId: sentId },
      });
    }
    if (
      parsed.pathname.endsWith("/session-messages") ||
      parsed.pathname.endsWith("/session-messages/guarded")
    )
      return Response.json({
        messages: parsed.searchParams.get("session_id") === "A" ? messages : otherMessages,
        truncated: false,
        hostId: DEFAULT_TEST_HOST_ID,
      });
    if (parsed.pathname.endsWith("/codex/thread"))
      return ipcProjection ? Response.json(ipcProjection) : new Response(null, { status: 404 });
    if (parsed.pathname.endsWith("/codex/queue"))
      return Response.json({ actions: [], blockedReasonCode: null });
    if (parsed.pathname.endsWith("/session-files"))
      return Response.json({ files: [], truncated: false });
    if (parsed.pathname.endsWith("/channel"))
      return Response.json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
    return Response.json({
      items: [],
      available: false,
      options: [],
      questions: [],
      subagents: [],
    });
  });
  vi.stubGlobal("fetch", fetchMock);
  return {
    fetchMock,
    posts: () =>
      fetchMock.mock.calls.filter(
        ([url]) =>
          String(url) === "/m/api/v1/session-send" ||
          String(url) === "/m/api/v1/session-send/guarded"
      ),
    checks: () =>
      fetchMock.mock.calls
        .map(([url]) => new URL(String(url), "http://localhost"))
        .filter((u) => u.pathname.endsWith("/codex/action") && u.searchParams.has("action_id")),
    history: () =>
      fetchMock.mock.calls
        .map(([url]) => new URL(String(url), "http://localhost"))
        .filter(
          (u) =>
            (u.pathname.endsWith("/session-messages") ||
              u.pathname.endsWith("/session-messages/guarded")) &&
            u.searchParams.get("session_id") === "A"
        ),
    setPhase: (p: Phase) => {
      current = p;
      checkResponse = null;
    },
    setPostResponse: (response: Response) => {
      postResponse = response;
    },
    setCheckResponse: (response: Record<string, unknown>) => {
      checkResponse = response;
    },
    setMessages: (m: ReturnType<typeof message>[]) => {
      messages = m;
    },
    setOtherMessages: (m: ReturnType<typeof message>[]) => {
      otherMessages = m;
    },
    setDiscovery: () => {
      discovery = true;
    },
    holdDiscovery: () => {
      holdDiscovery = true;
    },
    pendingDiscoveries: () => discoveryPending.length,
    discoverySignals: () => discoverySignals,
    resolveDiscovery: (index: number, phase: Phase) =>
      discoveryPending[index](Response.json(projection(phase))),
    setTicket: (id: string, nextTicket: string) => {
      infoValue = { ...infoValue, actionId: id, actionTicket: nextTicket };
    },
    setPendingInfo: () => {
      infoValue = {
        injectable: false,
        route,
        channels: [route],
        textOnly: true,
        reasonCode: "nq_thread_busy",
        pairingScope: info.pairingScope,
        hostId: "local",
      };
    },
    setInfo: (value: Record<string, unknown>) => {
      infoValue = value;
    },
    discoveries: () =>
      fetchMock.mock.calls
        .map(([url]) => new URL(String(url), "http://localhost"))
        .filter(
          (u) =>
            u.pathname.endsWith("/codex/action") &&
            !u.searchParams.has("action_id") &&
            u.searchParams.get("nq_thread_id") === "A"
        ),
    releaseResponse: (response: Response) => releasePost?.(response),
    setIpcProjection: (value: Record<string, unknown>) => {
      ipcProjection = value;
    },
    holdChecks: () => {
      holdChecks = true;
    },
    checkSignals: () => checkSignals,
    pendingChecks: () => checksPending.length,
    resolveCheck: (index: number, phase: Phase) =>
      checksPending[index](Response.json(projection(phase))),
    rePair: () => {
      infoValue = {
        ...infoValue,
        pairingScope: "d".repeat(64),
        hostGenerationDigest: "e".repeat(64),
      };
    },
    changeGeneration: () => {
      infoValue = { ...infoValue, hostGenerationDigest: "e".repeat(64) };
    },
    release: (p: Phase) => releasePost?.(Response.json(projection(p))),
    releasePostAt: (index: number, p: Phase, id: string) => {
      const result = projection(p);
      pendingPosts[index](
        Response.json({ ...result, actionId: id, receipt: { ...result.receipt, actionId: id } })
      );
    },
  };
}
async function send() {
  const input = await screen.findByTestId("composer-input");
  fireEvent.change(input, { target: { value: text } });
  await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("composer-send"));
  return input;
}
async function receipt(variant: Phase) {
  const node = await screen.findByTestId(
    "send-receipt-desktop-native-queue",
    {},
    { timeout: 2500 }
  );
  await waitFor(() => expect(node).toHaveAttribute("data-variant", variant), { timeout: 4000 });
  return node;
}
function detail() {
  return render(<SessionDetail session={session} onBack={() => {}} />);
}

describe("Codex App native queue", () => {
  it("一次点击只发送一次并携带原票和原文", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(JSON.parse(String(api.posts()[0][1]?.body))).toMatchObject({
      sessionId: "A",
      text,
      actionId,
      actionTicket: ticket,
      codexRoute: route,
    });
    await receipt("queued");
    expect(api.posts()).toHaveLength(1);
  });
  it("入队只显示等待并保留草稿，以原票只读轮询", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    const input = await send();
    const node = await receipt("queued");
    expect(node).toHaveTextContent(/已入队/);
    expect(node).not.toHaveTextContent(/已送达|已读回|回合完成/);
    expect(input).toHaveValue(text);
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0), { timeout: 4000 });
    expect(Object.fromEntries(api.checks()[0].searchParams)).toMatchObject({
      nq_thread_id: "A",
      action_id: actionId,
      action_ticket: ticket,
    });
    expect(api.posts()).toHaveLength(1);
  });
  it("观察到消息后刷新 A 的正式历史，尚未宣称回复完成", async () => {
    const api = setup();
    const view = detail();
    await send();
    await receipt("queued");
    const before = api.history().length;
    api.setMessages([message(1, "user", text)]);
    api.setPhase("observed");
    const node = await receipt("observed");
    expect(node).toHaveTextContent(/原线程.*观察到/);
    await waitFor(() => expect(api.history().length).toBeGreaterThan(before));
    // 输入区仍保稿，正文也会出现在同文本；用消息节点避免 findByText 双命中。
    expect(await within(view.container).findByTestId("msg-1")).toHaveTextContent(text);
    expect(node).not.toHaveTextContent(/回复.*完成|已读到对应/);
    expect(api.posts()).toHaveLength(1);
  });
  it.each([false, true])("对应回复完成时按草稿版本清理，发送后编辑=%s", async (edit) => {
    const api = setup();
    const view = detail();
    const input = await send();
    await receipt("queued");
    if (edit) fireEvent.change(input, { target: { value: "新的草稿" } });
    api.setMessages([message(1, "user", text), message(2, "assistant", reply)]);
    api.setPhase("replied");
    expect(await receipt("replied")).toHaveTextContent(/已读到对应.*回复/);
    expect(await within(view.container).findByTestId("msg-1")).toHaveTextContent(text);
    expect(await within(view.container).findByTestId("msg-2")).toHaveTextContent(reply);
    // 重渲染后重新取输入节点，避免持有旧 DOM 引用读到失效的 value。
    expect(screen.getByTestId("composer-input")).toHaveValue(edit ? "新的草稿" : "");
    expect(api.posts()).toHaveLength(1);
  });
  it("旧同文助手、其他线程和本地输入不能冒充正式新消息", async () => {
    const api = setup();
    api.setMessages([message(1, "assistant", text, "old-turn")]);
    const view = detail();
    const input = await send();
    const node = await receipt("queued");
    expect(await within(view.container).findByTestId("msg-1")).toHaveTextContent(text);
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0), { timeout: 4000 });
    expect(node).toHaveAttribute("data-variant", "queued");
    expect(input).toHaveValue(text);
    expect(node).not.toHaveTextContent(/观察到|已读到对应/);
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["unknown", "not_sent"] as const)("%s 保留草稿且不自动重发", async (phase) => {
    const api = setup(phase);
    render(<MessageComposer session={session} />);
    const input = await send();
    const node = await receipt(phase);
    expect(node).toHaveTextContent(phase === "unknown" ? /未知.*桌面/ : /未发送/);
    expect(input).toHaveValue(text);
    expect(api.posts()).toHaveLength(1);
    if (phase === "unknown") {
      fireEvent.click(screen.getByRole("button", { name: /只读核对/ }));
      await waitFor(() => expect(api.checks().length).toBeGreaterThan(0));
      expect(api.posts()).toHaveLength(1);
    }
  });
  it("换卡后旧响应不能覆盖 B 或清除 B 草稿", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    view.rerender(<MessageComposer session={{ ...session, id: "B" }} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "B 新稿" } });
    await act(async () => api.release("replied"));
    expect(input).toHaveValue("B 新稿");
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    expect(api.posts()).toHaveLength(1);
  });
  it("重配和刷新后旧响应不能清除新稿或重发", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    api.rePair();
    view.unmount();
    render(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "重配新稿" } });
    await act(async () => api.release("replied"));
    expect(input).toHaveValue("重配新稿");
    expect(api.posts()).toHaveLength(1);
  });
  it("纯文本禁用文件与图片上传并裁切控制面", async () => {
    setup();
    const open = vi.spyOn(XMLHttpRequest.prototype, "open").mockImplementation(() => {});
    vi.spyOn(XMLHttpRequest.prototype, "send").mockImplementation(() => {});
    const view = detail();
    const input = await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    const file = new File(["image"], "image.png", { type: "image/png" });
    fireEvent.paste(input, { clipboardData: { files: [file] } });
    const fileInput = view.container.querySelector('input[type="file"]');
    expect(fileInput).not.toBeNull();
    fireEvent.change(fileInput!, { target: { files: [file] } });
    expect(
      open.mock.calls.filter(([, url]) => String(url).includes("/session-attachment"))
    ).toHaveLength(0);
    expect(screen.queryByRole("button", { name: /审批|问答|模型|权限|停止回合/ })).toBeNull();
  });
  it("另一线程的同文正式回复不能推动 A 的队列回执", async () => {
    const api = setup();
    api.setOtherMessages([
      message(1, "user", text, "other-turn"),
      message(2, "assistant", reply, "other-turn"),
    ]);
    const other = render(
      <SessionDetail session={{ ...session, id: "B", title: "B 卡" }} onBack={() => {}} />
    );
    expect(await within(other.container).findByText(reply)).toBeInTheDocument();
    other.unmount();
    const a = detail();
    const input = await send();
    const node = await receipt("queued");
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0), { timeout: 4000 });
    expect(within(a.container).queryByText(reply)).toBeNull();
    expect(node).toHaveAttribute("data-variant", "queued");
    expect(node).not.toHaveTextContent(/观察到|已读到对应/);
    expect(input).toHaveValue(text);
    expect(api.posts()).toHaveLength(1);
  });
  it("replied 终态后迟到的 queued 核对不得回退或清除新稿", async () => {
    const api = setup("queued", false, true);
    render(<MessageComposer session={session} />);
    const input = await send();
    await receipt("queued");
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(1), { timeout: 4000 });
    const refresh = screen.getByRole("button", { name: /刷新状态|只读核对/ });
    fireEvent.click(refresh);
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(2));
    fireEvent.change(input, { target: { value: "终态后的新草稿" } });
    await act(async () => api.resolveCheck(1, "replied"));
    await receipt("replied");
    await act(async () => api.resolveCheck(0, "queued"));
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
      "data-variant",
      "replied"
    );
    expect(input).toHaveValue("终态后的新草稿");
    expect(api.posts()).toHaveLength(1);
  });
  it("刷新重挂后以原线程和原票只读恢复未决动作", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} />);
    await send();
    await receipt("queued");
    api.setDiscovery();
    api.setPhase("observed");
    view.unmount();
    render(<MessageComposer session={session} />);
    await receipt("observed");
    await waitFor(() =>
      expect(
        api
          .checks()
          .some(
            (u) =>
              u.searchParams.get("nq_thread_id") === "A" &&
              u.searchParams.get("action_id") === actionId &&
              u.searchParams.get("action_ticket") === ticket
          )
      ).toBe(true)
    );
    expect(api.posts()).toHaveLength(1);
  });
  it("not_sent 后手动刷新领取新票，只有再次点击才发送", async () => {
    const api = setup("not_sent");
    const nextId = "b2222222-2222-4222-8222-222222222222";
    const nextTicket = "d".repeat(64);
    function Harness() {
      const [revision, setRevision] = useState(0);
      return (
        <>
          <button onClick={() => setRevision((n) => n + 1)}>刷新发送资格</button>
          <MessageComposer session={session} refreshSendInfoSignal={revision} />
        </>
      );
    }
    render(<Harness />);
    const input = await send();
    await receipt("not_sent");
    expect(input).toHaveValue(text);
    api.setTicket(nextId, nextTicket);
    const infoCalls = () =>
      api.fetchMock.mock.calls.filter(([u]) => String(u).includes("/session-send-info")).length;
    const previous = infoCalls();
    fireEvent.click(screen.getByRole("button", { name: "刷新发送资格" }));
    await waitFor(() => expect(infoCalls()).toBeGreaterThan(previous));
    expect(api.posts()).toHaveLength(1);
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    expect(JSON.parse(String(api.posts()[1][1]?.body))).toMatchObject({
      sessionId: "A",
      text,
      actionId: nextId,
      actionTicket: nextTicket,
      codexRoute: route,
    });
  });
  it("队列只读轮询在 180 秒内停止且不会重发", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    vi.useFakeTimers();
    await act(async () => {
      fireEvent.click(screen.getByTestId("composer-send"));
    });
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
      "data-variant",
      "queued"
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(182000);
    });
    const count = api.checks().length;
    expect(count).toBeGreaterThan(0);
    expect(count).toBeLessThanOrEqual(91);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20000);
    });
    expect(api.checks()).toHaveLength(count);
    expect(api.posts()).toHaveLength(1);
  });
  it("无代际摘要的未决资格仍按原票恢复且禁止发送", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} />);
    await send();
    await receipt("queued");
    api.setPendingInfo();
    api.setDiscovery();
    api.setPhase("unknown");
    view.unmount();
    const before = api.checks().length;
    render(<MessageComposer session={session} />);
    await receipt("unknown");
    await waitFor(() =>
      expect(
        api
          .checks()
          .slice(before)
          .some(
            (u) =>
              u.searchParams.get("nq_thread_id") === "A" &&
              u.searchParams.get("action_id") === actionId &&
              u.searchParams.get("action_ticket") === ticket
          )
      ).toBe(true)
    );
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(api.posts()).toHaveLength(1);
  });
  it("跨重挂草稿版本碰撞时 observed 不清新所有者草稿", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} />);
    await send();
    await receipt("queued");
    api.setDiscovery();
    api.setPhase("observed");
    view.unmount();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "重挂后第一次编辑的新稿" } });
    await receipt("observed");
    expect(input).toHaveValue("重挂后第一次编辑的新稿");
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["replied", "not_sent"] as const)(
    "%s 结算后旧票不可再次投递，刷新新票后才可手动发送",
    async (phase) => {
      const api = setup(phase);
      const nextId = "b2222222-2222-4222-8222-222222222222";
      const nextTicket = "d".repeat(64);
      function Harness() {
        const [revision, setRevision] = useState(0);
        return (
          <>
            <button onClick={() => setRevision((n) => n + 1)}>刷新发送资格</button>
            <MessageComposer session={session} refreshSendInfoSignal={revision} />
          </>
        );
      }
      render(<Harness />);
      await send();
      await receipt(phase);
      const input = screen.getByTestId("composer-input");
      fireEvent.change(input, { target: { value: "下一条手动消息" } });
      fireEvent.click(screen.getByTestId("composer-send"));
      expect(screen.getByTestId("composer-send")).toBeDisabled();
      expect(api.posts()).toHaveLength(1);
      api.setTicket(nextId, nextTicket);
      const before = api.fetchMock.mock.calls.filter(([u]) =>
        String(u).includes("/session-send-info")
      ).length;
      fireEvent.click(screen.getByRole("button", { name: "刷新发送资格" }));
      await waitFor(() =>
        expect(
          api.fetchMock.mock.calls.filter(([u]) => String(u).includes("/session-send-info")).length
        ).toBeGreaterThan(before)
      );
      await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
      expect(api.posts()).toHaveLength(1);
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(api.posts()).toHaveLength(2));
      expect(JSON.parse(String(api.posts()[1][1]?.body))).toMatchObject({
        actionId: nextId,
        actionTicket: nextTicket,
        codexRoute: route,
        text: "下一条手动消息",
      });
    }
  );
  it.each(["observed", "queued"] as const)(
    "replied 与迟到 %s 同批收敛时阶段原子单调",
    { timeout: 12000 },
    async (older) => {
      const api = setup("queued", false, true);
      render(<MessageComposer session={session} />);
      const input = await send();
      await receipt("queued");
      await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(1), { timeout: 4000 });
      fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
      await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(2), { timeout: 2000 });
      fireEvent.change(input, { target: { value: "不可清的新稿" } });
      await act(async () => {
        api.resolveCheck(1, "replied");
        api.resolveCheck(0, older);
      });
      await receipt("replied");
      expect(input).toHaveValue("不可清的新稿");
      expect(api.posts()).toHaveLength(1);
    }
  );
  it("180 秒硬截止使 179 秒在途 GET 终止或失效", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    vi.useFakeTimers();
    await act(async () => {
      fireEvent.click(screen.getByTestId("composer-send"));
    });
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
      "data-variant",
      "queued"
    );
    api.holdChecks();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(api.pendingChecks()).toBe(1);
    await act(async () => api.resolveCheck(0, "queued"));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(api.pendingChecks()).toBe(2);
    await act(async () => api.resolveCheck(1, "queued"));
    for (let i = 2; i < 88; i++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      await act(async () => api.resolveCheck(i, "queued"));
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(api.pendingChecks()).toBe(89);
    const count = api.checks().length;
    expect(count).toBeLessThanOrEqual(91);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(api.checkSignals().at(-1)?.aborted).toBe(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(21000);
    });
    expect(api.checks()).toHaveLength(count);
    await act(async () => api.resolveCheck(88, "replied"));
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).not.toHaveAttribute(
      "data-variant",
      "replied"
    );
    expect(api.posts()).toHaveLength(1);
  });
  it("正式历史优先于同文旧 IPC 投影", async () => {
    const api = setup("replied");
    api.setMessages([message(1, "user", text), message(2, "assistant", reply)]);
    api.setIpcProjection({
      threadId: "A",
      revision: 1,
      stale: false,
      availability: "controllable",
      capabilities: {
        send: true,
        state: true,
        command: true,
        permissions: true,
        blockingInput: true,
      },
      runtimeStatus: "idle",
      contentState: "ready",
      messages: [
        {
          id: "old",
          text: reply,
          role: "assistant",
          kind: "message",
          ts: null,
          turnId: "old-turn",
        },
      ],
      truncated: false,
      pending: [],
    });
    const view = detail();
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    await act(async () =>
      MockEventSource.latest().emit("snapshot", {
        threadId: "A",
        revision: 1,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: true,
          state: true,
          command: true,
          permissions: true,
          blockingInput: true,
        },
        runtimeStatus: "idle",
        contentState: "ready",
        messages: [
          {
            id: "old",
            text: reply,
            role: "assistant",
            kind: "message",
            ts: null,
            turnId: "old-turn",
          },
        ],
        truncated: false,
        pending: [],
      })
    );
    await send();
    await receipt("replied");
    expect(await within(view.container).findByTestId("msg-1")).toHaveTextContent(text);
    expect(await within(view.container).findByTestId("msg-2")).toHaveTextContent(reply);
    expect(within(view.container).queryByTestId("codex-projection")).toBeNull();
    expect(api.history().length).toBeGreaterThan(0);
  });
  it("原生队列裁切 IPC 控制面且 POST 不含其他写入参数", async () => {
    const api = setup();
    api.setIpcProjection({
      threadId: "A",
      revision: 1,
      stale: false,
      availability: "controllable",
      capabilities: {
        send: true,
        state: true,
        command: true,
        permissions: true,
        blockingInput: true,
      },
      runtimeStatus: "idle",
      contentState: "ready",
      messages: [],
      truncated: false,
      pending: [],
    });
    detail();
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThan(0));
    await act(async () =>
      MockEventSource.latest().emit("snapshot", {
        threadId: "A",
        revision: 1,
        stale: false,
        availability: "controllable",
        capabilities: {
          send: true,
          state: true,
          command: true,
          permissions: true,
          blockingInput: true,
        },
        runtimeStatus: "idle",
        contentState: "ready",
        messages: [],
        truncated: false,
        pending: [],
      })
    );
    await send();
    await receipt("queued");
    const body = JSON.parse(String(api.posts()[0][1]?.body));
    expect(Object.keys(body).sort()).toEqual(
      [
        "sessionId",
        "text",
        "actionId",
        "expectedHostId",
        "agentType",
        "codexRoute",
        "actionTicket",
      ].sort()
    );
    expect(body).not.toHaveProperty("queueOnly");
    expect(body).not.toHaveProperty("bypassPausedQueue");
    expect(body).not.toHaveProperty("instanceId");
    expect(screen.queryByTestId("codex-projection-health")).toBeNull();
    expect(screen.queryByTestId("codex-queue-panel")).toBeNull();
    expect(screen.queryByRole("button", { name: /审批|问答|模型|权限|停止|插队/ })).toBeNull();
    fireEvent.click(screen.getByTestId("codex-ops-details"));
    const sheet = await screen.findByTestId("codex-adapt-sheet");
    expect(within(sheet).queryByTestId("codex-adapt-ops")).toBeNull();
    expect(sheet).not.toHaveTextContent(/IPC 已连接|IPC.*能力/);
    expect(api.posts()).toHaveLength(1);
  });
  it("about_to_spawn 不冒称入队，随后采纳 not_sent", async () => {
    const api = setup("queued", false, true);
    api.setPostResponse(
      Response.json({
        ...projection("queued"),
        phase: "about_to_spawn",
        state: "reserved",
        cliQueueId: null,
      })
    );
    render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).not.toHaveTextContent(
      /已入队/
    );
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0), { timeout: 4000 });
    await act(async () => api.resolveCheck(0, "not_sent"));
    await receipt("not_sent");
  });
  it.each([404, 409])("POST %s 保留恢复锚并只读核对", async (status) => {
    const api = setup();
    api.setPostResponse(Response.json({ error: "failure" }, { status }));
    const view = render(<MessageComposer session={session} />);
    const input = await send();
    await receipt("unknown");
    expect(input).toHaveValue(text);
    view.unmount();
    api.setDiscovery();
    render(<MessageComposer session={session} />);
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0));
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["unknown", "observed", "queued"] as const)(
    "replied 后迟到 %s 不覆盖终态",
    async (older) => {
      const api = setup("queued", false, true);
      render(<MessageComposer session={session} />);
      await send();
      await receipt("queued");
      await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(1), { timeout: 4000 });
      fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
      await waitFor(() => expect(api.pendingChecks()).toBeGreaterThanOrEqual(2));
      await act(async () => api.resolveCheck(1, "replied"));
      await receipt("replied");
      await act(async () => api.resolveCheck(0, older));
      expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "replied"
      );
    }
  );
  it.each(["queued", "observed"] as const)("%s 已有入队证据时 not_sent 不可解锚", async (phase) => {
    const api = setup(phase, false, true);
    render(<MessageComposer session={session} />);
    await send();
    await receipt(phase);
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    await act(async () => api.resolveCheck(0, "not_sent"));
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).not.toHaveAttribute(
      "data-variant",
      "not_sent"
    );
    expect(localStorage.getItem(key!)).toBe(anchor);
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["replied", "not_sent"] as const)(
    "POST 前台超时产生本地 unknown 后手动核对收敛到 %s",
    async (phase) => {
      const api = setup("queued", true);
      render(<MessageComposer session={session} />);
      const input = await screen.findByTestId("composer-input");
      fireEvent.change(input, { target: { value: text } });
      await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
      vi.useFakeTimers();
      await act(async () => fireEvent.click(screen.getByTestId("composer-send")));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(182000);
      });
      expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "unknown"
      );
      fireEvent.change(input, { target: { value: "超时后的新草稿" } });
      api.setPhase(phase);
      await act(async () => fireEvent.click(screen.getByRole("button", { name: /只读核对/ })));
      expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        phase
      );
      expect(input).toHaveValue("超时后的新草稿");
      expect(api.posts()).toHaveLength(1);
    }
  );
  it("宿主换代后中止旧 GET 并清除旧回执", async () => {
    const api = setup("queued", false, true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await send();
    await receipt("queued");
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0), { timeout: 4000 });
    const signal = api.checkSignals().at(-1);
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(1)
    );
    await waitFor(() => expect(signal?.aborted).toBe(true));
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    fireEvent.change(input, { target: { value: "新代际草稿" } });
    await act(async () => api.resolveCheck(0, "replied"));
    expect(input).toHaveValue("新代际草稿");
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
  });
  it.each(["observed", "replied"] as const)("缺代际摘要恢复 %s 不清草稿", async (phase) => {
    const api = setup();
    const view = render(<MessageComposer session={session} />);
    await send();
    await receipt("queued");
    api.setPendingInfo();
    api.setDiscovery();
    api.holdChecks();
    view.unmount();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "无法证明属于旧代际的草稿" } });
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    await act(async () => api.resolveCheck(0, phase));
    await receipt(phase);
    expect(input).toHaveValue("无法证明属于旧代际的草稿");
  });
  it("连续结算两票后第一张旧票跨重挂仍不可再次发送", async () => {
    const api = setup("replied");
    const nextId = "b2222222-2222-4222-8222-222222222222";
    const nextTicket = "d".repeat(64);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await receipt("replied");
    api.setTicket(nextId, nextTicket);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    const input = screen.getByTestId("composer-input");
    fireEvent.change(input, { target: { value: "第二条" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    await receipt("replied");
    const infoBefore = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.setTicket(actionId, ticket);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(infoBefore)
    );
    await act(async () => {});
    fireEvent.change(input, { target: { value: "第三条" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeDisabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(2);
    view.unmount();
    render(<MessageComposer session={session} />);
    const again = await screen.findByTestId("composer-input");
    fireEvent.change(again, { target: { value: "重挂第三条" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeDisabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(2);
  });
  it("双挂载中 B 的失败结算不得覆盖 A 恢复锚", async () => {
    const api = setup("queued", true);
    const bId = "b2222222-2222-4222-8222-222222222222";
    api.setTicket(bId, "d".repeat(64));
    const b = render(<MessageComposer session={session} />);
    const input = await within(b.container).findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "B 的消息" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    api.setTicket(actionId, ticket);
    const a = render(<MessageComposer session={session} />);
    const aInput = await within(a.container).findByTestId("composer-input");
    fireEvent.change(aInput, { target: { value: text } });
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    await act(async () => api.releasePostAt(1, "queued", actionId));
    await waitFor(() =>
      expect(within(a.container).getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "queued"
      )
    );
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    await act(async () => api.releasePostAt(0, "not_sent", bId));
    await waitFor(() =>
      expect(within(b.container).getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "not_sent"
      )
    );
    expect(localStorage.getItem(key!)).toBe(anchor);
    b.unmount();
    a.unmount();
    api.setDiscovery();
    const before = api.checks().length;
    render(<MessageComposer session={session} />);
    await waitFor(() =>
      expect(
        api
          .checks()
          .slice(before)
          .some(
            (u) =>
              u.searchParams.get("action_id") === actionId &&
              u.searchParams.get("action_ticket") === ticket
          )
      ).toBe(true)
    );
  });
  it("NQ 卡不提供 SQLite 历史切换且不显示 IPC 控制面", async () => {
    setup();
    const view = detail();
    await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    expect(within(view.container).queryByTestId("codex-sqlite-history-choice")).toBeNull();
    expect(within(view.container).queryByTestId("codex-projection")).toBeNull();
    expect(within(view.container).queryByTestId("codex-queue-panel")).toBeNull();
  });
  it("重挂同锚后沿用首次发送的 180 秒截止", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    vi.useFakeTimers();
    await act(async () => fireEvent.click(screen.getByTestId("composer-send")));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(179000);
    });
    view.unmount();
    api.setDiscovery();
    render(<MessageComposer session={session} />);
    await act(async () => {});
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    const count = api.checks().length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(api.checks()).toHaveLength(count);
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["queued", "not_sent"] as const)("宿主换代后旧 POST %s 回执不写回", async (phase) => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => api.release(phase));
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    expect(input).toHaveValue(text);
  });
  it("换代后旧 POST 超时不得写回未知回执", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    vi.useFakeTimers();
    await act(async () => fireEvent.click(screen.getByTestId("composer-send")));
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await act(async () => {});
    await act(async () => {
      await vi.advanceTimersByTimeAsync(31000);
    });
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    expect(input).toHaveValue(text);
  });
  it("资格刷新移除代际摘要后不得清除未编辑原稿", async () => {
    const api = setup("queued", false, true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await send();
    await receipt("queued");
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.setPendingInfo();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    await act(async () => api.resolveCheck(0, "replied"));
    expect(input).toHaveValue(text);
  });
  it("已结算回执随宿主换代隐藏", async () => {
    const api = setup("replied");
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await receipt("replied");
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await waitFor(() =>
      expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull()
    );
  });
  it("NQ 未决时切 IPC 仍禁止发送并保留原票核对", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await receipt("queued");
    api.setInfo({ ...info, route: "desktop_ipc", channels: ["desktop_ipc"] });
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0));
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(1);
    api.setInfo(info);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await receipt("queued");
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["无锚", "损坏锚"])("%s 时只读发现线程未决动作", async (kind) => {
    const api = setup();
    api.setDiscovery();
    if (kind === "损坏锚")
      localStorage.setItem(
        `tuvis:nq:v2:${JSON.stringify([info.pairingScope, info.hostId, "A"])}`,
        "{bad"
      );
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "本地草稿" } });
    await waitFor(() => expect(api.discoveries()).toHaveLength(1));
    expect(await receipt("queued")).toBeInTheDocument();
    expect(input).toHaveValue("本地草稿");
    expect(api.posts()).toHaveLength(0);
  });
  it("线程发现无结果时不发送且保留草稿", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "保留草稿" } });
    await waitFor(() => expect(api.discoveries()).toHaveLength(1));
    expect(input).toHaveValue("保留草稿");
    expect(api.posts()).toHaveLength(0);
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
  });
  it("POST 挂起期间资格失效后超时释放在途锁并保留核对", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    vi.useFakeTimers();
    await act(async () => fireEvent.click(screen.getByTestId("composer-send")));
    api.setPendingInfo();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await act(async () => {});
    await act(async () => {
      await vi.advanceTimersByTimeAsync(31000);
    });
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
      "data-variant",
      "unknown"
    );
    expect(screen.getByRole("button", { name: /只读核对/ })).toBeEnabled();
    expect(screen.getByTestId("composer-send")).not.toHaveTextContent(/发送中/);
    expect(
      Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).some((k) =>
        k?.startsWith("tuvis:nq:v2:")
      )
    ).toBe(true);
    expect(api.posts()).toHaveLength(1);
  });
  it("双挂载并发结算不同票后两票均持久", async () => {
    const api = setup("queued", true);
    const bId = "b2222222-2222-4222-8222-222222222222";
    const bTicket = "d".repeat(64);
    api.setTicket(bId, bTicket);
    const b = render(<MessageComposer session={session} />);
    const bi = await within(b.container).findByTestId("composer-input");
    fireEvent.change(bi, { target: { value: "B" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    api.setTicket(actionId, ticket);
    const a = render(<MessageComposer session={session} />);
    const ai = await within(a.container).findByTestId("composer-input");
    fireEvent.change(ai, { target: { value: text } });
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    await act(async () => {
      api.releasePostAt(0, "replied", bId);
      api.releasePostAt(1, "replied", actionId);
    });
    await waitFor(() =>
      expect(within(a.container).getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "replied"
      )
    );
    await waitFor(() =>
      expect(within(b.container).getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "replied"
      )
    );
    const entries = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i))
      .filter((k) => k?.startsWith("tuvis:nq-settled:v1:"))
      .flatMap(
        (k) =>
          JSON.parse(localStorage.getItem(k!) || "[]") as Array<{
            actionId: string;
            actionTicket: string;
          }>
      );
    expect(entries).toEqual(
      expect.arrayContaining([
        { actionId, actionTicket: ticket },
        { actionId: bId, actionTicket: bTicket },
      ])
    );
  });
  it("结算票持久化失败时保留恢复锚", async () => {
    const api = setup("queued", true);
    render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    const original = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, k, v) {
      if (k.startsWith("tuvis:nq-settled:v1:")) throw new Error("storage full");
      return original.call(this, k, v);
    });
    await act(async () => api.release("replied"));
    expect(localStorage.getItem(key!)).toBe(anchor);
  });
  it("按动作锚第二次写入失败不留下未发送幽灵锚", async () => {
    const api = setup();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    const original = Storage.prototype.setItem;
    let writes = 0;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, k, v) {
      if ((k.startsWith("tuvis:nq:v2:") || k.startsWith("tuvis:nq-anchor:v1:")) && ++writes === 2)
        throw new Error("storage full");
      return original.call(this, k, v);
    });
    fireEvent.click(screen.getByTestId("composer-send"));
    await act(async () => {});
    expect(writes).toBe(2);
    expect(api.posts()).toHaveLength(0);
    expect(
      Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k) =>
        k?.startsWith("tuvis:nq:v2:")
      )
    ).toHaveLength(0);
  });
  it("IPC 资格无分区字段时保留 NQ 未决锚和只读入口", async () => {
    const api = setup();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await receipt("queued");
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.setInfo({ injectable: true, route: "desktop_ipc", channels: ["desktop_ipc"] });
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => {});
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toBeInTheDocument();
    expect(localStorage.getItem(key!)).toBe(anchor);
    expect(screen.getByRole("button", { name: /刷新状态|只读核对/ })).toBeEnabled();
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(1);
    api.setInfo(info);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await receipt("queued");
    expect(api.posts()).toHaveLength(1);
  });
  it.each(["queued", "observed"] as const)("重挂恢复 %s 后拒绝 not_sent 倒退", async (phase) => {
    const api = setup(phase);
    const view = render(<MessageComposer session={session} />);
    await send();
    await receipt(phase);
    api.setPhase("not_sent");
    api.holdChecks();
    view.unmount();
    const beforeInfo = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    render(<MessageComposer session={session} />);
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    await act(async () => api.resolveCheck(0, "not_sent"));
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).not.toHaveAttribute(
      "data-variant",
      "not_sent"
    );
    expect(localStorage.getItem(key!)).toBe(anchor);
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(
      api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
    ).toBeLessThanOrEqual(beforeInfo + 1);
  });
  it("发现 GET 在途时禁止发送", async () => {
    const api = setup();
    api.holdDiscovery();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(api.pendingDiscoveries()).toBeGreaterThan(0));
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(0);
    await act(async () => api.resolveDiscovery(0, "queued"));
    await receipt("queued");
  });
  it("从无分区 IPC 切回 NQ 触发线程发现", async () => {
    const api = setup();
    api.setInfo({ injectable: true, route: "desktop_ipc", channels: ["desktop_ipc"] });
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await screen.findByTestId("composer-input");
    api.setInfo(info);
    api.setDiscovery();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() => expect(api.discoveries().length).toBeGreaterThan(0));
    await receipt("queued");
    expect(api.posts()).toHaveLength(0);
  });
  it("发现服务端 unknown 后迟到 replied 不得推翻终态", async () => {
    const api = setup("unknown");
    api.setDiscovery();
    api.holdChecks();
    render(<MessageComposer session={session} />);
    await receipt("unknown");
    fireEvent.click(screen.getByRole("button", { name: /只读核对/ }));
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    await act(async () => api.resolveCheck(0, "replied"));
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
      "data-variant",
      "unknown"
    );
    expect(api.posts()).toHaveLength(0);
  });
  it("发现临时无票锚核对时省略空 action_ticket", async () => {
    const api = setup();
    api.setDiscovery();
    api.holdChecks();
    render(<MessageComposer session={session} />);
    await receipt("queued");
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0));
    expect(api.checks().at(-1)?.searchParams.has("action_ticket")).toBe(false);
    expect(api.posts()).toHaveLength(0);
  });
  it("旧代际 GET 返回时不结算或刷新历史", async () => {
    const api = setup("queued", false, true);
    const refresh = vi.fn();
    const view = render(
      <MessageComposer session={session} refreshSendInfoSignal={0} onSendHistoryRefresh={refresh} />
    );
    const input = await send();
    await receipt("queued");
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.changeGeneration();
    view.rerender(
      <MessageComposer session={session} refreshSendInfoSignal={1} onSendHistoryRefresh={refresh} />
    );
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => api.resolveCheck(0, "replied"));
    expect(input).toHaveValue(text);
    expect(screen.queryByText(/已读到对应正式回复/)).toBeNull();
    expect(refresh).not.toHaveBeenCalled();
  });
  it("发现临时锚撤去摘要后仍可核对且不清草稿", async () => {
    const api = setup();
    api.setDiscovery();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "本地新稿" } });
    await receipt("queued");
    api.setPendingInfo();
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    expect(screen.getByTestId("send-receipt-desktop-native-queue")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /刷新状态|只读核对/ })).toBeEnabled();
    expect(input).toHaveValue("本地新稿");
  });
  it("线程发现 replied 结算临时锚并禁止重复发送旧票", async () => {
    const api = setup("replied");
    api.setDiscovery();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "新草稿" } });
    await receipt("replied");
    expect(input).toHaveValue("新草稿");
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    fireEvent.click(screen.getByTestId("composer-send"));
    expect(api.posts()).toHaveLength(0);
  });
  it("挂起 POST 切 CLI 再回 App 后释放锁并保留恢复锚", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    const key = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).find(
      (k) => k?.startsWith("tuvis:nq:v2:")
    );
    expect(key).toBeTruthy();
    const anchor = localStorage.getItem(key!);
    view.rerender(<MessageComposer session={{ ...session, form: "cli" }} />);
    view.rerender(<MessageComposer session={session} />);
    expect(localStorage.getItem(key!)).toBe(anchor);
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(0));
    expect(screen.getByTestId("composer-send")).not.toHaveTextContent(/发送中/);
    expect(screen.getByRole("button", { name: /刷新状态|只读核对/ })).toBeEnabled();
    expect(api.posts()).toHaveLength(1);
  });
  it("双挂载第二张结算票写入失败不删第一张", async () => {
    const api = setup("queued", true);
    const bId = "b2222222-2222-4222-8222-222222222222";
    api.setTicket(bId, "d".repeat(64));
    const b = render(<MessageComposer session={session} />);
    const bi = await within(b.container).findByTestId("composer-input");
    fireEvent.change(bi, { target: { value: "B" } });
    await waitFor(() => expect(within(b.container).getByTestId("composer-send")).toBeEnabled());
    api.setTicket(actionId, ticket);
    const a = render(<MessageComposer session={session} />);
    const ai = await within(a.container).findByTestId("composer-input");
    fireEvent.change(ai, { target: { value: text } });
    await waitFor(() => expect(within(a.container).getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(within(b.container).getByTestId("composer-send"));
    fireEvent.click(within(a.container).getByTestId("composer-send"));
    await waitFor(() => expect(api.posts()).toHaveLength(2));
    await act(async () => api.releasePostAt(0, "replied", bId));
    await waitFor(() =>
      expect(within(b.container).getByTestId("send-receipt-desktop-native-queue")).toHaveAttribute(
        "data-variant",
        "replied"
      )
    );
    const settledKeys = () =>
      Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k) =>
        k?.startsWith("tuvis:nq-settled:v1:")
      );
    const prior = settledKeys()
      .map((k) => localStorage.getItem(k!))
      .join("|");
    expect(prior).toContain(bId);
    const original = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, k, v) {
      if (k.startsWith("tuvis:nq-settled:v1:")) throw new Error("storage full");
      return original.call(this, k, v);
    });
    await act(async () => api.releasePostAt(1, "replied", actionId));
    expect(
      settledKeys()
        .map((k) => localStorage.getItem(k!))
        .join("|")
    ).toContain(bId);
  });
  it.each(["queued", "replied"] as const)("重配后无分区 IPC 不复用旧配对 %s", async (phase) => {
    const api = setup(phase);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await receipt(phase);
    const calls = () =>
      api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length;
    let before = calls();
    api.rePair();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() => expect(calls()).toBeGreaterThan(before));
    await act(async () => {});
    before = calls();
    api.setInfo({ injectable: true, route: "desktop_ipc", channels: ["desktop_ipc"] });
    const checksBefore = api.checks().length;
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await waitFor(() => expect(calls()).toBeGreaterThan(before));
    await act(async () => {});
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    expect(
      api
        .checks()
        .slice(checksBefore)
        .some((u) => u.searchParams.get("action_ticket") === ticket)
    ).toBe(false);
    const input = screen.getByTestId("composer-input");
    fireEvent.change(input, { target: { value: "新配对消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
  });
  it("缺摘要时发起的核对即使摘要恢复也不清原稿", async () => {
    const api = setup("queued", false, true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await send();
    await receipt("queued");
    const calls = () =>
      api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length;
    let before = calls();
    api.setPendingInfo();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() => expect(calls()).toBeGreaterThan(before));
    await act(async () => {});
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.pendingChecks()).toBeGreaterThan(0));
    before = calls();
    api.setInfo(info);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await waitFor(() => expect(calls()).toBeGreaterThan(before));
    await act(async () => {});
    await act(async () => api.resolveCheck(0, "replied"));
    await receipt("replied");
    expect(input).toHaveValue(text);
  });
  it("换代重发 discovery 且旧请求结束不能释放新 gate", async () => {
    const api = setup();
    api.holdDiscovery();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(api.pendingDiscoveries()).toBe(1));
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() => expect(api.pendingDiscoveries()).toBe(2));
    expect(api.discoverySignals()[0]?.aborted).toBe(true);
    await act(async () => api.resolveDiscovery(0, "queued"));
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    const button = screen.getByTestId("composer-send") as HTMLButtonElement;
    const propsKey = Object.keys(button).find((key) => key.startsWith("__reactProps$"));
    expect(propsKey).toBeTruthy();
    const props = (button as unknown as Record<string, { onClick: () => void }>)[propsKey!];
    await act(async () => props.onClick());
    expect(api.posts()).toHaveLength(0);
  });
  it("旧 POST 在途换代后新发现结论前发送保持关闭", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    api.holdDiscovery();
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => {});
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    await act(async () => api.release("queued"));
    await waitFor(() => expect(api.pendingDiscoveries()).toBeGreaterThan(0));
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    const button = screen.getByTestId("composer-send") as HTMLButtonElement;
    const propsKey = Object.keys(button).find((key) => key.startsWith("__reactProps$"));
    expect(propsKey).toBeTruthy();
    await act(async () =>
      (button as unknown as Record<string, { onClick: () => void }>)[propsKey!].onClick()
    );
    expect(api.posts()).toHaveLength(1);
    await act(async () => api.resolveDiscovery(0, "queued"));
  });
  it("换代发现期间摘要暂缺不取消发现或放开发送", async () => {
    const api = setup("queued", true);
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    api.holdDiscovery();
    api.changeGeneration();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() => expect(api.pendingDiscoveries()).toBeGreaterThan(0));
    const signal = api.discoverySignals().at(-1);
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    const { hostGenerationDigest: _digest, ...withoutDigest } = info;
    api.setInfo(withoutDigest);
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={2} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => {});
    expect(signal?.aborted === false || api.pendingDiscoveries() > 1).toBe(true);
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    await act(async () => api.release("queued"));
    expect(screen.getByTestId("composer-send")).toBeDisabled();
    expect(api.posts()).toHaveLength(1);
    await act(async () => api.resolveDiscovery(api.pendingDiscoveries() - 1, "queued"));
  });
  it("发现 gate 在途时直接调用发送处理器仍零 POST", async () => {
    const api = setup();
    api.holdDiscovery();
    render(<MessageComposer session={session} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: text } });
    await waitFor(() => expect(api.pendingDiscoveries()).toBe(1));
    const button = screen.getByTestId("composer-send") as HTMLButtonElement;
    const propsKey = Object.keys(button).find((key) => key.startsWith("__reactProps$"));
    expect(propsKey).toBeTruthy();
    const props = (button as unknown as Record<string, { onClick: () => void }>)[propsKey!];
    await act(async () => props.onClick());
    expect(api.posts()).toHaveLength(0);
  });
  it("无票临时锚撤摘要后点击核对并以终态释放", async () => {
    const api = setup();
    api.setDiscovery();
    api.holdChecks();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await receipt("queued");
    const before = api.fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("session-send-info")
    ).length;
    api.setPendingInfo();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await waitFor(() =>
      expect(
        api.fetchMock.mock.calls.filter(([u]) => String(u).includes("session-send-info")).length
      ).toBeGreaterThan(before)
    );
    await act(async () => {});
    const checksBefore = api.checks().length;
    fireEvent.click(screen.getByRole("button", { name: /刷新状态|只读核对/ }));
    await waitFor(() => expect(api.checks().length).toBeGreaterThan(checksBefore));
    const check = api.checks().at(-1)!;
    expect(check.searchParams.get("action_id")).toBe(actionId);
    expect(check.searchParams.has("action_ticket")).toBe(false);
    await act(async () => api.resolveCheck(api.pendingChecks() - 1, "replied"));
    await receipt("replied");
    expect(api.posts()).toHaveLength(0);
  });
  it("无票临时锚撤摘要后原轮询仍在 180 秒截止", async () => {
    const api = setup();
    api.setDiscovery();
    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    await receipt("queued");
    vi.useFakeTimers();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(179000);
    });
    api.setPendingInfo();
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    await act(async () => {});
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    const count = api.checks().length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(api.checks()).toHaveLength(count);
    expect(api.posts()).toHaveLength(0);
  });
  it("拖拽图片不上传", async () => {
    setup();
    const open = vi.spyOn(XMLHttpRequest.prototype, "open").mockImplementation(() => {});
    const view = detail();
    await screen.findByTestId("composer-input");
    await waitFor(() => expect(screen.getByTestId("attach-add")).toBeDisabled());
    fireEvent.drop(screen.getByTestId("composer-input"), {
      dataTransfer: { files: [new File(["x"], "x.png", { type: "image/png" })], types: ["Files"] },
    });
    expect(
      open.mock.calls.filter(([, url]) => String(url).includes("/session-attachment"))
    ).toHaveLength(0);
    expect(view.container).toBeInTheDocument();
  });
  it("IPC 未连接时队列仍可发送且不声称 IPC 已连接", async () => {
    const api = setup();
    render(<MessageComposer session={session} codexDisconnected />);
    await send();
    await waitFor(() => expect(api.posts()).toHaveLength(1));
    expect(screen.queryByText(/IPC 已连接/)).toBeNull();
  });
  it("普通 desktop_native_queue 支持路径型附件上传并展示本地路径引用提示", async () => {
    const api = setup("queued");
    api.setInfo({
      ...info,
      textOnly: false,
      attachmentUploadOnly: false,
      attachmentReferenceMode: "local_path",
      attachmentUnavailableReasonCode: undefined,
      codexWindowsText: {
        preferences: {
          nativeThread: { effective: true, explicit: true },
          ipcTextCompat: { effective: false, explicit: false },
        },
        environment: "ordinary_native",
        presentation: "native_ready",
        reasonCode: null,
      },
    });
    const prevXhr = globalThis.XMLHttpRequest;
    class MockXhr {
      upload: Record<string, ((ev: unknown) => void) | undefined> = {};
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      onabort: (() => void) | null = null;
      status = 200;
      responseText = JSON.stringify({ path: "E:/proj/.tuvis-attachments/A/shot.png", size: 3 });
      open() {}
      setRequestHeader() {}
      send() {
        setTimeout(() => {
          this.onload?.();
        }, 0);
      }
      abort() {
        this.onabort?.();
      }
    }
    vi.stubGlobal("XMLHttpRequest", MockXhr as unknown as typeof XMLHttpRequest);
    try {
      render(<MessageComposer session={session} />);
      await screen.findByTestId("composer-input");
      await waitFor(() => expect(screen.getByTestId("attach-add")).toBeEnabled());
      expect(screen.queryByText(/只发送纯文本/)).toBeNull();
      expect(screen.queryByTestId("composer-nq-local-path-hint")).toBeNull();

      fireEvent.change(screen.getByTestId("attach-file-input"), {
        target: { files: [new File(["png"], "shot.png", { type: "image/png" })] },
      });
      fireEvent.change(screen.getByTestId("composer-input"), {
        target: { value: "请看附件" },
      });
      await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
      fireEvent.click(screen.getByTestId("composer-send"));
      await waitFor(() => expect(api.posts()).toHaveLength(1));
      const posted = JSON.parse(String(api.posts()[0][1]?.body)) as { text?: string };
      expect(posted.text).toContain('<image path="E:/proj/.tuvis-attachments/A/shot.png">');
    } finally {
      vi.stubGlobal("XMLHttpRequest", prevXhr);
    }
  });
});

describe("Task 9: desktop_native_queue 忙时 Tuvis 本地待发队列控件", () => {
  it("忙时 native_queue_busy_local 显示加入待发队列，发送后清空草稿且不锁输入框", async () => {
    const onQueueChanged = vi.fn();
    let postBody: Record<string, unknown> | null = null;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/m/api/v1/session-send-info")) {
        return new Response(
          JSON.stringify({
            ...info,
            queueLocalOnly: true,
            reasonCode: "nq_thread_busy",
            codexWindowsText: {
              preferences: {
                nativeThread: { effective: true, explicit: true },
                ipcTextCompat: { effective: false, explicit: false },
              },
              environment: "ordinary_native",
              presentation: "native_queue_busy_local",
              reasonCode: "nq_thread_busy",
            },
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/session-send")) {
        postBody = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        return new Response(
          JSON.stringify({
            status: "desktop_native_queue_local_queued",
            route,
            actionId,
            phase: "local_queued",
            position: 1,
          }),
          { status: 200 }
        );
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MessageComposer session={session} onQueueChanged={onQueueChanged} />);
    const input = await screen.findByTestId("composer-input");
    const sendBtn = await screen.findByTestId("composer-send");
    await waitFor(() => expect(sendBtn).toHaveTextContent(/加入待发队列/));
    expect(screen.getByTestId("composer-nq-busy-local-note")).toHaveTextContent(
      /当前线程正在运行，新消息将加入 Tuvis 待发队列/
    );
    expect(screen.queryByTestId("send-disabled-reason")).toBeNull();

    fireEvent.change(input, { target: { value: "忙时排队消息" } });
    await waitFor(() => expect(sendBtn).toBeEnabled());
    fireEvent.click(sendBtn);

    await waitFor(() => expect(postBody).not.toBeNull());
    expect(postBody?.["text"]).toBe("忙时排队消息");
    await waitFor(() => expect(input).toHaveValue(""));
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
    expect(onQueueChanged).toHaveBeenCalled();
  });

  it("CodexQueuePanel 支持本地队列编辑、撤回、暂停，禁插队，并在 queued_waiting 后转只读追踪", async () => {
    let queueActions: Array<Record<string, unknown>> = [
      {
        actionId,
        route,
        state: "queued",
        position: 1,
        textPreview: "原始本地排队文案",
        receipt: null,
      },
    ];
    let queuePaused = false;
    let editPayload: Record<string, unknown> | null = null;
    let retractCalls = 0;
    let pauseCalls = 0;

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/codex/queue/edit-source?"))
        return Response.json({ actionId, text: "原始本地排队文案", revision: "test-rev" });
      if (url.endsWith("/m/api/v1/codex/queue/edit")) {
        editPayload = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        queueActions = [
          {
            ...queueActions[0],
            textPreview: String(editPayload.text ?? ""),
          },
        ];
        return new Response(
          JSON.stringify({
            actionId,
            text: String(editPayload.text ?? ""),
            state: "queued",
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/codex/queue/retract")) {
        retractCalls += 1;
        queueActions = [];
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      if (url.includes("/m/api/v1/codex/queue/pause")) {
        pauseCalls += 1;
        queuePaused = true;
        return new Response(JSON.stringify({ ok: true, queuePaused: true }), { status: 200 });
      }
      if (url.includes("/m/api/v1/codex/queue")) {
        return new Response(
          JSON.stringify({
            actions: queueActions,
            blockedReasonCode: null,
            blockedActionIds: [],
            canInterrupt: false,
            queuePaused,
            queuePauseToken: queuePaused ? "pause-tok-1" : null,
          }),
          { status: 200 }
        );
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    const view = render(<CodexQueuePanel sessionId="A" refreshSignal={0} />);
    await screen.findByTestId(`codex-queue-row-${actionId}`);
    expect(screen.getByTestId("codex-queue-panel")).toHaveTextContent(/待发（Tuvis 本地队列）/);
    expect(screen.queryByTestId(`codex-queue-prioritize-${actionId}`)).toBeNull();

    // 1) 编辑并保存
    fireEvent.click(screen.getByTestId(`codex-queue-edit-${actionId}`));
    const editInput = await screen.findByTestId(`codex-queue-edit-input-${actionId}`);
    fireEvent.change(editInput, { target: { value: "修改后的本地排队文案" } });
    fireEvent.click(screen.getByTestId(`codex-queue-edit-save-${actionId}`));
    await waitFor(() => expect(editPayload?.["text"]).toBe("修改后的本地排队文案"));
    await waitFor(() =>
      expect(screen.getByTestId(`codex-queue-preview-${actionId}`)).toHaveTextContent(
        "修改后的本地排队文案"
      )
    );

    // 2) 暂停派发
    fireEvent.click(screen.getByTestId("codex-queue-pause"));
    await waitFor(() => expect(pauseCalls).toBe(1));
    await screen.findByTestId("codex-queue-resume");

    // 3) 服务端推进为 queued_waiting（已交 Codex 原生队列）后，编辑/撤回按钮消失，显示「已入队，等待 Codex App 消费」
    queueActions = [
      {
        actionId,
        route,
        state: "accepted",
        phase: "queued_waiting",
        position: null,
        textPreview: "修改后的本地排队文案",
        receipt: null,
      },
    ];
    view.rerender(<CodexQueuePanel sessionId="A" refreshSignal={1} />);
    await waitFor(() =>
      expect(screen.getByTestId(`codex-queue-position-${actionId}`)).toHaveTextContent(
        /已入队，等待 Codex App 消费/
      )
    );
    expect(screen.queryByTestId(`codex-queue-edit-${actionId}`)).toBeNull();
    expect(screen.queryByTestId(`codex-queue-retract-${actionId}`)).toBeNull();

    // 4) 切回 queued 后点击撤回，条目移除
    queueActions = [
      {
        actionId,
        route,
        state: "queued",
        position: 1,
        textPreview: "待撤回条目",
        receipt: null,
      },
    ];
    view.rerender(<CodexQueuePanel sessionId="A" refreshSignal={2} />);
    const retractBtn = await screen.findByTestId(`codex-queue-retract-${actionId}`);
    fireEvent.click(retractBtn);
    await waitFor(() => expect(retractCalls).toBe(1));
    await waitFor(() => expect(screen.queryByTestId(`codex-queue-row-${actionId}`)).toBeNull());
  });

  it("CodexQueuePanel 支持 barrierActionIds + native_delivery_unknown 渲染人工继续按钮并触发解除", async () => {
    let released = false;
    let forceContinueActionId: string | null = null;
    const onQueueStateChanged = vi.fn();
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/m/api/v1/codex/queue/force-continue")) {
        const body = JSON.parse(String(init?.body ?? "{}")) as { actionId?: string };
        forceContinueActionId = body.actionId ?? null;
        released = true;
        return new Response(
          JSON.stringify({
            actionId,
            state: "unknown",
            position: null,
            receipt: null,
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/codex/queue")) {
        return new Response(
          JSON.stringify({
            actions: [],
            blockedReasonCode: released ? null : "native_delivery_unknown",
            barrierActionIds: released ? [] : [actionId],
            canInterrupt: false,
            queuePaused: false,
          }),
          { status: 200 }
        );
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <CodexQueuePanel sessionId="A" refreshSignal={0} onQueueStateChanged={onQueueStateChanged} />
    );
    await screen.findByTestId("codex-queue-blocked");
    expect(screen.getByTestId("codex-queue-blocked")).toHaveAttribute(
      "data-reason",
      "native_delivery_unknown"
    );
    const forceBtn = await screen.findByTestId("codex-queue-force-continue");
    fireEvent.click(forceBtn);
    const confirmYes = await screen.findByTestId("codex-queue-force-yes");
    fireEvent.click(confirmYes);
    await waitFor(() => expect(forceContinueActionId).toBe(actionId));
    await waitFor(() => expect(onQueueStateChanged).toHaveBeenCalled());
  });

  it("前一条处于 queued 运行态且 send-info 返回 native_queue_busy_local 时仍允许加入待发队列", async () => {
    let sentCount = 0;
    let sendInfoPhase = 0;
    const secondActionId = "b2222222-2222-4222-8222-222222222222";
    const secondTicket = "d".repeat(64);
    const postedBodies: Array<Record<string, unknown>> = [];

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/m/api/v1/session-send-info")) {
        if (sendInfoPhase === 0) {
          return new Response(
            JSON.stringify({
              ...info,
              textOnly: false,
              attachmentUploadOnly: false,
              attachmentReferenceMode: "local_path",
              codexWindowsText: {
                preferences: {
                  nativeThread: { effective: true, explicit: true },
                  ipcTextCompat: { effective: false, explicit: false },
                },
                environment: "ordinary_native",
                presentation: "native_ready",
                reasonCode: null,
              },
            }),
            { status: 200 }
          );
        }
        return new Response(
          JSON.stringify({
            ...info,
            actionId: secondActionId,
            actionTicket: secondTicket,
            textOnly: false,
            attachmentUploadOnly: false,
            attachmentReferenceMode: "local_path",
            queueLocalOnly: true,
            reasonCode: "nq_thread_busy",
            codexWindowsText: {
              preferences: {
                nativeThread: { effective: true, explicit: true },
                ipcTextCompat: { effective: false, explicit: false },
              },
              environment: "ordinary_native",
              presentation: "native_queue_busy_local",
              reasonCode: "nq_thread_busy",
            },
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/session-send")) {
        const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        postedBodies.push(body);
        sentCount += 1;
        if (sentCount === 1) {
          sendInfoPhase = 1;
          return new Response(JSON.stringify(projection("queued")), { status: 200 });
        }
        return new Response(
          JSON.stringify({
            status: "desktop_native_queue_local_queued",
            route,
            actionId: secondActionId,
            phase: "local_queued",
            position: 1,
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/codex/action")) {
        if (sentCount === 0) {
          return new Response(JSON.stringify({ error: "no_action" }), { status: 404 });
        }
        return new Response(JSON.stringify(projection("queued")), { status: 200 });
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    const view = render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "第一条在跑消息" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(postedBodies).toHaveLength(1));

    // 刷新 send-info 进入 busy-local 模式（此时第 1 条仍在 queued 运行中）
    view.rerender(<MessageComposer session={session} refreshSendInfoSignal={1} />);
    const queueBtn = await screen.findByTestId("composer-send");
    await waitFor(() => expect(queueBtn).toHaveTextContent(/加入待发队列/));
    expect(screen.queryByTestId("send-disabled-reason")).toBeNull();

    fireEvent.change(input, { target: { value: "排队第二条消息" } });
    await waitFor(() => expect(queueBtn).toBeEnabled());
    fireEvent.click(queueBtn);

    await waitFor(() => expect(postedBodies).toHaveLength(2));
    expect(postedBodies[1]["text"]).toBe("排队第二条消息");
    expect(postedBodies[1]["actionId"]).toBe(secondActionId);
    await waitFor(() => expect(input).toHaveValue(""));
  });

  it("localStorage 遗留的 expired unknown 锚在服务端返回 barrierReleased=true 时自动清理并解锁", async () => {
    const scopeKey = `tuvis:nq:v2:${JSON.stringify(["local", "c".repeat(64), "A"])}`;
    localStorage.setItem(
      scopeKey,
      JSON.stringify({
        actionId,
        actionTicket: ticket,
        threadId: "A",
        scopeKey,
        draftVersion: 0,
        textVersion: 0,
        hostGenerationDigest: "b".repeat(64),
        ownerToken: "owner-1",
        createdAt: Date.now() - 300_000,
        deadlineAt: Date.now() - 120_000,
      })
    );
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/m/api/v1/session-send-info")) {
        return new Response(
          JSON.stringify({
            ...info,
            textOnly: false,
            attachmentUploadOnly: false,
            attachmentReferenceMode: "local_path",
            queueLocalOnly: true,
            reasonCode: "nq_thread_busy",
            codexWindowsText: {
              preferences: {
                nativeThread: { effective: true, explicit: true },
                ipcTextCompat: { effective: false, explicit: false },
              },
              environment: "ordinary_native",
              presentation: "native_queue_busy_local",
              reasonCode: "nq_thread_busy",
            },
          }),
          { status: 200 }
        );
      }
      if (url.includes("/m/api/v1/codex/action")) {
        return new Response(JSON.stringify({ ...projection("unknown"), barrierReleased: true }), {
          status: 200,
        });
      }
      return new Response("{}", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MessageComposer session={session} refreshSendInfoSignal={0} />);
    const input = await screen.findByTestId("composer-input");
    fireEvent.change(input, { target: { value: "解除后可入队" } });
    await waitFor(() => expect(screen.getByTestId("composer-send")).toBeEnabled());
    expect(screen.queryByTestId("send-receipt-desktop-native-queue")).toBeNull();
  });
});
