// T06：六种工作区组合、自动档位与跨档接管的纯逻辑（先于实现落盘的红灯）。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §1.1–§1.3：原型阈值 880/1200；未选会话永远甲；已选默认按档位 乙 / 乙丙 / 甲乙丙；
// 同档保留手选，跨档由新档默认接管；手选甲跨档仍为甲；全屏阅读跨档保持丙。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";
import {
  DEFAULT_LAYOUT_THRESHOLDS,
  layoutIncludes,
  layoutOptions,
  layoutWithConversation,
  layoutWithDetail,
  layoutWithoutDetail,
  resolveAutoLayout,
  resolveResizeLayout,
  resolveWidthTier,
  type LayoutOption,
  type WorkspaceLayout,
} from "@/mobile/workspace-layout";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

function option(layout: WorkspaceLayout, options: LayoutOption[]): LayoutOption {
  const found = options.find((item) => item.layout === layout);
  if (found === undefined) throw new Error(`missing layout option: ${layout}`);
  return found;
}

describe("resolveWidthTier：880 / 1200 两侧临界值", () => {
  it("原型阈值默认 880 / 1200，临界值归入更高档", () => {
    expect(DEFAULT_LAYOUT_THRESHOLDS).toEqual({ twoPane: 880, threePane: 1200 });
    expect(resolveWidthTier(879)).toBe(1);
    expect(resolveWidthTier(880)).toBe(2);
    expect(resolveWidthTier(1199)).toBe(2);
    expect(resolveWidthTier(1200)).toBe(3);
  });

  it("可使用自定义阈值（发布前按实测校准，不改调用方语义）", () => {
    const thresholds = { twoPane: 700, threePane: 1000 };
    expect(resolveWidthTier(699, thresholds)).toBe(1);
    expect(resolveWidthTier(700, thresholds)).toBe(2);
    expect(resolveWidthTier(999, thresholds)).toBe(2);
    expect(resolveWidthTier(1000, thresholds)).toBe(3);
  });
});

describe("resolveAutoLayout：未选永远甲，已选按档位默认", () => {
  it("无选中会话：任何档位都是甲", () => {
    expect(resolveAutoLayout(1, false)).toBe("a");
    expect(resolveAutoLayout(2, false)).toBe("a");
    expect(resolveAutoLayout(3, false)).toBe("a");
  });

  it("已选会话：1/2/3 档默认 乙 / 乙丙 / 甲乙丙", () => {
    expect(resolveAutoLayout(1, true)).toBe("b");
    expect(resolveAutoLayout(2, true)).toBe("bc");
    expect(resolveAutoLayout(3, true)).toBe("abc");
  });
});

describe("layoutIncludes：组合与栏位", () => {
  it("单栏只含自己，双栏含两栏，三栏含三栏", () => {
    expect(layoutIncludes("a", "a")).toBe(true);
    expect(layoutIncludes("a", "b")).toBe(false);
    expect(layoutIncludes("ab", "a")).toBe(true);
    expect(layoutIncludes("ab", "b")).toBe(true);
    expect(layoutIncludes("ab", "c")).toBe(false);
    expect(layoutIncludes("bc", "a")).toBe(false);
    expect(layoutIncludes("bc", "b")).toBe(true);
    expect(layoutIncludes("bc", "c")).toBe(true);
    expect(layoutIncludes("abc", "a")).toBe(true);
    expect(layoutIncludes("abc", "b")).toBe(true);
    expect(layoutIncludes("abc", "c")).toBe(true);
  });
});

describe("layoutOptions：每档可用组合与不可用原因", () => {
  it("档位 1：只有甲/乙/丙可用，双栏需双栏空间、三栏需三栏空间", () => {
    const options = layoutOptions(1, true);
    expect(options.map((item) => item.layout)).toEqual(["a", "b", "c", "ab", "bc", "abc"]);
    expect(option("a", options)).toMatchObject({ available: true, reason: null });
    expect(option("b", options)).toMatchObject({ available: true, reason: null });
    expect(option("c", options)).toMatchObject({ available: true, reason: null });
    expect(option("ab", options)).toMatchObject({ available: false, reason: "needs-two-pane" });
    expect(option("bc", options)).toMatchObject({ available: false, reason: "needs-two-pane" });
    expect(option("abc", options)).toMatchObject({ available: false, reason: "needs-three-pane" });
  });

  it("档位 2：甲乙/乙丙可用，甲乙丙需三栏空间", () => {
    const options = layoutOptions(2, true);
    expect(option("ab", options)).toMatchObject({ available: true, reason: null });
    expect(option("bc", options)).toMatchObject({ available: true, reason: null });
    expect(option("abc", options)).toMatchObject({ available: false, reason: "needs-three-pane" });
  });

  it("档位 3：六种组合全部可用", () => {
    const options = layoutOptions(3, true);
    expect(options.filter((item) => !item.available)).toEqual([]);
  });

  it("未选会话：除甲以外全部不可用，原因是先选会话（优先于空间不足）", () => {
    const options = layoutOptions(3, false);
    expect(option("a", options)).toMatchObject({ available: true, reason: null });
    for (const layout of ["b", "c", "ab", "bc", "abc"] as const) {
      expect(option(layout, options)).toMatchObject({
        available: false,
        reason: "needs-session",
      });
    }
  });
});

describe("resolveResizeLayout：同档保留、跨档接管、甲与全屏例外", () => {
  it("无选中会话：任何尺寸变化回到甲", () => {
    expect(resolveResizeLayout({ layout: "bc", tier: 2, manual: true }, 3, false, false)).toEqual({
      layout: "a",
      manual: false,
    });
  });

  it("同档：保留手选组合与 manual 标记（窗口小幅缩放/切会话不接管）", () => {
    expect(resolveResizeLayout({ layout: "ab", tier: 3, manual: true }, 3, true, false)).toEqual({
      layout: "ab",
      manual: true,
    });
    expect(resolveResizeLayout({ layout: "c", tier: 1, manual: true }, 1, true, false)).toEqual({
      layout: "c",
      manual: true,
    });
  });

  it("跨档：采用新档默认组合并清 manual", () => {
    expect(resolveResizeLayout({ layout: "ab", tier: 3, manual: true }, 2, true, false)).toEqual({
      layout: "bc",
      manual: false,
    });
    expect(resolveResizeLayout({ layout: "bc", tier: 2, manual: true }, 1, true, false)).toEqual({
      layout: "b",
      manual: false,
    });
    expect(resolveResizeLayout({ layout: "b", tier: 1, manual: true }, 3, true, false)).toEqual({
      layout: "abc",
      manual: false,
    });
  });

  it("手选甲跨档仍为甲（甲不参与自动接管）", () => {
    expect(resolveResizeLayout({ layout: "a", tier: 3, manual: true }, 1, true, false)).toEqual({
      layout: "a",
      manual: true,
    });
  });

  it("全屏阅读：跨档保持丙（c），退出动作由调用方按进入前的档位/组合恢复", () => {
    expect(resolveResizeLayout({ layout: "abc", tier: 3, manual: true }, 1, true, true)).toEqual({
      layout: "c",
      manual: false,
    });
    expect(resolveResizeLayout({ layout: "c", tier: 2, manual: false }, 2, true, true)).toEqual({
      layout: "c",
      manual: false,
    });
  });

  it("全屏退出：原档恢复进入前组合，跨档走当前档默认", () => {
    const entered = { layout: "abc" as const, tier: 3 as const, manual: true };
    // 仍在原档：restore 进入前的组合
    expect(resolveResizeLayout(entered, 3, true, false)).toEqual({
      layout: "abc",
      manual: true,
    });
    // 已跨到 1 档：当前档默认 = 乙
    expect(resolveResizeLayout(entered, 1, true, false)).toEqual({ layout: "b", manual: false });
  });
});

describe("组合展开/收起辅助：文件/详情入口与返回乙", () => {
  it("展开详情：含丙保持不变；1 档回丙；双栏档加丙优先保乙", () => {
    expect(layoutWithDetail("bc", 3)).toBe("bc");
    expect(layoutWithDetail("abc", 3)).toBe("abc");
    expect(layoutWithDetail("b", 1)).toBe("c");
    expect(layoutWithDetail("b", 2)).toBe("bc");
    expect(layoutWithDetail("ab", 2)).toBe("bc");
    expect(layoutWithDetail("ab", 3)).toBe("abc");
    expect(layoutWithDetail("a", 3)).toBe("bc");
  });

  it("展开对话：含乙保持不变；甲加乙按档位给甲乙/乙；丙回乙丙或乙", () => {
    expect(layoutWithConversation("abc", 3)).toBe("abc");
    expect(layoutWithConversation("a", 1)).toBe("b");
    expect(layoutWithConversation("a", 2)).toBe("ab");
    expect(layoutWithConversation("a", 3)).toBe("ab");
    expect(layoutWithConversation("c", 1)).toBe("b");
    expect(layoutWithConversation("c", 2)).toBe("bc");
    expect(layoutWithConversation("c", 3)).toBe("bc");
  });

  it("收起详情：甲乙丙→甲乙，乙丙/丙→乙，不含丙保持原样", () => {
    expect(layoutWithoutDetail("abc")).toBe("ab");
    expect(layoutWithoutDetail("bc")).toBe("b");
    expect(layoutWithoutDetail("c")).toBe("b");
    expect(layoutWithoutDetail("ab")).toBe("ab");
    expect(layoutWithoutDetail("a")).toBe("a");
    expect(layoutWithoutDetail("b")).toBe("b");
  });
});

// ============================================================
// App 工作区外壳：六种组合可达、手机返回、控件原因、单实例与状态保持
// ============================================================

function sessionFixture(
  id: string,
  projectName: string,
  overrides: Partial<Session> = {}
): Session {
  return {
    id,
    agentType: "claude",
    projectName,
    projectPath: `/tmp/${projectName}`,
    title: `${projectName} 任务`,
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

const SESSION_A = sessionFixture("sess-a", "proj-a");
const SESSION_WAITING = sessionFixture("sess-wait", "proj-wait", { status: "waiting" });

function sessionsPayload(sessions: Session[]): SessionsResponse {
  return { sessions, totalCount: sessions.length, waitingCount: 0 };
}

/** 脚本化 EventSource：连接后送达一次快照（App 探测成功 → 看板可点） */
function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** T06 外壳的确定性 fetch 分路（看板 + 详情 + 预览 + 问答/审批探测）。 */
function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const sessionId = url.searchParams.get("session_id") ?? "";
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: { name: "JARVIS-Mac", platform: "macos", version: "0.4.1" },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-messages")) {
        return new Response(
          JSON.stringify({
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: `消息-${sessionId}`,
                ts: 1,
                collapsed: false,
              },
              {
                seq: 1,
                role: "assistant",
                kind: "assistant",
                content: `回复-${sessionId}`,
                ts: 2,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files")) {
        return new Response(
          JSON.stringify({
            files: [
              {
                path: "/tmp/proj/file.txt",
                lastSeq: 1,
                lastTs: 1000,
                hits: 1,
                modified: true,
                origin: "tool_write",
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-subagent-messages")) {
        return new Response(JSON.stringify({ messages: [], truncated: false, supported: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question")) {
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/channel")) {
        return new Response(JSON.stringify({ via: "direct", limited: false }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(sessionsPayload([SESSION_A, SESSION_WAITING])), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/sessions-archived")) {
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

function setViewportWidth(width: number) {
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    writable: true,
    value: width,
  });
  act(() => {
    window.dispatchEvent(new Event("resize"));
  });
}

function openSession(projectName: string) {
  const text = screen.getByText(projectName);
  const card = text.closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

function chooseLayout(layout: WorkspaceLayout) {
  fireEvent.click(screen.getByTestId("layout-control"));
  fireEvent.click(screen.getByTestId(`layout-option-${layout}`));
}

function expectPanes(visible: { a?: boolean; b?: boolean; c?: boolean }) {
  const paneA = screen.getByTestId("workspace-pane-a");
  const paneB = screen.getByTestId("pane-conversation");
  const paneC = screen.getByTestId("pane-detail");
  expect(paneA.hidden).toBe(visible.a !== true);
  expect(paneB.hidden).toBe(visible.b !== true);
  expect(paneC.hidden).toBe(visible.c !== true);
}

beforeEach(() => {
  MockEventSource.reset();
  setViewportWidth(1024);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("App 工作区外壳：六种组合从统一控件可达", () => {
  it("三栏档：默认甲乙丙，六种组合逐一可达且栏位可见性正确", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 三栏档选中会话 → 默认甲乙丙
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    expectPanes({ a: true, b: true, c: true });

    chooseLayout("a");
    expectPanes({ a: true, b: false, c: false });
    chooseLayout("b");
    expectPanes({ a: false, b: true, c: false });
    chooseLayout("c");
    expectPanes({ a: false, b: false, c: true });
    chooseLayout("ab");
    expectPanes({ a: true, b: true, c: false });
    chooseLayout("bc");
    expectPanes({ a: false, b: true, c: true });
    chooseLayout("abc");
    expectPanes({ a: true, b: true, c: true });

    // 乙丙上下仍是乙丙：排列参数变化，组合标签保留（上下）
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-stacked"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    expect(screen.getByTestId("workspace-panes").getAttribute("data-arrangement")).toBe("stacked");
    expectPanes({ a: false, b: true, c: true });
    fireEvent.click(screen.getByTestId("layout-control"));
    expect(screen.getByTestId("layout-control").textContent).toContain("上下");
    expect(screen.getByTestId("layout-option-stacked").getAttribute("aria-pressed")).toBe("true");
    // 关闭菜单。跨档时上下参数不继承：三栏档的乙丙上下 → 双栏档默认并排乙丙
    fireEvent.click(screen.getByTestId("layout-control"));
    setViewportWidth(1000);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-bc-stacked")).toBe("false");
    expect(screen.getByTestId("workspace-panes").getAttribute("data-arrangement")).toBe("side");
    setViewportWidth(1400);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 验证手选有效期：同档小幅缩放保留，跨档才由新档默认接管
    chooseLayout("ab");
    setViewportWidth(1300);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    setViewportWidth(1000);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
  });
});

describe("App 工作区外壳：手机返回与文件返回", () => {
  it("320px 单栏档：丙 → 乙 → 甲逐级返回；详情页内文件返回回到文件列表", async () => {
    // 规格要求单栏重排基准 320 CSS px：统一布局控件在该宽度下仍可达
    setViewportWidth(320);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 单栏档选中会话 → 默认乙
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    expectPanes({ a: false, b: true, c: false });
    expect(screen.getByTestId("detail-back").getAttribute("aria-label")).toBe("返回看板");

    // 同一入口切到丙（详情首次可见 = 当前会话文件列表）
    chooseLayout("c");
    expectPanes({ a: false, b: false, c: true });
    expect(screen.getByTestId("detail-back").getAttribute("aria-label")).toBe("返回对话");
    expect(await screen.findByTestId("file-row-0-open")).toBeTruthy();

    // 文件返回：先回文件列表，再点返回才回乙
    fireEvent.click(screen.getByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    fireEvent.click(screen.getByTestId("preview-back-list"));
    expect(await screen.findByTestId("file-row-0-open")).toBeTruthy();
    expectPanes({ a: false, b: false, c: true });

    fireEvent.click(screen.getByTestId("detail-back"));
    expectPanes({ a: false, b: true, c: false });
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");

    // 乙 → 甲：清空选中，详情卸载，看板回前台
    fireEvent.click(screen.getByTestId("detail-back"));
    await waitFor(() => expect(screen.queryByTestId("session-detail")).toBeNull());
    expect(screen.getByTestId("workspace-pane-a").hidden).toBe(false);
    expect(await screen.findByText("proj-a")).toBeTruthy();
  });
});

describe("App 工作区外壳：不可用组合显示可见原因", () => {
  it("单栏/双栏档的禁用项给出「需先选会话 / 需双栏空间 / 需三栏空间」", async () => {
    setViewportWidth(500);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    // 未选会话：除甲以外全部禁用，原因优先「需先选会话」
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-b") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-b").textContent).toBe("需先选会话");
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByTestId("layout-control"));

    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 单栏档：双栏组合给双栏原因，三栏给三栏原因
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-ab").textContent).toBe("需双栏空间");
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-abc").textContent).toBe("需三栏空间");
    // 乙布局不含丙：全屏阅读入口禁用并给出「需先显示详情栏」
    expect((screen.getByTestId("layout-option-fullscreen") as HTMLButtonElement).disabled).toBe(
      true
    );
    expect(screen.getByTestId("layout-reason-fullscreen").textContent).toBe("需先显示详情栏");
    fireEvent.click(screen.getByTestId("layout-option-b"));

    // 放宽到双栏档：甲乙/乙丙可用，甲乙丙仍给三栏原因
    setViewportWidth(1000);
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("layout-option-bc") as HTMLButtonElement).disabled).toBe(false);
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-abc").textContent).toBe("需三栏空间");
    // 跨档后丙首次可见 → 文件列表落地（等异步拉取结束，避免 act 警告）
    expect(await screen.findByTestId("file-panel")).toBeTruthy();
  });
});

describe("App 工作区外壳：唯一 SessionDetail 与 T05 状态保持", () => {
  it("布局切换不重建 SessionDetail / 对话滚动容器，草稿与滚动位置保留", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getAllByTestId("session-detail")).toHaveLength(1);
    const detailNode = screen.getByTestId("session-detail");
    const messageArea = screen.getByTestId("message-area");

    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "T06 草稿" } });

    // 注入阅读位置：距底 2500px（读历史）
    const area = screen.getByTestId("message-area");
    Object.defineProperty(area, "scrollHeight", { value: 5000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 1000, configurable: true });
    area.scrollTop = 1500;
    fireEvent.scroll(area);

    chooseLayout("ab");
    chooseLayout("c");
    chooseLayout("abc");
    chooseLayout("b");
    chooseLayout("abc");

    expect(screen.getAllByTestId("session-detail")).toHaveLength(1);
    expect(screen.getByTestId("session-detail")).toBe(detailNode);
    expect(screen.getByTestId("message-area")).toBe(messageArea);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("T06 草稿");
    expect((screen.getByTestId("message-area") as HTMLDivElement).scrollTop).toBe(1500);

    // 同一档位内跨过「乙隐藏」再回来：滚动锚点仍是同一容器原值
    chooseLayout("c");
    expect(screen.getByTestId("pane-conversation").hidden).toBe(true);
    chooseLayout("abc");
    expect(screen.getByTestId("pane-conversation").hidden).toBe(false);
    expect((screen.getByTestId("message-area") as HTMLDivElement).scrollTop).toBe(1500);
  });
});

describe("App 工作区外壳：全屏阅读跨档与退出恢复", () => {
  it("同档退出恢复进入前组合；跨档退出采用当前档默认", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 进入全屏：布局记为用户视角的丙，详情栏 fixed 覆盖工作区（顶栏仍可达）
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-fullscreen"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    expect(screen.getByTestId("pane-detail").className).toContain("fixed");
    expect(screen.getByTestId("layout-control").textContent).toContain("仅详情");

    // 同档退出：恢复进入前的甲乙丙
    fireEvent.click(screen.getByTestId("layout-control"));
    expect(screen.getByTestId("layout-option-fullscreen").getAttribute("aria-pressed")).toBe(
      "true"
    );
    fireEvent.click(screen.getByTestId("layout-option-fullscreen"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    expect(screen.getByTestId("pane-detail").className).not.toContain("fixed");

    // 再次进入全屏后跨档（1400 → 500）：阅读保持丙
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-fullscreen"));
    setViewportWidth(500);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    expect(screen.getByTestId("pane-detail").className).toContain("fixed");

    // 跨档退出：采用单栏档默认乙（不回三栏时代的 abc），详情隐藏但预览目标保留
    fireEvent.click(screen.getByTestId("preview-close"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    expectPanes({ a: false, b: true, c: false });
    expect(screen.getByTestId("detail-back").getAttribute("aria-label")).toBe("返回看板");
  });
});

describe("App 工作区外壳：乙隐藏时的待处理入口", () => {
  it("等待批准/答题的会话在乙隐藏时显示提示，一键回到对话并保持当前布局的其他栏", async () => {
    setViewportWidth(500);
    installSse(sessionsPayload([SESSION_WAITING]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-wait")).toBeTruthy();
    openSession("proj-wait");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 默认乙：乙可见时没有提示
    expect(screen.queryByTestId("waiting-hint")).toBeNull();

    chooseLayout("c");
    expect(screen.getByTestId("pane-conversation").hidden).toBe(true);
    const hint = await screen.findByTestId("waiting-hint");
    expect(hint.textContent).toContain("等待你处理");
    fireEvent.click(screen.getByTestId("waiting-enter"));
    expectPanes({ a: false, b: true, c: false });
    expect(screen.queryByTestId("waiting-hint")).toBeNull();
  });
});
