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

/** 旧布局 `operation:<id>`（只读参与；v1 无轮号 / 上一版 v2 带 payload round）。 */
function legacyLogPrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:operation:`;
}

/** 新布局尝试键 `op/<r>/<id>`（轮号进键）。 */
function attemptLogPrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:op/`;
}

function attemptLogKey(fingerprint: string, round: number, id: string): string {
  return `${attemptLogPrefix(fingerprint)}${round}/${encodeURIComponent(id)}`;
}

function operationLogKeys(storage: MemoryStorage, fingerprint: string): string[] {
  const prefix = attemptLogPrefix(fingerprint);
  return Object.keys(storage.snapshot()).filter((key) => key.startsWith(prefix));
}

function operationLogIds(storage: MemoryStorage, fingerprint: string): string[] {
  const prefix = attemptLogPrefix(fingerprint);
  return operationLogKeys(storage, fingerprint).map((key) => {
    const suffix = key.slice(prefix.length);
    const slash = suffix.indexOf("/");
    return decodeURIComponent(slash === -1 ? suffix : suffix.slice(slash + 1));
  });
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
    // 新布局：完成轮的尝试键可被裁剪；活跃前缀始终有界。
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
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
        `${legacyLogPrefix(HOST)}${encodeURIComponent(record.id)}`,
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
        if (failLogRead && key.startsWith(attemptLogPrefix(HOST))) throw new Error("read denied");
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
    // 有界：活跃尝试键与快照登记的应用 ID 都不超过上限。
    expect(logCount()).toBeLessThanOrEqual(32);
    const snapshot = storedSnapshot(storage);
    expect(snapshot).not.toBeNull();
    const applied = snapshot?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);
    expect(new Set(applied).size).toBe(applied.length);
    // 终态仍是最后一次动作的结果（有界不等于丢当前状态）。
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });

  it("并发新到的未合并日志不被本次裁剪误删", async () => {
    const storage = memoryStorage();
    // 先灌入超过上限的历史日志（模拟长期积压）。
    for (let i = 0; i < 40; i += 1) {
      storage.setItem(
        `${legacyLogPrefix(HOST)}${encodeURIComponent(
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
    // 快照确实没写进去；accepted 提交点不在主槽，读取仍必须看到本次操作。
    expect(inner.read(HOST_SLOT)).toBeNull();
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
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 111,
      "claude:y": 222,
    });
  });

  it("旧/新布局混排：迁移 legacyIds 完整覆盖旧日志，最新动作由检查点承载", async () => {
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
        `${legacyLogPrefix(HOST)}${encodeURIComponent(id)}`,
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
    // 新布局：活跃尝试键有界；迁移 cp/0 的 legacyIds 完整覆盖旧日志，done(1)
    // 之后旧日志才可删除；最新动作由 cp/1 承载。
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
    const applied = storedSnapshot(storage)?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);
    expect(
      Object.keys(storage.snapshot()).filter((key) => key.startsWith(legacyLogPrefix(HOST)))
    ).toHaveLength(0);
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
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
        `${legacyLogPrefix(HOST)}${encodeURIComponent(id)}`,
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
    expect(operationLogKeys(storage, HOST).length).toBeLessThanOrEqual(32);
    const applied = storedSnapshot(storage)?.appliedOperationIds ?? [];
    expect(applied.length).toBeLessThanOrEqual(32);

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
        if (!firstLog && key.startsWith(attemptLogPrefix(HOST))) firstLog = key;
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
        if (key.startsWith(attemptLogPrefix(HOST))) {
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
            attemptLogKey(HOST, 3, id),
            JSON.stringify({
              id,
              round: 3,
              state: "accepted",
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
          inner.removeItem?.(attemptLogKey(HOST, 3, id));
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
      attemptLogKey(HOST, 2, bOpId),
      JSON.stringify({
        id: bOpId,
        round: 2,
        state: "accepted",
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
    storage.removeItem?.(attemptLogKey(HOST, 2, bOpId));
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
      `${HOST_SLOT}:late/${encodeURIComponent(aOpId)}`,
      JSON.stringify({ id: aOpId, state: "accepted", operation: aOperation })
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
        if (failSnapshotRead && !key.startsWith(`${attemptLogPrefix(HOST)}`)) {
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
    // 提交点在 accepted（可能已被完成轮裁剪）；读取必须仍看到本次移组。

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

// ============================================================
// C06 协议 §7：round / seal / done / cp 的独立写者验收
// 夹具约定：每例自带 MemoryStorage 与「可暂停的单键存储」；预期集合由测试
// 调度器在单键写成功时独立记录，不从被测代码回读。
// ============================================================
describe("C06 协议：登记边界", () => {
  /** 记录每个键第一次写入的值，供「登记 → 封口 → 终态」停点注入。 */
  function _recordingStorage(inner: MemoryStorage) {
    const writes: { key: string; value: string }[] = [];
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        writes.push({ key, value });
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    return { storage, writes };
  }

  it("停点一：登记写成功、终态写失败 → 未提交（返回值 null），pending 阻止裁剪", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    let failAccepted = false;
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        const parsed = JSON.parse(value) as { state?: string };
        if (failAccepted && parsed.state === "accepted") throw new Error("quota");
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    failAccepted = true;
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      storage,
      null
    );
    // 终态未写成功 = 未提交。
    expect(saved).toBeNull();
    // 恢复写入后，读取不得把 pending 当 accepted 重放。
    failAccepted = false;
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({});
    // 但保留的 pending 登记确实存在（撤销封口证据的前提）。
    const pendingKeys = Object.keys(inner.snapshot()).filter((key) =>
      key.startsWith(attemptLogPrefix(HOST))
    );
    expect(pendingKeys).toHaveLength(1);
    expect(JSON.parse(inner.read(pendingKeys[0]) as string).state).toBe("pending");
  });

  it("停点二：登记写失败 → 零提交、零残留", async () => {
    const inner = memoryStorage();
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.startsWith(attemptLogPrefix(HOST))) throw new Error("quota");
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(saved).toBeNull();
    expect(operationLogIds(inner, HOST)).toEqual([]);
    expect(loadBoardPreferences(HOST, inner).preferences.view.density).toBe("full");
  });

  it("封口后才登记者改投较新轮：每个成功动作恰有一个提交轮", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    // 基线发布：ckpt(1) 已发布并完成。
    expect(
      publishBoardMilestone(
        HOST,
        prefsWith({ projectOrder: ["/a", "/b", "/c"] }),
        inner,
        [],
        0,
        null,
        []
      )
    ).toMatchObject({ kind: "published" });
    // 正常两笔动作（每笔一轮）：验证多轮提交与重试去重。
    const first = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "a", pinned: true, at: 1 },
      inner,
      null
    );
    const second = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "b", pinned: true, at: 2 },
      inner,
      null
    );
    expect(first?.pinned).toEqual({ a: 1 });
    expect(second?.pinned).toEqual({ a: 1, b: 2 });

    // **封口后登记 → 改投**：在 pending 写入之后、封口查询之前把该轮封口。
    // 公开入口自己生成 ID，因此按「pending 写」取轮号注入封口，并记录该 ID 的
    // 全部状态写入（登记 → deferred → 改投 accepted）。
    let sealedRound = 0;
    const lateStates: { state?: string; round?: number }[] = [];
    const racing: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        const parsed = JSON.parse(value) as {
          id?: string;
          round?: number;
          state?: string;
          operation?: { kind?: string; key?: string };
        };
        if (sealedRound === 0 && parsed.state === "pending" && typeof parsed.round === "number") {
          // 登记（pending）已可见之后，另一页封口同一轮。
          sealedRound = parsed.round;
          inner.setItem(`${HOST_SLOT}:seal/0/${parsed.round - 1}`, "1");
        }
        if (parsed.operation?.kind === "pin" && parsed.operation.key === "late") {
          lateStates.push({ state: parsed.state, round: parsed.round });
        }
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    const lateSaved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "late", pinned: true, at: 3 },
      racing,
      null
    );
    expect(sealedRound).toBeGreaterThan(0);
    expect(lateSaved).not.toBeNull();
    // 改投后的动作仍只提交一次（accepted 的轮号大于被封口的轮）。
    const afterLate = loadBoardPreferences(HOST, inner).preferences;
    expect(afterLate.pinned).toMatchObject({ late: 3 });
    expect(loadBoardPreferences(HOST, inner).preferences).toEqual(afterLate);
    // 登记序列必须是 pending → (deferred) → 改投 accepted(轮号更大)。
    expect(lateStates[0]?.state).toBe("pending");
    const acceptedWrite = lateStates.find((entry) => entry.state === "accepted");
    expect(acceptedWrite).toBeDefined();
    expect(acceptedWrite!.round).toBeGreaterThan(sealedRound);

    // **同一动作 ID 重试**：登记路径复用，不重复提交。
    const retried = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "a", pinned: true, at: 1 },
      inner,
      null
    );
    expect(retried?.pinned).toMatchObject({ a: 1 });
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toMatchObject({ a: 1 });

    // 两条动作各自只出现一次（重放恰好一次）。
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toMatchObject({ a: 1, b: 2 });
    // 已应用 ID 有界且无重复。
    const applied = storedSnapshot(inner)?.appliedOperationIds ?? [];
    expect(new Set(applied).size).toBe(applied.length);
  });
});

describe("C06 协议：同轮同值与遍历中裁剪", () => {
  it("A 在 cp/r 写入前暂停，B 完成发布并裁剪，A 恢复后 B 的移组仍在", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    const baseline = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, baseline, inner, [], 0, null, []).kind).toBe("published");

    // A 复核（读取完成前缀视图与 head）。
    const aView = loadBoardPreferences(HOST, inner).preferences;
    const head = JSON.parse(inner.read(`${HOST_SLOT}:cphead`) as string) as { epoch: number };

    // 停点：B 用独立读者提交一次移组并完成压缩（正常轮号，真实裁剪）。
    const bOp = nextBoardPreferenceOperationId();
    inner.setItem(
      attemptLogKey(HOST, 2, bOp),
      JSON.stringify({
        id: bOp,
        round: 2,
        state: "accepted",
        operation: {
          kind: "moveProject",
          movedPath: "/a",
          targetPath: "/b",
          before: false,
          visibleProjectPaths: ["/a", "/b", "/c"],
        },
      })
    );
    // B 通过自己的发布通道落盘（会读取第 2 轮的 accepted）。
    const bView = loadBoardPreferences(HOST, inner).preferences;
    expect(bView.projectOrder).toEqual(["/b", "/a", "/c"]);
    const bPublished = publishBoardMilestone(HOST, bView, inner, [bOp], head.epoch, bOp, [bOp]);
    expect(bPublished.kind).toBe("published");

    // A 恢复：用已过期的 head 发布 → 必须 conflict（不覆盖 B）。
    const stale = publishBoardMilestone(HOST, aView, inner, [], head.epoch, null, []);
    expect(stale).toEqual({ kind: "conflict" });
    // B 的移组仍可读，且不在任何一步丢失。
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
  });

  it("B 在 A 的遍历中间裁剪 → A 放弃残缺候选（不发布旧内容）", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    const baseline = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, baseline, inner, [], 0, null, []).kind).toBe("published");

    const aView = loadBoardPreferences(HOST, inner).preferences;
    const head = JSON.parse(inner.read(`${HOST_SLOT}:cphead`) as string) as { epoch: number };

    // 精确停点：A 完成遍历、读取 cp/(r−1) 时，B 完成整轮提交与压缩。
    // 该点位于 A 的稳定扫描之后、发布前 done(r) 复核之前。
    let interleaved = false;
    const racing: BoardPreferencesStorage = {
      getItem: (key) => {
        if (!interleaved && key === `${HOST_SLOT}:cp/1`) {
          interleaved = true;
          // B 用一份独立完整提交（写 accepted → 封口 → 压缩 → 裁掉原日志）。
          const bId = "0000000000-000009-b";
          inner.setItem(
            attemptLogKey(HOST, 2, bId),
            JSON.stringify({
              id: bId,
              round: 2,
              state: "accepted",
              operation: {
                kind: "moveProject",
                movedPath: "/b",
                targetPath: "/a",
                before: true,
                visibleProjectPaths: ["/a", "/b", "/c"],
              },
            })
          );
          const bMerged = loadBoardPreferences(HOST, inner).preferences;
          expect(bMerged.projectOrder).toEqual(["/b", "/a", "/c"]);
          expect(
            publishBoardMilestone(HOST, bMerged, inner, [bId], head.epoch, bId, [bId]).kind
          ).toBe("published");
          inner.removeItem?.(attemptLogKey(HOST, 2, bId));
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
    const late = publishBoardMilestone(HOST, aView, racing, [], head.epoch, null, []);
    expect(interleaved).toBe(true);
    expect(late).toEqual({ kind: "conflict" });
    // B 的移组（/b 移到 /a 前）在最终读取中仍在。
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
  });
});

describe("C06 协议：冲突顺序与全序重放", () => {
  const from = ["/x", "/y", "/z"];

  /** 独立写者：把一条 accepted 记录直接写入（测试调度器记录成功写入）。 */
  function writeAccepted(
    storage: MemoryStorage,
    id: string,
    round: number,
    operation: Record<string, unknown>
  ): void {
    storage.setItem(
      `${legacyLogPrefix(HOST)}${encodeURIComponent(id)}`,
      JSON.stringify({ id, round, state: "accepted", operation })
    );
  }

  it("两页同时移动同一组：按 (轮号, ID) 全序重放，两种顺序各得精确数组", () => {
    // 全序 = (轮号, ID)。A 的 ID 更小 → A 先重放：[Y,X,Z] → [Y,Z,X]。
    for (const aFirst of [true, false]) {
      const storage = memoryStorage();
      saveBoardPreferences(HOST, prefsWith({ projectOrder: from }), storage);
      publishBoardMilestone(HOST, prefsWith({ projectOrder: from }), storage, [], 0, null, []);
      const aId = "0000000000-000001-a";
      const bId = "0000000000-000002-b";
      const aOp = {
        kind: "moveProject",
        movedPath: "/x",
        targetPath: "/y",
        before: false,
        visibleProjectPaths: from,
      };
      const bOp = {
        kind: "moveProject",
        movedPath: "/x",
        targetPath: "/z",
        before: false,
        visibleProjectPaths: from,
      };
      // 轮号相同、ID 决定顺序；物理写入顺序与 ID 顺序相反。
      // 基线发布已占第 1 轮（done），这两位写者落在第 2 轮。
      for (const [id, op] of aFirst
        ? [
            [bId, bOp],
            [aId, aOp],
          ]
        : [
            [aId, aOp],
            [bId, bOp],
          ]) {
        writeAccepted(storage, id, 2, op);
      }
      // 无论物理写入顺序，重放结果由 (轮号, ID) 唯一决定：[Y,X,Z] → [Y,Z,X]。
      expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
        "/y",
        "/z",
        "/x",
      ]);
    }
  });

  it("第三次移动引用 X：不遗漏、不重复执行", () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: from }), storage);
    publishBoardMilestone(HOST, prefsWith({ projectOrder: from }), storage, [], 0, null, []);
    const ops = [
      {
        id: "0000000000-000001-a",
        operation: {
          kind: "moveProject",
          movedPath: "/x",
          targetPath: "/y",
          before: false,
          visibleProjectPaths: from,
        },
      },
      {
        id: "0000000000-000002-b",
        operation: {
          kind: "moveProject",
          movedPath: "/x",
          targetPath: "/z",
          before: false,
          visibleProjectPaths: from,
        },
      },
      {
        id: "0000000000-000003-c",
        operation: {
          kind: "moveProject",
          movedPath: "/z",
          targetPath: "/x",
          before: true,
          visibleProjectPaths: from,
        },
      },
    ];
    for (const op of ops) writeAccepted(storage, op.id, 2, op.operation);
    const once = loadBoardPreferences(HOST, storage).preferences.projectOrder;
    // 期望 = 按同一全序逐条重放的独立结果。
    const expected = ops.reduce(
      (order, op) =>
        moveProjectGroupRelativeTo(
          order,
          op.operation.visibleProjectPaths,
          op.operation.movedPath,
          op.operation.targetPath,
          op.operation.before
        ),
      [...from]
    );
    expect(once).toEqual(expected);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
  });
});

describe("C06 协议：单调读与错误读取", () => {
  it("迟到旧检查点（cp/ 更小轮号）不改变完成前缀定位", () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    publishBoardMilestone(
      HOST,
      prefsWith({ projectOrder: ["/a", "/b", "/c"] }),
      storage,
      [],
      0,
      null,
      []
    );
    // 正常提交两轮。
    return (async () => {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "a", pinned: true, at: 1 },
        storage,
        null
      );
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "b", pinned: true, at: 2 },
        storage,
        null
      );
      const before = loadBoardPreferences(HOST, storage).preferences;
      // 注入一份伪造的更小轮号检查点（迟到重建旧键）：读取不得倒退。
      const smallKey = `${HOST_SLOT}:cp/1`;
      storage.setItem(
        smallKey,
        JSON.stringify({
          version: 1,
          hostFingerprint: HOST,
          view: { sort: "time", density: "full" },
          pinned: {},
          projectOrder: [],
          round: 1,
          appliedOperationIds: [],
          foldedThroughId: null,
          foldedLogIds: [],
        })
      );
      expect(loadBoardPreferences(HOST, storage).preferences).toMatchObject({
        pinned: before.pinned,
      });
    })();
  });

  it("枚举索引位移（length/key 漂移）时不把未读到的追加登记为已折叠", async () => {
    const inner = memoryStorage({ unrelated: "x" });
    let ownId = "";
    let shifted = false;
    let enumerations = 0;
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.startsWith(attemptLogPrefix(HOST))) {
          ownId = (JSON.parse(value) as { id: string }).id;
        }
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => {
        const result = inner.key?.(index) ?? null;
        if (index === 0) enumerations += 1;
        if (!shifted && enumerations === 3 && index === 0) {
          shifted = true;
          inner.removeItem?.("unrelated");
        }
        return result;
      },
    };
    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "x", pinned: true, at: 1 },
        storage,
        null
      )
    ).not.toBeNull();
    expect(shifted).toBe(true);
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({ x: 1 });
    // 最终读取仍恰好一次。
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({ x: 1 });
    expect(ownId).not.toBe("");
  });

  it("checkpoint 损坏 → 视图不可用但主槽派生值不被抹掉（canPersist=false）", async () => {
    const inner = memoryStorage();
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "x", pinned: true, at: 1 },
      inner,
      null
    );
    const milestoneKeys = Object.keys(inner.snapshot()).filter((key) =>
      key.startsWith(`${HOST_SLOT}:milestone:`)
    );
    expect(milestoneKeys.length).toBeGreaterThan(0);
    // 破坏最新检查点（wheel 高度对应的 cp 与镜像同时损坏）。
    for (const key of milestoneKeys) inner.setItem(key, "{ broken");
    const cpKeys = Object.keys(inner.snapshot()).filter((key) =>
      key.startsWith(`${HOST_SLOT}:cp/`)
    );
    for (const key of cpKeys) inner.setItem(key, "{ broken");
    const loaded = loadBoardPreferences(HOST, inner);
    // 损坏检查点不得被当作空偏好静默重置为可写基线。
    expect(loaded.canPersist).toBe(false);
  });
});

describe("C06 协议：回收与空间", () => {
  it("旧 pin 原始键删除失败后取消置顶，跨 40 轮旧 pin 不复活", async () => {
    const inner = memoryStorage();
    let pinnedLogKey = "";
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        const parsed = JSON.parse(value) as { operation?: { kind?: string; pinned?: boolean } };
        if (!pinnedLogKey && parsed.operation?.kind === "pin" && parsed.operation.pinned === true) {
          pinnedLogKey = key;
        }
        inner.setItem(key, value);
      },
      removeItem: (key) => {
        if (key === pinnedLogKey) throw new Error("delete denied");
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
    expect(pinnedLogKey).not.toBe("");
    // 取消置顶 + 跨多轮压缩（> 40 轮，超过有界窗口）。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "x", pinned: false, at: 2 },
      storage,
      null
    );
    for (let i = 0; i < 40; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: i % 2 ? "full" : "compact" },
        storage,
        null
      );
    }
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({});
    expect(inner.read(pinnedLogKey)).not.toBeNull();
  });

  it("静止并清理后：登记记录与去重元数据都有界", async () => {
    const inner = memoryStorage();
    for (let i = 0; i < 60; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: `k${i}`, pinned: true, at: i + 1 },
        inner,
        null
      );
    }
    const keys = Object.keys(inner.snapshot());
    const opKeys = keys.filter((key) => key.startsWith(attemptLogPrefix(HOST)));
    const applied = storedSnapshot(inner)?.appliedOperationIds ?? [];
    // 全部 60 条动作都已压缩进完成前缀：残留登记不超过一个有界窗口。
    expect(opKeys.length).toBeLessThanOrEqual(32);
    expect(applied.length).toBeLessThanOrEqual(32);
    expect(new Set(applied).size).toBe(applied.length);
    // 证书数量有界：seal/done 合并后每份至多 64 块，远小于逐轮计数。
    const certKeys = keys.filter((key) => key.includes(":seal/") || key.includes(":done/"));
    expect(certKeys.length).toBeLessThanOrEqual(64 * 2 + 8);
    // 终态仍正确：60 条置顶全在。
    expect(Object.keys(loadBoardPreferences(HOST, inner).preferences.pinned)).toHaveLength(60);
  });

  it("永久 pending 阻止裁剪，但其它页仍可继续提交；配额失败返回未提交", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    // 注入一条永久 pending（bleeding 登记）：它属于首轮且没有终态。
    const pendingId = "0000000000-000009-stuck";
    inner.setItem(
      attemptLogKey(HOST, 1, pendingId),
      JSON.stringify({
        id: pendingId,
        round: 1,
        state: "pending",
        operation: { kind: "pin", key: "stuck", pinned: true, at: 9 },
      })
    );
    // 其它页仍可提交（提交点不依赖压缩）。
    const ok = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "fresh", pinned: true, at: 10 },
      inner,
      null
    );
    expect(ok).not.toBeNull();
    expect(ok?.pinned).toEqual({ fresh: 10 });
    // 读取忽略 pending（不把它当已提交），且 pending 键仍在（未裁剪）。
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({ fresh: 10 });
    expect(inner.read(attemptLogKey(HOST, 1, pendingId))).not.toBeNull();
  });
});

describe("C06 协议：故障归属", () => {
  it("done 证书持续写失败且动作多于有界窗口：不得提前裁剪原日志（否则整轮丢失）", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.includes(":done/")) throw new Error("quota");
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    // 40 条 > 有界窗口（32）：只有 done 已持久才允许裁剪，否则整轮动作会丢。
    for (let i = 0; i < 40; i += 1) {
      expect(
        await saveBoardPreferenceOperation(
          HOST,
          { kind: "pin", key: `k${i}`, pinned: true, at: i + 1 },
          storage,
          null
        )
      ).not.toBeNull();
    }
    const loaded = loadBoardPreferences(HOST, storage).preferences;
    // 40 条一条都不少（done 未持久 → 未完成轮的全部 accepted 都必须可重放）。
    expect(Object.keys(loaded.pinned)).toHaveLength(40);
    expect(loaded.pinned.k0).toBe(1);
    expect(loaded.pinned.k39).toBe(40);
  });

  it("done 证书写失败：先落盘的 cp/r 不得让动作丢失，恢复后仍可读", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    let failDone = true;
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (failDone && key.includes(":done/")) throw new Error("quota");
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
    expect(
      await saveBoardPreferenceOperation(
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
      )
    ).not.toBeNull();
    // done 写失败时轮次未完成：未完成轮的 accepted 必须仍在，读取靠它重放。
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
    // 恢复 done 写入后再提交一次：轮次闭合，动作不重复。
    failDone = false;
    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        null
      )
    ).not.toBeNull();
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
  });

  it("检查点写入失败：accepted 仍是提交点，返回已应用视图不谎报回滚", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    let failCheckpoint = true;
    const storage: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (failCheckpoint && key.startsWith(`${HOST_SLOT}:cp/`)) throw new Error("quota");
        inner.setItem(key, value);
      },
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
      storage,
      null
    );
    expect(saved).not.toBeNull();
    expect(saved?.projectOrder).toEqual(["/b", "/a", "/c"]);
    // 恢复写入后刷新：落盘重放结果一致，恰好一次。
    failCheckpoint = false;
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
  });

  it("旧格式冻结迁移：主槽 + 里程碑 + 残余日志规范化为 cp/0，旧日志删除后再读不重复", async () => {
    const inner = memoryStorage();
    // 旧格式现场：主槽带已应用 ID、一条旧版（无 round/state）日志、一份旧里程碑。
    const legacyId = "m0000000-2-old";
    const base = prefsWith({
      pinned: { "claude:a": 7 },
      projectOrder: ["/a", "/b"],
    });
    inner.setItem(HOST_SLOT, JSON.stringify({ ...base, appliedOperationIds: [legacyId] }));
    inner.setItem(
      `${legacyLogPrefix(HOST)}${encodeURIComponent(legacyId)}`,
      JSON.stringify({
        id: legacyId,
        operation: {
          kind: "moveProject",
          movedPath: "/a",
          targetPath: "/b",
          before: true,
          visibleProjectPaths: ["/a", "/b"],
        },
      })
    );
    const migrated = loadBoardPreferences(HOST, inner).preferences;
    expect(Object.keys(migrated.pinned)).toEqual(["claude:a"]);
    // 触发一次提交完成 cp/0 冻结与旧日志折叠。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      inner,
      null
    );
    expect(inner.read(`${HOST_SLOT}:initial`)).not.toBeNull();
    const after = loadBoardPreferences(HOST, inner).preferences;
    expect(after.pinned).toEqual({ "claude:a": 7 });
    expect(after.view.density).toBe("compact");
    // 再读两次不重复移组（旧日志已被折叠/删除或隔离）。
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(after.projectOrder);
    expect(loadBoardPreferences(HOST, inner).preferences).toEqual(after);
  });

  it("host A 的迟到失败回执不改 host B 的偏好与状态", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(
      OTHER_HOST,
      { ...createDefaultBoardPreferences(OTHER_HOST), pinned: { "codex:keep": 7 } },
      inner
    );
    const _otherBefore = inner.read(OTHER_SLOT);
    const gate = deferred();
    const delayedLocks = {
      request<T>(_name: string, _options: { mode: "exclusive" }, callback: () => T | Promise<T>) {
        return gate.promise.then(callback);
      },
    };
    const failingA = guardedStorage(inner, (key) => key.startsWith(HOST_SLOT));
    const lateA = saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      failingA,
      delayedLocks
    );
    const bSaved = await saveBoardPreferenceOperation(
      OTHER_HOST,
      { kind: "pin", key: "claude:new", pinned: true, at: 55 },
      inner,
      null
    );
    expect(bSaved?.pinned).toEqual({ "codex:keep": 7, "claude:new": 55 });
    const otherAfterB = inner.read(OTHER_SLOT);
    gate.resolve();
    await expect(lateA).resolves.toBeNull();
    expect(inner.read(OTHER_SLOT)).toBe(otherAfterB);
    expect(loadBoardPreferences(OTHER_HOST, inner).preferences.pinned).toEqual({
      "codex:keep": 7,
      "claude:new": 55,
    });
    expect(inner.read(HOST_SLOT)).toBeNull();
    expect(operationLogKeys(inner, HOST)).toEqual([]);
  });
});
