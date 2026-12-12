// T08 · IndexedDB 单事务 delta 权威 + 旧 localStorage base 分层回归。
//
// 权威模型：
// - 旧 localStorage 协议只读，每次读取现算 base（cp/h + accepted 尾部 + no-round/late）；
// - IDB 只存新 app 的 delta 操作/检查点；读取 = base 叠加 delta（delta 后写必赢）；
// - 旧键永不写、永不删、不标 migrated；IDB 单事务、常数高度、有界 delta。
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  loadBoardPreferences,
  loadBoardPreferencesFromAuthority,
  moveProjectGroupRelativeTo,
  nextBoardPreferenceOperationId,
  publishBoardMilestone,
  saveBoardPreferenceOperationWithReceipt,
  saveBoardPreferences,
  type BoardPreferences,
} from "@/mobile/board-preferences";

const DB_NAME = "tuvis-board-prefs";
const STORE = "protocol";

let hostCounter = 0;
function freshHost(label: string): string {
  hostCounter += 1;
  return `host-idb-${label}-${hostCounter}-${Math.random().toString(36).slice(2, 8)}`;
}

interface IdbTestState {
  version: 1;
  hostFingerprint: string;
  clock: number;
  attempts: {
    id: string;
    round: number;
    state: string;
    operation: Record<string, unknown>;
    clock: number;
  }[];
  deltaOps: {
    id: string;
    round: number;
    operation: Record<string, unknown>;
    clock: number;
  }[];
  deltaProjectOrder?: string[] | null;
  deltaPinStates?: Record<string, { pinned: boolean; at: number }>;
  sealedThrough: number;
  doneThrough: number;
  checkpoints: Record<
    string,
    BoardPreferences & {
      round: number;
      legacyIds?: string[] | null;
      versions?: Record<string, string>;
      pinFloor?: string | null;
      appliedOperationIds?: string[];
    }
  >;
}

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, 1);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE);
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function readState(host: string): Promise<IdbTestState | null> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readonly");
    const request = tx.objectStore(STORE).get(host);
    let result: IdbTestState | null = null;
    request.onsuccess = () => {
      result = (request.result as IdbTestState | undefined) ?? null;
    };
    tx.oncomplete = () => resolve(result);
    tx.onerror = () => reject(tx.error);
  });
}

async function mutateState(
  host: string,
  mutate: (state: IdbTestState) => void
): Promise<IdbTestState> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readwrite");
    const store = tx.objectStore(STORE);
    const get = store.get(host);
    let result: IdbTestState | null = null;
    get.onsuccess = () => {
      result = get.result as IdbTestState;
      mutate(result);
      store.put(result, host);
    };
    tx.oncomplete = () => resolve(result as IdbTestState);
    tx.onerror = () => reject(tx.error);
    tx.onabort = () => reject(tx.error);
  });
}

function prefsWith(host: string, overrides: Partial<BoardPreferences>): BoardPreferences {
  return { ...createDefaultBoardPreferences(host), ...overrides };
}

function headHeight(state: IdbTestState): number {
  return state.doneThrough;
}

/** 旧 localStorage 键快照（排除新版派生 idb-cache）。 */
function legacyKeys(host: string): Record<string, string> {
  const slot = boardPreferencesStorageKey(host);
  return Object.fromEntries(
    Object.keys(localStorage)
      .filter((key) => key.startsWith(slot) && key !== `${slot}:idb-cache`)
      .sort()
      .map((key) => [key, localStorage.getItem(key) as string])
  );
}

/** 旧协议基线：主槽 + cp1/done1。 */
function seedOldProtocol(host: string, preferences = createDefaultBoardPreferences(host)): void {
  saveBoardPreferences(host, preferences, localStorage);
  expect(publishBoardMilestone(host, preferences, localStorage, [], 0, null, []).kind).toBe(
    "published"
  );
}

function writeOldAccepted(
  host: string,
  round: number,
  id: string,
  clock: number,
  operation: Record<string, unknown>
): string {
  const key = `${boardPreferencesStorageKey(host)}:op/${round}/${encodeURIComponent(id)}`;
  localStorage.setItem(key, JSON.stringify({ id, round, state: "accepted", clock, operation }));
  return key;
}

function writeOldLegacyLog(host: string, id: string, operation: Record<string, unknown>): string {
  const key = `${boardPreferencesStorageKey(host)}:operation:${encodeURIComponent(id)}`;
  localStorage.setItem(key, JSON.stringify({ id, operation }));
  return key;
}

beforeEach(() => {
  localStorage.clear();
});

describe("IDB 事务原子性", () => {
  it("A 的写事务失败 → 零 partial pending；B 发布后 A 重试仍可见", async () => {
    const host = freshHost("atomic");
    const putSpy = vi.spyOn(IDBObjectStore.prototype, "put");
    putSpy.mockImplementationOnce(() => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    });
    const failed = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:a",
      pinned: true,
      at: 1,
    });
    putSpy.mockRestore();
    expect(failed).toBeNull();
    expect(await readState(host)).toBeNull();

    const b = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    expect(b).not.toBeNull();
    const retryA = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:a",
      pinned: true,
      at: 1,
    });
    expect(retryA).not.toBeNull();
    const state = await readState(host);
    expect(state!.attempts.some((attempt) => attempt.state === "pending")).toBe(false);
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).toEqual({ "codex:a": 1 });
    expect(view?.preferences.view.density).toBe("compact");
  });

  it("两页并发 readwrite 事务串行化：两项动作都在，且无 pending 残留", async () => {
    const host = freshHost("concurrent");
    vi.resetModules();
    const pageA = await import("@/mobile/board-preferences");
    vi.resetModules();
    const pageB = await import("@/mobile/board-preferences");
    const [a, b] = await Promise.all([
      pageA.saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: "codex:a",
        pinned: true,
        at: 1,
      }),
      pageB.saveBoardPreferenceOperationWithReceipt(host, {
        kind: "view",
        field: "density",
        value: "compact",
      }),
    ]);
    expect(a).not.toBeNull();
    expect(b).not.toBeNull();
    const state = await readState(host);
    expect(state!.attempts.some((attempt) => attempt.state === "pending")).toBe(false);
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).toEqual({ "codex:a": 1 });
    expect(view?.preferences.view.density).toBe("compact");
  });

  it("受控双事务：A 持有 readwrite 时 B 生产保存阻塞；A abort 后 B 提交并刷新正确", async () => {
    const host = freshHost("locking");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:base",
      pinned: true,
      at: 1,
    });
    const db = await openDb();
    const stateBefore = await readState(host);
    const transactionA = db.transaction(STORE, "readwrite");
    const storeA = transactionA.objectStore(STORE);
    storeA.put(
      { ...stateBefore, hostFingerprint: host, clock: 0, doneThrough: 0, checkpoints: {} },
      host
    );
    let holding = true;
    let cursorRan = false;
    const pump = () => {
      const request = storeA.openCursor();
      request.onsuccess = () => {
        cursorRan = true;
        if (!holding) return;
        const cursor = request.result;
        if (cursor !== null) cursor.continue();
        else pump();
      };
    };
    pump();
    for (let i = 0; i < 20 && !cursorRan; i += 1) {
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
    expect(cursorRan).toBe(true);

    let bSettled = false;
    const bPromise = saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    }).then((receipt) => {
      bSettled = true;
      return receipt;
    });
    for (let i = 0; i < 30; i += 1) {
      await new Promise<void>((resolve) => setImmediate(resolve));
    }
    expect(bSettled).toBe(false);

    holding = false;
    transactionA.abort();
    const bReceipt = await bPromise;
    expect(bSettled).toBe(true);
    expect(bReceipt).not.toBeNull();
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).toEqual({ "codex:base": 1 });
    expect(view?.preferences.view.density).toBe("compact");
    db.close();
  });
});

describe("IDB 格式边界与 delta 体积", () => {
  it("旧 IDB 格式未发布：无 deltaOps 记录按无 delta 处理，不恢复旧 pin/组序", async () => {
    const host = freshHost("old-format");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:keep",
      pinned: true,
      at: 1,
    });
    await mutateState(host, (state) => {
      const raw = state as unknown as Record<string, unknown>;
      delete raw.deltaOps;
      const cp = state.checkpoints[String(state.doneThrough)];
      cp.preferences.pinned = { "codex:old": 9 };
      cp.preferences.projectOrder = ["/legacy/z", "/legacy/a"];
      cp.versions = { "pin:codex:old": "0000000000-000001-old" };
    });
    const view = await loadBoardPreferencesFromAuthority(host);
    // 旧 IDB 格式只存在于未提交工作，不兼容：pin x/组序都不恢复。
    expect(view?.preferences.pinned).toEqual({});
    expect(view?.preferences.projectOrder).toEqual([]);
    // 下一次保存从 base 重新开始，只写新 delta。
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    const after = await loadBoardPreferencesFromAuthority(host);
    expect(after?.preferences.pinned).toEqual({});
    expect(after?.preferences.view.density).toBe("compact");
  });

  it("旧 base 临时读失败：权威读返回 null，不写残缺缓存；恢复后 base+delta 可读", async () => {
    const host = freshHost("base-unreadable");
    const slot = boardPreferencesStorageKey(host);
    seedOldProtocol(host, prefsWith(host, { pinned: { "codex:x": 1 } }));
    const receipt = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    expect(receipt).not.toBeNull();
    const cacheKey = `${slot}:idb-cache`;
    localStorage.removeItem(cacheKey);

    const original = Storage.prototype.getItem;
    const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string
    ) {
      if (key === `${slot}:cp/1`) throw new DOMException("denied", "SecurityError");
      return original.call(this, key);
    });
    const failed = await loadBoardPreferencesFromAuthority(host);
    spy.mockRestore();
    expect(failed).toBeNull();
    expect(localStorage.getItem(cacheKey)).toBeNull();

    const recovered = await loadBoardPreferencesFromAuthority(host);
    expect(recovered?.preferences.pinned).toEqual({ "codex:x": 1 });
    expect(recovered?.preferences.view.density).toBe("compact");
    expect(localStorage.getItem(cacheKey)).not.toBeNull();
  });

  it("delta move 有界：三组反复移动 N 次只存最终组序，不存逐条 visible 数组", async () => {
    const host = freshHost("move-bounded");
    const paths = ["/a", "/b", "/c"];
    seedOldProtocol(host, prefsWith(host, { projectOrder: paths }));
    let expected = [...paths];
    for (let i = 0; i < 60; i += 1) {
      const moved = paths[i % 3];
      const target = paths[(i + 1) % 3];
      const before = i % 2 === 0;
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "moveProject",
        movedPath: moved,
        targetPath: target,
        before,
        visibleProjectPaths: paths,
      });
      expected = moveProjectGroupRelativeTo(expected, paths, moved, target, before);
    }
    const state = await readState(host);
    expect(state!.deltaOps.filter((entry) => entry.operation.kind === "moveProject")).toHaveLength(
      0
    );
    expect((state!.deltaProjectOrder ?? []).length).toBeLessThanOrEqual(3);
    const bytes = new TextEncoder().encode(JSON.stringify(state)).length;
    expect(bytes).toBeLessThan(12_000);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.projectOrder).toEqual(
      expected
    );
  });

  it("delta pin/unpin 有界：多会话只留每会话最终 tombstone，条数不随动作翻倍", async () => {
    const host = freshHost("pin-bounded");
    for (let i = 0; i < 40; i += 1) {
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: `codex:s${i}`,
        pinned: true,
        at: i + 1,
      });
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: `codex:s${i}`,
        pinned: false,
        at: i + 100,
      });
    }
    const state = await readState(host);
    expect(state!.deltaOps.filter((entry) => entry.operation.kind === "pin")).toHaveLength(0);
    const pinStates = Object.entries(state!.deltaPinStates ?? {});
    expect(pinStates).toHaveLength(40);
    expect(pinStates.every(([, value]) => value.pinned === false)).toBe(true);
    const bytes = new TextEncoder().encode(JSON.stringify(state)).length;
    expect(bytes).toBeLessThan(16_000);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.pinned).toEqual({});
  });

  it("N05：唯一会话取消置顶历史只保留 64 个墓碑，有效置顶不被淘汰", async () => {
    const host = freshHost("pin-tombstone-window");
    const livePins = ["codex:live-a", "claude:live-b", "kimi:live-c"];
    for (const [index, key] of livePins.entries()) {
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key,
        pinned: true,
        at: index + 1,
      });
    }
    for (let i = 0; i < 70; i += 1) {
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: `codex:history-${i}`,
        pinned: true,
        at: i + 10,
      });
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: `codex:history-${i}`,
        pinned: false,
        at: i + 100,
      });
    }

    const state = await readState(host);
    const pinStates = Object.entries(state!.deltaPinStates ?? {});
    const tombstones = pinStates.filter(([, value]) => !value.pinned);
    const active = pinStates.filter(([, value]) => value.pinned);
    expect(tombstones).toHaveLength(64);
    expect(active.map(([key]) => key).sort()).toEqual([...livePins].sort());
    expect(pinStates).toHaveLength(67);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.pinned).toEqual({
      "codex:live-a": 1,
      "claude:live-b": 2,
      "kimi:live-c": 3,
    });
  });
});

describe("base + delta 分层视图", () => {
  it("旧 cp1/accepted 晚发现：base 重新计算，旧置顶与新 delta 共存", async () => {
    const host = freshHost("late-cp");
    const saved = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:new",
      pinned: true,
      at: 20,
    });
    expect(saved).not.toBeNull();
    // IDB delta 已存在后才出现旧协议现场。
    seedOldProtocol(host);
    const xId = nextBoardPreferenceOperationId(5000);
    const xKey = writeOldAccepted(host, 2, xId, 5000, {
      kind: "pin",
      key: "codex:x",
      pinned: true,
      at: 10,
    });
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).toEqual({ "codex:x": 10, "codex:new": 20 });
    expect(localStorage.getItem(xKey)).not.toBeNull();
    const state = await readState(host);
    expect(state!.deltaOps.map((entry) => entry.id)).not.toContain(xId);
  });

  it("旧相对移组分批发现：base 每次完整重算，按旧动作顺序", async () => {
    const host = freshHost("late-moves");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    const from = ["/x", "/y", "/z"];
    const firstId = nextBoardPreferenceOperationId(1000);
    const secondId = nextBoardPreferenceOperationId(1001);
    const firstKey = writeOldLegacyLog(host, firstId, {
      kind: "moveProject",
      movedPath: "/z",
      targetPath: "/x",
      before: true,
      visibleProjectPaths: from,
    });
    const firstView = await loadBoardPreferencesFromAuthority(host);
    expect(firstView?.preferences.projectOrder).toEqual(["/z", "/x", "/y"]);

    writeOldLegacyLog(host, secondId, {
      kind: "moveProject",
      movedPath: "/x",
      targetPath: "/y",
      before: false,
      visibleProjectPaths: from,
    });
    const secondView = await loadBoardPreferencesFromAuthority(host);
    expect(secondView?.preferences.projectOrder).toEqual(["/z", "/y", "/x"]);
    expect(localStorage.getItem(firstKey)).not.toBeNull();
  });

  it("旧 pin 晚发现 + 新版 unpin：delta tombstone 最后生效，不复活", async () => {
    const host = freshHost("late-unpin");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:x",
      pinned: true,
      at: 1,
    });
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:x",
      pinned: false,
      at: 2,
    });
    const oldKey = writeOldLegacyLog(host, nextBoardPreferenceOperationId(9000), {
      kind: "pin",
      key: "codex:x",
      pinned: true,
      at: 1,
    });
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).not.toHaveProperty("codex:x");
    expect(localStorage.getItem(oldKey)).not.toBeNull();

    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:x",
      pinned: true,
      at: 3,
    });
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.pinned["codex:x"]).toBe(3);
  });

  it("N05：迁移后真实 legacy 重排可推进已存在路径，后续 IDB 移组仍权威发布", async () => {
    const host = freshHost("post-migration-reorder");
    const paths = ["/a", "/b", "/c"];
    seedOldProtocol(host, prefsWith(host, { projectOrder: paths }));
    const migrated = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "moveProject",
      movedPath: "/c",
      targetPath: "/a",
      before: true,
      visibleProjectPaths: paths,
    });
    expect(migrated?.preferences.projectOrder).toEqual(["/c", "/a", "/b"]);

    // 旧页面在迁移之后真实重排，但其 accepted 记录较晚才被本页枚举到。
    const lateId = nextBoardPreferenceOperationId(migrated!.clock + 1000);
    const lateKey = writeOldAccepted(host, 2, lateId, migrated!.clock + 1000, {
      kind: "moveProject",
      movedPath: "/b",
      targetPath: "/a",
      before: true,
      visibleProjectPaths: paths,
    });
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
    expect(localStorage.getItem(lateKey)).not.toBeNull();

    // 再发生的新 delta 必须重新成为组序后写者，而不是永久让位给 legacy base。
    const next = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "moveProject",
      movedPath: "/a",
      targetPath: "/b",
      before: true,
      visibleProjectPaths: ["/b", "/a", "/c"],
    });
    expect(next?.preferences.projectOrder).toEqual(["/a", "/b", "/c"]);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.projectOrder).toEqual([
      "/a",
      "/b",
      "/c",
    ]);
  });

  it("旧键零写零删：IDB delta 保存前后旧 localStorage 内容完全一致", async () => {
    const host = freshHost("readonly-old");
    seedOldProtocol(
      host,
      prefsWith(host, {
        pinned: { "codex:old": 1 },
        projectOrder: ["/a", "/b"],
      })
    );
    const oldLogKey = writeOldAccepted(host, 2, nextBoardPreferenceOperationId(5000), 5000, {
      kind: "pin",
      key: "codex:tail",
      pinned: true,
      at: 2,
    });
    const before = legacyKeys(host);
    expect(before[oldLogKey]).toBeDefined();

    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:new",
      pinned: true,
      at: 3,
    });
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    expect(legacyKeys(host)).toEqual(before);
    const view = await loadBoardPreferencesFromAuthority(host);
    expect(view?.preferences.pinned).toMatchObject({
      "codex:old": 1,
      "codex:tail": 2,
      "codex:new": 3,
    });
  });
});

describe("IDB 轮集合、pending 与回执", () => {
  it("pending 阻止该轮发布且永不删除", async () => {
    const host = freshHost("pending");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    const before = await readState(host);
    const height = headHeight(before!);
    const pendingId = nextBoardPreferenceOperationId(5000);
    await mutateState(host, (state) => {
      state.attempts.push({
        id: pendingId,
        round: height + 1,
        state: "pending",
        operation: { kind: "pin", key: "codex:stuck", pinned: true, at: 1 },
        clock: 5000,
      });
      state.sealedThrough = Math.max(state.sealedThrough, height + 1);
    });
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "sort",
      value: "project",
    });
    const state = await readState(host);
    expect(state!.attempts.some((attempt) => attempt.id === pendingId)).toBe(true);
    expect(headHeight(state!)).toBe(height);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.pinned).not.toHaveProperty(
      "codex:stuck"
    );
  });

  it("回执在同一事务读出：后续回执包含前序动作、token 单调、同步缓存一致", async () => {
    const host = freshHost("receipt");
    const first = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:a",
      pinned: true,
      at: 1,
    });
    const second = await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    expect(first).not.toBeNull();
    expect(second).not.toBeNull();
    expect(second!.clock).toBeGreaterThan(first!.clock);
    expect(second!.height).toBeGreaterThanOrEqual(first!.height);
    expect(second!.preferences.pinned).toEqual({ "codex:a": 1 });
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences).toEqual(
      second!.preferences
    );
    expect(loadBoardPreferences(host).preferences).toEqual(second!.preferences);
  });

  it("缓存平铺格式可被新 realm 同步读取", async () => {
    const host = freshHost("cache");
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "pin",
      key: "codex:cache",
      pinned: true,
      at: 1,
    });
    await saveBoardPreferenceOperationWithReceipt(host, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    const raw = JSON.parse(
      localStorage.getItem(`${boardPreferencesStorageKey(host)}:idb-cache`) as string
    ) as Record<string, unknown>;
    expect(raw.view).toEqual({ sort: "time", density: "compact" });
    expect(raw.preferences).toBeUndefined();

    vi.resetModules();
    const fresh = await import("@/mobile/board-preferences");
    const sync = fresh.loadBoardPreferences(host);
    expect(sync.canPersist).toBe(true);
    expect(sync.preferences.pinned["codex:cache"]).toBe(1);
    expect(sync.preferences.view.density).toBe("compact");
  });

  it("indexedDB 不可用 → 保存 null、读取只读；旧键不写", async () => {
    const host = freshHost("unavailable");
    const original = globalThis.indexedDB;
    vi.stubGlobal("indexedDB", undefined);
    try {
      const receipt = await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: "codex:a",
        pinned: true,
        at: 1,
      });
      expect(receipt).toBeNull();
      expect(loadBoardPreferences(host).canPersist).toBe(false);
      expect(legacyKeys(host)).toEqual({});
    } finally {
      vi.stubGlobal("indexedDB", original);
    }
  });

  it("200 轮 delta 记录与派生镜像字节有界", async () => {
    const host = freshHost("long");
    for (let i = 0; i < 200; i += 1) {
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "view",
        field: "density",
        value: i % 2 === 0 ? "compact" : "full",
      });
    }
    const state = await readState(host);
    expect(state!.doneThrough).toBe(200);
    expect(state!.sealedThrough).toBe(200);
    expect(state!.attempts.length).toBeLessThanOrEqual(32);
    // 同一 view 目标压成最新一条 delta 操作。
    expect(state!.deltaOps).toHaveLength(1);
    expect(Object.keys(state!.checkpoints).length).toBeLessThanOrEqual(3);
    const encoder = new TextEncoder();
    const recordBytes = encoder.encode(JSON.stringify(state)).length;
    const cacheBytes = encoder.encode(
      localStorage.getItem(`${boardPreferencesStorageKey(host)}:idb-cache`) ?? ""
    ).length;
    const legacy = legacyKeys(host);
    const legacyBytes = encoder.encode(JSON.stringify(legacy)).length;
    expect(recordBytes).toBeLessThan(20_000);
    expect(cacheBytes).toBeLessThan(2_000);
    // 旧键零写：全新 host 不产生旧协议键（仅派生 cache）。
    expect(legacy).toEqual({});
    expect(legacyBytes).toBeLessThan(10);
    expect((await loadBoardPreferencesFromAuthority(host))?.preferences.view.density).toBe("full");
  });
});
