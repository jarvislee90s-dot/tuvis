// T08（C06／I1）补充回归：权威检查点与临时重放分离、发布/覆盖/裁剪无丢失证明、
// 迟到旧操作水位、迁移、容量失败、长周期压缩与两页 realm 交错。
//
// 夹具纪律：
// - 只用正常轮号（从完成前缀推进），不使用「第 999 轮但未裁剪」的假尾部来证明竞态；
// - 停点测试的另一页发布必须走真实发布路径并让它**实际删除**原日志（>32 条新日志
//   把目标日志挤出有界保留窗口），而不是测试手工删键；
// - 断言原始协议数据（cp 载荷、versions、appliedOperationIds、cphead、里程碑、
//   键数/字节），不只比较对象 id。
import { describe, expect, it, vi } from "vitest";
import {
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  loadBoardPreferences,
  nextBoardPreferenceOperationId,
  publishBoardMilestone,
  saveBoardPreferenceOperation,
  saveBoardPreferenceOperationWithReceipt,
  saveBoardPreferences,
  type BoardPreferences,
  type BoardPreferencesStorage,
} from "@/mobile/board-preferences";

const HOST = "host-t08-mac";
const SLOT = boardPreferencesStorageKey(HOST);
const OP_PREFIX = `${SLOT}:operation:`;
const ATTEMPT_PREFIX = `${SLOT}:op/`;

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

/** 只让命中条件的键写入抛错；其余读写/枚举原样委托（模拟配额只卡住一部分键）。 */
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

function prefsWith(overrides: Partial<BoardPreferences>): BoardPreferences {
  return { ...createDefaultBoardPreferences(HOST), ...overrides };
}

function operationKey(id: string): string {
  return `${OP_PREFIX}${encodeURIComponent(id)}`;
}

function attemptKey(round: number, id: string): string {
  return `${ATTEMPT_PREFIX}${round}/${encodeURIComponent(id)}`;
}

function attemptKeys(storage: MemoryStorage): string[] {
  return snapshotKeys(storage).filter((key) => key.startsWith(ATTEMPT_PREFIX));
}

function snapshotKeys(storage: MemoryStorage): string[] {
  return Object.keys(storage.snapshot());
}

function checkpointKeys(storage: MemoryStorage): string[] {
  return snapshotKeys(storage).filter((key) => key.startsWith(`${SLOT}:cp/`));
}

interface CheckpointPayload extends BoardPreferences {
  round: number;
  clock?: number;
  legacyIds?: string[] | null;
  appliedOperationIds?: string[];
  foldedLogIds?: string[];
  foldedThroughId?: string | null;
  versions?: Record<string, string>;
  pinFloor?: string | null;
  parentDigest?: string | null;
  digest?: string | null;
}

function checkpointPayloads(storage: MemoryStorage): CheckpointPayload[] {
  return checkpointKeys(storage).map((key) => {
    const parsed = JSON.parse(storage.read(key) as string) as CheckpointPayload;
    return parsed;
  });
}

function latestCheckpoint(storage: MemoryStorage): CheckpointPayload {
  const payloads = checkpointPayloads(storage).sort((a, b) => a.round - b.round);
  const latest = payloads[payloads.length - 1];
  if (!latest) throw new Error("missing checkpoint");
  return latest;
}

function headRound(storage: MemoryStorage): number {
  const raw = storage.read(`${SLOT}:cphead`);
  if (!raw) throw new Error("missing cphead");
  return (JSON.parse(raw) as { round: number }).round;
}

function headEpoch(storage: MemoryStorage): number {
  const raw = storage.read(`${SLOT}:cphead`);
  if (!raw) throw new Error("missing cphead");
  return (JSON.parse(raw) as { epoch: number }).epoch;
}

function headClock(storage: MemoryStorage): number {
  const raw = storage.read(`${SLOT}:cphead`);
  if (!raw) throw new Error("missing cphead");
  return (JSON.parse(raw) as { clock: number }).clock;
}

function innerRead(storage: MemoryStorage, key: string): string | null {
  return storage.read(key);
}

function milestoneKeys(storage: MemoryStorage): string[] {
  return snapshotKeys(storage).filter((key) => key.startsWith(`${SLOT}:milestone:`));
}

function latestMilestone(storage: MemoryStorage): {
  round: number;
  pinned: Record<string, number>;
  projectOrder: string[];
} {
  const keys = milestoneKeys(storage);
  if (keys.length === 0) throw new Error("missing milestone");
  const epoch = Math.max(...keys.map((key) => Number(key.slice(`${SLOT}:milestone:`.length))));
  const payload = JSON.parse(
    storage.read(`${SLOT}:milestone:${String(epoch).padStart(16, "0")}`) as string
  ) as CheckpointPayload;
  return { round: payload.round, pinned: payload.pinned, projectOrder: payload.projectOrder };
}

function totalBytes(storage: MemoryStorage): number {
  const encoder = new TextEncoder();
  return Object.entries(storage.snapshot()).reduce(
    (sum, [key, value]) => sum + encoder.encode(key).length + encoder.encode(value).length,
    0
  );
}

/** 独立写者：把一条 accepted 记录直接写入正常轮号（调度器记录成功写）。 */
function writeAccepted(
  storage: MemoryStorage,
  id: string,
  round: number,
  operation: Record<string, unknown>
): void {
  storage.setItem(
    attemptKey(round, id),
    JSON.stringify({ id, round, state: "accepted", operation })
  );
}

/** 另一页通过真实发布路径推进一轮（含真实裁剪）。 */
function publishRoundThroughPage(storage: MemoryStorage, acceptedId: string, round: number): void {
  expect(headRound(storage)).toBeLessThan(round);
  const merged = loadBoardPreferences(HOST, storage).preferences;
  const result = publishBoardMilestone(
    HOST,
    merged,
    storage,
    [acceptedId],
    headEpoch(storage),
    acceptedId,
    [acceptedId]
  );
  expect(result.kind).toBe("published");
  expect(headRound(storage)).toBe(round);
}

describe("T08：权威检查点与本次读取临时重放", () => {
  it("尾部只临时重放（不写 cp）；下一次压缩才把同一 ID 写进权威检查点", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    const baseRound = headRound(storage);
    const cpCountBefore = checkpointKeys(storage).length;
    const latestBefore = latestCheckpoint(storage);

    // 另一个写者在下一轮 accepted 后暂停；日志可见，但尚未写进任何 cp。
    const lateId = nextBoardPreferenceOperationId();
    const appliedBefore = latestBefore.appliedOperationIds ?? [];
    expect(appliedBefore.length === 0 || lateId > appliedBefore[appliedBefore.length - 1]).toBe(
      true
    );
    writeAccepted(storage, lateId, baseRound + 1, {
      kind: "pin",
      key: "codex:late",
      pinned: true,
      at: 77,
    });

    const temporary = loadBoardPreferences(HOST, storage).preferences;
    expect(temporary.pinned).toEqual({ "codex:late": 77 });
    // 本次读取是临时重放：cp 数量与载荷都没变，lateId 不在权威覆盖存证里。
    expect(checkpointKeys(storage)).toHaveLength(cpCountBefore);
    expect(latestCheckpoint(storage)).toEqual(latestBefore);
    expect(latestBefore.appliedOperationIds ?? []).not.toContain(lateId);
    // 重复读取仍只应用一次（从 cp 重新计算，不是累加日志）。
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:late": 77,
    });

    // 下一次真实提交触发压缩：lateId 进入权威 cp 的覆盖窗口与目标水位。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      storage,
      null
    );
    const latest = latestCheckpoint(storage);
    // 临时尾部与本次新动作在同一轮被压缩成权威检查点。
    expect(latest.round).toBe(baseRound + 1);
    expect(latest.appliedOperationIds ?? []).toContain(lateId);
    const pinVersions = Object.entries(latest.versions ?? {}).filter(
      ([target]) => target === "pin:codex:late"
    );
    expect(pinVersions).toEqual([["pin:codex:late", lateId]]);
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:late": 77,
    });
  });
});

describe("T08：迟到旧操作（目标水位）", () => {
  it("更早 ID 的迟到密度操作不得盖过之后保存的新密度，折叠后也只生效一次", async () => {
    const storage = memoryStorage();
    // 先取号（动作创建时刻早于 B），但日志迟到落盘。
    const lateId = nextBoardPreferenceOperationId();
    const first = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(first?.view.density).toBe("compact");
    const newer = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      storage,
      null
    );
    expect(newer?.view.density).toBe("full");
    const newerVersion = latestCheckpoint(storage).versions?.["view:density"];
    expect(newerVersion).toBeDefined();
    expect(newerVersion! > lateId).toBe(true);

    // 迟到旧操作在封口后的更高轮 accepted 落盘（正常轮号，不是 999 夹具）。
    const lateRound = headRound(storage) + 1;
    writeAccepted(storage, lateId, lateRound, {
      kind: "view",
      field: "density",
      value: "compact",
    });
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
    // 刷新复读：不重复、不反转。
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");

    // 折叠它：ID 进入覆盖窗口，但目标水位仍是更新的 B。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      storage,
      null
    );
    const folded = latestCheckpoint(storage);
    expect(folded.appliedOperationIds ?? []).toContain(lateId);
    expect(folded.versions?.["view:density"]).toBe(newerVersion);
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 1,
    });
  });

  it("更早 ID 的迟到取消置顶不得取代之后保存的置顶（按置顶键水位）", async () => {
    const storage = memoryStorage();
    const lateUnpinId = nextBoardPreferenceOperationId();
    // B 之后保存：置顶 x。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 100 },
      storage,
      null
    );
    const pinVersion = latestCheckpoint(storage).versions?.["pin:codex:x"];
    expect(pinVersion).toBeDefined();
    expect(pinVersion! > lateUnpinId).toBe(true);

    // A 的迟到旧取消置顶（同一键）：不得删掉 B 之后保存的置顶。
    writeAccepted(storage, lateUnpinId, headRound(storage) + 1, {
      kind: "pin",
      key: "codex:x",
      pinned: false,
      at: 50,
    });
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 100,
    });
    // 同一迟到批次里针对另一个键的旧置顶仍应用一次（不因一个键被取代整条丢弃）。
    writeAccepted(storage, nextBoardPreferenceOperationId(), headRound(storage) + 1, {
      kind: "pin",
      key: "codex:y",
      pinned: true,
      at: 60,
    });
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 100,
      "codex:y": 60,
    });

    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(latestCheckpoint(storage).versions?.["pin:codex:x"]).toBe(pinVersion);
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).toEqual({
      "codex:x": 100,
      "codex:y": 60,
    });
  });

  it("超过水位窗口的当前置顶仍保留写入者水位：70 个置顶键不被墓碑窗口挤掉", async () => {
    const storage = memoryStorage();
    const lateUnpinId = nextBoardPreferenceOperationId();
    for (let i = 0; i < 70; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: `codex:many${i}`, pinned: true, at: i + 1 },
        storage,
        null
      );
    }
    const latest = latestCheckpoint(storage);
    const pinTargets = Object.keys(latest.versions ?? {}).filter((target) =>
      target.startsWith("pin:")
    );
    // 当前置顶是「essential」水位：数量跟随真实置顶记录，不受 64 条墓碑窗口限制。
    expect(pinTargets).toHaveLength(70);
    expect(Object.keys(latest.pinned)).toHaveLength(70);

    // 迟到旧取消置顶针对第 1 个置顶键（其水位即使排在最旧也不能被淘汰）。
    writeAccepted(storage, lateUnpinId, headRound(storage) + 1, {
      kind: "pin",
      key: "codex:many0",
      pinned: false,
      at: 1,
    });
    const pinned = loadBoardPreferences(HOST, storage).preferences.pinned;
    expect(pinned["codex:many0"]).toBe(1);
    expect(Object.keys(pinned)).toHaveLength(70);
  });

  it("更早 ID 的迟到移组不得盖过之后保存的新组序（非幂等操作按次水位）", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    const lateId = nextBoardPreferenceOperationId();
    const visible = ["/a", "/b", "/c"];
    // B1：a 移到 b 后 → [b,a,c]；B2：b 移到 c 后 → [a,c,b]。
    await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/a",
        targetPath: "/b",
        before: false,
        visibleProjectPaths: visible,
      },
      storage,
      null
    );
    await saveBoardPreferenceOperation(
      HOST,
      {
        kind: "moveProject",
        movedPath: "/b",
        targetPath: "/c",
        before: false,
        visibleProjectPaths: visible,
      },
      storage,
      null
    );
    const expected = ["/a", "/c", "/b"];
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
    const orderVersion = latestCheckpoint(storage).versions?.projectOrder;
    expect(orderVersion! > lateId).toBe(true);

    // A 的迟到旧移组：c 移到 a 前。若按到达顺序应用会得到 [c,a,b]。
    writeAccepted(storage, lateId, headRound(storage) + 1, {
      kind: "moveProject",
      movedPath: "/c",
      targetPath: "/a",
      before: true,
      visibleProjectPaths: visible,
    });
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);

    // 折叠后仍保持新组序：旧操作被考虑一次，但不再改变状态。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(latestCheckpoint(storage).appliedOperationIds ?? []).toContain(lateId);
    expect(latestCheckpoint(storage).versions?.projectOrder).toBe(orderVersion);
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual(expected);
  });
});

describe("T08：两个停点 · 另一页发布并真实裁剪原日志", () => {
  it("停点甲：publishBoardMilestone 在权威 cp 写入前暂停，另一页推进 40 轮并删掉原日志", () => {
    const inner = memoryStorage();
    const base = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    saveBoardPreferences(HOST, base, inner);
    const initial = publishBoardMilestone(HOST, base, inner, [], 0, null, []);
    expect(initial.kind).toBe("published");
    const initialState = initial as { epoch: number };

    // B 的移组先以 accepted 落在第 2 轮；A 稍后会封第 2 轮并在扫描中读到它。
    const moveId = nextBoardPreferenceOperationId();
    writeAccepted(inner, moveId, 2, {
      kind: "moveProject",
      movedPath: "/a",
      targetPath: "/b",
      before: false,
      visibleProjectPaths: ["/a", "/b", "/c"],
    });

    let stopHit = false;
    let pageBPublished = 0;
    let moveLogDeleted = false;
    const pendingId = nextBoardPreferenceOperationId();
    const hooked: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (!stopHit && key === `${SLOT}:cp/2`) {
          stopHit = true;
          // —— 停点：A 的候选已经算完，但真正权威的 cp/2 还没落盘 ——
          // 另一页用真实发布路径推进：第 2 轮（含 B 移组）+ 40 条置顶。
          publishRoundThroughPage(inner, moveId, 2);
          for (let i = 0; i < 40; i += 1) {
            const id = nextBoardPreferenceOperationId();
            const round = 3 + i;
            writeAccepted(inner, id, round, {
              kind: "pin",
              key: `codex:p${i}`,
              pinned: true,
              at: i + 1,
            });
            publishRoundThroughPage(inner, id, round);
            pageBPublished += 1;
          }
          // 目标日志已被真实裁剪（>32 条更新日志把它挤出保留窗口）。
          moveLogDeleted = inner.read(attemptKey(2, moveId)) === null;
          // 未决尝试在任何裁剪下都必须保留。
          inner.setItem(
            attemptKey(2, pendingId),
            JSON.stringify({
              id: pendingId,
              round: 2,
              state: "pending",
              operation: { kind: "pin", key: "stuck", pinned: true, at: 9 },
            })
          );
        }
        inner.setItem(key, value);
      },
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };

    const lateA = publishBoardMilestone(HOST, base, hooked, [], initialState.epoch, null, []);
    expect(stopHit).toBe(true);
    expect(pageBPublished).toBe(40);
    expect(moveLogDeleted).toBe(true);
    expect(inner.read(attemptKey(2, pendingId))).not.toBeNull();
    expect(lateA.kind).toBe("published");

    // 无丢失：B 的移组与 40 条置顶都在；A 的迟到低轮发布没有回退水位/可观察检查点。
    const final = loadBoardPreferences(HOST, inner).preferences;
    expect(final.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(Object.keys(final.pinned)).toHaveLength(40);
    expect(final.pinned["codex:p0"]).toBe(1);
    expect(final.pinned["codex:p39"]).toBe(40);
    expect(headRound(inner)).toBe(42);
    expect(latestMilestone(inner).round).toBe(42);
    expect(Object.keys(latestMilestone(inner).pinned)).toHaveLength(40);
    // 检查点不按轮累积：initial + 最近两个 cp。
    expect(checkpointKeys(inner).length).toBeLessThanOrEqual(2);
    expect(milestoneKeys(inner)).toHaveLength(1);
    // 未决记录不参与重放。
    expect(loadBoardPreferences(HOST, inner).preferences.pinned.stuck).toBeUndefined();
  });

  it("停点乙：saveBoardPreferenceOperation 的压缩在权威 cp 写入前暂停，另一页推进并删掉原日志", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    const base = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, base, inner, [], 0, null, []).kind).toBe("published");

    let aOperationId = "";
    let stopHit = false;
    let pageBPublished = 0;
    let aLogDeleted = false;
    const hooked: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.startsWith(ATTEMPT_PREFIX)) {
          const parsed = JSON.parse(value) as {
            id?: string;
            state?: string;
            operation?: { kind?: string };
          };
          if (
            aOperationId === "" &&
            parsed.state === "accepted" &&
            parsed.operation?.kind === "moveProject"
          ) {
            aOperationId = parsed.id ?? "";
          }
        }
        if (!stopHit && key === `${SLOT}:cp/2`) {
          stopHit = true;
          // —— 停点：accepted 已提交，压缩候选已算完，权威 cp/2 尚未落盘 ——
          expect(aOperationId).not.toBe("");
          publishRoundThroughPage(inner, aOperationId, 2);
          for (let i = 0; i < 40; i += 1) {
            const id = nextBoardPreferenceOperationId();
            const round = 3 + i;
            writeAccepted(inner, id, round, {
              kind: "pin",
              key: `codex:q${i}`,
              pinned: true,
              at: i + 1,
            });
            publishRoundThroughPage(inner, id, round);
            pageBPublished += 1;
          }
          aLogDeleted = inner.read(attemptKey(2, aOperationId)) === null;
        }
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
      hooked,
      null
    );
    expect(stopHit).toBe(true);
    expect(pageBPublished).toBe(40);
    expect(aLogDeleted).toBe(true);
    expect(saved).not.toBeNull();
    expect(saved?.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(Object.keys(saved?.pinned ?? {})).toHaveLength(40);

    const final = loadBoardPreferences(HOST, inner).preferences;
    expect(final.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(Object.keys(final.pinned)).toHaveLength(40);
    expect(headRound(inner)).toBe(42);
    expect(latestMilestone(inner).round).toBe(42);
    expect(Object.keys(latestMilestone(inner).pinned)).toHaveLength(40);
    expect(checkpointKeys(inner).length).toBeLessThanOrEqual(2);
    expect(milestoneKeys(inner)).toHaveLength(1);
    // 派生快照与协议视图一致（不把临时重放当权威，也不丢已提交动作）。
    const snapshot = JSON.parse(inner.read(SLOT) as string) as BoardPreferences & {
      appliedOperationIds?: string[];
    };
    expect(snapshot.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(Object.keys(snapshot.pinned)).toHaveLength(40);
    expect(attemptKeys(inner).length).toBeLessThanOrEqual(32);
  });
});

describe("T08：迁移、容量失败与长周期压缩", () => {
  it("旧格式迁移无损；迁移后迟到的更旧 legacy 操作不覆盖新密度且只折叠一次", async () => {
    const inner = memoryStorage();
    const legacyMoveId = "m0000000-2-old";
    const legacySlot = prefsWith({
      view: { sort: "project", density: "compact" },
      pinned: { "claude:a": 7 },
      projectOrder: ["/a", "/b"],
    });
    inner.setItem(SLOT, JSON.stringify({ ...legacySlot, appliedOperationIds: [] }));
    inner.setItem(
      operationKey(legacyMoveId),
      JSON.stringify({
        id: legacyMoveId,
        operation: {
          kind: "moveProject",
          movedPath: "/b",
          targetPath: "/a",
          before: true,
          visibleProjectPaths: ["/a", "/b"],
        },
      })
    );

    // 迁移 + 新密度（v2）：cp/0 冻结旧视图，旧日志按动作加入 cp/0 的覆盖/水位。
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "full" },
      inner,
      null
    );
    expect(saved?.view.density).toBe("full");
    expect(saved?.pinned).toEqual({ "claude:a": 7 });
    expect(saved?.projectOrder).toEqual(["/b", "/a"]);
    const migrated = latestCheckpoint(inner);
    expect(migrated.versions?.projectOrder).toBe(legacyMoveId);
    expect(inner.read(`${SLOT}:initial`)).not.toBeNull();

    // 迁移后才落盘的更旧 legacy 日志（无轮号）：密度不得被它改回 compact。
    const lateLegacyId = "m0000000-1-late";
    inner.setItem(
      operationKey(lateLegacyId),
      JSON.stringify({
        id: lateLegacyId,
        operation: { kind: "view", field: "density", value: "compact" },
      })
    );
    expect(loadBoardPreferences(HOST, inner).preferences.view.density).toBe("full");
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a"]);
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({ "claude:a": 7 });

    // 无轮号尾部永不折叠：late legacy 不进 cp，但每次读取只应用一次，
    // 且密度水位保持 v2 的新写入者（不被旧日志覆盖）。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "claude:b", pinned: true, at: 2 },
      inner,
      null
    );
    const folded = latestCheckpoint(inner);
    expect(folded.appliedOperationIds ?? []).not.toContain(lateLegacyId);
    expect(folded.legacyIds ?? []).not.toContain(lateLegacyId);
    expect(folded.versions?.["view:density"]).not.toBe(lateLegacyId);
    expect(loadBoardPreferences(HOST, inner).preferences.view.density).toBe("full");
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a"]);
  });

  it("容量失败：accepted 提交但 cp/done 写不进 → 返回已提交视图，权威检查点不推进；恢复后一次折叠", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b"] }), inner);
    let failPublish = true;
    const flaky = guardedStorage(inner, (key) => {
      if (!failPublish) return false;
      return (
        key.startsWith(`${SLOT}:cp/`) ||
        key.startsWith(`${SLOT}:done/`) ||
        key.startsWith(`${SLOT}:milestone:`) ||
        key === `${SLOT}:cphead`
      );
    });

    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:quota", pinned: true, at: 5 },
      flaky,
      null
    );
    expect(saved).not.toBeNull();
    expect(saved?.pinned).toEqual({ "codex:quota": 5 });
    expect(checkpointKeys(inner)).toHaveLength(0);
    expect(inner.read(`${SLOT}:cphead`)).toBeNull();
    // 临时重放可见且稳定；不假装权威检查点已推进。
    expect(loadBoardPreferences(HOST, flaky).preferences.pinned).toEqual({
      "codex:quota": 5,
    });
    expect(loadBoardPreferences(HOST, flaky).preferences.pinned).toEqual({
      "codex:quota": 5,
    });

    failPublish = false;
    const second = await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:quota2", pinned: true, at: 6 },
      flaky,
      null
    );
    expect(second?.pinned).toEqual({ "codex:quota": 5, "codex:quota2": 6 });
    const checkpoint = latestCheckpoint(inner);
    expect(checkpoint.round).toBe(2);
    expect(new Set(checkpoint.appliedOperationIds ?? []).size).toBe(
      (checkpoint.appliedOperationIds ?? []).length
    );
    expect(loadBoardPreferences(HOST, inner).preferences.pinned).toEqual({
      "codex:quota": 5,
      "codex:quota2": 6,
    });

    // accepted 本身写不进 → 真实失败（返回 null、零残留、默认值）。
    const innerBroken = memoryStorage();
    const broken = guardedStorage(
      innerBroken,
      (key) => key.startsWith(OP_PREFIX) || key.startsWith(ATTEMPT_PREFIX)
    );
    await expect(
      saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        broken,
        null
      )
    ).resolves.toBeNull();
    expect(attemptKeys(innerBroken)).toHaveLength(0);
    expect(loadBoardPreferences(HOST, innerBroken).preferences.view.density).toBe("full");
  });

  it("长周期压缩：协议键、完整检查点、兼容里程碑与字节都有界", async () => {
    const storage = memoryStorage();
    for (let i = 0; i < 200; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: i % 2 === 0 ? "compact" : "full" },
        storage,
        null
      );
    }
    const keys = snapshotKeys(storage);
    expect(attemptKeys(storage).length).toBeLessThanOrEqual(32);

    // 完整检查点只保留 initial + 最近两个轮号；每个载荷字段齐全且轮号与键一致。
    const cpKeys = checkpointKeys(storage);
    expect(cpKeys).toHaveLength(2);
    expect(keys.filter((key) => key === `${SLOT}:initial`)).toHaveLength(1);
    for (const key of cpKeys) {
      const expectedRound = Number(key.slice(`${SLOT}:cp/`.length));
      const payload = JSON.parse(storage.read(key) as string) as CheckpointPayload;
      expect(payload).toMatchObject({
        version: 1,
        hostFingerprint: HOST,
        round: expectedRound,
      });
      expect(payload.view).toEqual({ sort: expect.any(String), density: expect.any(String) });
      expect(typeof payload.pinned).toBe("object");
      expect(Array.isArray(payload.projectOrder)).toBe(true);
      expect(Array.isArray(payload.appliedOperationIds)).toBe(true);
      expect(Array.isArray(payload.foldedLogIds)).toBe(true);
      expect(typeof payload.versions).toBe("object");
      expect(typeof payload.clock).toBe("number");
      expect(Array.isArray(payload.legacyIds)).toBe(true);
      expect((payload.legacyIds ?? []).length).toBeLessThanOrEqual(128);
      expect((payload.appliedOperationIds ?? []).length).toBeLessThanOrEqual(32);
      expect((payload.foldedLogIds ?? []).length).toBeLessThanOrEqual(32);
      expect(new Set(payload.appliedOperationIds ?? []).size).toBe(
        (payload.appliedOperationIds ?? []).length
      );
      expect(payload.pinFloor === null || typeof payload.pinFloor === "string").toBe(true);
      expect(payload.digest).toMatch(/^[0-9a-f]{8}$/);
      expect(
        payload.parentDigest === null || /^[0-9a-f]{8}$/.test(payload.parentDigest ?? "")
      ).toBe(true);
    }
    const latest = latestCheckpoint(storage);
    expect(latest.round).toBe(200);
    expect(latest.view.density).toBe("full");
    // 里程碑只有最新一份，且与最新检查点同轮。
    expect(milestoneKeys(storage)).toHaveLength(1);
    expect(latestMilestone(storage).round).toBe(200);
    // 水位一个键、隔离名单至多一个键、证书按区间合并后有界。
    expect(keys.filter((key) => key === `${SLOT}:cphead`)).toHaveLength(1);
    expect(keys.filter((key) => key === `${SLOT}:cpq`).length).toBeLessThanOrEqual(1);
    const certificateKeys = keys.filter(
      (key) => key.startsWith(`${SLOT}:seal/`) || key.startsWith(`${SLOT}:done/`)
    );
    expect(certificateKeys.length).toBeLessThanOrEqual(64 * 2 + 8);
    // 全部协议键都在已知分类内，没有漏计的其它前缀。
    const known = (key: string) =>
      key === SLOT ||
      key.startsWith(OP_PREFIX) ||
      key.startsWith(ATTEMPT_PREFIX) ||
      key.startsWith(`${SLOT}:late/`) ||
      key.startsWith(`${SLOT}:cp/`) ||
      key === `${SLOT}:initial` ||
      key === `${SLOT}:cphead` ||
      key === `${SLOT}:cpq` ||
      key.startsWith(`${SLOT}:milestone:`) ||
      key.startsWith(`${SLOT}:seal/`) ||
      key.startsWith(`${SLOT}:done/`);
    expect(keys.filter((key) => key.startsWith(SLOT) && !known(key))).toEqual([]);
    const protocolKeys = keys.filter((key) => key.startsWith(`${SLOT}:`));
    expect(protocolKeys.length).toBeLessThanOrEqual(32 + 2 + 1 + 1 + 1 + 1 + (64 * 2 + 8));
    // 全部协议键的字节总量有界（200 轮不随轮号线性增长）。
    expect(totalBytes(storage)).toBeLessThan(16_000);
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });
});

describe("T08：同源两页 realm 与刷新", () => {
  it("两个独立模块 realm 无 Web Locks 并发提交，刷新/新页收敛且两项都在", async () => {
    const storage = memoryStorage();
    vi.resetModules();
    const pageA = await import("@/mobile/board-preferences");
    vi.resetModules();
    const pageB = await import("@/mobile/board-preferences");
    expect(pageA).not.toBe(pageB);

    const [pinResult, densityResult] = await Promise.all([
      pageA.saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: "codex:pageA", pinned: true, at: 11 },
        storage,
        null
      ),
      pageB.saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        null
      ),
    ]);
    expect(pinResult).not.toBeNull();
    expect(densityResult).not.toBeNull();

    // 第三页（新刷新 realm）读共享存储：两项都保留且各只出现一次。
    vi.resetModules();
    const refreshed = await import("@/mobile/board-preferences");
    const loaded = refreshed.loadBoardPreferences(HOST, storage).preferences;
    expect(loaded.pinned).toEqual({ "codex:pageA": 11 });
    expect(loaded.view.density).toBe("compact");
    // 两个已有页面各自刷新也收敛到同一权威视图。
    expect(pageA.loadBoardPreferences(HOST, storage).preferences).toEqual(loaded);
    expect(pageB.loadBoardPreferences(HOST, storage).preferences).toEqual(loaded);
    // 日志/检查点不因两页并发而重复登记。
    const checkpoint = refreshed.loadBoardPreferences(HOST, storage);
    expect(checkpoint.canPersist).toBe(true);
  });
});

describe("T2 cp/0 竞态与旧日志删除授权", () => {
  it("A 扫描后重查看到 B 已建立 cp/0/done(1) → 放弃写 cp/0；旧日志只在 done(1) 后删除", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), inner);
    const legacyIds: string[] = [];
    for (let i = 0; i < 40; i += 1) {
      const id = nextBoardPreferenceOperationId(1000 + i);
      legacyIds.push(id);
      inner.setItem(
        operationKey(id),
        JSON.stringify({
          id,
          operation: { kind: "pin", key: `codex:legacy${i}`, pinned: true, at: i + 1 },
        })
      );
    }

    let slotReads = 0;
    let migrated = false;
    let aInitialWrites = 0;
    const hooked: BoardPreferencesStorage = {
      getItem: (key) => {
        const value = inner.getItem(key);
        if (!migrated && key === SLOT) {
          slotReads += 1;
          if (slotReads === 2) {
            migrated = true;
            // B：真实迁移 + 发布 cp/1 + 裁剪旧日志（同步发布路径）。
            const merged = loadBoardPreferences(HOST, inner).preferences;
            expect(merged.pinned).toHaveProperty("codex:legacy39");
            expect(publishBoardMilestone(HOST, merged, inner, [], 0, null, []).kind).toBe(
              "published"
            );
          }
        }
        return value;
      },
      setItem: (key, value) => {
        if (key === `${SLOT}:initial`) aInitialWrites += 1;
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
      hooked,
      null
    );
    expect(migrated).toBe(true);
    // A 没有写 cp/0（扫描后重查看到协议证据，采用 B 的持久初态）。
    expect(aInitialWrites).toBe(0);
    const initial = JSON.parse(inner.read(`${SLOT}:initial`) as string) as CheckpointPayload;
    expect(initial.legacyIds ?? []).toHaveLength(40);
    // 旧日志只在 done(1) 后由 legacyIds 授权删除。
    expect(Object.keys(inner.snapshot()).filter((key) => key.startsWith(OP_PREFIX))).toHaveLength(
      0
    );
    expect(saved).not.toBeNull();
    const final = loadBoardPreferences(HOST, inner).preferences;
    expect(Object.keys(final.pinned)).toHaveLength(40);
    expect(final.view.density).toBe("compact");
  });

  it("变体：B 只写 cp/0/cp/1（done 失败）不删旧日志；A 恢复后重复读取一致", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), inner);
    for (let i = 0; i < 8; i += 1) {
      const id = nextBoardPreferenceOperationId(1500 + i);
      inner.setItem(
        operationKey(id),
        JSON.stringify({
          id,
          operation: { kind: "pin", key: `codex:early${i}`, pinned: true, at: i + 1 },
        })
      );
    }
    const failingDone = guardedStorage(inner, (key) => key.includes(":done/"));
    const migrated = loadBoardPreferences(HOST, inner).preferences;
    expect(publishBoardMilestone(HOST, migrated, failingDone, [], 0, null, []).kind).toBe(
      "write_failed"
    );
    // cp/0 已持久、done(1) 未写：旧日志必须全部仍在。
    expect(inner.read(`${SLOT}:initial`)).not.toBeNull();
    expect(Object.keys(inner.snapshot()).filter((key) => key.startsWith(OP_PREFIX))).toHaveLength(
      8
    );
    const saved = await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      inner,
      null
    );
    expect(saved).not.toBeNull();
    const once = loadBoardPreferences(HOST, inner).preferences;
    expect(Object.keys(once.pinned)).toHaveLength(8);
    expect(once.view.density).toBe("compact");
    expect(loadBoardPreferences(HOST, inner).preferences).toEqual(once);
  });
});

describe("T3 裁剪竞态与轮号进键", () => {
  it("deferred r 与 accepted r+1 分键共存；删 r 键不会碰到已提交的新轮动作", () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    const baseline = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, baseline, storage, [], 0, null, []).kind).toBe("published");

    const id = nextBoardPreferenceOperationId();
    const move = {
      kind: "moveProject",
      movedPath: "/a",
      targetPath: "/b",
      before: false,
      visibleProjectPaths: ["/a", "/b", "/c"],
    };
    storage.setItem(
      attemptKey(2, id),
      JSON.stringify({ id, round: 2, state: "deferred", operation: move })
    );
    storage.setItem(`${SLOT}:seal/0/1`, "1");
    storage.setItem(
      attemptKey(3, id),
      JSON.stringify({ id, round: 3, state: "accepted", operation: move })
    );
    storage.setItem(`${SLOT}:seal/0/2`, "1");
    // 轮号进键：同一逻辑操作在两轮是两个互不覆盖的存储尝试。
    expect(attemptKey(2, id)).not.toBe(attemptKey(3, id));
    expect(JSON.parse(innerRead(storage, attemptKey(2, id)) as string).state).toBe("deferred");
    expect(JSON.parse(innerRead(storage, attemptKey(3, id)) as string).state).toBe("accepted");

    // 只发布第 2 轮：deferred 尝试不是覆盖项，不能被删；第 3 轮 accepted 也不受影响。
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, storage).preferences,
        storage,
        [],
        headEpoch(storage),
        null,
        []
      ).kind
    ).toBe("published");
    expect(innerRead(storage, attemptKey(2, id))).not.toBeNull();
    expect(innerRead(storage, attemptKey(3, id))).not.toBeNull();
    // 高度 2 + 第 3 轮尾部 accepted：动作只应用一次。
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);

    // 发布第 3 轮：先折叠 accepted(3)，随后才删 deferred(2)（a<r）与已覆盖的 accepted(3)。
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, storage).preferences,
        storage,
        [],
        headEpoch(storage),
        null,
        []
      ).kind
    ).toBe("published");
    const cp3 = checkpointPayloads(storage).find((payload) => payload.round === 3);
    expect(cp3?.appliedOperationIds ?? []).toContain(id);
    expect(innerRead(storage, attemptKey(2, id))).toBeNull();
    expect(innerRead(storage, attemptKey(3, id))).toBeNull();
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
  });

  it("deferred 重试换新键：pending/deferred 与 accepted 的存储键都带各自轮号", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), inner);
    publishBoardMilestone(HOST, prefsWith({}), inner, [], 0, null, []);
    let sealedRound = 0;
    const writes: { key: string; id: string; round: number; state: string }[] = [];
    const racing: BoardPreferencesStorage = {
      getItem: (key) => inner.getItem(key),
      setItem: (key, value) => {
        if (key.startsWith(ATTEMPT_PREFIX)) {
          const parsed = JSON.parse(value) as {
            id?: string;
            round?: number;
            state?: string;
            operation?: { key?: string };
          };
          if (
            parsed.id &&
            typeof parsed.round === "number" &&
            parsed.state &&
            parsed.operation?.key === "retry"
          ) {
            writes.push({ key, id: parsed.id, round: parsed.round, state: parsed.state });
            if (sealedRound === 0 && parsed.state === "pending") {
              // pending 可见后另一页封口该轮 → 本写者必须 deferred 并换新轮新键。
              sealedRound = parsed.round;
              inner.setItem(`${SLOT}:seal/0/${sealedRound - 1}`, "1");
            }
          }
        }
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
      { kind: "pin", key: "retry", pinned: true, at: 1 },
      racing,
      null
    );
    expect(saved).not.toBeNull();
    const accepted = writes.find(
      (entry) => entry.state === "accepted" && entry.round > sealedRound
    );
    expect(accepted).toBeDefined();
    const pending = writes.find((entry) => entry.state === "pending");
    expect(pending).toBeDefined();
    expect(accepted!.key).toBe(attemptKey(accepted!.round, accepted!.id));
    expect(pending!.key).toBe(attemptKey(pending!.round, pending!.id));
    expect(pending!.key).not.toBe(accepted!.key);
  });

  it("旧布局带 round 的记录只读参与：折叠/重放一次，永不删除，改写后不重复", () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), storage);
    const baseline = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, baseline, storage, [], 0, null, []).kind).toBe("published");
    const id = nextBoardPreferenceOperationId();
    const op = {
      kind: "moveProject",
      movedPath: "/a",
      targetPath: "/b",
      before: false,
      visibleProjectPaths: ["/a", "/b", "/c"],
    };
    storage.setItem(
      operationKey(id),
      JSON.stringify({ id, round: 2, state: "accepted", operation: op })
    );
    storage.setItem(`${SLOT}:seal/0/1`, "1");
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, storage).preferences,
        storage,
        [],
        headEpoch(storage),
        null,
        []
      ).kind
    ).toBe("published");
    // 旧布局永不删除。
    expect(innerRead(storage, operationKey(id))).not.toBeNull();
    const once = loadBoardPreferences(HOST, storage).preferences.projectOrder;
    expect(once).toEqual(["/b", "/a", "/c"]);
    // 同一旧键被改写为下一轮 accepted：仍只读，不重复应用（版本相等跳过）。
    storage.setItem(
      operationKey(id),
      JSON.stringify({ id, round: 3, state: "accepted", operation: op })
    );
    storage.setItem(`${SLOT}:seal/0/2`, "1");
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, storage).preferences,
        storage,
        [],
        headEpoch(storage),
        null,
        []
      ).kind
    ).toBe("published");
    expect(innerRead(storage, operationKey(id))).not.toBeNull();
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/b",
      "/a",
      "/c",
    ]);
  });
});

describe("T5 同毫秒双页 HLC", () => {
  it("后保存页观察到先行页时钟：clock(B) > clock(A)，density 由后保存者胜", async () => {
    const T = 1_700_000_000_000;
    const now = vi.spyOn(Date, "now").mockReturnValue(T);
    try {
      const storage = memoryStorage();
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "compact" },
        storage,
        null
      );
      const cp1 = latestCheckpoint(storage);
      expect(cp1.clock).toBe(T);
      const aId = (cp1.appliedOperationIds ?? [])[0];
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "density", value: "full" },
        storage,
        null
      );
      const cp2 = latestCheckpoint(storage);
      expect(cp2.clock).toBe(T + 1);
      expect(headClock(storage)).toBe(T + 1);
      expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");

      // A 的旧副本在更高轮 accepted：版本更小，不得改回 compact。
      writeAccepted(storage, aId, headRound(storage) + 1, {
        kind: "view",
        field: "density",
        value: "compact",
      });
      expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
      expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
    } finally {
      now.mockRestore();
    }
  });

  it("真并发（同 clock 双页）按 ID 全序确定唯一胜者，两页刷新一致", () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), storage);
    publishBoardMilestone(HOST, prefsWith({}), storage, [], 0, null, []);
    const stamp = (1700000000000).toString(36).padStart(10, "0");
    const aId = `${stamp}-000001-aaaa`;
    const bId = `${stamp}-000002-bbbb`;
    writeAccepted(storage, aId, 2, { kind: "view", field: "density", value: "compact" });
    writeAccepted(storage, bId, 2, { kind: "view", field: "density", value: "full" });
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
    expect(loadBoardPreferences(HOST, storage).preferences.view.density).toBe("full");
  });

  it("同轮 accepted 的临时重放与折叠都用 (round,id) 升序：cp 结果与读取一致", () => {
    const storage = memoryStorage();
    const from = ["/x", "/y", "/z"];
    saveBoardPreferences(HOST, prefsWith({ projectOrder: from }), storage);
    publishBoardMilestone(HOST, prefsWith({ projectOrder: from }), storage, [], 0, null, []);
    const aId = "0000000000-000001-a";
    const bId = "0000000000-000002-b";
    writeAccepted(storage, aId, 2, {
      kind: "moveProject",
      movedPath: "/z",
      targetPath: "/x",
      before: true,
      visibleProjectPaths: from,
    });
    writeAccepted(storage, bId, 2, {
      kind: "moveProject",
      movedPath: "/x",
      targetPath: "/y",
      before: false,
      visibleProjectPaths: from,
    });
    // [x,y,z] → O1: [z,x,y] → O2: [z,y,x]；只应用 O2 会得到 [y,x,z]，顺序不同。
    expect(loadBoardPreferences(HOST, storage).preferences.projectOrder).toEqual([
      "/z",
      "/y",
      "/x",
    ]);
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, storage).preferences,
        storage,
        [],
        headEpoch(storage),
        null,
        []
      ).kind
    ).toBe("published");
    const cp2 = checkpointPayloads(storage).find((payload) => payload.round === 2);
    expect(cp2?.projectOrder).toEqual(["/z", "/y", "/x"]);
  });
});

describe("T6 done 故障恢复", () => {
  it("done 写失败后 cp/r 保留；恢复重写同字节并补 done，临时序=折叠序", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ projectOrder: ["/a", "/b", "/c"] }), inner);
    const baseline = prefsWith({ projectOrder: ["/a", "/b", "/c"] });
    expect(publishBoardMilestone(HOST, baseline, inner, [], 0, null, []).kind).toBe("published");

    const id = nextBoardPreferenceOperationId();
    const move = {
      kind: "moveProject",
      movedPath: "/a",
      targetPath: "/b",
      before: false,
      visibleProjectPaths: ["/a", "/b", "/c"],
    };
    inner.setItem(
      attemptKey(2, id),
      JSON.stringify({ id, round: 2, state: "deferred", operation: move })
    );
    inner.setItem(`${SLOT}:seal/0/1`, "1");
    inner.setItem(
      attemptKey(3, id),
      JSON.stringify({ id, round: 3, state: "accepted", operation: move })
    );
    inner.setItem(`${SLOT}:seal/0/2`, "1");

    let failDone = true;
    const flaky = guardedStorage(inner, (key) => failDone && key.includes(":done/"));
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      flaky,
      null
    );
    // 第 2 轮 cp 已落盘、done 未写；读取用 cp(1)+尾部，移组不跳过。
    const cp2Before = inner.read(`${SLOT}:cp/2`);
    expect(cp2Before).not.toBeNull();
    expect(loadBoardPreferences(HOST, flaky).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(loadBoardPreferences(HOST, flaky).preferences.view.density).toBe("compact");

    failDone = false;
    // 恢复：重算同一轮候选（字节相同）并补 done。
    expect(
      publishBoardMilestone(
        HOST,
        loadBoardPreferences(HOST, inner).preferences,
        inner,
        [],
        headEpoch(inner),
        null,
        []
      ).kind
    ).toBe("published");
    expect(inner.read(`${SLOT}:cp/2`)).toBe(cp2Before);
    expect(loadBoardPreferences(HOST, inner).preferences.projectOrder).toEqual(["/b", "/a", "/c"]);
    expect(loadBoardPreferences(HOST, inner).preferences.view.density).toBe("compact");
  });
});

describe("T7 迁移 40 条旧日志", () => {
  it("cp/0 的 legacyIds 完整覆盖 40 条旧日志；晚到日志留在尾部且只应用一次", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), inner);
    for (let i = 0; i < 40; i += 1) {
      const id = nextBoardPreferenceOperationId(2000 + i);
      inner.setItem(
        operationKey(id),
        JSON.stringify({
          id,
          operation: { kind: "pin", key: `codex:old${i}`, pinned: true, at: i + 1 },
        })
      );
    }
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      inner,
      null
    );
    const initial = JSON.parse(inner.read(`${SLOT}:initial`) as string) as CheckpointPayload;
    expect(initial.legacyIds ?? []).toHaveLength(40);
    // done(1) 之后旧日志才被删除。
    expect(Object.keys(inner.snapshot()).filter((key) => key.startsWith(OP_PREFIX))).toHaveLength(
      0
    );
    const first = loadBoardPreferences(HOST, inner).preferences;
    expect(Object.keys(first.pinned)).toHaveLength(40);
    expect(first.view.density).toBe("compact");
    expect(loadBoardPreferences(HOST, inner).preferences).toEqual(first);

    // 晚到的更旧 v1 日志：不进入 cp，尾部重放一次，且不得覆盖更新的 v2 值。
    const lateId = nextBoardPreferenceOperationId(1);
    inner.setItem(
      operationKey(lateId),
      JSON.stringify({
        id: lateId,
        operation: { kind: "pin", key: "codex:old0", pinned: false, at: 0 },
      })
    );
    const second = loadBoardPreferences(HOST, inner).preferences;
    expect(second.pinned["codex:old0"]).toBe(1);
    expect(Object.keys(second.pinned)).toHaveLength(40);
    const cp = latestCheckpoint(inner);
    expect(cp.legacyIds ?? []).not.toContain(lateId);
    expect(cp.appliedOperationIds ?? []).not.toContain(lateId);

    await saveBoardPreferenceOperation(
      HOST,
      { kind: "view", field: "sort", value: "project" },
      inner,
      null
    );
    expect(loadBoardPreferences(HOST, inner).preferences.pinned["codex:old0"]).toBe(1);
  });
});

describe("T8 late 盲提交", () => {
  function failingSlot(inner: MemoryStorage): BoardPreferencesStorage {
    return {
      getItem: (key) => {
        if (key === SLOT) throw new Error("slot denied");
        return inner.getItem(key);
      },
      setItem: (key, value) => inner.setItem(key, value),
      removeItem: (key) => inner.removeItem?.(key),
      get length() {
        return inner.length;
      },
      key: (index) => inner.key?.(index) ?? null,
    };
  }

  it("元数据/主槽不可读但 setItem 可用 → late 盲提交非 null；恢复后只应用一次", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({ pinned: { "codex:keep": 1 } }), inner);
    const flaky = failingSlot(inner);
    const receipt = await saveBoardPreferenceOperationWithReceipt(
      HOST,
      { kind: "pin", key: "codex:late", pinned: true, at: 5 },
      flaky,
      null
    );
    expect(receipt).not.toBeNull();
    expect(
      Object.keys(inner.snapshot()).filter((key) => key.startsWith(`${SLOT}:late/`))
    ).toHaveLength(1);
    // 恢复后：主槽基础 + late 尾部，恰好一次。
    const once = loadBoardPreferences(HOST, inner).preferences;
    expect(once.pinned).toEqual({ "codex:keep": 1, "codex:late": 5 });
    expect(loadBoardPreferences(HOST, inner).preferences).toEqual(once);
  });

  it("late 达到 32 上限 → 盲提交返回 null（不假装已存）", async () => {
    const inner = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), inner);
    for (let i = 0; i < 32; i += 1) {
      const id = nextBoardPreferenceOperationId(3000 + i);
      inner.setItem(
        `${SLOT}:late/${encodeURIComponent(id)}`,
        JSON.stringify({
          id,
          state: "accepted",
          operation: { kind: "view", field: "density", value: "compact" },
        })
      );
    }
    const receipt = await saveBoardPreferenceOperationWithReceipt(
      HOST,
      { kind: "view", field: "sort", value: "project" },
      failingSlot(inner),
      null
    );
    expect(receipt).toBeNull();
    expect(
      Object.keys(inner.snapshot()).filter((key) => key.startsWith(`${SLOT}:late/`))
    ).toHaveLength(32);
  });
});

describe("T10 墓碑淘汰后的 pinFloor", () => {
  it("墓碑被挤出 64 窗口后，迟到旧 pin 仍被 pinFloor 拒绝；新 pin 正常生效", async () => {
    const storage = memoryStorage();
    saveBoardPreferences(HOST, prefsWith({}), storage);
    const latePinId = nextBoardPreferenceOperationId(Date.now() - 10_000);
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      storage,
      null
    );
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: false, at: 2 },
      storage,
      null
    );
    const afterUnpin = latestCheckpoint(storage);
    const unpinVersion = afterUnpin.versions?.["pin:codex:x"];
    expect(unpinVersion).toBeDefined();
    expect(afterUnpin.pinFloor! >= unpinVersion!).toBe(true);

    for (let i = 0; i < 70; i += 1) {
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: `codex:tomb${i}`, pinned: true, at: i + 3 },
        storage,
        null
      );
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "pin", key: `codex:tomb${i}`, pinned: false, at: i + 100 },
        storage,
        null
      );
    }
    const latest = latestCheckpoint(storage);
    expect(latest.versions?.["pin:codex:x"]).toBeUndefined();
    expect(latest.pinFloor! >= unpinVersion!).toBe(true);

    // 迟到旧 pin（版本早于取消置顶）在更高轮 accepted：pinFloor 必须拒绝。
    writeAccepted(storage, latePinId, headRound(storage) + 1, {
      kind: "pin",
      key: "codex:x",
      pinned: true,
      at: 1,
    });
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).not.toHaveProperty("codex:x");
    expect(loadBoardPreferences(HOST, storage).preferences.pinned).not.toHaveProperty("codex:x");

    // 新 pin（铸钟 > pinFloor）正常生效。
    await saveBoardPreferenceOperation(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 999 },
      storage,
      null
    );
    expect(loadBoardPreferences(HOST, storage).preferences.pinned["codex:x"]).toBe(999);
  });
});

describe("T11 保存回执", () => {
  it("回执含 (height, clock)；后保存回执 token 更大且偏好等于权威视图", async () => {
    const storage = memoryStorage();
    const first = await saveBoardPreferenceOperationWithReceipt(
      HOST,
      { kind: "pin", key: "codex:x", pinned: true, at: 1 },
      storage,
      null
    );
    expect(first).not.toBeNull();
    const second = await saveBoardPreferenceOperationWithReceipt(
      HOST,
      { kind: "view", field: "density", value: "compact" },
      storage,
      null
    );
    expect(second).not.toBeNull();
    expect(second!.clock).toBeGreaterThan(first!.clock);
    expect(second!.height).toBeGreaterThanOrEqual(first!.height);
    expect(second!.preferences).toEqual(loadBoardPreferences(HOST, storage).preferences);
    // token 单调：高度优先，其次时钟。
    const token = (receipt: { height: number; clock: number }) =>
      receipt.height * 1_000_000_000 + receipt.clock;
    expect(token(second!)).toBeGreaterThan(token(first!));
    // 旧入口仍返回合并偏好。
    expect(
      await saveBoardPreferenceOperation(
        HOST,
        { kind: "view", field: "sort", value: "project" },
        storage,
        null
      )
    ).toMatchObject({ view: { sort: "project", density: "compact" } });
  });
});
