import { describe, expect, it } from "vitest";
import {
  DEFAULT_BOARD_VIEW,
  normalizeProjectPath,
  projectBoardView,
  projectGroupLabel,
  sessionIdentityKey,
  type BoardView,
  type BoardViewLabels,
  type BoardViewMode,
} from "@/mobile/board-view";
import type { Session } from "@/types/session";

// 会话夹具：仅 board-view 消费的字段有语义，其余给合法默认值
function makeSession(
  overrides: Partial<Session> & Pick<Session, "id" | "agentType" | "lastActivityAt">
): Session {
  return {
    projectName: "proj",
    projectPath: "/tmp/proj",
    title: null,
    gitBranch: null,
    githubUrl: null,
    status: "idle",
    lastMessage: null,
    lastMessageRole: null,
    lastMessageSubagentReport: false,
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
    flapFromSubagentActivity: false,
    ...overrides,
  };
}

// 任务书夹具：旧等待 A、新空闲 B、同目录跨工具 C（路径带尾斜杠）、
// 同名异目录 D、无有效路径 E。输入顺序故意打乱，排序必须真正发生。
const A = makeSession({
  id: "a",
  agentType: "claude",
  status: "waiting",
  lastActivityAt: "2026-11-20T10:00:00Z",
  projectName: "alpha",
  projectPath: "/work/alpha",
  title: "Old waiting A",
});
const B = makeSession({
  id: "b",
  agentType: "codex",
  status: "idle",
  lastActivityAt: "2026-11-20T12:00:00Z",
  projectName: "beta",
  projectPath: "/work/beta",
  title: "New idle B",
});
const C = makeSession({
  id: "c",
  agentType: "codex",
  status: "idle",
  lastActivityAt: "2026-11-20T11:00:00Z",
  projectName: "alpha",
  projectPath: "/work/alpha/",
  title: "Same dir C",
});
const D = makeSession({
  id: "d",
  agentType: "opencode",
  status: "idle",
  lastActivityAt: "2026-11-20T09:00:00Z",
  projectName: "alpha",
  projectPath: "/other/alpha",
  title: "Same name D",
});
const E = makeSession({
  id: "e",
  agentType: "kimi",
  status: "waiting",
  lastActivityAt: "2026-11-20T08:00:00Z",
  projectName: "misc",
  projectPath: "   ",
  title: "No valid path E",
});
const FIXTURES: Session[] = [B, D, A, E, C];

// 投影不读 i18n：显示文案由调用方传入（Board 侧传当前语言的「未归类」）
const LABELS: BoardViewLabels = { ungrouped: "未归类" };

function project(sessions: Session[], viewMode: BoardViewMode): BoardView {
  return projectBoardView(sessions, viewMode, LABELS);
}

function mode(
  sort: BoardViewMode["sort"],
  density: BoardViewMode["density"] = "full"
): BoardViewMode {
  return { sort, density };
}

/** 按渲染顺序摊平所有组的会话 key（去重与顺序断言共用） */
function flatKeys(view: BoardView): string[] {
  return view.sections.flatMap((section) => section.sessions.map(sessionIdentityKey));
}

function flatIds(view: BoardView): string[] {
  return view.sections.flatMap((section) => section.sessions.map((session) => session.id));
}

describe("board-view 默认值与稳定身份", () => {
  it("首次默认：按时间 + 完整卡片", () => {
    expect(DEFAULT_BOARD_VIEW).toEqual({ sort: "time", density: "full" });
  });

  it("稳定会话身份 = `${agentType}:${id}`（id 只在工具内唯一）", () => {
    expect(sessionIdentityKey({ agentType: "claude", id: "a" })).toBe("claude:a");
    expect(sessionIdentityKey({ agentType: "codex", id: "a" })).toBe("codex:a");
  });
});

describe("board-view 时间排序", () => {
  it("严格按 lastActivityAt 降序：较新的空闲 B 排在较旧的等待 A 之前", () => {
    const view = project(FIXTURES, mode("time"));
    expect(flatIds(view)).toEqual(["b", "c", "a", "d", "e"]);
    expect(view.sections).toHaveLength(1);
    expect(view.sections[0].label).toBeNull();
    expect(view.sections[0].projectPath).toBeNull();
    expect(view.sessionCount).toBe(5);
    expect(view.density).toBe("full");
    // 不分组，但仍保留原 Session 对象（渲染用同一份数据）
    expect(view.sections[0].sessions[0]).toBe(B);
  });

  it("时间戳无效的会话排在本排序范围末尾（同无效按稳定身份升序）", () => {
    const newValid = makeSession({
      id: "new-valid",
      agentType: "codex",
      lastActivityAt: "2026-11-21T12:00:00Z",
    });
    const oldValid = makeSession({
      id: "old-valid",
      agentType: "claude",
      lastActivityAt: "2026-11-21T08:00:00Z",
    });
    const badZ = makeSession({ id: "bad-z", agentType: "claude", lastActivityAt: "not-a-date" });
    const badA = makeSession({ id: "bad-a", agentType: "codex", lastActivityAt: "" });
    const view = project([badA, oldValid, badZ, newValid], mode("time"));
    expect(flatKeys(view)).toEqual([
      "codex:new-valid",
      "claude:old-valid",
      "claude:bad-z",
      "codex:bad-a",
    ]);
  });

  it("时间相同按稳定身份升序（输入顺序不影响结果）", () => {
    const t = "2026-11-21T00:00:00Z";
    const claudeZ = makeSession({ id: "z", agentType: "claude", lastActivityAt: t });
    const codexA = makeSession({ id: "a", agentType: "codex", lastActivityAt: t });
    const claudeA = makeSession({ id: "a", agentType: "claude", lastActivityAt: t });
    const view = project([codexA, claudeZ, claudeA], mode("time"));
    expect(flatKeys(view)).toEqual(["claude:a", "claude:z", "codex:a"]);
  });
});

describe("board-view 状态排序", () => {
  it("等待优先于运行与空闲：旧的等待 A 排在新的空闲 B 之前", () => {
    const view = project(FIXTURES, mode("status"));
    // 等待：A(10:00) → E(08:00)；空闲：B(12:00) → C(11:00) → D(09:00)
    expect(flatIds(view)).toEqual(["a", "e", "b", "c", "d"]);
    expect(view.sections).toHaveLength(1);
    expect(view.sections[0].label).toBeNull();
  });

  it("无效时间排在同优先级范围末尾，不越过更低优先级", () => {
    const waitingValid = makeSession({
      id: "w-valid",
      agentType: "claude",
      status: "waiting",
      lastActivityAt: "2026-11-21T05:00:00Z",
    });
    const waitingInvalid = makeSession({
      id: "w-invalid",
      agentType: "claude",
      status: "waiting",
      lastActivityAt: "invalid",
    });
    const idleValid = makeSession({
      id: "i-valid",
      agentType: "codex",
      status: "idle",
      lastActivityAt: "2026-11-21T12:00:00Z",
    });
    const idleInvalid = makeSession({
      id: "i-invalid",
      agentType: "codex",
      status: "idle",
      lastActivityAt: "invalid",
    });
    const view = project([idleInvalid, idleValid, waitingInvalid, waitingValid], mode("status"));
    expect(flatIds(view)).toEqual(["w-valid", "w-invalid", "i-valid", "i-invalid"]);
  });
});

describe("board-view 项目分组", () => {
  it("按归一化完整目录分组：同目录跨工具 C 与 A 同组，同名异目录 D 独立成组", () => {
    const view = project(FIXTURES, mode("project"));
    expect(view.sections.map((section) => section.projectPath)).toEqual([
      "/work/beta",
      "/work/alpha",
      "/other/alpha",
      null,
    ]);
    // 组标题取目录末段；两组都可叫 alpha，但 key（完整目录）不同
    expect(view.sections.map((section) => section.label)).toEqual([
      "beta",
      "alpha",
      "alpha",
      "未归类",
    ]);
    // 同名组必须可区分：两个 alpha 组标记 collision，渲染层补完整路径
    expect(view.sections.map((section) => section.labelCollision)).toEqual([
      false,
      true,
      true,
      false,
    ]);
    // 组按组内最新活动降序：B(12:00) → alpha 组(11:00) → D(09:00) → 未归类
    expect(view.sections[1].sessions.map((session) => session.id)).toEqual(["c", "a"]);
    expect(view.sections[2].sessions.map((session) => session.id)).toEqual(["d"]);
    // 未归类恒在最后
    expect(view.sections[3].sessions.map((session) => session.id)).toEqual(["e"]);
    expect(flatIds(view)).toEqual(["b", "c", "a", "d", "e"]);
  });

  it("labels 由调用方提供：投影本身不依赖当前语言", () => {
    const view = projectBoardView(FIXTURES, mode("project"), { ungrouped: "No project" });
    expect(view.sections[3].label).toBe("No project");
  });

  it("无效项目路径（空白 / 点号）合并为一个「未归类」组，即使其活动时间最新也排最后", () => {
    const blank = makeSession({
      id: "blank",
      agentType: "claude",
      lastActivityAt: "2026-11-21T20:00:00Z",
      projectPath: "   ",
    });
    const dot = makeSession({
      id: "dot",
      agentType: "codex",
      lastActivityAt: "2026-11-21T19:00:00Z",
      projectPath: ".",
    });
    const older = makeSession({
      id: "older",
      agentType: "kimi",
      lastActivityAt: "2026-11-21T08:00:00Z",
      projectPath: "/work/older",
      projectName: "older",
    });
    const view = project([blank, dot, older], mode("project"));
    expect(view.sections.map((section) => section.projectPath)).toEqual(["/work/older", null]);
    const ungrouped = view.sections[1];
    expect(ungrouped.label).toBe("未归类");
    // 未归类组内仍按时间倒序
    expect(ungrouped.sessions.map((session) => session.id)).toEqual(["blank", "dot"]);
  });

  it("组间最新活动相同按完整目录键升序；组内最新活动无效的组排在有效组之后", () => {
    const alpha = makeSession({
      id: "alpha",
      agentType: "claude",
      lastActivityAt: "2026-11-21T10:00:00Z",
      projectPath: "/work/alpha",
      projectName: "alpha",
    });
    const zeta = makeSession({
      id: "zeta",
      agentType: "claude",
      lastActivityAt: "2026-11-21T10:00:00Z",
      projectPath: "/work/zeta",
      projectName: "zeta",
    });
    const bad = makeSession({
      id: "bad",
      agentType: "claude",
      lastActivityAt: "broken",
      projectPath: "/work/bad",
      projectName: "bad",
    });
    const view = project([zeta, bad, alpha], mode("project"));
    expect(view.sections.map((section) => section.projectPath)).toEqual([
      "/work/alpha",
      "/work/zeta",
      "/work/bad",
    ]);
    expect(view.sections.map((section) => section.latestActivityMs)).toEqual([
      Date.parse(alpha.lastActivityAt),
      Date.parse(zeta.lastActivityAt),
      null,
    ]);
  });

  it("组内始终按最近活动倒序（与当前排序无关）", () => {
    const waitingOld = makeSession({
      id: "waiting-old",
      agentType: "claude",
      status: "waiting",
      lastActivityAt: "2026-11-21T08:00:00Z",
      projectPath: "/work/shared",
    });
    const idleNew = makeSession({
      id: "idle-new",
      agentType: "codex",
      status: "idle",
      lastActivityAt: "2026-11-21T12:00:00Z",
      projectPath: "/work/shared",
    });
    const view = project([waitingOld, idleNew], mode("project"));
    expect(view.sections[0].sessions.map((session) => session.id)).toEqual([
      "idle-new",
      "waiting-old",
    ]);
  });
});

describe("board-view 归一化与不变量", () => {
  it("路径归一化：去首尾空白、尾斜杠与反斜杠；空白与点号无效", () => {
    expect(normalizeProjectPath("  /work/alpha/  ")).toBe("/work/alpha");
    expect(normalizeProjectPath("/work/alpha///")).toBe("/work/alpha");
    expect(normalizeProjectPath("C:\\work\\alpha")).toBe("C:/work/alpha");
    expect(normalizeProjectPath("")).toBeNull();
    expect(normalizeProjectPath("   ")).toBeNull();
    expect(normalizeProjectPath(".")).toBeNull();
    expect(normalizeProjectPath("./")).toBeNull();
    expect(normalizeProjectPath(null)).toBeNull();
    expect(normalizeProjectPath(undefined)).toBeNull();
  });

  it("组标题取末段；末段为空时回落 projectName", () => {
    expect(projectGroupLabel("/work/alpha", "alpha")).toBe("alpha");
    expect(projectGroupLabel("/", "fallback")).toBe("fallback");
  });

  it("六种视图均不重不漏：摊平后 key 唯一且与输入一致", () => {
    const expected = new Set(FIXTURES.map(sessionIdentityKey));
    for (const sort of ["time", "project", "status"] as const) {
      for (const density of ["full", "compact"] as const) {
        const view = project(FIXTURES, { sort, density });
        const keys = flatKeys(view);
        expect(view.density).toBe(density);
        expect(keys).toHaveLength(FIXTURES.length);
        expect(new Set(keys).size).toBe(FIXTURES.length);
        expect(new Set(keys)).toEqual(expected);
      }
    }
  });

  it("不改入参：输入顺序、对象引用与 lastActivityAt 原样保留", () => {
    const inputOrder = [...FIXTURES];
    const times = FIXTURES.map((session) => session.lastActivityAt);
    for (const sort of ["time", "project", "status"] as const) {
      project(FIXTURES, mode(sort));
    }
    expect(FIXTURES.map((session) => session.id)).toEqual(inputOrder.map((session) => session.id));
    expect(FIXTURES.map((session) => session.lastActivityAt)).toEqual(times);
    const view = project(FIXTURES, mode("time"));
    expect(view.sections[0].sessions[0]).toBe(B);
    expect(view.sections[0].sessions[0].lastActivityAt).toBe(B.lastActivityAt);
  });
});
