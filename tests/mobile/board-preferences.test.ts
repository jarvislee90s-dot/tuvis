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
  nextBoardPreferenceOperationId,
  publishBoardMilestone,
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
    get length() {
      return values.size;
    },
    key: (index) => [...values.keys()][index] ?? null,
    read: (key) => values.get(key) ?? null,
    snapshot: () => Object.fromEntries(values),
  };
}

/** 只让指定键写入抛错；其余读写与枚举原样委托（模拟配额只卡住一部分键）。 */
function guardedStorage(
  inner: MemoryStorage,
  shouldFail: (key: string) => boolean
): BoardPreferencesStorage {
  return {
    getItem: (key) => inner.getItem(key),
    setItem: (key, value) => {
      if (shouldFail(key)) throw new Error("QuotaExceededError");
      inner.setItem(key, value);
    },
    removeItem: (key) => inner.removeItem?.(key),
    get length() {
      return inner.length;
    },
    key: (index) => inner.key?.(index) ?? null,
  };
}

function operationLogPrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:operation:`;
}

function operationLogKeys(storage: MemoryStorage, fingerprint: string): string[] {
  const prefix = operationLogPrefix(fingerprint);
  return Object.keys(storage.snapshot()).filter((key) => key.startsWith(prefix));
}

function operationLogIds(storage: MemoryStorage, fingerprint: string): string[] {
  const prefix = operationLogPrefix(fingerprint);
  return operationLogKeys(storage, fingerprint).map((key) =>
    decodeURIComponent(key.slice(prefix.length))
  );
}

interface StoredSnapshot extends BoardPreferences {
  appliedOperationIds?: string[];
}

function storedSnapshot(storage: MemoryStorage, fingerprint = HOST): StoredSnapshot | null {
  const raw = storage.read(boardPreferencesStorageKey(fingerprint));
  return raw === null ? null : (JSON.parse(raw) as StoredSnapshot);
}

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  return { promise, resolve };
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
describe("C06 并发提交反例", () => {
  it("无锁慢写者覆盖新检查点后，超过窗口的已提交置顶仍可恢复", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    const oldSnapshotA = storage.read(HOST_SLOT) as string;
    const oldSnapshotB = storage.read(HOST_SLOT) as string;
    expect(oldSnapshotA).toBe(oldSnapshotB);

    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "codex:committed", pinned: true, at: 123 },
        storage,
        null
      )
    ).not.toBeNull();
    for (let i = 0; i < 40; i += 1) {
      expect(
        await saveBoardPreferenceOperation(
          HOST,
          { kind: "pin", key: `claude:${i}`, pinned: true, at: i + 1 },
          storage,
          null
        )
      ).not.toBeNull();
    }
    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        null
      )
    ).not.toBeNull();
    // 两个在合并前读取基线的跨 realm 写者依次迟到。
    storage.setItem(HOST_SLOT, oldSnapshotA);
    storage.setItem(HOST_SLOT, oldSnapshotB);
    for (let page = 0; page < 2; page += 1) {
      const refreshed = loadBoardPreferences(HOST, storage).preferences;
      expect(refreshed.pinned["codex:committed"]).toBe(123);
      expect(Object.keys(refreshed.pinned)).toHaveLength(41);
      expect(refreshed.view.density).toBe("compact");
    }
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
    expect((storedSnapshot(storage)?.appliedOperationIds ?? []).length).toBeLessThanOrEqual(32);
  });

  it("旧格式同毫秒序号与新格式混排时按动作顺序重放且刷新不重复移组", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    const visibleProjectPaths = ["/a", "/b", "/c"];
    const records = [
      {
        id: "m0000000-2-old",
        operation: {
          kind: "moveProject",
          movedPath: "/a",
          targetPath: "/b",
          before: false,
          visibleProjectPaths,
        },
      },
      {
        id: "m0000000-10-old",
        operation: {
          kind: "moveProject",
          movedPath: "/b",
          targetPath: "/c",
          before: false,
          visibleProjectPaths,
        },
      },
      {
        id: "00m0000001-000001-new",
        operation: { kind: "view", field: "density", value: "compact" },
      },
    ];
    for (const record of records) {
      storage.setItem(
        `${operationLogPrefix(HOST)}${encodeURIComponent(record.id)}`,
        JSON.stringify(record)
      );
    }
    for (let page = 0; page < 2; page += 1) {
      const loaded = loadBoardPreferences(HOST, storage).preferences;
      expect(loaded.projectOrder).toEqual(["/a", "/c", "/b"]);
      expect(loaded.view.density).toBe("compact");
    }
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      storage,
      null
    );
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/a",
      "/c",
      "/b",
    ]);
  });

  it("追加成功后日志读取暂时失败，恢复后已提交移组不丢且不重复", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    let failLogRead = true;
    const flaky: BoardPreferencesStorage = {
      getItem: (key) => {
        if (failLogRead && key.startsWith(operationLogPrefix(HOST))) throw new Error("read denied");
        return inner.getItem(key);
      },
      setItem: (key, value) => inner.setItem(key, value),
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/a",
        targetPath: "/b",
        before: false,
        visibleProjectPaths: ["/a", "/b", "/c"],
      },
      flaky,
      null
    );
    expect(operationLogIds(inner, HOST)).toHaveLength(1);
    failLogRead = false;
    for (let page = 0; page < 2; page += 1) {
      expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual([
        "/b",
        "/a",
        "/c",
      ]);
    }
    await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/b",
        targetPath: "/c",
        before: false,
        visibleProjectPaths: ["/a", "/b", "/c"],
      },
      inner,
      null
    );
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/a", "/c", "/b"]);
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/a", "/c", "/b"]);
  });
});

describe("C06：操作日志有界", () => {
  it("无锁连续写入 40 次后，日志与快照已应用 ID 同时被压到上限内且终态正确", async () => {
    const storage = memoryStorage();
    const logCount = () => operationLogKeys(storage, HOST).length;

    for (let i = 0; i < 40; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: i % 2 === 0 ? "compact" : "full" },
        storage,
        null // 无锁
      );
    }
    // 有界窗口：日志与快照登记的应用 ID 都不得超过上限。
    expect(logCount()).toBeLessThanOrEqual(32);
    const snapshot = storedSnapshot(storage);
    expect(snapshot).not.toBeNull();
    const applied = snapshot?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);
    expect(new Set(applied).size).toBe(applied.length);
    // 裁剪后日志与已应用 ID 一一对应：不留未合并日志，也不留无日志可恢复的孤儿 ID。
    expect(new Set(operationLogIds(storage, HOST))).toEqual(new Set(applied));
    // 终态仍是最后一次动作的结果（有界不等于丢当前状态）。
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });

  it("并发新到的未合并日志不被本次裁剪误删", async () => {
    const storage = memoryStorage();
    // 先灌入超过上限的历史日志（模拟长期积压）。
    for (let i = 0; i < 40; i += 1) {
      storage.setItem(
        `${operationLogPrefix(HOST)}${encodeURIComponent(
          `0000000000-${String(i).padStart(6, "0")}-seed`
        )}`,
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
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
  });

  it("写盘失败但日志已落盘：操作不丢失、不谎报回滚", async () => {
    const inner = memoryStorage();
    let failSnapshot = true;
    // 只让「快照槽」写入失败；日志写入放行（模拟配额只卡住主槽）。
    const flaky = guardedStorage(inner, (key) => failSnapshot && key === HOST_SLOT);

    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      flaky,
      null
    );
    // 日志是持久提交点：返回合并结果，不能返回 null（谎报未保存）。
    expect(saved).not.toBeNull();
    expect(saved?.pinned).toEqual({ "codex:x": 1 });
    // 快照确实没写进去，但本次日志仍在（不能当成回滚删掉）。
    expect(inner.read(HOST_SLOT)).toBeNull();
    expect(operationLogIds(inner, HOST)).toHaveLength(1);
    // 下次加载从日志重放：刷新/重开不丢本次操作。
    expect(loadBoardPreferences(HOST, flaky).preferences.pinned).toEqual({ "codex:x": 1 });

    // 解除写失败后再保存一次：快照正常落盘，且只包含两次真实动作。
    failSnapshot = false;
    const second = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      flaky,
      null
    );
    expect(second).not.toBeNull();
    expect(second?.pinned).toEqual({ "codex:x": 1 });
    expect(second?.view.density).toBe("compact");
    const snapshot = storedSnapshot(inner);
    expect(snapshot?.pinned).toEqual({ "codex:x": 1 });
    expect(snapshot?.view.density).toBe("compact");
    // 快照登记的就是两次用户动作；不存在「从未生效」的操作日志。
    const applied = snapshot?.appliedOperationIds ?? [];
    expect(applied).toHaveLength(2);
    expect(new Set(applied).size).toBe(2);
    expect(new Set(operationLogIds(inner, HOST))).toEqual(new Set(applied));
    expect(loadBoardPreferences(HOST, flaky).preferences).toMatchObject({
      pinned: { "codex:x": 1 },
      view: { sort: "time", density: "compact" },
    });
  });

  it("两份旧快照：A 置顶 + B 改密度从各自旧基线追加日志，陈旧快照覆盖后两项都恢复且各应用一次", async () => {
    const storage = memoryStorage();
    // 两页动作前读到同一份旧快照（空基线）。
    const oldBaseline = loadBoardPreferences(HOST, storage).preferences;
    // A 页：置顶（追加日志 + 写快照）。
    const pinnedSave = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 111 },
      storage,
      null
    );
    expect(pinnedSave?.pinned).toEqual({ "codex:x": 111 });
    // B 页：仍以旧基线为底，只追加自己的密度操作。
    const densitySave = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(densitySave?.pinned).toEqual({ "codex:x": 111 });
    expect(densitySave?.view.density).toBe("compact");
    expect(operationLogIds(storage, HOST)).toHaveLength(2);

    // 第三个慢写者用一份陈旧全量快照覆盖主槽（无 appliedOperationIds）。
    expect(saveBoardPreferences(HOST, oldBaseline, storage)).toBe(true);
    const recovered = loadBoardPreferences(HOST, storage).preferences;
    expect(recovered.pinned).toEqual({ "codex:x": 111 });
    expect(recovered.view.density).toBe("compact");

    // 再保存一次触发下一份快照：两页操作各自只登记一次（不重复、不遗漏）。
    const third = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "claude:y", pinned: true, at: 222 },
      storage,
      null
    );
    expect(third?.pinned).toEqual({ "codex:x": 111, "claude:y": 222 });
    const applied = storedSnapshot(storage)?.appliedOperationIds ?? [];
    expect(applied).toHaveLength(3);
    expect(new Set(applied).size).toBe(3);
    expect(new Set(operationLogIds(storage, HOST))).toEqual(new Set(applied));
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 111,
      "claude:y": 222,
    });
  });

  it("旧/新格式 ID 混排（旧 ID 更多）：有界裁剪不得把最新日志当最旧裁掉", async () => {
    const storage = memoryStorage();
    // 升级前的旧日志没有补零，字典序排在新的定长补零 ID 之后；40 条旧 ID
    // 足以把「最近 32 条」窗口全部占满，使最新的新格式日志被挤出保留集。
    const legacyIds = Array.from({ length: 40 }, (_, index) => String(index + 2));
    const paddedIds = Array.from(
      { length: 20 },
      (_, index) => `${String(index + 1).padStart(10, "0")}-000001-seed`
    );
    const seededIds = [...paddedIds, ...legacyIds];
    for (const id of seededIds) {
      storage.setItem(
        `${operationLogPrefix(HOST)}${encodeURIComponent(id)}`,
        JSON.stringify({
          id,
          operation: { kind: "view", field: "density", value: "compact" },
        })
      );
    }
    const baseline = {
      ...createDefaultBoardPreferences(HOST),
      view: { sort: "time" as const, density: "compact" as const },
    };
    storage.setItem(HOST_SLOT, JSON.stringify({ ...baseline, appliedOperationIds: seededIds }));

    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      storage,
      null
    );
    expect(saved?.view.density).toBe("full");
    // 有界：日志与快照登记的应用 ID 都不超过上限。
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
    const applied = storedSnapshot(storage)?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);
    // 最新操作的日志与登记 ID 必须保留（不能因旧 ID 排序把它当最旧裁掉）。
    const seededSet = new Set(seededIds);
    const latestLogIds = operationLogIds(storage, HOST).filter((id) => !seededSet.has(id));
    expect(latestLogIds).toHaveLength(1);
    expect(applied).toContain(latestLogIds[0]);
  });

  it("旧/新格式 ID 混排：陈旧快照覆盖后的重放顺序不得让旧动作压过最新动作", async () => {
    const storage = memoryStorage();
    // 升级前留下的无补零 ID（"2" 与 "10" 按字典序 10 < 2）与新格式定长补零 ID 混排。
    const legacyIds = [
      "2",
      "10",
      "3",
      "11",
      "4",
      "12",
      "5",
      "13",
      "6",
      "14",
      "7",
      "15",
      "8",
      "16",
      "9",
      "17",
      "18",
      "19",
      "20",
      "21",
    ];
    const paddedIds = Array.from(
      { length: 20 },
      (_, index) => `${String(index + 1).padStart(10, "0")}-000001-seed`
    );
    const seededIds = [...legacyIds, ...paddedIds];
    // 已合并的 40 条历史操作都改密度为 compact；日志仍在，快照登记全部 ID。
    for (const id of seededIds) {
      storage.setItem(
        `${operationLogPrefix(HOST)}${encodeURIComponent(id)}`,
        JSON.stringify({
          id,
          operation: { kind: "view", field: "density", value: "compact" },
        })
      );
    }
    const baseline = {
      ...createDefaultBoardPreferences(HOST),
      view: { sort: "time" as const, density: "compact" as const },
    };
    storage.setItem(HOST_SLOT, JSON.stringify({ ...baseline, appliedOperationIds: seededIds }));

    // 最新的一次用户动作（ID 为新格式定长补零）。
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      storage,
      null
    );
    expect(saved?.view.density).toBe("full");
    // 有界：日志与快照登记的应用 ID 都不超过上限。
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
    const applied = storedSnapshot(storage)?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);
    const seededSet = new Set(seededIds);
    const latestLogIds = operationLogIds(storage, HOST).filter((id) => !seededSet.has(id));
    expect(latestLogIds).toHaveLength(1);
    expect(applied).toContain(latestLogIds[0]);

    // 另一 realm 用陈旧全量快照覆盖后，重放不得让旧动作压过最新动作。
    expect(saveBoardPreferences(HOST, baseline, storage)).toBe(true);
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });

  it("另一页先合并：tab B 用更早基线保存自己的操作，不得静默覆盖 tab A 的结果", async () => {
    const storage = memoryStorage();
    // tab B 停留在自己的旧快照基线上。
    const tabBBaseline = loadBoardPreferences(HOST, storage).preferences;
    // tab A 先追加并写快照。
    const a = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:a", pinned: true, at: 10 },
      storage,
      null
    );
    expect(a?.pinned).toEqual({ "codex:a": 10 });
    // tab B 仍用旧基线整份写回（慢写者/旧写路径），随后再追加自己的操作。
    expect(saveBoardPreferences(HOST, tabBBaseline, storage)).toBe(true);
    const b = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(b?.pinned).toEqual({ "codex:a": 10 });
    expect(b?.view.density).toBe("compact");
    // A、B 两项最终都保留，且快照（非仅日志）已含 A。
    const final = loadBoardPreferences(HOST, storage).preferences;
    expect(final.pinned).toEqual({ "codex:a": 10 });
    expect(final.view.density).toBe("compact");
    const snapshot = storedSnapshot(storage);
    expect(snapshot?.pinned).toEqual({ "codex:a": 10 });
    expect(snapshot?.view.density).toBe("compact");
  });

  it("快照与日志都写失败：返回 null（真实失败，不假装已保存）", async () => {
    const inner = memoryStorage();
    const broken = guardedStorage(inner, () => true);
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      broken,
      null
    );
    expect(saved).toBeNull();
    expect(inner.snapshot()).toEqual({});
    // 没有任何日志可重放，加载仍是默认值。
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({});
  });

  it("换机迟到失败：hostA 的失败结果不得写 hostB 槽", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(
      OTHER_HOST,
      { ...createDefaultBoardPreferences(OTHER_HOST), pinned: { "codex:keep": 7 } },
      storage
    );
    const otherBefore = storage.read(OTHER_SLOT);
    // hostA 的日志与快照写入全部失败（配额只卡住 A 的键）。
    const failingA = guardedStorage(storage, (key) => key.startsWith(HOST_SLOT));
    // 把 A 的写挂起，模拟结果迟到：先让 B 完成自己的保存，再释放 A。
    const gate = deferred();
    const delayedLocks = {
      request<T>(
        _name: string,
        _options: { mode: "exclusive" },
        callback: () => T | Promise<T>
      ): Promise<T> {
        return gate.promise.then(callback);
      },
    };
    const lateA = saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      failingA,
      delayedLocks
    );
    // B（当前主机）先正常保存。
    const bSaved = await saveBoardPreferenceOperation(
      OTHER_HOST,
      { kind: "pin", key: "claude:new", pinned: true, at: 55 },
      storage,
      null
    );
    expect(bSaved?.pinned).toEqual({ "codex:keep": 7, "claude:new": 55 });
    const otherAfterB = storage.read(OTHER_SLOT);
    expect(otherAfterB).not.toBe(otherBefore);
    const otherLogsAfterB = operationLogKeys(storage, OTHER_HOST);
    // 释放 A：日志追加失败 → 真实失败，且不得触碰 B 槽。
    gate.resolve();
    await expect(lateA).resolves.toBeNull();
    expect(storage.read(OTHER_SLOT)).toBe(otherAfterB);
    expect(operationLogKeys(storage, OTHER_HOST)).toEqual(otherLogsAfterB);
    expect(loadBoardPreferences(OTHER_HOST, storage).preferences.pinned).toEqual({
      "codex:keep": 7,
      "claude:new": 55,
    });
    // A 槽零写入：没有快照，也没有残留日志。
    expect(storage.read(HOST_SLOT)).toBeNull();
    expect(operationLogKeys(storage, HOST)).toEqual([]);
  });
});

describe("C06 里程碑迟到与写入失败反例", () => {
  it("旧读取者在另一页完成裁剪后发布里程碑仍保留置顶和进度", async () => {
    const storage = memoryStorage();
    expect(saveBoardPreferences(HOST, createDefaultBoardPreferences(HOST), storage)).toBe(true);
    const oldBaseline = storage.read(HOST_SLOT) as string;
    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "codex:committed", pinned: true, at: 123 },
        storage,
        null
      )
    ).not.toBeNull();
    const firstId = operationLogIds(storage, HOST)[0];
    for (let i = 0; i < 40; i += 1) {
      expect(
        await saveBoardPreferenceOperation(
          HOST,
          { kind: "pin", key: `claude:${i}`, pinned: true, at: i + 1 },
          storage,
          null
        )
      ).not.toBeNull();
    }
    expect(operationLogIds(storage, HOST)).not.toContain(firstId);
    const milestonePrefix = `${HOST_SLOT}:milestone:`;
    const epochsBefore = Object.keys(storage.snapshot())
      .filter((key) => key.startsWith(milestonePrefix))
      .map((key) => Number(key.slice(milestonePrefix.length)));
    const maxBefore = Math.max(...epochsBefore);
    expect(maxBefore).toBeGreaterThan(0);
    expect(
      JSON.parse(storage.read(`${milestonePrefix}${String(maxBefore).padStart(16, "0")}`) as string)
        .pinned["codex:committed"]
    ).toBe(123);

    storage.setItem(HOST_SLOT, oldBaseline);
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(saved?.pinned["codex:committed"]).toBe(123);
    const epochsAfter = Object.keys(storage.snapshot())
      .filter((key) => key.startsWith(milestonePrefix))
      .map((key) => Number(key.slice(milestonePrefix.length)));
    expect(Math.max(...epochsAfter)).toBeGreaterThan(maxBefore);
    const refreshed = loadBoardPreferences(HOST, storage).preferences;
    expect(refreshed.pinned["codex:committed"]).toBe(123);
    expect(Object.keys(refreshed.pinned)).toHaveLength(41);
    expect(refreshed.view.density).toBe("compact");
  });

  it("主槽已写但里程碑首次写失败时操作持久且恢复后不重复重放", async () => {
    const inner = memoryStorage();
    expect(saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner)).toBe(
      true
    );
    let failMilestone = true;
    let failures = 0;
    const storage = guardedStorage(inner, (key) => {
      if (failMilestone && key.startsWith(`${HOST_SLOT}:milestone:`)) {
        failures += 1;
        return true;
      }
      return false;
    });
    const first = await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/a",
        targetPath: "/b",
        before: false,
        visibleProjectPaths: ["/a", "/b", "/c"],
      },
      storage,
      null
    );
    expect(failures).toBe(1);
    expect(first).not.toBeNull();
    expect(storedSnapshot(inner)?.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(storedSnapshot(inner)?.appliedOperationIds).toHaveLength(1);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
    failMilestone = false;
    const second = await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/b",
        targetPath: "/c",
        before: false,
        visibleProjectPaths: ["/a", "/b", "/c"],
      },
      storage,
      null
    );
    expect(second?.projectOrder).toEqual(["/a", "/c", "/b"]);
    expect(storedSnapshot(inner)?.appliedOperationIds).toHaveLength(2);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/a",
      "/c",
      "/b",
    ]);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/a",
      "/c",
      "/b",
    ]);
  });
});

// ============================================================
// C06 独立写者 × 受控停点：无锁并发反例（不以 44/44 冒充交错证据）
// ============================================================
describe("R14 发布中交错", () => {
  it("删除早期置顶日志失败，超过 128 条存证后取消置顶不会复活", async () => {
    const inner = memoryStorage();
    let firstLog = "";
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (!firstLog && key.startsWith(operationLogPrefix(HOST))) firstLog = key;
        inner.setItem(key, value);
      },
      removeItem: (key) => {
        if (key === firstLog) throw new Error("delete denied");
        inner.removeItem?.(key);
      },
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "x", pinned: true, at: 1 },
      storage,
      null
    );
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "x", pinned: false, at: 2 },
      storage,
      null
    );
    for (let i = 0; i < 135; i++) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: i % 2 ? "full" : "compact" },
        storage,
        null
      );
    }
    expect(inner.read(firstLog)).not.toBeNull();
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).not.toHaveProperty("x");
  });

  it("枚举期间删除键导致位移时，不得把未读取的追加登记为已折叠", async () => {
    const inner = memoryStorage({ unrelated: "x" });
    let appended = false;
    let shifted = false;
    let enumerationStarts = 0;
    let ownId = "";
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.startsWith(operationLogPrefix(HOST))) {
          appended = true;
          ownId = JSON.parse(value).id as string;
        }
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => {
        const result = inner.key?.(index) ?? null;
        if (appended && index === 0) enumerationStarts += 1;
        if (!shifted && enumerationStarts === 2 && index === 0) {
          shifted = true;
          inner.removeItem?.("unrelated");
        }
        return result;
      },
    };
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "x", pinned: true, at: 1 },
      storage,
      null
    );
    expect(shifted).toBe(true);
    const milestones = Object.entries(inner.snapshot()).filter(([key]) =>
      key.startsWith(`${HOST_SLOT}:milestone:`)
    );
    for (const [, raw] of milestones) {
      const checkpoint = JSON.parse(raw) as {
        pinned: Record<string, number>;
        foldedLogIds?: string[];
        appliedOperationIds?: string[];
      };
      if (checkpoint.pinned.x !== 1) {
        expect(checkpoint.foldedLogIds ?? []).not.toContain(ownId);
        expect(checkpoint.appliedOperationIds ?? []).not.toContain(ownId);
      }
    }
    expect(loadBoardPreferences(HOST, inner).preferences.pinned.x).toBe(1);
  });
  it("A 通过复核后暂停，B 发布并删除日志，A 恢复后 B 的操作仍可见", () => {
    const inner = memoryStorage();
    const base = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    saveBoardPreferences(HOST, base, inner);
    const initial = publishBoardMilestone(HOST, base, inner, [], 0, null, []);
    expect(initial.kind).toBe("published");
    if (initial.kind !== "published") throw new Error("missing baseline");
    const id = nextBoardPreferenceOperationId();
    let paused = false;
    const storage: BoardPreferencesStorage = {
      getItem: (key) => {
        const value = inner.getItem(key);
        if (!paused && key.startsWith(`${HOST_SLOT}:milestone:`)) {
          paused = true;
          inner.setItem(
            `${operationLogPrefix(HOST)}${id}`,
            JSON.stringify({
              id,
              operation: {
                kind: "moveProject",
                movedPath: "/a",
                targetPath: "/b",
                before: false,
                visibleProjectPaths: ["/a", "/b", "/c"],
              },
            })
          );
          const merged = loadBoardPreferences(HOST, inner).preferences;
          expect(
            publishBoardMilestone(HOST, merged, inner, [id], initial.epoch, id, [id]).kind
          ).toBe("published");
          inner.removeItem?.(`${operationLogPrefix(HOST)}${id}`);
        }
        return value;
      },
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
      removeItem: (key) => inner.removeItem?.(key),
      setItem: (key, value) => inner.setItem(key, value),
    };
    publishBoardMilestone(HOST, base, storage, [], initial.epoch, null, []);
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
  });
});

describe("C06 独立写者受控停点交错", () => {
  /** 慢写者 A 的停点：读取并复核基线后暂停；B 完整提交 + 裁剪；A 再继续写。 */
  function milestoneEpochs(storage: MemoryStorage): number[] {
    const prefix = `${HOST_SLOT}:milestone:`;
    return Object.keys(storage.snapshot())
      .filter((key) => key.startsWith(prefix))
      .map((key) => Number(key.slice(prefix.length)));
  }

  function latestMilestone(storage: MemoryStorage): {
    epoch: number;
    preferences: BoardPreferences;
    appliedOperationIds: string[];
    foldedLogIds?: string[] | null;
    foldedThroughId?: string | null;
  } {
    const epochs = milestoneEpochs(storage);
    const epoch = Math.max(...epochs);
    // 代次在键里，载荷里还有代次之外的偏好字段。
    const parsed = JSON.parse(
      storage.read(`${HOST_SLOT}:milestone:${String(epoch).padStart(16, "0")}`) as string
    ) as BoardPreferences & {
      appliedOperationIds?: string[];
      foldedLogIds?: string[] | null;
      foldedThroughId?: string | null;
    };
    return {
      epoch,
      preferences: {
        version: parsed.version,
        hostFingerprint: parsed.hostFingerprint,
        view: parsed.view,
        pinned: parsed.pinned,
        projectOrder: parsed.projectOrder,
      },
      appliedOperationIds: parsed.appliedOperationIds ?? [],
      foldedLogIds: parsed.foldedLogIds,
      foldedThroughId: parsed.foldedThroughId,
    };
  }

  it("反例一：慢写者 A 复核后暂停，B 提交并压缩，A 的迟到写必须被冲突拒绝且不得成为现态", () => {
    const storage = memoryStorage();
    // 共同基线：主槽 + 里程碑。
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    expect(
      publishBoardMilestone(
        HOST,
        prefsWith({ projectOrder: ["/a", "/b", "/c"] }),
        storage,
        [],
        0,
        null,
        []
      )
    ).toMatchObject({ kind: "published" });

    // A：读取并复核基线（这就是它的 baseEpoch / 待合并快照）。
    const aLoad = loadBoardPreferences(HOST, storage);
    const aBaseEpoch = latestMilestone(storage).epoch;
    expect(aLoad.canPersist).toBe(true);

    // —— 停点：B 作为独立写者完整提交并压缩 ——
    const bOpId = nextBoardPreferenceOperationId();
    storage.setItem(
      `${operationLogPrefix(HOST)}${encodeURIComponent(bOpId)}`,
      JSON.stringify({
        id: bOpId,
        operation: { kind: "pin", key: "codex:b", pinned: true, at: 500 },
      })
    );
    const bMerged = loadBoardPreferences(HOST, storage).preferences;
    expect(bMerged.pinned).toEqual({ "codex:b": 500 });
    const bPublished = publishBoardMilestone(HOST, bMerged, storage, [bOpId], aBaseEpoch, bOpId, [
      bOpId,
    ]);
    expect(bPublished).toMatchObject({ kind: "published" });
    // B 压缩：B 已把该日志烘进检查点并删掉日志。
    storage.removeItem?.(`${operationLogPrefix(HOST)}${encodeURIComponent(bOpId)}`);
    expect(operationLogIds(storage, HOST)).toEqual([]);
    const bEpoch = (bPublished as { epoch: number }).epoch;

    // A 恢复：用自己陈旧的 baseEpoch 发布里程碑 → 必须冲突，绝不能被冠以更高代次。
    const aStale = publishBoardMilestone(
      HOST,
      aLoad.preferences,
      storage,
      [],
      aBaseEpoch,
      null,
      []
    );
    expect(aStale).toEqual({ kind: "conflict" });

    // A 若仍走整份陈旧快照写主槽（旧写路径），现态仍必须由 B 的检查点决定。
    expect(saveBoardPreferences(HOST, aLoad.preferences, storage)).toBe(true);
    const live = loadBoardPreferences(HOST, storage).preferences;
    expect(live.pinned).toEqual({ "codex:b": 500 });
    // 最新检查点仍是 B 的那一份，且内容含 B 的操作。
    const latest = latestMilestone(storage);
    expect(latest.epoch).toBeGreaterThanOrEqual(bEpoch);
    expect(latest.preferences.pinned).toEqual({ "codex:b": 500 });
  });

  it("反例二：A 先取号，B 提交并推进水位越过 A 的 ID，A 迟到落盘仍恰好应用一次", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);

    // A：先认领操作 ID（尚未落盘）——这是「先取号、后写日志」的迟到写者。
    const aOpId = nextBoardPreferenceOperationId();
    const aOperation = {
      kind: "moveProject" as const,
      movedPath: "/a",
      targetPath: "/b",
      before: false,
      visibleProjectPaths: ["/a", "/b", "/c"],
    };

    // B：独立写者提交自己的操作并发布检查点——B 的 ID 晚于 A（时间序更大），
    // 因此水位 foldedThroughId 会越过 A 的 ID，而 A 的日志尚不存在。
    const bSaved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:b", pinned: true, at: 900 },
      storage,
      null
    );
    expect(bSaved).not.toBeNull();
    const bMilestone = latestMilestone(storage);
    expect(bMilestone.foldedThroughId).not.toBeNull();
    // 水位确实越过了 A 认领但尚未落盘的 ID。
    expect(
      (bMilestone.foldedThroughId as string) > aOpId ||
        (bMilestone.foldedThroughId as string) === aOpId
    ).toBe(true);
    // 且 B 并不知道 A 这条日志（存证里没有它）。
    expect(bMilestone.foldedLogIds ?? []).not.toContain(aOpId);

    // A 迟到落盘：日志此刻才出现。它必须被应用（不是 0 次）且只应用一次。
    storage.setItem(
      `${operationLogPrefix(HOST)}${encodeURIComponent(aOpId)}`,
      JSON.stringify({ id: aOpId, operation: aOperation })
    );
    const afterLateAppend = loadBoardPreferences(HOST, storage).preferences;
    expect(afterLateAppend.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(afterLateAppend.pinned).toEqual({ "codex:b": 900 });

    // 刷新复读（两次独立加载）= 仍恰好一次，不重复应用非幂等移组。
    const firstRefresh = loadBoardPreferences(HOST, storage).preferences;
    const secondRefresh = loadBoardPreferences(HOST, storage).preferences;
    expect(firstRefresh.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(secondRefresh.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(secondRefresh).toEqual(firstRefresh);

    // 再提交一次（C 页）后，A 的迟到操作应已折叠进新检查点：仍是一次的结果。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    const converged = loadBoardPreferences(HOST, storage).preferences;
    expect(converged.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(converged.pinned).toEqual({ "codex:b": 900 });
    expect(converged.view.density).toBe("compact");
  });

  it("反例三：日志追加成功后快照读失败不得谎报未保存；恢复后两页刷新收敛到同一态", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    // 追加放行；之后读主槽/里程碑全部失败（模拟写入成功、快照读短暂不可用）。
    let failSnapshotRead = true;
    const flaky: BoardPreferencesStorage = {
      getItem: (key) => {
        if (failSnapshotRead && !key.startsWith(`${operationLogPrefix(HOST)}`)) {
          throw new Error("snapshot read denied");
        }
        return inner.getItem(key);
      },
      setItem: (key, value) => inner.setItem(key, value),
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };

    const saved = await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/a",
        targetPath: "/b",
        before: false,
        visibleProjectPaths: ["/a", "/b", "/c"],
      },
      flaky,
      null
    );
    // 追加已成功 = 已提交：返回值必须非 null（不能谎报未保存 / 假回滚）。
    expect(saved).not.toBeNull();
    // 日志仍在（不因快照读失败被当成回滚删掉）。
    expect(operationLogIds(inner, HOST)).toHaveLength(1);

    // 恢复读能力后「刷新」：两页各自独立加载，收敛到同一结果且恰好应用一次。
    failSnapshotRead = false;
    const pageA = loadBoardPreferences(HOST, inner).preferences;
    const pageB = loadBoardPreferences(HOST, inner).preferences;
    expect(pageA.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(pageB).toEqual(pageA);
    // 再刷新一次也不重复应用（非幂等移组只生效一次）。
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
  });
});
