import { describe, expect, it } from "vitest";
import {
  BOARD_PREFERENCES_STORAGE_KEY,
  BOARD_PREFERENCES_VERSION,
  boardHostFingerprint,
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  isSessionPinned,
  isValidHostIdentity,
  loadBoardPreferences,
  moveProjectGroupRelativeTo,
  moveProjectGroupTo,
  saveBoardPreferenceOperation,
  saveBoardPreferences,
  togglePinnedSession,
  type BoardPreferences,
  type BoardPreferencesStorage,
} from "@/mobile/board-preferences";
import {
  DEFAULT_BOARD_VIEW,
  projectBoardView,
  sessionIdentityKey,
  type BoardView,
  type BoardViewLabels,
  type BoardViewMode,
} from "@/mobile/board-view";
import { filterByAgent } from "@/mobile/board-logic";
import type { Session } from "@/types/session";

// 会话夹具：仅看板投影消费的字段有语义，其余给合法默认值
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

const LABELS: BoardViewLabels = { ungrouped: "未归类" };

function mode(sort: BoardViewMode["sort"], density: BoardViewMode["density"] = "full") {
  return { sort, density } as const;
}

function view(
  sessions: Session[],
  viewMode: BoardViewMode,
  options: Parameters<typeof projectBoardView>[3] = {}
): BoardView {
  return projectBoardView(sessions, viewMode, LABELS, options);
}

/** 摊平置顶区 + 主体区（用于唯一性与完整覆盖断言） */
function flatKeys(projection: BoardView): string[] {
  const pinned = projection.pinned?.sessions.map(sessionIdentityKey) ?? [];
  return [...pinned, ...projection.sections.flatMap((s) => s.sessions.map(sessionIdentityKey))];
}

function bodyKeys(projection: BoardView): string[] {
  return projection.sections.flatMap((section) => section.sessions.map((session) => session.id));
}

interface MemoryStorage extends BoardPreferencesStorage {
  read(key: string): string | null;
  snapshot(): Record<string, string>;
}

function memoryStorage(initial: Record<string, string> = {}): MemoryStorage {
  const values = new Map(Object.entries(initial));
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
    removeItem: (key) => {
      values.delete(key);
    },
    removeItem: (key) => {
      values.delete(key);
    },
    get length() {
      return values.size;
    },
    key: (index) => [...values.keys()][index] ?? null,
    read: (key) => values.get(key) ?? null,
    snapshot: () => Object.fromEntries(values),
  };
}

const HOST = "host-jarvis-mac-a1b2";
const OTHER_HOST = "host-other-box";
const HOST_SLOT = boardPreferencesStorageKey(HOST);
const OTHER_SLOT = boardPreferencesStorageKey(OTHER_HOST);

function prefsWith(overrides: Partial<BoardPreferences>): BoardPreferences {
  return { ...createDefaultBoardPreferences(HOST), ...overrides };
}

describe("board-preferences 版本化载荷与存储", () => {
  it("默认载荷：version=1、view 默认时间+完整、pinned/projectOrder 为空", () => {
    const defaults = createDefaultBoardPreferences(HOST);
    expect(defaults).toEqual({
      version: BOARD_PREFERENCES_VERSION,
      hostFingerprint: HOST,
      view: DEFAULT_BOARD_VIEW,
      pinned: {},
      projectOrder: [],
    });
    expect(BOARD_PREFERENCES_STORAGE_KEY).toBe("tuvis.mobile.board-prefs.v1");
  });

  it("槽位键按主机指纹隔离且可逆（encodeURIComponent 保护 | 等字符）", () => {
    expect(HOST_SLOT).toBe(`tuvis.mobile.board-prefs.v1:${encodeURIComponent(HOST)}`);
    expect(OTHER_SLOT).not.toBe(HOST_SLOT);
    expect(decodeURIComponent(HOST_SLOT.split(":").slice(1).join(":"))).toBe(HOST);
  });

  // **C04 / R05（架构师方案 A）**：指纹**只认** hostId，不再回退 name|platform。
  // 旧契约（同名同平台可当同一台主机）会直接违反「B Session 不写 A 槽位」。
  it("主机指纹 = 稳定 hostId；缺失即未确认（绝不回退 name|platform）", () => {
    expect(boardHostFingerprint({ hostId: "host-a", name: "JARVIS-Mac", platform: "macos" })).toBe(
      "host-a"
    );
    // 同名同平台、不同 hostId → 不同主机
    expect(boardHostFingerprint({ hostId: "host-b", name: "JARVIS-Mac", platform: "macos" })).toBe(
      "host-b"
    );
    // 同 hostId、改名/换 bootId → 仍是同一台
    expect(boardHostFingerprint({ hostId: "host-a", name: "RENAMED", platform: "linux" })).toBe(
      "host-a"
    );
    // 缺失/空/空白 → 未确认
    expect(boardHostFingerprint({ name: "JARVIS-Mac", platform: "macos" })).toBe("");
    expect(boardHostFingerprint({ hostId: null, name: "JARVIS-Mac", platform: "macos" })).toBe("");
    expect(boardHostFingerprint({ hostId: "   ", name: "JARVIS-Mac", platform: "macos" })).toBe("");
  });

  it("C04：空指纹不得写偏好槽位（零落盘）", () => {
    const storage = memoryStorage();
    expect(
      saveBoardPreferences(
        "",
        { ...createDefaultBoardPreferences(""), hostFingerprint: "" },
        storage
      )
    ).toBe(false);
    expect(boardPreferencesStorageKey("")).not.toContain("undefined");
    expect(storage.length).toBe(0);
  });

  it("F05 修复轮 1：host.name/platform 必须非空才确认身份", () => {
    expect(isValidHostIdentity({ name: "JARVIS-Mac", platform: "macos" })).toBe(true);
    expect(isValidHostIdentity({ name: "", platform: "macos" })).toBe(false);
    expect(isValidHostIdentity({ name: "   ", platform: "macos" })).toBe(false);
    expect(isValidHostIdentity({ name: "JARVIS-Mac", platform: "" })).toBe(false);
    expect(isValidHostIdentity({ name: "JARVIS-Mac" })).toBe(false);
    expect(isValidHostIdentity(null)).toBe(false);
    expect(isValidHostIdentity(undefined)).toBe(false);
  });

  it("保存后按 key 落 JSON：字段齐全、项目路径归一化并去重", () => {
    const storage = memoryStorage();
    const prefs = prefsWith({
      view: { sort: "project", density: "compact" },
      pinned: { "claude:a": 1700000000000 },
      projectOrder: [" /work/alpha/ ", "/work/alpha", "/work/beta", "   "],
    });
    expect(saveBoardPreferences(HOST, prefs, storage)).toBe(true);

    const raw = storage.read(HOST_SLOT);
    expect(raw).not.toBeNull();
    const parsed = JSON.parse(raw as string) as BoardPreferences;
    expect(parsed.version).toBe(1);
    expect(parsed.hostFingerprint).toBe(HOST);
    expect(parsed.view).toEqual({ sort: "project", density: "compact" });
    expect(parsed.pinned).toEqual({ "claude:a": 1700000000000 });
    expect(parsed.projectOrder).toEqual(["/work/alpha", "/work/beta"]);
    // 其它指纹的槽位不产生记录
    expect(storage.read(OTHER_SLOT)).toBeNull();
  });

  it("读回后保留全部字段；非法置顶值被剔除、非法版本按无记录处理", () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      HOST,
      prefsWith({ pinned: { "claude:a": 1 }, projectOrder: ["/work/alpha"] }),
      storage
    );
    const loaded = loadBoardPreferences(HOST, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences.pinned).toEqual({ "claude:a": 1 });
    expect(loaded.preferences.projectOrder).toEqual(["/work/alpha"]);

    storage.setItem(
      HOST_SLOT,
      JSON.stringify({
        version: 2,
        hostFingerprint: HOST,
        view: { sort: "status", density: "compact" },
        pinned: {},
        projectOrder: [],
      })
    );
    const legacy = loadBoardPreferences(HOST, storage);
    expect(legacy.canPersist).toBe(true);
    expect(legacy.preferences.view).toEqual(DEFAULT_BOARD_VIEW);

    storage.setItem(
      HOST_SLOT,
      JSON.stringify({
        version: 1,
        hostFingerprint: HOST,
        view: { sort: "time", density: "full" },
        pinned: { "claude:a": "not-a-number", "codex:b": 42 },
        projectOrder: ["/work/alpha"],
      })
    );
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({ "codex:b": 42 });
  });
});

describe("置顶投影：三种排序 × 两种密度", () => {
  const PINNED = { "claude:a": 1000, "codex:b": 2000 };

  it("置顶会话只在置顶区出现一次，区外主体去除；六种呈现一致", () => {
    for (const sort of ["time", "project", "status"] as const) {
      for (const density of ["full", "compact"] as const) {
        const projection = view(FIXTURES, mode(sort, density), { pinned: PINNED });
        expect(projection.pinned).not.toBeNull();
        // 区内按置顶时间倒序：B(2000) → A(1000)
        expect(projection.pinned?.sessions.map((s) => s.id)).toEqual(["b", "a"]);
        // 主体区不得再出现置顶会话（逐项断言，避免弱匹配）
        const body = bodyKeys(projection);
        expect(body).not.toContain("b");
        expect(body).not.toContain("a");
        // 不重不漏：置顶 + 主体 = 输入全集
        const keys = flatKeys(projection);
        expect(keys).toHaveLength(FIXTURES.length);
        expect(new Set(keys).size).toBe(FIXTURES.length);
        expect(projection.sessionCount).toBe(FIXTURES.length);
      }
    }
  });

  it("活动时间与状态变化不改变置顶区内顺序（仍按置顶时间）", () => {
    const mutated = FIXTURES.map((session) => {
      if (session.id === "a") {
        return {
          ...session,
          status: "processing" as const,
          lastActivityAt: "2026-11-21T23:59:00Z",
        };
      }
      if (session.id === "b") {
        return { ...session, status: "waiting" as const, lastActivityAt: "2026-01-01T00:00:00Z" };
      }
      return session;
    });
    for (const sort of ["time", "project", "status"] as const) {
      const projection = view(mutated, mode(sort), { pinned: PINNED });
      expect(projection.pinned?.sessions.map((s) => s.id)).toEqual(["b", "a"]);
    }
  });

  it("取消置顶后立即回到正常排序位置", () => {
    // 只留 B 置顶：A 回到时间排序主体（C 11:00 → A 10:00 → D 09:00 → E 08:00）
    const projection = view(FIXTURES, mode("time"), { pinned: { "codex:b": 2000 } });
    expect(projection.pinned?.sessions.map((s) => s.id)).toEqual(["b"]);
    expect(bodyKeys(projection)).toEqual(["c", "a", "d", "e"]);

    // 全部取消：置顶区不渲染，回到 T03 原排序
    const unpinned = view(FIXTURES, mode("time"));
    expect(unpinned.pinned).toBeNull();
    expect(bodyKeys(unpinned)).toEqual(["b", "c", "a", "d", "e"]);
  });

  it("项目排序：整组会话都置顶时该组从主体消失，置顶区位于项目组之外", () => {
    // B 是 beta 组唯一会话 → beta 组整体进入置顶区
    const projection = view(FIXTURES, mode("project"), { pinned: { "codex:b": 2000 } });
    expect(projection.pinned?.sessions.map((s) => s.id)).toEqual(["b"]);
    expect(projection.sections.some((section) => section.projectPath === "/work/beta")).toBe(false);
    expect(projection.sections.map((section) => section.projectPath)).toEqual([
      "/work/alpha",
      "/other/alpha",
      null,
    ]);
  });
});

describe("置顶记录与筛选/暂时缺失", () => {
  it("工具筛选排除置顶会话时不丢置顶记录，筛选回全量后恢复置顶", () => {
    const prefs = prefsWith({ pinned: { "claude:a": 1000 } });
    const codexOnly = filterByAgent(FIXTURES, "codex");
    const filtered = view(codexOnly, mode("time"), { pinned: prefs.pinned });
    expect(filtered.pinned).toBeNull();
    expect(bodyKeys(filtered)).not.toContain("a");
    // 记录本身未被删除（纯函数不改入参）
    expect(prefs.pinned).toEqual({ "claude:a": 1000 });

    const restored = view(FIXTURES, mode("time"), { pinned: prefs.pinned });
    expect(restored.pinned?.sessions.map((s) => s.id)).toEqual(["a"]);
  });

  it("暂时离线/快照缺失不删除置顶记录；重新出现后仍置顶", () => {
    const prefs = prefsWith({ pinned: { "claude:a": 1000 } });
    const withoutA = FIXTURES.filter((session) => session.id !== "a");
    const missing = view(withoutA, mode("time"), { pinned: prefs.pinned });
    expect(missing.pinned).toBeNull();
    // 存储层往返也不会清理「当前快照里不存在」的置顶
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefs, storage);
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({ "claude:a": 1000 });

    const reappeared = view(FIXTURES, mode("time"), {
      pinned: loadBoardPreferences(HOST, storage).preferences.pinned,
    });
    expect(reappeared.pinned?.sessions.map((s) => s.id)).toEqual(["a"]);
  });

  it("置顶开关是纯函数：置顶写入 inspection 时间，再点取消并返回新记录", () => {
    const first = togglePinnedSession({}, A, 1234);
    expect(first).toEqual({ "claude:a": 1234 });
    expect(isSessionPinned(first, A)).toBe(true);
    expect(isSessionPinned(first, B)).toBe(false);
    const second = togglePinnedSession(first, A, 5678);
    expect(second).toEqual({});
    // 入参未被修改
    expect(first).toEqual({ "claude:a": 1234 });
  });
});

describe("项目手动组序", () => {
  it("保存后按顺序重排：未保存的新组排在已保存组之后，未归类恒最后", () => {
    const saved = view(FIXTURES, mode("project"), {
      projectOrder: ["/other/alpha", "/work/alpha"],
    });
    expect(saved.sections.map((section) => section.projectPath)).toEqual([
      "/other/alpha",
      "/work/alpha",
      "/work/beta",
      null,
    ]);

    // 新组（活动时间最新）也不得插到已保存组之前
    const zeta = makeSession({
      id: "z",
      agentType: "claude",
      lastActivityAt: "2026-11-22T00:00:00Z",
      projectPath: "/work/zeta",
      projectName: "zeta",
    });
    const withNew = view([...FIXTURES, zeta], mode("project"), {
      projectOrder: ["/work/alpha"],
    });
    expect(withNew.sections.map((section) => section.projectPath)).toEqual([
      "/work/alpha",
      "/work/zeta",
      "/work/beta",
      "/other/alpha",
      null,
    ]);
  });

  it("切换工具筛选保持已保存组的相对顺序；刷新后从存储恢复", () => {
    const prefs = prefsWith({
      view: { sort: "project", density: "full" },
      projectOrder: ["/other/alpha", "/work/alpha", "/work/beta"],
    });
    const codexOnly = filterByAgent(FIXTURES, "codex"); // B(/work/beta) + C(/work/alpha)
    const filtered = view(codexOnly, mode("project"), { projectOrder: prefs.projectOrder });
    expect(filtered.sections.map((section) => section.projectPath)).toEqual([
      "/work/alpha",
      "/work/beta",
    ]);

    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefs, storage);
    const reloaded = loadBoardPreferences(HOST, storage);
    const afterReload = view(FIXTURES, reloaded.preferences.view, {
      projectOrder: reloaded.preferences.projectOrder,
    });
    expect(afterReload.sections.map((section) => section.projectPath)).toEqual([
      "/other/alpha",
      "/work/alpha",
      "/work/beta",
      null,
    ]);
  });

  it("移动整组：按可见邻居换位，未显示组保持既有相对位置", () => {
    expect(
      moveProjectGroupTo(
        [],
        ["/work/beta", "/work/alpha", "/other/alpha"],
        "/other/alpha",
        "/work/beta"
      )
    ).toEqual(["/other/alpha", "/work/beta", "/work/alpha"]);

    // B 组当前被筛选隐藏，仍在完整顺序中保留原槽位
    expect(moveProjectGroupTo(["/a", "/b", "/c"], ["/a", "/c"], "/c", "/a")).toEqual([
      "/c",
      "/a",
      "/b",
    ]);
    expect(moveProjectGroupTo(["/a", "/b", "/c", "/d"], ["/a", "/c", "/d"], "/d", "/c")).toEqual([
      "/a",
      "/b",
      "/d",
      "/c",
    ]);

    // 新组首次移动时并入完整顺序
    expect(moveProjectGroupTo(["/a"], ["/a", "/b"], "/b", "/a")).toEqual(["/b", "/a"]);
    // 目标不可见/原地移动：不产生新顺序
    expect(moveProjectGroupTo(["/a", "/b"], ["/a", "/b"], "/a", "/missing")).toEqual(["/a", "/b"]);
    expect(moveProjectGroupTo(["/a", "/b"], ["/a", "/b"], "/a", "/a")).toEqual(["/a", "/b"]);
  });

  it("F08 重放：按动作时方位（before）插入，磁盘已满足方位时不反向", () => {
    // 早视图 [X,Z] 把 Z 上移到 X 前；磁盘已是 [Z,X] → 保持 [Z,X]（不反向成 [X,Z]）
    expect(moveProjectGroupRelativeTo(["/x", "/z"], ["/x", "/z"], "/z", "/x", true)).toEqual([
      "/z",
      "/x",
    ]);
    // 磁盘 [X,Y,Z]，可见 [X,Z]（Y 被隐藏）：Z 前移到 X 之前，Y 保留原相对位置
    expect(moveProjectGroupRelativeTo(["/x", "/y", "/z"], ["/x", "/z"], "/z", "/x", true)).toEqual([
      "/z",
      "/x",
      "/y",
    ]);
    // 磁盘 [X,H,Z]，H 当前无会话（不在可见快照）：重放只移动 Z，H 保留原相对位置
    expect(moveProjectGroupRelativeTo(["/x", "/h", "/z"], ["/x", "/z"], "/z", "/x", true)).toEqual([
      "/z",
      "/x",
      "/h",
    ]);
    // 下移（插到 target 之后）：磁盘 [Z,X,Y]，X 下移到 Z 之后
    expect(moveProjectGroupRelativeTo(["/z", "/x", "/y"], ["/z", "/x"], "/x", "/z", false)).toEqual(
      ["/z", "/x", "/y"]
    );
    // 磁盘 [X,Y,Z]，Y 下移到 X 之后
    expect(moveProjectGroupRelativeTo(["/x", "/y", "/z"], ["/x", "/y"], "/y", "/x", false)).toEqual(
      ["/x", "/y", "/z"]
    );
    // 方位未满足：正常搬移；其余组原相对位置保持
    expect(
      moveProjectGroupRelativeTo(["/a", "/b", "/c"], ["/a", "/b", "/c"], "/c", "/a", true)
    ).toEqual(["/c", "/a", "/b"]);
    expect(
      moveProjectGroupRelativeTo(["/a", "/b", "/c"], ["/a", "/b", "/c"], "/a", "/c", false)
    ).toEqual(["/b", "/c", "/a"]);
    // 已相对满足但不相邻：按 before 重插到 target 前（同方位、不反向）
    expect(
      moveProjectGroupRelativeTo(["/z", "/y", "/x"], ["/z", "/y", "/x"], "/z", "/x", true)
    ).toEqual(["/y", "/z", "/x"]);
    expect(
      moveProjectGroupRelativeTo(["/z", "/y", "/x"], ["/z", "/y", "/x"], "/x", "/z", false)
    ).toEqual(["/z", "/x", "/y"]);
  });

  it("F08 重放：可见缺失组按可见顺序追加，空磁盘组序也能得到完整早视图顺序", () => {
    // 磁盘为空、早视图 [A,B,C] 把 C 上移到 B 前：不得只剩 [C,B]，A 保留在最前
    expect(moveProjectGroupRelativeTo([], ["/a", "/b", "/c"], "/c", "/b", true)).toEqual([
      "/a",
      "/c",
      "/b",
    ]);
    expect(moveProjectGroupRelativeTo([], ["/a", "/b", "/c"], "/a", "/c", false)).toEqual([
      "/b",
      "/c",
      "/a",
    ]);
    // 磁盘已有项优先且不被覆盖；可见缺失项按可见顺序追加在后
    expect(moveProjectGroupRelativeTo(["/b"], ["/a", "/b", "/c"], "/c", "/b", true)).toEqual([
      "/c",
      "/b",
      "/a",
    ]);
    // 磁盘已有项的相对顺序保留（b 在 a 前，不按可见顺序重排）
    expect(moveProjectGroupRelativeTo(["/b", "/a"], ["/a", "/b", "/c"], "/c", "/a", true)).toEqual([
      "/b",
      "/c",
      "/a",
    ]);
    // 空 projectOrder + 空可见：target 先追加，再按 before 决定前后
    expect(moveProjectGroupRelativeTo([], [], "/a", "/b", true)).toEqual(["/a", "/b"]);
    expect(moveProjectGroupRelativeTo([], [], "/a", "/b", false)).toEqual(["/b", "/a"]);
    // moved 缺失（新组未落盘）：插到已保存 target 前/后
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/new", "/a", true)).toEqual([
      "/new",
      "/a",
      "/b",
    ]);
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/new", "/a", false)).toEqual([
      "/a",
      "/new",
      "/b",
    ]);
    // target 缺失：先追加 target，再移除 moved 并插到 target 前/后
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/a", "/new", true)).toEqual([
      "/b",
      "/a",
      "/new",
    ]);
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/a", "/new", false)).toEqual([
      "/b",
      "/new",
      "/a",
    ]);
    // 两者都缺失：target 先追加，moved 再插到 target 前/后
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/m", "/t", true)).toEqual([
      "/a",
      "/b",
      "/m",
      "/t",
    ]);
    expect(moveProjectGroupRelativeTo(["/a", "/b"], [], "/m", "/t", false)).toEqual([
      "/a",
      "/b",
      "/t",
      "/m",
    ]);
    // 无效路径（空/空白）不猜落点：原样返回（仅做归一化/去重）
    expect(moveProjectGroupRelativeTo(["/a"], [], "   ", "/a", true)).toEqual(["/a"]);
    expect(moveProjectGroupRelativeTo(["/a"], [], "/a", "", false)).toEqual(["/a"]);
    expect(moveProjectGroupRelativeTo([" /a/ ", "/a", "/b"], [], "/b", "/a", true)).toEqual([
      "/b",
      "/a",
    ]);
    // 可见列表同样归一化/去重（尾斜杠与重复项不产生重复组）
    expect(moveProjectGroupRelativeTo([], [" /c/ ", "/a", "/c"], "/c", "/a", true)).toEqual([
      "/c",
      "/a",
    ]);
  });
});

describe("存储隔离：存储不可用与不同配对主机", () => {
  it("存储不可用（读写均抛）→ 内存默认值、可继续置顶，不崩溃", () => {
    const broken: BoardPreferencesStorage = {
      getItem: () => {
        throw new Error("storage denied");
      },
      setItem: () => {
        throw new Error("storage denied");
      },
    };
    const loaded = loadBoardPreferences(HOST, broken);
    expect(loaded.canPersist).toBe(false);
    expect(loaded.preferences.view).toEqual(DEFAULT_BOARD_VIEW);
    expect(loaded.preferences.pinned).toEqual({});
    expect(saveBoardPreferences(HOST, loaded.preferences, broken)).toBe(false);
    // 会话内交互仍可用（置顶只依赖内存记录）
    const pinned = togglePinnedSession(loaded.preferences.pinned, A, 9);
    expect(pinned).toEqual({ "claude:a": 9 });
  });

  it("不同主机指纹各用独立槽位：读各自的记录，写入不覆盖对方", () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      OTHER_HOST,
      {
        ...createDefaultBoardPreferences(OTHER_HOST),
        view: { sort: "status", density: "compact" },
        pinned: { "codex:b": 777 },
      },
      storage
    );
    const otherBefore = storage.read(OTHER_SLOT);

    // 当前主机槽位为空 → 默认值，可正常开始持久化（不读另一主机的记录）
    const loaded = loadBoardPreferences(HOST, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences.view).toEqual(DEFAULT_BOARD_VIEW);
    expect(loaded.preferences.pinned).toEqual({});

    expect(
      saveBoardPreferences(
        HOST,
        { ...loaded.preferences, view: { sort: "project", density: "full" } },
        storage
      )
    ).toBe(true);
    // 另一主机槽位原样保留；当前主机槽位独立存在
    expect(storage.read(OTHER_SLOT)).toBe(otherBefore);
    expect(JSON.parse(storage.read(HOST_SLOT) as string).view).toEqual({
      sort: "project",
      density: "full",
    });
    expect(loadBoardPreferences(OTHER_HOST, storage).preferences.pinned).toEqual({
      "codex:b": 777,
    });
  });

  it("主机改名得到新槽位：旧槽位原样保留（不自动迁移偏好）", () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      HOST,
      { ...createDefaultBoardPreferences(HOST), projectOrder: ["/work/alpha"] },
      storage
    );
    const oldSlot = boardPreferencesStorageKey(HOST);
    const renamed = "JARVIS-Mac-Renamed|macos";
    const renamedSlot = boardPreferencesStorageKey(renamed);

    const loaded = loadBoardPreferences(renamed, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences.projectOrder).toEqual([]);
    expect(
      saveBoardPreferences(
        renamed,
        { ...loaded.preferences, projectOrder: ["/work/beta"] },
        storage
      )
    ).toBe(true);

    // 旧指纹的偏好仍在旧槽位，新槽位独立
    expect(JSON.parse(storage.read(oldSlot) as string).projectOrder).toEqual(["/work/alpha"]);
    expect(JSON.parse(storage.read(renamedSlot) as string).projectOrder).toEqual(["/work/beta"]);
  });

  it("主机载荷缺席：不读不写，使用内存默认值", () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      HOST,
      { ...createDefaultBoardPreferences(HOST), pinned: { "claude:a": 1 } },
      storage
    );
    const before = storage.read(HOST_SLOT);

    const loaded = loadBoardPreferences(null, storage);
    expect(loaded.canPersist).toBe(false);
    expect(loaded.preferences.pinned).toEqual({});
    expect(saveBoardPreferences(null, loaded.preferences, storage)).toBe(false);
    expect(storage.read(HOST_SLOT)).toBe(before);
  });

  it("损坏的槽位 → 内存默认值且不崩溃；下次用户动作写回干净记录", () => {
    const storage = memoryStorage({ [HOST_SLOT]: "{ not-json" });
    const loaded = loadBoardPreferences(HOST, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences.view).toEqual(DEFAULT_BOARD_VIEW);

    expect(
      saveBoardPreferences(HOST, { ...loaded.preferences, pinned: { "claude:a": 3 } }, storage)
    ).toBe(true);
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({ "claude:a": 3 });
  });

  it("同指纹重载：已存记录完整应用（排序/密度/置顶/组序）", () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      HOST,
      prefsWith({
        view: { sort: "status", density: "compact" },
        pinned: { "codex:b": 42 },
        projectOrder: ["/work/beta"],
      }),
      storage
    );
    const loaded = loadBoardPreferences(HOST, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences).toEqual(
      prefsWith({
        view: { sort: "status", density: "compact" },
        pinned: { "codex:b": 42 },
        projectOrder: ["/work/beta"],
      })
    );
  });

  it("无历史记录：使用默认值但允许在主机已知时开始持久化", () => {
    const storage = memoryStorage();
    const loaded = loadBoardPreferences(HOST, storage);
    expect(loaded.canPersist).toBe(true);
    expect(loaded.preferences.hostFingerprint).toBe(HOST);
    expect(loaded.preferences.view).toEqual(DEFAULT_BOARD_VIEW);
    expect(storage.snapshot()).toEqual({});
  });
});

describe("R09 跨标签页操作式合并与真实互斥", () => {
  function exclusiveLocks() {
    let tail = Promise.resolve();
    let active = 0;
    let maxActive = 0;
    return {
      maxActive: () => maxActive,
      request<T>(
        _name: string,
        _options: { mode: "exclusive" },
        callback: () => T | Promise<T>
      ): Promise<T> {
        const run = tail.then(async () => {
          active += 1;
          maxActive = Math.max(maxActive, active);
          try {
            return await callback();
          } finally {
            active -= 1;
          }
        });
        tail = run.then(
          () => undefined,
          () => undefined
        );
        return run;
      },
    };
  }

  it("同主机两页近同时 pin 与 compact，最终两项都保留；交换顺序也成立", async () => {
    for (const reverse of [false, true]) {
      const storage = memoryStorage();
      saveBoardPreferences(HOST, createDefaultBoardPreferences(HOST), storage);
      const locks = exclusiveLocks();
      const pin = () =>
        saveBoardPreferenceOperation(
          HOST,
          { kind: "pin", key: "codex:b", pinned: true, at: 100 },
          storage,
          locks
        );
      const density = () =>
        saveBoardPreferenceOperation(
          HOST,
          { kind: "view", field: "density", value: "compact" },
          storage,
          locks
        );
      await Promise.all(reverse ? [density(), pin()] : [pin(), density()]);
      const final = loadBoardPreferences(HOST, storage).preferences;
      expect(final.pinned).toEqual({ "codex:b": 100 });
      expect(final.view.density).toBe("compact");
      expect(locks.maxActive()).toBe(1);
    }
  });

  it("无 Web Locks 时追加日志可从另一 realm 的陈旧基线覆盖后恢复全部独立操作", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, createDefaultBoardPreferences(HOST), storage);
    await Promise.all([
      saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "codex:b", pinned: true, at: 100 },
        storage,
        null
      ),
      saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        null
      ),
    ]);
    const operationKeys = Object.keys(storage.snapshot()).filter((key) =>
      key.includes(":operation:")
    );
    expect(operationKeys.length).toBe(2);
    // 模拟无法共享本进程队列的另一 realm 写入旧基线；读取必须重放日志而非接受覆盖。
    storage.setItem(HOST_SLOT, JSON.stringify(createDefaultBoardPreferences(HOST)));
    const recovered = loadBoardPreferences(HOST, storage).preferences;
    expect(recovered.pinned).toEqual({ "codex:b": 100 });
    expect(recovered.view.density).toBe("compact");
  });

  it("移组只合并本操作，筛选隐藏组与另一页排序字段不丢；不同主机互不影响", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/hidden", "/c"] }), storage);
    saveBoardPreferences(
      OTHER_HOST,
      prefsWith({ ...createDefaultBoardPreferences(OTHER_HOST), pinned: { "claude:a": 9 } }),
      storage
    );
    const locks = exclusiveLocks();
    await Promise.all([
      saveBoardPreferenceOperation(
        HOST,
        {
          kind: "moveProject",
          movedPath: "/c",
          targetPath: "/a",
          before: true,
          visibleProjectPaths: ["/a", "/c"],
        },
        storage,
        locks
      ),
      saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "sort", value: "status" },
        storage,
        locks
      ),
      saveBoardPreferenceOperation(
        OTHER_HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        locks
      ),
    ]);
    const host = loadBoardPreferences(HOST, storage).preferences;
    expect(host.projectOrder).toEqual(["/c", "/a", "/hidden"]);
    expect(host.view.sort).toBe("status");
    expect(loadBoardPreferences(OTHER_HOST, storage).preferences).toMatchObject({
      view: { density: "compact" },
      pinned: { "claude:a": 9 },
    });
  });

  it("连续非幂等移组在快照与日志往返中恰好应用一次", async () => {
    for (const useLocks of [true, false]) {
      const storage = memoryStorage();
      saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
      const locks = useLocks ? exclusiveLocks() : null;
      const visibleProjectPaths = ["/a", "/b", "/c"];
      const move = (movedPath: string, targetPath: string) =>
        saveBoardPreferenceOperation(
          HOST,
          { kind: "moveProject", movedPath, targetPath, before: false, visibleProjectPaths },
          storage,
          locks
        );

      // [a,b,c] → [b,a,c] → [a,c,b]；若在快照上重放全部日志会错成 [c,b,a]。
      expect(await move("/a", "/b")).not.toBeNull();
      expect(await move("/b", "/c")).not.toBeNull();
      const expected = ["/a", "/c", "/b"];
      expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
      expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);

      const snapshot = JSON.parse(storage.read(HOST_SLOT) as string) as {
        projectOrder: string[];
        appliedOperationIds?: string[];
      };
      expect(snapshot.projectOrder).toEqual(expected);
      expect(snapshot.appliedOperationIds).toHaveLength(2);

      // 模拟另一 realm 用陈旧全量基线覆盖；两条日志仍须各恢复一次。
      saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
      expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
    }
  });
});

// ============================================================
// C06 / R09：操作日志有界（有界保留窗口）
// ============================================================
describe("C06：操作日志有界", () => {
  it("无锁连续写入 40 次后，日志键数被压到上限内且终态正确", async () => {
    const storage = memoryStorage();
    const prefix = `${boardPreferencesStorageKey(HOST)}:operation:`;
    const logCount = () =>
      Object.keys(storage.snapshot()).filter((key) => key.startsWith(prefix)).length;

    for (let i = 0; i < 40; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: i % 2 === 0 ? "compact" : "full" },
        storage,
        null // 无锁
      );
    }
    expect(logCount()).toBeLessThanOrEqual(32);
    // 终态仍是最后一次动作的结果（有界不等于丢当前状态）。
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });

  it("并发新到的未合并日志不被本次裁剪误删", async () => {
    const storage = memoryStorage();
    const prefix = `${boardPreferencesStorageKey(HOST)}:operation:`;
    // 先灌入超过上限的历史日志（模拟长期积压）。
    for (let i = 0; i < 40; i += 1) {
      storage.setItem(
        `${prefix}${encodeURIComponent(`0000000000-${String(i).padStart(6, "0")}-seed`)}`,
        JSON.stringify({
          id: `0000000000-${String(i).padStart(6, "0")}-seed`,
          operation: { kind: "view", field: "density", value: "compact" },
        })
      );
    }
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      storage,
      null
    );
    // 本次操作已合并进快照 → 终态正确。
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
    const count = Object.keys(storage.snapshot()).filter((k) => k.startsWith(prefix)).length;
    expect(count).toBeLessThanOrEqual(32);
  });

  it("写盘失败时回滚本次日志（不留从未生效的日志）", async () => {
    const inner = memoryStorage();
    let failWrites = true;
    const flaky: MemoryStorage = {
      ...inner,
      setItem: (key, value) => {
        // 只让「快照槽」写入失败；日志写入放行（模拟配额只卡住主槽）。
        if (failWrites && key === boardPreferencesStorageKey(HOST)) {
          throw new Error("QuotaExceededError");
        }
        inner.setItem(key, value);
      },
    };
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      flaky,
      null
    );
    expect(saved).toBeNull();
    const prefix = `${boardPreferencesStorageKey(HOST)}:operation:`;
    const leftover = Object.keys(inner.snapshot()).filter((key) => key.startsWith(prefix));
    expect(leftover).toEqual([]);
    failWrites = false;
  });
});
