// C11：对话顶栏收敛（App 层集成）。
//
// 规格：layout 含 b/c 时，App 工作区顶栏一行承载 返回/标题/状态/分栏/过程/只读刷新/设置
// 四键直达；字号统一归远程设置，顶栏不再有 ⋯ 二级入口。
// 工作区外壳下的 SessionDetail 不再渲染自己的页头，因此页面上不会出现第二份
// detail-refresh / font-scale-select。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { setRemotePreferencesScope } from "@/mobile/remote-preferences";
import { resetUiConfigForTests } from "@/mobile/theme";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

function setViewportWidth(width: number) {
  Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: width });
  act(() => {
    window.dispatchEvent(new Event("resize"));
  });
}

beforeEach(() => {
  localStorage.clear();
  setRemotePreferencesScope("https://c11-layout.example");
  resetUiConfigForTests();
  MockEventSource.reset();
  MockEventSource.setFixtureHostId("c11-host");
  setViewportWidth(1024);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  MockEventSource.setFixtureHostId("");
  setRemotePreferencesScope(null);
  localStorage.clear();
});

function sessionFixture(status: Session["status"] = "processing"): Session {
  return {
    id: "sess-c11",
    agentType: "claude",
    projectName: "proj-c11",
    projectPath: "/tmp/proj-c11",
    title: "C11 顶栏会话",
    gitBranch: null,
    githubUrl: null,
    status,
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
  };
}

function sessionsPayload(sessions: Session[] = [sessionFixture()]): SessionsResponse {
  return { hostId: "c11-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** 含过程消息（thinking / tool-call 默认折叠）的会话消息夹具 */
const MESSAGES = [
  { seq: 0, role: "user", kind: "user", content: "查一下", ts: 1, collapsed: false },
  { seq: 1, role: "assistant", kind: "thinking", content: "内部思考内容", ts: 2, collapsed: true },
  {
    seq: 2,
    role: "assistant",
    kind: "tool-call",
    content: "调用 Bash",
    ts: 3,
    collapsed: true,
    toolName: "Bash",
    toolArgs: '{"command":"ls"}',
  },
  { seq: 3, role: "assistant", kind: "assistant", content: "最终结论", ts: 4, collapsed: false },
];

interface Counters {
  messageReads: number;
}

function installAppFetch(counters: Counters, messages: unknown[] = MESSAGES) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return json({
          host: { hostId: "c11-host", name: "JARVIS-Mac", platform: "macos", version: "0.4.1" },
          enabledTools: ["claude"],
          installedTools: ["claude"],
        });
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) return json(sessionsPayload());
      if (url.pathname.endsWith("/session-messages/guarded")) {
        counters.messageReads += 1;
        return json({ hostId: "c11-host", messages, truncated: false });
      }
      if (url.pathname.endsWith("/session-files/guarded"))
        return json({ hostId: "c11-host", files: [], truncated: false });
      if (url.pathname.endsWith("/session-subagents")) return json({ subagents: [] });
      if (url.pathname.endsWith("/session-send-info")) {
        return json({ injectable: true, channels: ["tmux"], visibility: "realtime" });
      }
      if (url.pathname.endsWith("/session-question"))
        return json({ available: false, questions: [] });
      if (url.pathname.endsWith("/session-approve-options")) {
        return json({
          available: false,
          options: [],
          verifiedWith: "test",
          currentVersion: null,
          drift: false,
        });
      }
      if (url.pathname.endsWith("/session-queue")) return json({ items: [] });
      if (url.pathname.endsWith("/m/api/v1/channel")) {
        return json({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 });
      }
      return new Response("{}", { status: 404 });
    })
  );
}

async function openConversation(counters: Counters = { messageReads: 0 }) {
  installSse(sessionsPayload());
  installAppFetch(counters);
  render(<App />);
  expect(await screen.findByText("proj-c11")).toBeTruthy();
  fireEvent.click(screen.getByText("proj-c11").closest("li") as HTMLLIElement);
  expect(await screen.findByText("最终结论")).toBeTruthy();
  return counters;
}

describe("C11 App 对话顶栏", () => {
  it("打开会话后 workspace-bar 有分栏/过程/刷新/设置四键直达；布局入口在同一行", async () => {
    await openConversation();
    const bar = screen.getByTestId("workspace-bar");
    for (const id of ["process-toggle", "layout-control", "detail-refresh", "settings-open"]) {
      expect(bar.contains(screen.getByTestId(id))).toBe(true);
    }
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(bar.textContent).toContain("proj-c11");
    // 顶栏只有一行：不存在第二个工作区顶栏
    expect(screen.getAllByTestId("workspace-bar")).toHaveLength(1);
  });

  it("process-toggle 点击折叠/展开过程消息：默认折叠 → 展开显示思考内容 → 再点收起", async () => {
    await openConversation();
    const toggle = () => screen.getByTestId("process-toggle") as HTMLButtonElement;
    await waitFor(() => expect(toggle().disabled).toBe(false));
    // 运行态默认过程折叠
    expect(screen.queryByText("内部思考内容")).toBeNull();
    const collapsedLabel = toggle().getAttribute("aria-label");
    expect(toggle().querySelector("svg")?.classList.contains("lucide-unfold-vertical")).toBe(true);

    fireEvent.click(toggle());
    expect(screen.getByText("内部思考内容")).toBeTruthy();
    // 状态回报到顶栏：可访问名从「展开」翻成「收起」
    expect(toggle().getAttribute("aria-label")).not.toBe(collapsedLabel);
    expect(toggle().querySelector("svg")?.classList.contains("lucide-fold-vertical")).toBe(true);
    // 最终回复不在过程段内：全程可见
    expect(screen.getByText("最终结论")).toBeTruthy();

    fireEvent.click(toggle());
    expect(screen.queryByText("内部思考内容")).toBeNull();
    expect(toggle().getAttribute("aria-label")).toBe(collapsedLabel);
    expect(toggle().querySelector("svg")?.classList.contains("lucide-unfold-vertical")).toBe(true);
    expect(screen.getByText("最终结论")).toBeTruthy();
  });

  it("无过程消息的会话：process-toggle 在场但禁用，点击不改变消息", async () => {
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 }, [
      MESSAGES[0],
      {
        seq: 1,
        role: "assistant",
        kind: "assistant",
        content: "最终结论",
        ts: 2,
        collapsed: false,
      },
    ]);
    render(<App />);
    expect(await screen.findByText("proj-c11")).toBeTruthy();
    fireEvent.click(screen.getByText("proj-c11").closest("li") as HTMLLIElement);
    expect(await screen.findByText("最终结论")).toBeTruthy();
    const toggle = screen.getByTestId("process-toggle") as HTMLButtonElement;
    await waitFor(() => expect(toggle.disabled).toBe(true));
    fireEvent.click(toggle);
    expect(screen.getByText("最终结论")).toBeTruthy();
  });

  it("UI-3：顶栏为分栏/过程/只读刷新/设置四键直达；字号只在远程设置", async () => {
    await openConversation();
    // 设计 §9.1：「会话顶栏依次为分栏、折叠／展开、只读刷新、设置」。
    expect(screen.queryAllByTestId("layout-control")).toHaveLength(1);
    expect(screen.queryAllByTestId("process-toggle")).toHaveLength(1);
    expect(screen.queryAllByTestId("detail-refresh")).toHaveLength(1);
    expect(screen.queryAllByTestId("settings-open")).toHaveLength(1);
    // 顶栏不再有 ⋯ / font-scale-select；字号统一在 settings-open 页面
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("conversation-more-menu")).toBeNull();
    expect(screen.queryAllByTestId("font-scale-select")).toHaveLength(0);
    fireEvent.click(screen.getByTestId("settings-open"));
    expect(await screen.findByTestId("text-size-option-standard")).toBeTruthy();
    fireEvent.click(screen.getByTestId("remote-settings-back"));
  });

  it("detail-refresh 走真实刷新：点击顶栏直达键后重新拉取消息", async () => {
    const counters = await openConversation();
    const before = counters.messageReads;
    // UI-3：刷新已是顶栏直达键，不需要先开 ⋯ 菜单。
    fireEvent.click(screen.getByTestId("detail-refresh"));
    await waitFor(() => expect(counters.messageReads).toBeGreaterThan(before));
    // 顶栏没有二级菜单可被顺带打开
    expect(screen.queryByTestId("conversation-more")).toBeNull();
  });

  it("设置页字号切换写本地偏好并即时作用到消息区", async () => {
    await openConversation();
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1");
    fireEvent.click(screen.getByTestId("settings-open"));
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");
  });

  it("工作区下 SessionDetail 不渲染自己的页头：没有第二份 detail-back / file-panel 页头钮重复", async () => {
    await openConversation();
    // 返回只有顶栏一份
    expect(screen.queryAllByTestId("detail-back")).toHaveLength(1);
    expect(screen.getByTestId("workspace-bar").contains(screen.getByTestId("detail-back"))).toBe(
      true
    );
    // 过程折叠只有顶栏 process-toggle 一份（独立渲染才有 process-collapse-toggle）
    expect(screen.queryAllByTestId("process-collapse-toggle")).toHaveLength(0);
  });

  it("仅看板（layout=a）时 App 顶栏不渲染，进入会话后才出现", async () => {
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 });
    render(<App />);
    expect(await screen.findByText("proj-c11")).toBeTruthy();
    expect(screen.queryByTestId("workspace-bar")).toBeNull();
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
    fireEvent.click(screen.getByText("proj-c11").closest("li") as HTMLLIElement);
    expect(await screen.findByTestId("workspace-bar")).toBeTruthy();
  });
});
