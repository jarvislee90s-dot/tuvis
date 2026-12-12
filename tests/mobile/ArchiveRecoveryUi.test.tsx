import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ArchiveWorkspace } from "@/mobile/ArchiveBoard";
import type { ArchivedPayload } from "@/mobile/api";
import type { WidthTier } from "@/mobile/workspace-layout";

// 文案走 mobile.* 双语键后按 zh 断言（ArchiveBoard/ArchiveDetail 测试同款）
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const WORKSPACE_HOST_ID = "host-a-confirmed";

const payload: ArchivedPayload = {
  hostId: WORKSPACE_HOST_ID,
  archived: [
    {
      sessionId: "dead-1",
      form: "cli",
      agentType: "codex",
      projectPath: "/tmp/p1",
      projectName: "proj-1",
      title: "旧任务",
      lastStatus: "idle",
      lastSeenAt: new Date(Date.now() - 3600_000).toISOString(),
    },
    {
      sessionId: "alive-1",
      agentType: "claude",
      projectPath: "/tmp/p2",
      projectName: "proj-2",
      title: "活跃任务",
      lastStatus: "idle",
      lastSeenAt: new Date(Date.now() - 1800_000).toISOString(),
      hiddenAlive: true,
    },
    {
      sessionId: "nopath-1",
      form: "cli",
      agentType: "codex",
      projectPath: "",
      projectName: "proj-3",
      title: null,
      lastStatus: "idle",
      lastSeenAt: new Date(Date.now() - 7200_000).toISOString(),
    },
    {
      sessionId: "unsup-1",
      form: "app",
      agentType: "workbuddy",
      projectPath: "/tmp/p4",
      projectName: "proj-4",
      title: null,
      lastStatus: "idle",
      lastSeenAt: new Date(Date.now() - 9000_000).toISOString(),
    },
  ],
  projects: ["proj-1", "proj-2", "proj-3", "proj-4"],
};

interface FetchCall {
  url: string;
  init?: RequestInit;
}

type OpenReply =
  { status: "opening"; trustPromptExpected?: boolean } | { status: "failed"; error: string };

interface FetchOptions {
  openReply?: OpenReply;
  openThrows?: boolean;
  hostId?: string;
  /** `/sessions-archived` 列表响应的 hostId；缺省与 renderWorkspace 已确认身份一致。 */
  listHostId?: string;
}

let calls: FetchCall[] = [];

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function installFetch(options: FetchOptions = {}) {
  calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      if (url.includes("/m/api/v1/host")) {
        return jsonResponse({
          host: {
            name: "JARVIS-Mac",
            platform: "macos",
            version: "0.4.1",
            ...(options.hostId ? { hostId: options.hostId } : {}),
          },
          enabledTools: ["claude", "codex"],
          installedTools: ["claude", "codex", "kimi", "opencode"],
        });
      }
      if (url.includes("/sessions-archived")) {
        return jsonResponse({ ...payload, hostId: options.listHostId ?? WORKSPACE_HOST_ID });
      }
      if (url.includes("/session-unhide")) return jsonResponse({ ok: true, removed: 1 });
      if (url.includes("/session-open/guarded")) {
        if (options.openThrows) throw new TypeError("network down");
        return jsonResponse(options.openReply ?? { status: "opening" });
      }
      if (url.includes("/session-messages")) {
        // guarded 读取必须回带与请求一致的主机身份：回显 expected_host_id
        // （模拟主机按自身身份作答）；缺失时下游匹配会拒绝展示。
        const expectedHostId = new URL(url, "http://localhost").searchParams.get(
          "expected_host_id"
        );
        return jsonResponse({
          messages: [{ seq: 1, role: "user", content: "旧消息", kind: "text", ts: 1 }],
          truncated: false,
          ...(expectedHostId ? { hostId: expectedHostId } : {}),
        });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

function resumeCalls(): FetchCall[] {
  return calls.filter((call) => call.url.includes("/session-open/guarded"));
}

function archivedCalls(): FetchCall[] {
  return calls.filter((call) => call.url.includes("/sessions-archived"));
}

function messageCalls(): FetchCall[] {
  return calls.filter((call) => call.url.includes("/session-messages"));
}

function unhideCalls(): FetchCall[] {
  return calls.filter((call) => call.url.includes("/session-unhide"));
}

function renderWorkspace(tier: WidthTier = 1, hostId: string | null = WORKSPACE_HOST_ID) {
  const onExit = vi.fn();
  const onUnpaired = vi.fn();
  const view = render(
    <ArchiveWorkspace tier={tier} hostId={hostId} onExit={onExit} onUnpaired={onUnpaired} />
  );
  return { ...view, onExit, onUnpaired };
}

async function openCard(sessionId: string) {
  fireEvent.click(await screen.findByTestId(`archive-card-${sessionId}`));
}

describe("ArchiveWorkspace：历史浏览、恢复原会话与移回看板", () => {
  beforeEach(() => installFetch());
  afterEach(() => {
    vi.unstubAllGlobals();
    cleanup();
  });

  it("点击列表记录只打开只读详情：恢复请求为 0，无发送控件", async () => {
    const { onExit } = renderWorkspace(1);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    // 正文经 guarded 端点读取，且绑定 App 传入的已确认 hostId
    const messageCall = messageCalls()[0];
    expect(messageCall.url).toContain("/m/api/v1/session-messages/guarded?");
    expect(messageCall.url).toContain(`expected_host_id=${WORKSPACE_HOST_ID}`);

    expect(resumeCalls()).toHaveLength(0);
    expect(calls.some((call) => call.url.includes("/session-create"))).toBe(false);
    expect(document.querySelector("textarea")).toBeNull();
    expect(screen.queryByText("发送")).toBeNull();
    expect((screen.getByTestId("archive-list-pane") as HTMLElement).hidden).toBe(true);
    expect(onExit).not.toHaveBeenCalled();
  });

  it("支持的归档只通过 sessionOpen 请求原会话身份，不发首句；opening 后仍显示只读历史", async () => {
    installFetch({ openReply: { status: "opening" } });
    const { onExit } = renderWorkspace(1);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    // 操作附近如实展示主机、工具、原目录与「不会发送首句」
    const target = screen.getByTestId("resume-target");
    await waitFor(() => expect(target.textContent).toContain("JARVIS-Mac"));
    expect(target.textContent).toContain("Codex");
    expect(target.textContent).toContain("/tmp/p1");
    expect(screen.getByTestId("resume-no-first-message").textContent).toContain("不会发送首句");

    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() => expect(resumeCalls()).toHaveLength(1));
    const request = resumeCalls()[0];
    expect(request.url).toContain("/m/api/v1/session-open/guarded");
    const body = JSON.parse(String(request.init?.body)) as Record<string, unknown>;
    // 原会话身份与已确认主机原样透传；没有首句、消息正文或新建会话字段
    expect(body).toEqual({
      sessionId: "dead-1",
      agentType: "codex",
      abandon: false,
      expectedHostId: WORKSPACE_HOST_ID,
    });
    expect(body).not.toHaveProperty("firstMessage");
    expect(body).not.toHaveProperty("message");
    expect(calls.some((call) => call.url.includes("/session-create"))).toBe(false);

    // opening：只读历史仍在，状态诚实，不导航、不伪造新会话
    expect(await screen.findByText(/主机正在打开原会话/)).toBeTruthy();
    expect(screen.getByText("旧消息")).toBeTruthy();
    expect(screen.getByTestId("archive-detail-pane")).toBeTruthy();
    expect(onExit).not.toHaveBeenCalled();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByText(/恢复成功|已恢复/)).toBeNull();
  });

  it("R05：历史恢复只使用 App 已核对的 hostId，独立晚到 /host 不得换绑目标", async () => {
    installFetch({ hostId: "host-b-late-unconfirmed" });
    renderWorkspace(1, WORKSPACE_HOST_ID);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();
    // 正文读取同样绑定 App 已核对的 A，而不是晚到的 /host B
    const messageRequest = messageCalls()[0];
    expect(
      new URL(messageRequest.url, "http://localhost").searchParams.get("expected_host_id")
    ).toBe(WORKSPACE_HOST_ID);
    expect(messageRequest.url).not.toContain("host-b-late-unconfirmed");
    fireEvent.click(screen.getByTestId("session-open"));
    await waitFor(() => expect(resumeCalls()).toHaveLength(1));
    const body = JSON.parse(String(resumeCalls()[0].init?.body)) as Record<string, unknown>;
    expect(body).toMatchObject({
      sessionId: "dead-1",
      agentType: "codex",
      expectedHostId: WORKSPACE_HOST_ID,
    });
    expect(body.expectedHostId).not.toBe("host-b-late-unconfirmed");
  });

  it("信任提示阻断可识别：opening 回执带 trustPromptExpected 时显示主机处理位置", async () => {
    installFetch({ openReply: { status: "opening", trustPromptExpected: true } });
    renderWorkspace(1);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    fireEvent.click(screen.getByTestId("session-open"));
    const prompt = await screen.findByTestId("resume-trust-prompt");
    expect(prompt.textContent).toContain("请在主机终端应答信任提示");
    expect(screen.getByText("旧消息")).toBeTruthy();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
  });

  it("failed 回执不宣称成功：显示具体失败原因，恢复入口仍可再次核对", async () => {
    installFetch({ openReply: { status: "failed", error: "终端启动失败（模拟）" } });
    renderWorkspace(1);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    fireEvent.click(screen.getByTestId("session-open"));
    expect(await screen.findByText(/恢复失败：终端启动失败（模拟）/)).toBeTruthy();
    expect(screen.queryByText(/主机正在打开原会话/)).toBeNull();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(false);
  });

  it("请求结果未知不宣称成功：网络异常 → 未知状态，入口可重新检查", async () => {
    installFetch({ openThrows: true });
    renderWorkspace(1);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    fireEvent.click(screen.getByTestId("session-open"));
    expect(await screen.findByText(/结果未知/)).toBeTruthy();
    expect(screen.queryByText(/主机正在打开原会话/)).toBeNull();
    expect(screen.queryByText(/恢复成功|已恢复/)).toBeNull();
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(false);
  });

  it("缺少原目录：保留只读查看，显示具体原因并禁用恢复", async () => {
    renderWorkspace(1);
    await openCard("nopath-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();

    const reason = await screen.findByTestId("resume-blocked-reason");
    expect(reason.textContent).toContain("没有项目目录");
    expect(screen.getByTestId("resume-target").textContent).toContain("（无项目目录）");
    expect((screen.getByTestId("session-open") as HTMLButtonElement).disabled).toBe(true);
    expect(resumeCalls()).toHaveLength(0);
  });

  it("App 类归档可查看，不显示恢复入口", async () => {
    renderWorkspace(1);
    await openCard("unsup-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();
    expect(screen.getByTestId("archive-readonly")).toBeTruthy();
    expect(screen.queryByTestId("session-open")).toBeNull();
    expect(resumeCalls()).toHaveLength(0);
  });

  it("缺已确认 hostId：清除已展示正文，且不再发起消息读取", async () => {
    const { rerender, onExit, onUnpaired } = renderWorkspace(1, WORKSPACE_HOST_ID);
    await openCard("dead-1");
    expect(await screen.findByText("旧消息")).toBeTruthy();
    const messageFetchesBeforeLoss = messageCalls().length;
    const listFetchesBeforeLoss = archivedCalls().length;

    // 模拟 App 丢失主机确认：详情保留挂载，但正文读取因缺身份整体跳过。
    rerender(<ArchiveWorkspace tier={1} hostId={null} onExit={onExit} onUnpaired={onUnpaired} />);
    // 列表会因 hostId 变空转入加载失败；等它落定，避免留下未结算的异步更新。
    await waitFor(() => expect(archivedCalls().length).toBeGreaterThan(listFetchesBeforeLoss));
    await screen.findByTestId("archive-retry");

    expect(screen.queryByText("旧消息")).toBeNull();
    expect(screen.getByTestId("message-area").textContent).toContain("加载中");
    expect(messageCalls().length).toBe(messageFetchesBeforeLoss);
    expect((screen.getByTestId("archive-detail-pane") as HTMLElement).hidden).toBe(false);
  });

  it("隐藏但仍活跃：带已确认 hostId 移回看板，请求体绑定同一身份，成功后刷新并返回列表", async () => {
    const { onExit } = renderWorkspace(1, WORKSPACE_HOST_ID);
    await openCard("alive-1");
    expect(await screen.findByTestId("hidden-alive-badge")).toBeTruthy();

    expect(screen.queryByTestId("session-open")).toBeNull();
    expect(screen.getByTestId("unhide-hint").textContent).toContain("不会重新启动");
    const listFetchesBeforeUnhide = archivedCalls().length;
    fireEvent.click(screen.getByTestId("unhide-session"));
    await waitFor(() => expect(unhideCalls()).toHaveLength(1));
    const request = unhideCalls()[0];
    expect(request.url).toContain("/m/api/v1/session-unhide");
    expect(request.init?.method).toBe("POST");
    // 请求体与 App 已核对的 hostId 完全一致（与 session-open/hide 同契约）
    expect(JSON.parse(String(request.init?.body))).toEqual({
      sessionId: "alive-1",
      agentType: "claude",
      expectedHostId: WORKSPACE_HOST_ID,
    });
    expect(resumeCalls()).toHaveLength(0);
    // 成功后：归档列表重拉（刷新），窄屏回到列表页
    await waitFor(() => expect(archivedCalls().length).toBeGreaterThan(listFetchesBeforeUnhide));
    await waitFor(() =>
      expect((screen.getByTestId("archive-list-pane") as HTMLElement).hidden).toBe(false)
    );
    expect(onExit).not.toHaveBeenCalled();
  });

  it("隐藏但仍活跃缺 hostId：零 POST、不刷新不返回，保留详情并显示失败提示", async () => {
    const { rerender, onExit, onUnpaired } = renderWorkspace(1, WORKSPACE_HOST_ID);
    await openCard("alive-1");
    expect(await screen.findByTestId("hidden-alive-badge")).toBeTruthy();

    // 列表仍由已确认的 A 身份加载；详情打开后模拟 App 丢失主机确认。
    // 列表会因 hostId 变空转入加载失败，但详情保留——此时点击移回必须零 POST。
    const listFetchesBeforeLoss = archivedCalls().length;
    rerender(<ArchiveWorkspace tier={1} hostId={null} onExit={onExit} onUnpaired={onUnpaired} />);
    await waitFor(() => expect(archivedCalls().length).toBeGreaterThan(listFetchesBeforeLoss));
    const listFetchesBeforeUnhide = archivedCalls().length;

    fireEvent.click(screen.getByTestId("unhide-session"));
    expect(await screen.findByText("操作失败，请重试")).toBeTruthy();
    // 未确认 hostId 时客户端在发请求前即拒绝：开往 unhide 的请求为 0，全程无 POST
    expect(unhideCalls()).toHaveLength(0);
    expect(calls.some((call) => call.init?.method === "POST")).toBe(false);
    expect(archivedCalls().length).toBe(listFetchesBeforeUnhide);
    expect((screen.getByTestId("archive-detail-pane") as HTMLElement).hidden).toBe(false);
    expect(onExit).not.toHaveBeenCalled();
    expect(onUnpaired).not.toHaveBeenCalled();
  });
});

describe("ArchiveWorkspace：列表状态与阅读位置", () => {
  beforeEach(() => installFetch());
  afterEach(() => {
    vi.unstubAllGlobals();
    cleanup();
  });

  it("窄屏返回：保留列表滚动、项目筛选与归档内阅读位置", async () => {
    renderWorkspace(1);
    await screen.findByTestId("archive-card-dead-1");
    const listPane = screen.getByTestId("archive-list-pane") as HTMLElement;
    const projectFilter = screen.getByLabelText("按项目筛选") as HTMLSelectElement;

    fireEvent.change(projectFilter, { target: { value: "proj-1" } });
    expect(screen.queryByTestId("archive-card-alive-1")).toBeNull();
    const listFetchesBeforeDetail = archivedCalls().length;

    listPane.scrollTop = 240;
    fireEvent.scroll(listPane);
    fireEvent.click(screen.getByTestId("archive-card-dead-1"));
    expect(await screen.findByText("旧消息")).toBeTruthy();

    const area = screen.getByTestId("message-area") as HTMLElement;
    area.scrollTop = 1200;
    fireEvent.scroll(area);

    fireEvent.click(screen.getByRole("button", { name: "返回历史页" }));
    await waitFor(() => expect(listPane.hidden).toBe(false));
    expect(listPane.scrollTop).toBe(240);
    expect((screen.getByLabelText("按项目筛选") as HTMLSelectElement).value).toBe("proj-1");
    expect(archivedCalls().length).toBe(listFetchesBeforeDetail);

    // 重新打开同一条记录：消息没有重拉，阅读位置保持
    fireEvent.click(screen.getByTestId("archive-card-dead-1"));
    expect(await screen.findByText("旧消息")).toBeTruthy();
    expect((screen.getByTestId("message-area") as HTMLElement).scrollTop).toBe(1200);
    expect(archivedCalls().length).toBe(listFetchesBeforeDetail);
  });

  it("宽屏：列表与详情并排共存，选择记录不丢列表筛选与滚动", async () => {
    renderWorkspace(2);
    await screen.findByTestId("archive-card-dead-1");
    const listPane = screen.getByTestId("archive-list-pane") as HTMLElement;
    const detailPane = screen.getByTestId("archive-detail-pane") as HTMLElement;
    expect(screen.getByTestId("archive-workspace").getAttribute("data-mode")).toBe("wide");
    expect(listPane.hidden).toBe(false);
    expect(detailPane.hidden).toBe(false);
    expect(screen.getByTestId("archive-detail-placeholder")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("按项目筛选"), { target: { value: "proj-1" } });
    listPane.scrollTop = 200;
    fireEvent.scroll(listPane);
    fireEvent.click(screen.getByTestId("archive-card-dead-1"));
    expect(await screen.findByText("旧消息")).toBeTruthy();

    expect(listPane.hidden).toBe(false);
    expect(detailPane.hidden).toBe(false);
    expect((screen.getByLabelText("按项目筛选") as HTMLSelectElement).value).toBe("proj-1");
    expect(listPane.scrollTop).toBe(200);
    expect(screen.queryByTestId("archive-detail-placeholder")).toBeNull();
  });

  it("窄屏：列表 → 详情 → 返回列表，不退出历史页", async () => {
    const { onExit } = renderWorkspace(1);
    await screen.findByTestId("archive-card-dead-1");
    const listPane = screen.getByTestId("archive-list-pane") as HTMLElement;
    const detailPane = screen.getByTestId("archive-detail-pane") as HTMLElement;
    expect(screen.getByTestId("archive-workspace").getAttribute("data-mode")).toBe("narrow");
    expect(listPane.hidden).toBe(false);
    expect(detailPane.hidden).toBe(true);

    fireEvent.click(screen.getByTestId("archive-card-dead-1"));
    expect(await screen.findByText("旧消息")).toBeTruthy();
    expect(listPane.hidden).toBe(true);
    expect(detailPane.hidden).toBe(false);

    fireEvent.click(within(detailPane).getByRole("button", { name: "返回历史页" }));
    expect(listPane.hidden).toBe(false);
    expect(detailPane.hidden).toBe(true);
    expect(onExit).not.toHaveBeenCalled();
  });
});
