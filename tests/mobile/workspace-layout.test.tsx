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
  defaultBoardPaneWidth,
  layoutIncludes,
  layoutOptions,
  layoutWithConversation,
  layoutWithDetail,
  layoutWithoutDetail,
  resolveAutoLayout,
  resolveEntryLayout,
  resolveResizeLayout,
  resolveWidthTier,
  workspacePaneMetrics,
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

describe("defaultBoardPaneWidth：扣除分隔条后均分并守既有限幅", () => {
  it("甲乙与甲乙丙在可用空间中取最接近均分的甲宽", () => {
    expect(defaultBoardPaneWidth("ab", 1000)).toBe(497);
    expect(defaultBoardPaneWidth("abc", 1400)).toBeCloseTo((1400 - 6 - 6) / 3, 5);
  });

  it("空间不足先守最低宽，既有甲栏上限仍生效", () => {
    expect(defaultBoardPaneWidth("ab", 880)).toBe(437);
    expect(defaultBoardPaneWidth("abc", 2400)).toBe(560);
  });
});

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

  it("有实测度量时按当前最小宽分档：90% 的 1100 为三栏、800 为双栏", () => {
    const scaled = workspacePaneMetrics(14.4);
    expect(resolveWidthTier(1100, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(3);
    expect(resolveWidthTier(800, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(2);
    // 甲乙在 682.2 起可手选，但自动双栏档仍须容纳读文件时的乙丙（783）。
    expect(resolveWidthTier(700, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(1);
    expect(resolveWidthTier(1076.4, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(3);
    expect(resolveWidthTier(1076.39, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(2);
    expect(resolveWidthTier(782.99, DEFAULT_LAYOUT_THRESHOLDS, scaled)).toBe(1);
  });
});

describe("resolveEntryLayout / resolveAutoLayout：入场与跨档分离", () => {
  it("独立看板入场：1/2/3 档分别为乙 / 甲乙 / 甲乙丙", () => {
    expect(resolveEntryLayout(1)).toBe("b");
    expect(resolveEntryLayout(2)).toBe("ab");
    expect(resolveEntryLayout(3)).toBe("abc");
  });

  it("入场复核目标组合实际空间，回退仍按入场优先级而非跨档乙丙", () => {
    const metrics = workspacePaneMetrics(14.4);
    expect(resolveEntryLayout(3, { containerWidth: 1100, metrics })).toBe("abc");
    expect(resolveEntryLayout(2, { containerWidth: 800, metrics })).toBe("ab");
    expect(resolveEntryLayout(3, { containerWidth: 1000, metrics })).toBe("ab");
    expect(resolveEntryLayout(2, { containerWidth: 600, metrics })).toBe("b");
    expect(resolveEntryLayout(1, { containerWidth: 700, metrics })).toBe("b");
  });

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

  it("实测空间直接决定手选项：90% 下 1100 全可用、800 两种双栏可用", () => {
    const metrics = workspacePaneMetrics(14.4);
    const wide = layoutOptions(2, true, { containerWidth: 1100, metrics });
    expect(option("abc", wide)).toMatchObject({ available: true, reason: null });
    const twoPane = layoutOptions(2, true, { containerWidth: 800, metrics });
    expect(option("ab", twoPane)).toMatchObject({ available: true, reason: null });
    expect(option("bc", twoPane)).toMatchObject({ available: true, reason: null });
    expect(option("abc", twoPane)).toMatchObject({
      available: false,
      reason: "needs-three-pane",
    });
  });

  it("只放得下甲乙时自动档仍是一档，但甲乙手选不被固定档位误禁", () => {
    const metrics = workspacePaneMetrics(14.4);
    const options = layoutOptions(1, true, { containerWidth: 700, metrics });
    expect(option("ab", options)).toMatchObject({ available: true, reason: null });
    expect(option("bc", options)).toMatchObject({ available: false, reason: "needs-two-pane" });
    expect(option("abc", options)).toMatchObject({ available: false, reason: "needs-three-pane" });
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

  it("已选会话后即使手选甲，跨档也按阅读优先组合接管", () => {
    expect(resolveResizeLayout({ layout: "a", tier: 3, manual: true }, 1, true, false)).toEqual({
      layout: "b",
      manual: false,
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
  return { hostId: "board-test-host", sessions, totalCount: sessions.length, waitingCount: 0 };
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

/** T06 外壳的确定性 fetch 分路（看板 + 详情 + 预览 + 问答/审批探测）。
 *  injectable=false 用于验证发送阻断上报（工作区注意力入口）。 */
function installFetch(options: { injectable?: boolean } = {}) {
  const injectable = options.injectable ?? true;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      const sessionId = url.searchParams.get("session_id") ?? "";
      if (url.pathname.endsWith("/m/api/v1/pair/status")) {
        return new Response(
          JSON.stringify({ paired: true, approved: true, hostId: "board-test-host" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude", "codex", "kimi", "opencode"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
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
      if (url.pathname.endsWith("/session-files/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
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
          JSON.stringify({
            injectable,
            channels: ["tmux"],
            visibility: "realtime",
            reason: injectable ? null : "终端当前不可注入",
            reasonCode: injectable ? null : "capability_unavailable",
          }),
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

/** 可控 ResizeObserver：测试直接送 contentRect.width，锁定「按实测内容宽度分档」
 *  与「RO 回调即时接管」两条契约（不依赖 jsdom 的布局引擎）。 */
class ControlledResizeObserver {
  static instances: ControlledResizeObserver[] = [];
  private readonly callback: ResizeObserverCallback;
  readonly targets: Element[] = [];

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    ControlledResizeObserver.instances.push(this);
  }

  observe(target: Element) {
    this.targets.push(target);
  }
  unobserve() {}
  disconnect() {}

  trigger(width: number) {
    this.callback(
      [{ contentRect: { width } } as ResizeObserverEntry],
      this as unknown as ResizeObserver
    );
  }
}

function triggerObservedWidth(width: number) {
  act(() => {
    for (const observer of ControlledResizeObserver.instances) observer.trigger(width);
  });
}

/** 只给观察指定元素的 observer 送宽度（用来模拟「视口很宽、甲栏很窄」）。 */
function triggerObservedWidthFor(target: Element, width: number) {
  const observer = ControlledResizeObserver.instances.find((item) => item.targets.includes(target));
  expect(observer).toBeDefined();
  act(() => observer?.trigger(width));
}

function openSession(projectName: string) {
  const text = screen.getByText(projectName);
  const card = text.closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

/** C11：layout==="a" 时工作区顶栏不渲染，改走看板齿轮 → 切换布局；其余走顶栏 layout-control。 */
function chooseLayout(layout: WorkspaceLayout) {
  if (screen.queryByTestId("layout-control") === null) {
    fireEvent.click(screen.getByTestId("board-layout-open"));
    fireEvent.click(screen.getByTestId(`board-layout-option-${layout}`));
    return;
  }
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
    // C11：首页只有看板自己的一行顶栏（Tuvis 品牌），不再有「远程工作区」标题
    expect(screen.queryByText("远程工作区")).toBeNull();
    expect(screen.getAllByText("Tuvis")).toHaveLength(1);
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

    // UI-2：多栏恒为左右并排；「乙丙上下」「全屏阅读」入口不存在
    fireEvent.click(screen.getByTestId("layout-control"));
    expect(screen.queryByTestId("layout-option-stacked")).toBeNull();
    expect(screen.queryByTestId("layout-option-fullscreen")).toBeNull();
    fireEvent.keyDown(document, { key: "Escape" });
    // 跨档：三栏档的乙丙 → 双栏档默认并排乙丙
    setViewportWidth(1000);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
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

describe("App 工作区外壳：布局菜单可读性与键盘焦点", () => {
  it("不透明面板 + 高度上限；打开聚焦当前项，Escape 关闭并把焦点还给触发钮", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();

    fireEvent.click(screen.getByTestId("layout-control"));
    const menu = screen.getByTestId("layout-menu");
    expect(menu.getAttribute("role")).toBe("dialog");
    // 不透明承载面 + 面板内滚动，360px 下不让下层正文透出/菜单被截断
    expect(menu.className).toContain("bg-[var(--cbg)]");
    expect(menu.className).toContain("max-h-[min(70vh,28rem)]");
    expect(menu.className).toContain("overflow-y-auto");
    // 打开即聚焦当前组合
    expect(document.activeElement).toBe(screen.getByTestId("layout-option-abc"));

    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByTestId("layout-menu")).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId("layout-control"));
  });
});

describe("App 工作区外壳：独立看板布局弹层键盘退出", () => {
  it("打开聚焦当前项，Escape 关闭并归还布局按钮焦点", async () => {
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    fireEvent.click(screen.getByTestId("board-layout-open"));
    expect(document.activeElement).toBe(screen.getByTestId("board-layout-option-a"));
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByTestId("board-layout-menu")).toBeNull();
    expect(document.activeElement).toBe(screen.getByTestId("board-layout-open"));
  });
});

describe("App 工作区外壳：ResizeObserver 实测宽度与跨档边界", () => {
  it("手动甲乙后按 contentRect 与实际最小宽即时接管：1195→乙丙、1196→甲乙丙、870→乙丙、869→乙", async () => {
    ControlledResizeObserver.instances = [];
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    setViewportWidth(1440);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");

    chooseLayout("ab");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");

    // 1195 = 双栏档：跨档接管为乙丙（不等 rAF / 旧 clientWidth）
    triggerObservedWidth(1195);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    // 1196 恰好容纳三栏：重新跨档 → 新档默认甲乙丙
    triggerObservedWidth(1196);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    // 870 恰好容纳乙丙；869 进入单栏档 → 乙
    triggerObservedWidth(870);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    triggerObservedWidth(869);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("1");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
  });

  it("甲乙/甲乙丙里甲栏很窄时按自身栏宽收紧凑页头（视口仍宽）", async () => {
    ControlledResizeObserver.instances = [];
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
    // App 把唯一选中身份交给常驻 Board；视觉选中不依赖点击时的瞬时 DOM 状态。
    expect(screen.getByTestId("session-claude-sess-a")).toHaveAttribute("data-selected", "true");
    expect(screen.getByTestId("session-open-claude-sess-a")).toHaveAttribute(
      "aria-current",
      "page"
    );

    const boardRoot = screen.getByTestId("board-root");
    triggerObservedWidthFor(boardRoot, 330);
    expect(screen.getByTestId("board-root").getAttribute("data-compact-header")).toBe("true");
    // UI-3：甲栏实际宽度不足时新建/历史收为有名图标（文字不渲染）。
    expect(screen.getByTestId("create-open").getAttribute("aria-label")).toBe("新建会话");
    expect(screen.getByTestId("create-open").textContent).not.toContain("新建");
    expect(screen.getByTestId("history-open").getAttribute("aria-label")).toBe("历史会话");
    expect(screen.getByTestId("history-open").textContent).not.toContain("历史");
    // 视口与三栏布局不受甲栏紧凑页头影响
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    triggerObservedWidthFor(boardRoot, 900);
    expect(screen.getByTestId("board-root").getAttribute("data-compact-header")).toBe("false");
    expect(screen.getByTestId("create-open").textContent).not.toContain("新建");
    expect(screen.getByTestId("history-open").textContent).not.toContain("历史");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");
  });
});

describe("App 工作区外壳：多栏恒为左右并排（UI-2 取消上下）", () => {
  it("双栏档首次进入为甲乙，菜单六项且缩略图按甲乙丙顺序", async () => {
    setViewportWidth(1000);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("ab");
    expect(screen.getByTestId("workspace-panes").getAttribute("data-arrangement")).toBe("side");

    fireEvent.click(screen.getByTestId("layout-control"));
    expect(screen.queryByTestId("layout-option-stacked")).toBeNull();
    expect(screen.queryByTestId("layout-option-fullscreen")).toBeNull();
    // 六种组合齐全，且「仅详情」承接独立阅读
    for (const layout of ["a", "b", "c", "ab", "bc", "abc"] as const) {
      expect(screen.getByTestId(`layout-option-${layout}`)).toBeTruthy();
      expect(screen.getByTestId(`layout-thumbnail-${layout}`).getAttribute("data-panes")).toBe(
        [...layout].join(",")
      );
    }
  });
});

describe("App 工作区外壳：乙隐藏时的进入对话入口", () => {
  it("中性状态：顶栏常驻进入对话钮，不显示阻断横幅", async () => {
    setViewportWidth(320);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    chooseLayout("c");
    expect(await screen.findByTestId("file-panel")).toBeTruthy();
    expect(screen.getByTestId("pane-conversation").hidden).toBe(true);
    expect(screen.getByTestId("open-conversation").getAttribute("aria-label")).toBe("进入对话");
    expect(screen.queryByTestId("open-conversation-badge")).toBeNull();
    expect(screen.queryByTestId("waiting-hint")).toBeNull();

    fireEvent.click(screen.getByTestId("open-conversation"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    expectPanes({ a: false, b: true, c: false });
  });

  it("发送区不可注入：上报注意力并在乙隐藏时强调提示", async () => {
    setViewportWidth(320);
    installSse(sessionsPayload([SESSION_A]));
    installFetch({ injectable: false });
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 等 send-info 落地（不可注入原因可见）
    expect(await screen.findByTestId("send-disabled-reason")).toBeTruthy();
    chooseLayout("c");
    expect(await screen.findByTestId("file-panel")).toBeTruthy();
    const hint = await screen.findByTestId("waiting-hint");
    expect(hint.getAttribute("data-attention-source")).toBe("composer");
    expect(hint.textContent).toContain("发送需要你处理");
    expect(screen.getByTestId("open-conversation-badge")).toBeTruthy();

    fireEvent.click(screen.getByTestId("waiting-enter"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("b");
    expect(screen.queryByTestId("waiting-hint")).toBeNull();
  });
});

describe("App 工作区外壳：手机返回与文件返回", () => {
  it("系统返回连续两次从丙回乙再回甲", async () => {
    setViewportWidth(320);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);
    await screen.findByText("proj-a");
    openSession("proj-a");
    await screen.findByTestId("session-detail");
    chooseLayout("c");
    expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "c");
    window.history.back();
    await waitFor(() =>
      expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "b")
    );
    window.history.back();
    await waitFor(() => expect(screen.queryByTestId("session-detail")).toBeNull());
    expect(screen.getByTestId("workspace-pane-a")).toBeVisible();
  });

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
    // 未选会话（仅看板，无工作区顶栏）：走看板齿轮 → 切换布局；除甲以外全部禁用，原因优先「需先选会话」
    expect(screen.queryByTestId("layout-control")).toBeNull();
    fireEvent.click(screen.getByTestId("board-layout-open"));
    const optionB = screen.getByTestId("board-layout-option-b") as HTMLButtonElement;
    expect(optionB.disabled).toBe(true);
    expect(optionB.textContent).toContain("需先选会话");
    expect((screen.getByTestId("board-layout-option-abc") as HTMLButtonElement).disabled).toBe(
      true
    );
    // 点遮罩关闭看板布局菜单
    fireEvent.click(
      screen.getByTestId("board-layout-menu").querySelector("[aria-hidden='true']") as Element
    );
    expect(screen.queryByTestId("board-layout-menu")).toBeNull();

    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 单栏档：双栏组合给双栏原因，三栏给三栏原因
    fireEvent.click(screen.getByTestId("layout-control"));
    expect((screen.getByTestId("layout-option-ab") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-ab").textContent).toBe("需双栏空间");
    // 禁用原因用固定高对比色，不靠整体 opacity 变淡
    expect(screen.getByTestId("layout-reason-ab").className).toContain("text-[var(--status-warn)]");
    expect(screen.getByTestId("layout-option-ab").className).not.toContain("opacity-50");
    expect((screen.getByTestId("layout-option-abc") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId("layout-reason-abc").textContent).toBe("需三栏空间");
    // UI-2：全屏阅读入口已删除，六组合之外没有额外入口
    expect(screen.queryByTestId("layout-option-fullscreen")).toBeNull();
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

    // 任务书指定顺序：ab → abc → b 不丢草稿与对话滚动
    chooseLayout("ab");
    chooseLayout("abc");
    chooseLayout("b");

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

  it("丙隐藏→再显示 / 仅详情进入→返回：预览节点与文件阅读位置保持不变", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    // 打开具体文件预览
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();
    const filePreview = screen.getByTestId("file-preview");
    const previewContent = screen.getByTestId("preview-content");
    Object.defineProperty(previewContent, "scrollHeight", { value: 4000, configurable: true });
    Object.defineProperty(previewContent, "clientHeight", { value: 800, configurable: true });
    previewContent.scrollTop = 640;
    fireEvent.scroll(previewContent);

    // 丙因布局隐藏（乙）→ 再显示：同一 FilePreview 节点，内部滚动不变
    chooseLayout("b");
    expect(screen.getByTestId("pane-detail").hidden).toBe(true);
    expect(screen.getByTestId("file-preview")).toBe(filePreview);
    expect((screen.getByTestId("preview-content") as HTMLDivElement).scrollTop).toBe(640);
    chooseLayout("abc");
    expect(screen.getByTestId("pane-detail").hidden).toBe(false);
    expect(screen.getByTestId("file-preview")).toBe(filePreview);
    expect((screen.getByTestId("preview-content") as HTMLDivElement).scrollTop).toBe(640);

    // 仅详情（丙）进入/返回共用同一丙子树：节点身份与阅读位置都不重建
    chooseLayout("c");
    expect(screen.getByTestId("pane-detail").hidden).toBe(false);
    expect(screen.getByTestId("file-preview")).toBe(filePreview);
    expect((screen.getByTestId("preview-content") as HTMLDivElement).scrollTop).toBe(640);
    chooseLayout("abc");
    expect(screen.getByTestId("file-preview")).toBe(filePreview);
    expect((screen.getByTestId("preview-content") as HTMLDivElement).scrollTop).toBe(640);
  });
});

describe("App 工作区外壳：仅详情跨档与返回恢复（UI-2 承接全屏阅读）", () => {
  it("同档返回恢复进入前组合；跨档期间保持丙，返回采用当前档规则", async () => {
    setViewportWidth(1400);
    installSse(sessionsPayload([SESSION_A]));
    installFetch();
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession("proj-a");
    expect(await screen.findByTestId("session-detail")).toBeTruthy();
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 进入「仅详情」：布局为丙，详情栏不再有 fixed 全屏层
    chooseLayout("c");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    expect(screen.getByTestId("pane-detail").className).not.toContain("fixed");
    expect(screen.getByTestId("layout-control").getAttribute("aria-label")).toBe("工作区布局");
    expect(screen.getByTestId("layout-control").textContent).not.toContain("仅详情");

    // 同档返回：恢复进入前的甲乙丙
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 再次进入仅详情后跨档（1400 → 500）：阅读保持丙
    chooseLayout("c");
    setViewportWidth(500);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    expect(screen.getByTestId("pane-detail").className).not.toContain("fixed");

    // 跨档返回：采用单栏档默认乙（不回三栏时代的 abc），预览目标保留
    fireEvent.click(screen.getByTestId("detail-back"));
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
    // 默认乙：乙可见时没有提示，也没有乙隐藏入口
    expect(screen.queryByTestId("waiting-hint")).toBeNull();
    expect(screen.queryByTestId("open-conversation")).toBeNull();

    chooseLayout("c");
    expect(screen.getByTestId("pane-conversation").hidden).toBe(true);
    const hint = await screen.findByTestId("waiting-hint");
    expect(hint.getAttribute("data-attention-source")).toBe("waiting");
    expect(hint.textContent).toContain("等待你处理");
    expect(screen.getByTestId("open-conversation-badge")).toBeTruthy();
    expect(screen.getByTestId("open-conversation").getAttribute("aria-label")).toBe("进入对话");
    fireEvent.click(screen.getByTestId("waiting-enter"));
    expectPanes({ a: false, b: true, c: false });
    expect(screen.queryByTestId("waiting-hint")).toBeNull();
  });
});
