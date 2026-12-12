// T17 整机组合验收（烟雾）：把 T01–T16 已交付的生产组件放回同一产品路径，
// 只断言可观察状态/请求，不重复各任务已有的细粒度断言。
//
// 覆盖 task-17-brief 的组合用例：
// 1. 配对后首页为甲；选会话进入档位默认组合；甲/乙/丙切换；
//    打开/关闭远程设置后仍保留同一会话、草稿与文件预览。
// 2. 会话选项：合法可编辑、只读、未支持三例（未支持不得出现伪控件）。
// 3. 历史会话：只读查看不触发任何恢复请求。
// 4. 新建：只有精确匹配的已创建身份（agentType + sessionId）才跳转。
// 5. 问答骨架、原生插队、插队降级、回合未知与「无证据不折叠」烟雾。
// 6. 开发组件样板：四个区块都来自生产导出，且生产移动入口不引用它。
//
// 本文件不发明任何来源能力：问答只渲染共享骨架（无答题链路），队列只验证
// 组件回调，回合折叠只用合成消息证明降级路径。真实 Windows/ZCode/Codex 宿主、
// 真机触屏/键盘、PWA 与六皮肤矩阵不在 jsdom 可验证范围内，见 T17 验收文档。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import CreateSessionSheet from "@/mobile/CreateSessionSheet";
import InteractiveCard from "@/mobile/InteractiveCard";
import QueuedMessageActions, { type QueuedMessageItem } from "@/mobile/QueuedMessageActions";
import QuestionChoiceRow from "@/mobile/QuestionChoiceRow";
import QuestionNavigation, { QuestionProgress, QuestionStatus } from "@/mobile/QuestionNavigation";
import SessionOptionsSlot, { type SessionOption } from "@/mobile/SessionOptions";
import TurnActivityGroup from "@/mobile/TurnActivityGroup";
import RemoteUiGallery from "@/mobile/dev/RemoteUiGallery";
import { GALLERY_COPY } from "@/mobile/dev/gallery-copy";
import { resetConfirmedHostIdForTests, type ArchivedSession } from "@/mobile/api";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
/** jsdom 的 innerWidth 是档位回退口径：每个用例后恢复，避免跨用例污染。 */
const originalInnerWidth = Object.getOwnPropertyDescriptor(window, "innerWidth");

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  // C-7：主机平台缓存逐用例清空（模块级状态，避免上一用例的平台串味）。
  resetConfirmedHostIdForTests();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  if (originalInnerWidth) Object.defineProperty(window, "innerWidth", originalInnerWidth);
});

// ============================================================
// 通用夹具：一个已配对宿主 + 两条会话（组合路径只需要一条）
// ============================================================

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: "sess-t17",
    agentType: "claude",
    projectName: "proj-验收",
    projectPath: "/tmp/proj-t17",
    title: "整机验收会话",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-11-26T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

function okSessions(sessions: Session[]): SessionsResponse {
  return { hostId: "board-test-host", sessions, totalCount: sessions.length, waitingCount: 0 };
}

/** 脚本化 EventSource：连接后送达一次看板快照（App 探测成功 → 工作区上屏）。 */
function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

/** App 组合路径的 fetch 分路：只提供服务端确实已有的端点；未列出的 404。 */
function installAppFetch(calls: string[] = []) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      calls.push(`${url.pathname}${url.search}`);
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
                content: "整机验收首条",
                ts: 1,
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
                path: "/tmp/proj-t17/a.txt",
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
        return new Response(JSON.stringify({ content: "验收文件内容", mime: "text/plain" }), {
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
      if (url.pathname.endsWith("/sessions-archived")) {
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(okSessions([sessionFixture()])), { status: 200 });
      }
      return new Response("{}", { status: 404 });
    })
  );
}

function openCard(): void {
  fireEvent.click(screen.getByTestId("session-open-claude-sess-t17"));
}

function currentLayout(): string | null {
  return screen.getByTestId("workspace-grid").getAttribute("data-layout");
}

/** C11：layout==="a"（仅看板）时 App 顶栏不渲染，布局只能从看板齿轮菜单进；
 *  含乙/丙时走工作区顶栏的 layout-control。 */
function chooseLayout(layout: string): void {
  if (screen.queryByTestId("layout-control") !== null) {
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId(`layout-option-${layout}`));
    return;
  }
  fireEvent.click(screen.getByTestId("board-layout-open"));
  fireEvent.click(screen.getByTestId(`board-layout-option-${layout}`));
}

// ============================================================
// 1. 配对 → 甲 → 档位默认 → 甲乙丙切换 → 设置往返
// ============================================================

describe("T17 组合：出发为甲、档位默认、六组合往返、设置返回保持会话/草稿/文件", () => {
  it("1440 宽：首页甲 → 选会话进入甲乙丙 → 甲/乙/丙手选 → 设置往返不丢会话、草稿与文件", async () => {
    // jsdom 无布局：innerWidth 是档位回退口径（1440 = 三栏档）
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 1440 });

    const calls: string[] = [];
    installSse(okSessions([sessionFixture()]));
    installAppFetch(calls);
    render(<App />);

    // 配对成功：看板卡片出现，首页组合 = 甲
    expect(await screen.findByTestId("session-open-claude-sess-t17")).toBeTruthy();
    expect(currentLayout()).toBe("a");
    expect(screen.getByTestId("workspace-pane-a").hasAttribute("hidden")).toBe(false);

    // 选会话：三栏档默认组合 = 甲乙丙
    openCard();
    expect(await screen.findByTestId("detail-back")).toBeTruthy();
    expect(currentLayout()).toBe("abc");
    expect(screen.getByTestId("workspace-pane-a").hasAttribute("hidden")).toBe(false);
    // 乙/丙由同一个详情实例承载：对话与详情子树都可见
    expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(false);
    expect(screen.getByTestId("pane-detail").hasAttribute("hidden")).toBe(false);

    // 手选甲 → 甲；再手选乙、丙
    chooseLayout("a");
    expect(currentLayout()).toBe("a");
    expect(screen.getByTestId("workspace-pane-session").hasAttribute("hidden")).toBe(true);
    // C11：仅看板时没有工作区顶栏，也没有 layout-control；workspace-bar 只在含乙/丙时成立
    expect(screen.queryByTestId("layout-control")).toBeNull();
    expect(screen.queryByTestId("workspace-bar")).toBeNull();

    chooseLayout("b");
    expect(currentLayout()).toBe("b");
    expect(screen.getByTestId("workspace-bar")).toBeTruthy();
    expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(false);
    expect(screen.getByTestId("pane-detail").hasAttribute("hidden")).toBe(true);

    chooseLayout("c");
    expect(currentLayout()).toBe("c");
    expect(screen.getByTestId("pane-conversation").hasAttribute("hidden")).toBe(true);
    expect(screen.getByTestId("pane-detail").hasAttribute("hidden")).toBe(false);

    // 回到三栏，写草稿并打开一个文件预览
    chooseLayout("abc");
    expect(currentLayout()).toBe("abc");
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "T17 验收草稿" } });
    expect(input.value).toBe("T17 验收草稿");

    // 横屏进入详情时文件面板默认打开（既有行为）：直接选一个文件预览
    const fileRow = await screen.findByTestId("file-row-0-open");
    fireEvent.click(fileRow);
    const preview = await screen.findByTestId("preview-shell");
    expect(preview.getAttribute("data-open")).toBe("file");
    expect(await screen.findByText("验收文件内容")).toBeTruthy();

    const messagesBeforeSettings = calls.filter((url) => url.includes("/session-messages")).length;

    // 打开远程设置：外壳 inert 但仍挂载，工作区不卸载
    // UI-3：设置是顶栏直达键；顶栏不再有 ⋯ 二级入口。
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    fireEvent.click(screen.getByTestId("settings-open"));
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(true);
    expect(screen.getByTestId("session-detail")).toBeTruthy();

    // 返回工作区：同一会话、同一草稿、同一文件预览
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(false);
    expect(screen.getByTestId("workspace-bar").textContent).toContain("proj-验收");
    expect(screen.getByTestId("workspace-bar").textContent).toContain("整机验收会话");
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "T17 验收草稿"
    );
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");
    // 具体文件路径：设置往返后恢复的预览仍是同一个文件（请求 URL 可核）
    const fileRequests = calls.filter((url) => url.startsWith("/m/api/v1/file?"));
    expect(
      fileRequests.some(
        (url) => new URLSearchParams(url.split("?")[1]).get("path") === "/tmp/proj-t17/a.txt"
      )
    ).toBe(true);
    expect(currentLayout()).toBe("abc");
    // 打开/关闭设置不重拉消息（外壳常驻挂载）
    expect(calls.filter((url) => url.includes("/session-messages")).length).toBe(
      messagesBeforeSettings
    );
  });
});

// ============================================================
// 2. 会话选项：三例可用性（无伪控件）
// ============================================================

function option(overrides: Partial<SessionOption> & Pick<SessionOption, "key">): SessionOption {
  return {
    label: overrides.key,
    current: null,
    availability: "editable",
    choices: [],
    ...overrides,
  };
}

function acceptanceOptions(): SessionOption[] {
  return [
    option({
      key: "mode",
      label: "模式",
      current: "计划",
      availability: "editable",
      choices: [
        { value: "default", label: "操作" },
        { value: "plan", label: "计划" },
      ],
    }),
    option({
      key: "legacy",
      label: "旧字段",
      current: "默认",
      availability: "readOnly",
      choices: [],
    }),
    option({
      key: "unsupported",
      label: "未支持字段",
      current: null,
      availability: "unsupported",
      choices: [],
      reason: "该工具未提供此字段",
    }),
  ];
}

describe("T17 会话选项：合法可编辑、只读、未支持", () => {
  it("可编辑字段有真实选择器；只读无选择器；未支持项不占位也不生成伪控件", async () => {
    const onApply = vi.fn(async () => []);
    render(
      <SessionOptionsSlot
        sessionId="sess-t17"
        toolLabel="Claude"
        sessionLabel="整机验收会话"
        options={acceptanceOptions()}
        onApply={onApply}
      />
    );

    // 合法可编辑：短标签 + 打开面板后有选择集
    expect(screen.getByTestId("session-options-summary")).toHaveTextContent("计划");
    fireEvent.click(screen.getByTestId("session-options-summary"));
    const sheet = await screen.findByTestId("session-options-sheet");
    expect(within(sheet).getByTestId("session-option-select-mode")).toBeVisible();
    // 只读：只有值说明，没有选择器
    expect(within(sheet).getByTestId("session-option-readonly-legacy")).toHaveTextContent("仅展示");
    expect(within(sheet).queryByTestId("session-option-select-legacy")).toBeNull();
    // 未支持：工具带与面板里都不出现任何控件/字段名；唯一摘要仍在（其他字段可用）。
    expect(screen.getByTestId("session-options-summary")).toBeTruthy();
    expect(screen.queryByTestId("session-option-select-unsupported")).toBeNull();
    expect(screen.queryByText("未支持字段")).toBeNull();
    // 打开面板本身不触发写入
    expect(onApply).not.toHaveBeenCalled();
  });
});

// ============================================================
// 3. 历史会话：只读查看不触发恢复请求
// ============================================================

describe("T17 历史会话：只读查看无恢复请求", () => {
  it("打开归档详情只读消息；不自动 POST /session-open；恢复入口独立存在", async () => {
    const archived: ArchivedSession = {
      sessionId: "dead-t17",
      form: "cli",
      agentType: "claude",
      projectPath: "/tmp/proj-t17",
      projectName: "proj-验收",
      title: "历史验收",
      lastStatus: "idle",
      lastSeenAt: "2026-11-26T00:00:00Z",
    };
    const calls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = new URL(String(input), "http://localhost");
        calls.push(url.pathname);
        if (url.pathname.endsWith("/session-messages/guarded")) {
          return new Response(
            JSON.stringify({
              hostId: "board-test-host",
              messages: [{ seq: 1, role: "user", content: "历史只读消息", kind: "text", ts: 1 }],
              truncated: false,
            }),
            { status: 200 }
          );
        }
        return new Response("{}", { status: 404 });
      })
    );

    render(<ArchiveDetail session={archived} hostId="board-test-host" onBack={() => {}} />);
    expect(await screen.findByText("历史只读消息")).toBeTruthy();
    expect(screen.getByTestId("session-open")).toBeTruthy();
    // 只读查看：绝不自动发起恢复
    expect(calls.filter((path) => path.includes("/session-open/guarded"))).toHaveLength(0);
    expect(screen.queryByTestId("resume-status")).toBeNull();
  });
});

// ============================================================
// 4. 新建：只有精确身份才跳转
// ============================================================

function boardSession(overrides: Partial<Session> & Pick<Session, "id" | "agentType">): Session {
  return {
    projectName: "proj-验收",
    projectPath: "/tmp/proj-t17",
    title: null,
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-11-26T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

describe("T17 新建会话：精确上板身份才跳转", () => {
  it("done 未上板不跳；同名旧项不跳；精确 agentType+id 出现才跳且只跳一次", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-26T00:00:00Z"));
    interface StatusRoute {
      phase: string;
      detail: string | null;
      sessionId: string | null;
      spawnedPid: number | null;
    }
    const routes: { status: StatusRoute } = {
      status: { phase: "opening_terminal", detail: null, sessionId: null, spawnedPid: null },
    };
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes("/session-create/status")) {
          return new Response(JSON.stringify(routes.status), { status: 200 });
        }
        if (url.includes("/session-create")) {
          return new Response(JSON.stringify({ taskId: 7, hasActiveSession: false }), {
            status: 200,
          });
        }
        if (url.includes("/create-projects")) {
          return new Response(JSON.stringify({ projects: [] }), { status: 200 });
        }
        return new Response("{}", { status: 404 });
      })
    );
    const advance = async (ms: number) => {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    };
    const onOpenSession = vi.fn();
    const onClose = vi.fn();
    const view = render(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[]}
        hostName="JARVIS-Mac"
        hostId="board-test-host"
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    fireEvent.click(screen.getByTestId("create-tool-claude"));
    fireEvent.click(screen.getByTestId("create-manual-toggle"));
    fireEvent.change(screen.getByTestId("create-manual-input"), {
      target: { value: "/tmp/proj-t17" },
    });
    fireEvent.click(screen.getByTestId("create-submit"));
    fireEvent.click(screen.getByTestId("create-confirm"));
    await advance(0);

    // 进度完成但看板尚无该身份：不跳转
    routes.status = {
      phase: "done",
      detail: null,
      sessionId: "sess-new-t17",
      spawnedPid: 1,
      launchAttribution: "launch_marker_env",
    };
    await advance(2000);
    expect(screen.getByTestId("create-phase").textContent).toBe("完成");
    expect(onOpenSession).not.toHaveBeenCalled();

    // 同名但 id 不同的旧项：仍不跳
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "sess-old", agentType: "claude", projectName: "proj-验收" }),
        ]}
        hostName="JARVIS-Mac"
        hostId="board-test-host"
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).not.toHaveBeenCalled();

    // 精确身份（claude + sess-new-t17）出现 → 只跳一次并关闭
    view.rerender(
      <CreateSessionSheet
        enabledTools={new Set(["claude"])}
        installedTools={new Set(["claude", "codex", "kimi", "opencode"])}
        boardSessions={[
          boardSession({ id: "sess-old", agentType: "claude", projectName: "proj-验收" }),
          boardSession({ id: "sess-new-t17", agentType: "claude", projectName: "proj-验收" }),
        ]}
        hostName="JARVIS-Mac"
        hostId="board-test-host"
        onOpenSession={onOpenSession}
        onClose={onClose}
      />
    );
    await advance(0);
    expect(onOpenSession).toHaveBeenCalledTimes(1);
    expect(onOpenSession.mock.calls[0][0]).toMatchObject({
      id: "sess-new-t17",
      agentType: "claude",
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

// ============================================================
// 5. 问答骨架 / 原生插队 / 插队降级 / 回合未知与无证据折叠
// ============================================================

describe("T17 问答骨架：生产共享件 + 静态夹具，无答题链路", () => {
  it("单选圆形、多选方形、题号进度、逐题/跳题/只读导航与状态位都可观察", () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const onNext = vi.fn();
    const onSelect = vi.fn();

    render(
      <InteractiveCard
        tone="question"
        testId="acceptance-question-card"
        title="等待回答"
        pulsing={false}
      >
        <QuestionProgress current={2} total={3} />
        <QuestionChoiceRow
          index={0}
          label="选项 A"
          description="静态说明 A"
          marker="radio"
          checked={false}
          onClick={() => {}}
          testId="acceptance-choice-radio"
        />
        <QuestionChoiceRow
          index={1}
          label="选项 B"
          description="静态说明 B"
          marker="radio"
          checked
          onClick={() => {}}
          testId="acceptance-choice-radio-checked"
        />
        <QuestionChoiceRow
          index={0}
          label="多选 A"
          marker="checkbox"
          multiSelect
          checked
          onClick={() => {}}
          testId="acceptance-choice-checkbox"
        />
        <QuestionNavigation
          current={1}
          total={3}
          mode="host"
          onPrev={() => {}}
          onNext={onNext}
          prevTestId="acceptance-nav-prev"
          nextTestId="acceptance-nav-next"
        />
        <QuestionNavigation
          current={0}
          total={4}
          mode="steps"
          onSelect={onSelect}
          stepTestIdPrefix="acceptance-nav-step"
        />
        <QuestionNavigation current={1} total={3} readOnly testId="acceptance-nav-readonly" />
        <QuestionStatus tone="waiting" testId="acceptance-question-status">
          等待终端回执
        </QuestionStatus>
      </InteractiveCard>
    );

    // 选择标记形态来自真实组件（单选圆形 / 多选方形）
    expect(screen.getByTestId("acceptance-choice-radio-marker").dataset.marker).toBe("radio");
    expect(screen.getByTestId("acceptance-choice-checkbox-marker").dataset.marker).toBe("checkbox");
    expect(screen.getByTestId("acceptance-choice-radio-checked").getAttribute("aria-pressed")).toBe(
      "true"
    );
    // 题号进度用 progressbar 语义
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("2");
    // 逐题导航可点击；跳题模式渲染题号；只读历史没有任何按钮
    fireEvent.click(screen.getByTestId("acceptance-nav-next"));
    expect(onNext).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByTestId("acceptance-nav-step-2"));
    expect(onSelect).toHaveBeenCalledWith(2);
    expect(screen.getByTestId("acceptance-nav-readonly").querySelectorAll("button")).toHaveLength(
      0
    );
    expect(screen.getByTestId("acceptance-question-status").getAttribute("role")).toBe("status");
    // 静态骨架不接任何答题请求
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});

const pendingItem: QueuedMessageItem = {
  id: "q1",
  state: "pending",
  position: 1,
  preview: "待发消息",
};

describe("T17 队列插队：原生 steer 直达、降级路径先确认", () => {
  it("steer=native：点击即回调，不出现打断确认", () => {
    const onSteer = vi.fn();
    render(
      <QueuedMessageActions
        items={[pendingItem]}
        steer="native"
        running
        hasDraft={false}
        onSteer={onSteer}
      />
    );
    fireEvent.click(screen.getByTestId("queue-steer-q1"));
    expect(onSteer).toHaveBeenCalledTimes(1);
    expect(onSteer.mock.calls[0][0]).toMatchObject({ id: "q1" });
    expect(screen.queryByTestId("queue-confirm-q1")).toBeNull();
  });

  it("steer=interrupt：入口本身不派发，确认后才回调一次；unsupported 入口禁用", () => {
    const onSteer = vi.fn();
    const { rerender } = render(
      <QueuedMessageActions
        items={[pendingItem]}
        steer="interrupt"
        running
        hasDraft={false}
        onSteer={onSteer}
      />
    );
    fireEvent.click(screen.getByTestId("queue-steer-q1"));
    expect(screen.getByTestId("queue-confirm-q1").dataset.confirmAction).toBe("steer");
    expect(onSteer).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("queue-confirm-yes-q1"));
    expect(onSteer).toHaveBeenCalledTimes(1);

    rerender(
      <QueuedMessageActions
        items={[pendingItem]}
        steer="unsupported"
        running
        hasDraft={false}
        onSteer={onSteer}
      />
    );
    expect(screen.getByTestId("queue-steer-q1")).toBeDisabled();
  });
});

function foldMessage(overrides: {
  seq: number;
  kind: string;
  content: string;
  turnId?: string;
  turnStatus?: string;
}) {
  return {
    seq: overrides.seq,
    role: overrides.kind === "user" ? "user" : "assistant",
    kind: overrides.kind,
    ts: 1,
    content: overrides.content,
    collapsed: true,
    turnId: overrides.turnId,
    turnStatus: overrides.turnStatus,
  };
}

describe("T17 回合折叠：未知身份与无证据一律降级为逐条", () => {
  it("缺 turnId：不产生外层执行段，过程条目保留逐工具折叠", () => {
    const messages = [
      foldMessage({ seq: 0, kind: "user", content: "用户消息" }),
      foldMessage({ seq: 1, kind: "thinking", content: "思考正文" }),
      foldMessage({ seq: 2, kind: "tool-call", content: "工具正文" }),
      foldMessage({ seq: 3, kind: "assistant", content: "最终正文" }),
    ];
    const view = render(
      <TurnActivityGroup
        sessionId="sess-t17"
        messages={messages}
        renderBody={(message) => <p>{message.content}</p>}
      />
    );
    expect(view.container.querySelectorAll("[data-turn-id]")).toHaveLength(0);
    // 过程条目仍有逐工具折叠：默认收起，点击展开
    expect(screen.queryByText("思考正文")).toBeNull();
    fireEvent.click(screen.getByTestId("turn-activity-message-toggle-1"));
    expect(screen.getByText("思考正文")).toBeTruthy();
  });

  it("有 turnId 但可见窗口不是回合起点（缺 user 锚）→ 不折叠，不用连续条目猜回合", () => {
    const messages = [
      foldMessage({
        seq: 0,
        kind: "thinking",
        content: "窗口中部思考",
        turnId: "turn-x",
        turnStatus: "completed",
      }),
      foldMessage({
        seq: 1,
        kind: "tool-call",
        content: "窗口中部工具",
        turnId: "turn-x",
        turnStatus: "completed",
      }),
    ];
    const view = render(
      <TurnActivityGroup
        sessionId="sess-t17"
        messages={messages}
        renderBody={(message) => <p>{message.content}</p>}
      />
    );
    expect(view.container.querySelectorAll("[data-turn-id]")).toHaveLength(0);
    // 即使状态是 completed，也不显示「已工作」摘要（无回合起点证据不启用外层）
    expect(screen.queryByText(/已工作/)).toBeNull();
    expect(screen.getByTestId("turn-activity-message-toggle-0")).toBeTruthy();
    expect(screen.getByTestId("turn-activity-message-toggle-1")).toBeTruthy();
  });
});

// ============================================================
// 6. 开发组件样板：四个区块 + 生产入口隔离
// ============================================================

describe("T17 开发组件样板", () => {
  it("样板区块复用生产组件/样例（表面样例复用生产 CSS），且自身不发任何 API 请求", () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const view = render(<RemoteUiGallery />);

    expect(screen.getByTestId("gallery-surfaces")).toBeTruthy();
    expect(view.container.querySelector("#remote-ui-gallery")).toBeTruthy();
    // 表面角色来自 SurfaceExamples（dev 样例，只复用生产 mobile.css 类）
    expect(screen.getByTestId("gallery-surfaces").querySelector(".surface-board")).toBeTruthy();
    // 发送主位四态 + 队列逐项动作
    expect(screen.getByTestId("gallery-composer")).toBeTruthy();
    expect(screen.getByTestId("dev-primary-idle-empty")).toBeDisabled();
    expect(screen.getByTestId("queue-item-pending-a")).toBeTruthy();
    // §8.5 追加：发送在途、原生插队、逐回合接力
    expect(screen.getByTestId("gallery-composer-states")).toBeTruthy();
    expect(screen.getByTestId("gallery-primary-sending").textContent).toContain("发送中");
    expect(screen.getByTestId("gallery-native-steer").textContent).toContain("原生插队");
    expect(screen.getByTestId("gallery-relay-sample").textContent).toContain("队首");
    // 接力发生在回合自然结束后：此时没有可插队的当前回合
    expect(screen.getByTestId("queue-steer-gallery-relay-next")).toBeDisabled();
    // 问答骨架 + §8.5 追加：自由作答、Review/确认、失败、未知、成功
    expect(screen.getByTestId("gallery-questions")).toBeTruthy();
    expect(screen.getByTestId("gallery-question-single")).toBeTruthy();
    expect(screen.getByTestId("gallery-choice-radio-marker").dataset.marker).toBe("radio");
    expect(screen.getByTestId("gallery-choice-checkbox-marker").dataset.marker).toBe("checkbox");
    expect(screen.getByTestId("gallery-question-readonly")).toBeTruthy();
    expect(screen.getByTestId("gallery-question-freetext-input")).toBeTruthy();
    expect(screen.getByTestId("gallery-question-freetext-send")).toBeTruthy();
    expect(screen.getByTestId("gallery-question-composition-note").textContent).toContain(
      "组合样例"
    );
    expect(screen.getByTestId("gallery-review-submit")).toBeTruthy();
    expect(screen.getByTestId("gallery-review-back")).toBeTruthy();
    expect(screen.getByTestId("gallery-review-cancel")).toBeTruthy();
    expect(screen.getByTestId("gallery-question-failure-status").dataset.tone).toBe("error");
    expect(screen.getByTestId("gallery-question-unknown-status").dataset.tone).toBe("warning");
    expect(screen.getByTestId("gallery-question-success-status").dataset.tone).toBe("success");
    // 回合活动样例明确标注合成
    expect(screen.getByTestId("gallery-turn-activity")).toBeTruthy();
    expect(screen.getByTestId("turn-activity-synthetic-badge")).toBeTruthy();
    // 样板不接 API
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("样板文案中英键集一致且无空值（dev-only 文案不走全局 locale）", () => {
    expect(Object.keys(GALLERY_COPY.en).sort()).toEqual(Object.keys(GALLERY_COPY.zh).sort());
    for (const copy of [GALLERY_COPY.zh, GALLERY_COPY.en]) {
      for (const value of Object.values(copy)) expect(value.trim()).not.toBe("");
    }
  });

  it("生产移动入口与生产 HTML 不引用样板；样板不进入 build:mobile 输入", () => {
    const root = resolve(__dirname, "../..");
    const main = readFileSync(resolve(root, "src/mobile/main.tsx"), "utf8");
    const app = readFileSync(resolve(root, "src/mobile/App.tsx"), "utf8");
    const html = readFileSync(resolve(root, "mobile.html"), "utf8");
    const mobileConfig = readFileSync(resolve(root, "vite.config.mobile.ts"), "utf8");
    for (const source of [main, app]) {
      expect(source).not.toContain("RemoteUiGallery");
      expect(source).not.toMatch(/\/dev\/gallery/);
    }
    expect(html).toContain('src="/src/mobile/main.tsx"');
    expect(mobileConfig).toContain('path.resolve(__dirname, "mobile.html")');
    expect(mobileConfig).not.toContain("gallery");
  });
});
