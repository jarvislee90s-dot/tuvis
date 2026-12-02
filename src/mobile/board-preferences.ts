// T04 看板个人偏好：版本化 localStorage 记录 + 配对主机隔离 + 置顶/项目组序纯函数
//
// 职责边界：
// - 只存当前浏览器的个人偏好（排序/密度/置顶时刻/项目手动组序），绝不改宿主数据；
// - 每台主机一条独立槽位记录：优先 `${host.hostId}`，旧后端才回退
//   `${host.name}|${host.platform}`。同一端点换主机/改名时各写各的槽位，互不读取、
//   互不覆盖，旧槽位原样保留（不自动迁移）。bootId 每次进程启动都会变，不作为身份；
// - 旧后端的已知边界：同名同平台的两台主机会共用回退指纹；新后端以持久 hostId
//   区分，改名不换槽位；
// - 损坏 JSON / 存储不可用一律回退内存默认值，交互在本次会话内继续工作，不抛错；
// - 写入只由用户动作（置顶切换、组序移动、排序/密度切换）触发，渲染本身不写盘。
import { sessionIdentityKey } from "./board-logic";
import {
  DEFAULT_BOARD_VIEW,
  normalizeProjectPath,
  type BoardDensity,
  type BoardSort,
  type BoardViewMode,
} from "./board-view";
import type { Session } from "@/types/session";

/** localStorage 键前缀：v1 版本化；换 schema 时升 v2 而不是原地改语义 */
export const BOARD_PREFERENCES_STORAGE_KEY = "tuvis.mobile.board-prefs.v1";
export const BOARD_PREFERENCES_VERSION = 1 as const;

/**
 * 单主机槽位键：`tuvis.mobile.board-prefs.v1:<encodeURIComponent(fingerprint)>`。
 * 每台主机独立读写自己的槽位——改名 = 新槽位（老槽位保留），不同主机不会互相覆盖。
 * 主机场名含 `|` 等字符时经 encodeURIComponent 保证键安全且可逆。
 */
export function boardPreferencesStorageKey(hostFingerprint: string): string {
  return `${BOARD_PREFERENCES_STORAGE_KEY}:${encodeURIComponent(hostFingerprint)}`;
}

/** 一条看板偏好记录（落盘 JSON 与内存状态同形）。 */
export interface BoardPreferences {
  version: typeof BOARD_PREFERENCES_VERSION;
  /** `${host.name}|${host.platform}`；空串 = 主机未知（仅内存态，不落盘） */
  hostFingerprint: string;
  view: BoardViewMode;
  /** 稳定会话身份（`agentType:id`）→ 置顶时刻 epoch ms */
  pinned: Record<string, number>;
  /** 归一化完整项目目录的手动组序（不含「未归类」） */
  projectOrder: string[];
}

/** 存储最小接口（localStorage 同构；测试可注入内存/抛错实现）。 */
export interface BoardPreferencesStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  /** **C06 / R09**：删除单条记录（压缩超限的已合并日志用）。
   *  可选：精简 test stub 不实现时，压缩静默跳过（不抛不崩）。 */
  removeItem?(key: string): void;
  /** localStorage 的枚举能力：无 Web Locks 时是追加日志恢复的必要条件。 */
  readonly length?: number;
  key?(index: number): string | null;
}

/** 跨页写锁的最小接口（与 navigator.locks 同构，测试可注入确定性锁）。 */
export interface BoardPreferenceLockManager {
  request<T>(
    name: string,
    options: { mode: "exclusive" },
    callback: () => T | Promise<T>
  ): Promise<T>;
}

/** 只允许本次真实用户动作进入持久层，禁止拿整份陈旧 Board 快照覆盖其它页面。 */
export type BoardPreferenceOperation =
  | { kind: "view"; field: "sort"; value: BoardSort }
  | { kind: "view"; field: "density"; value: BoardDensity }
  | { kind: "pin"; key: string; pinned: boolean; at: number }
  | {
      kind: "moveProject";
      movedPath: string;
      targetPath: string;
      before: boolean;
      visibleProjectPaths: readonly string[];
    };

/** 同进程写链：Web Locks 负责跨标签页，本链同时固定本页多个动作的顺序。 */
const preferenceWriteTails = new Map<string, Promise<void>>();

function enqueuePreferenceWrite<T>(fingerprint: string, write: () => Promise<T>): Promise<T> {
  const previous = preferenceWriteTails.get(fingerprint) ?? Promise.resolve();
  const result = previous.then(write, write);
  preferenceWriteTails.set(
    fingerprint,
    result.then(
      () => undefined,
      () => undefined
    )
  );
  return result;
}

function browserPreferenceLocks(): BoardPreferenceLockManager | null {
  if (typeof navigator === "undefined" || !("locks" in navigator)) return null;
  return navigator.locks as unknown as BoardPreferenceLockManager;
}

function applyBoardPreferenceOperation(
  current: BoardPreferences,
  operation: BoardPreferenceOperation
): BoardPreferences {
  switch (operation.kind) {
    case "view":
      return {
        ...current,
        view: { ...current.view, [operation.field]: operation.value },
      };
    case "pin": {
      const pinned = { ...current.pinned };
      if (operation.pinned) pinned[operation.key] = operation.at;
      else delete pinned[operation.key];
      return { ...current, pinned };
    }
    case "moveProject":
      return {
        ...current,
        projectOrder: moveProjectGroupRelativeTo(
          current.projectOrder,
          operation.visibleProjectPaths,
          operation.movedPath,
          operation.targetPath,
          operation.before
        ),
      };
  }
}

interface BoardPreferenceOperationRecord {
  id: string;
  operation: BoardPreferenceOperation;
}

/** **C06 / R09**：已合并操作日志的保留上限（有界窗口）。
 *
 * 为什么不是「落盘就清空」：在局域网明文 HTTP 下浏览器**没有 Web Locks**
 * （`navigator.locks` 仅 Secure Context 可用），此时操作日志是跨标签页
 * 「陈旧快照覆盖后仍能复活操作」的唯一恢复机制。清空会直接破坏那条不变量
 * （既有两条测试守着它）。保留最近 N 条即可让日志有界且不丢近期恢复能力。
 *
 * N 的取值：真实跨标签写窗口只有毫秒级 1–2 次操作，32 是宽裕上界。 */
const MAX_APPLIED_OPERATION_LOG = 32;

let operationSequence = 0;

/** 生成一条操作日志 ID。导出仅供测试构造「先取号、后落盘」的独立写者交错
 *  （C06 反例二）；生产代码只在 saveBoardPreferenceOperation 内调用一次。 */
export function nextBoardPreferenceOperationId(): string {
  operationSequence += 1;
  // 定长补零：否则同一毫秒内第 36 条（"10"）在字典序里会排在第 2 条（"2"）之前，
  // 压缩按 id 排序时就会误删最新日志。
  return `${Date.now().toString(36).padStart(10, "0")}-${operationSequence
    .toString(36)
    .padStart(6, "0")}-${Math.random().toString(36).slice(2, 10)}`;
}

function operationLogPrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:operation:`;
}

/** **C06**：里程碑代次键前缀。每次带日志的合并写一条新代次记录，旧写者无法
 *  覆盖已存在的更高代次；加载取最大有效代次。删除只清远旧代次，保持有界。 */
function boardPreferencesMilestonePrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:milestone:`;
}

/** 保留的代次数量（里程碑只承载合并结果，32 份足够覆盖并发窗口）。 */
const MAX_MILESTONE_EPOCHS = 32;

interface BoardMilestone {
  epoch: number;
  preferences: BoardPreferences;
  appliedOperationIds: string[];
  /** 已折入本检查点的最大操作 ID（水位）。仅作诊断/兼容记录：**不作为丢弃依据**
   *  ——「小于水位但从未被任何检查点观察到」的日志是认领后迟到的追加，必须应用。 */
  foldedThroughId: string | null;
  /** **C06 反例二**：本次提交真正观察到并折叠的日志 ID 存证（有界）。加载时只按
   *  存证跳过残留日志；无存证的旧 ID 必须重放，否则「先取号、后落盘」的操作会被
   *  水位吞掉（0 次）。`null` = 旧格式检查点（只写了水位）。 */
  foldedLogIds: string[] | null;
}

/** 每份检查点保留的折叠存证上限（覆盖有界日志窗口 + 一次积压合并）。 */

function readMilestones(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardMilestone[] | null {
  // 无枚举能力 = 没有里程碑（旧存储/精简 stub）；枚举读取异常则明确失败（null），
  // 不能当成「没有里程碑」而让调用方把日志读成空集。
  if (!operationLogEnumerable(storage)) {
    return supportsOperationLog(storage) ? [] : null;
  }
  const prefix = boardPreferencesMilestonePrefix(fingerprint);
  const milestones: BoardMilestone[] = [];
  try {
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      const key = storage.key?.(index);
      if (!key?.startsWith(prefix)) continue;
      const raw = storage.getItem(key);
      if (!raw) continue;
      try {
        const parsed = parseStoredPreferences(raw);
        const epoch = Number.parseInt(key.slice(prefix.length), 10);
        if (
          parsed !== null &&
          parsed.hostFingerprint === fingerprint &&
          Number.isSafeInteger(epoch)
        ) {
          let foldedThroughId: string | null = null;
          try {
            const payload = JSON.parse(raw) as { foldedThroughId?: unknown };
            if (typeof payload.foldedThroughId === "string" && payload.foldedThroughId !== "") {
              foldedThroughId = payload.foldedThroughId;
            }
          } catch {
            foldedThroughId = null;
          }
          milestones.push({
            epoch,
            preferences: parsed,
            appliedOperationIds: parseStoredAppliedOperationIds(raw),
            foldedThroughId,
            foldedLogIds: parseStoredFoldedLogIds(raw),
          });
        }
      } catch {
        // 单个坏里程碑不影响其它代次。
      }
    }
  } catch {
    return null;
  }
  return milestones.sort((a, b) => b.epoch - a.epoch);
}

/** 里程碑代次：毫秒时间戳 ×1000 + 进程内序号。时间单调使「旧读者」不可能把自己
 *  的写入排在更高代次之上；同毫秒内多个独立 realm 仍可能撞号，因此发布后用
 *  「更小代次绝不覆盖更大代次」的写前检查兜底。 */
let milestoneSequence = 0;

function nextMilestoneEpoch(existingMax: number): number {
  milestoneSequence = (milestoneSequence + 1) % 1000;
  const now = Date.now() * 1000 + milestoneSequence;
  return Math.max(now, existingMax + 1);
}

type MilestonePublishResult =
  | { kind: "published"; epoch: number }
  /** 基线落后（另一页先发布了更高代次）：重载重放后再试。 */
  | { kind: "conflict" }
  /** 真实写入失败（配额/存储错误）：重试无意义，保留日志即可。 */
  | { kind: "write_failed" }
  /** 无法读取现有里程碑：保守放弃发布（日志仍是提交点）。 */
  | { kind: "unreadable" };

/**
 * 发布一次带日志的合并结果：写入一个**尚未存在**的新代次键。
 *
 * **C06 一致快照纪律**：检查点只能由「已成功读到全部日志并完整折叠」的结果
 * 发布。`baseEpoch` 是加载时的最新代次；若这期间已有更新里程碑出现，返回
 * conflict（调用方重新加载重放，绝不把旧内容冠以更高代次）。
 *
 * `foldedThroughId` 是诊断水位；`foldedLogIds` 是**本次提交实际观察并折叠的日志
 * 存证**——加载时只按存证跳过残留日志。二者都导出供 C06 交错测试使用（测试以
 * 独立「写者」身份发布更晚检查点，验证慢写者/迟到追加不会被吞或覆盖）。
 */
export function publishBoardMilestone(
  fingerprint: string,
  preferences: BoardPreferences,
  storage: BoardPreferencesStorage,
  appliedOperationIds: readonly string[],
  baseEpoch: number,
  foldedThroughId: string | null,
  foldedLogIds: readonly string[] = appliedOperationIds
): MilestonePublishResult {
  const existing = readMilestones(fingerprint, storage);
  if (existing === null) return { kind: "unreadable" };
  const latest = existing[0] ?? null;
  if ((latest?.epoch ?? 0) > baseEpoch) return { kind: "conflict" };
  const epoch = nextMilestoneEpoch(latest?.epoch ?? 0);
  const wrote = writeBoardPreferencesToKey(
    `${boardPreferencesMilestonePrefix(fingerprint)}${String(epoch).padStart(16, "0")}`,
    fingerprint,
    preferences,
    storage,
    appliedOperationIds,
    foldedThroughId,
    foldedLogIds
  );
  if (!wrote) return { kind: "write_failed" };
  if (typeof storage.removeItem === "function") {
    const stale = existing
      .filter((milestone) => milestone.epoch <= epoch - MAX_MILESTONE_EPOCHS)
      .slice(-8);
    for (const milestone of stale) {
      try {
        storage.removeItem(
          `${boardPreferencesMilestonePrefix(fingerprint)}${String(milestone.epoch).padStart(16, "0")}`
        );
      } catch {
        break;
      }
    }
  }
  return { kind: "published", epoch };
}

function supportsOperationLog(storage: BoardPreferencesStorage): boolean {
  try {
    return typeof storage.length === "number" && typeof storage.key === "function";
  } catch {
    // 枚举能力本身读取失败：按「暂不可枚举」处理，但绝不能等同于「日志为空」。
    return false;
  }
}

/** 明确的「不可枚举」判定；读取失败与不支持都返回 false（调用方据此拒绝当空日志）。 */
function operationLogEnumerable(storage: BoardPreferencesStorage): boolean {
  return supportsOperationLog(storage);
}

function sanitizeOperation(value: unknown): BoardPreferenceOperation | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const candidate = value as Record<string, unknown>;
  if (candidate.kind === "view") {
    if (candidate.field === "sort" && isSort(candidate.value))
      return { kind: "view", field: "sort", value: candidate.value };
    if (candidate.field === "density" && isDensity(candidate.value))
      return { kind: "view", field: "density", value: candidate.value };
    return null;
  }
  if (candidate.kind === "pin") {
    return typeof candidate.key === "string" &&
      candidate.key !== "" &&
      typeof candidate.pinned === "boolean" &&
      typeof candidate.at === "number" &&
      Number.isFinite(candidate.at)
      ? {
          kind: "pin",
          key: candidate.key,
          pinned: candidate.pinned,
          at: candidate.at,
        }
      : null;
  }
  if (candidate.kind === "moveProject") {
    return typeof candidate.movedPath === "string" &&
      typeof candidate.targetPath === "string" &&
      typeof candidate.before === "boolean" &&
      Array.isArray(candidate.visibleProjectPaths) &&
      candidate.visibleProjectPaths.every((path) => typeof path === "string")
      ? {
          kind: "moveProject",
          movedPath: candidate.movedPath,
          targetPath: candidate.targetPath,
          before: candidate.before,
          visibleProjectPaths: candidate.visibleProjectPaths,
        }
      : null;
  }
  return null;
}

/**
 * **C06**：旧/新操作 ID 的**真实时间序**比较。
 *
 * 新 ID = 10 位 base36 毫秒时间戳 + 6 位序号 + 随机串；旧 ID 可能是无补零的
 * base36 序号（"2"/"10"）或旧时间戳。直接按 ASCII 排序会把新 ID（补零后以
 * 数字开头）排在旧 ID 之前，裁剪时误删最新、重放时旧动作覆盖新动作。
 * - 新格式：解析首段 base36 → 毫秒；
 * - 旧纯 base36：数值 > 1e12 视为旧毫秒时间戳，否则视为无时间旧序号（排最前）；
 * - 无法识别：退回字典序，保持确定性。
 */
function operationIdTimestamp(id: string): number | null {
  const modern = /^([0-9a-z]{10})-[0-9a-z]{6}-/.exec(id);
  if (modern) {
    const parsed = Number.parseInt(modern[1], 36);
    return Number.isFinite(parsed) ? parsed : null;
  }
  // 历史生成器：8 位 base36 毫秒 + 未补零序号 + 随机串（`m...-2-rand`）。
  const legacy = /^([0-9a-z]{8})-[0-9a-z]+-/.exec(id);
  if (legacy) {
    const parsed = Number.parseInt(legacy[1], 36);
    if (Number.isFinite(parsed)) return parsed;
  }
  // 纯十进制毫秒时间戳（迁移/测试数据）；小数值视为旧序号。
  if (/^\d+$/.test(id)) {
    const parsed = Number.parseInt(id, 10);
    return Number.isFinite(parsed) && parsed > 1_000_000_000_000 ? parsed : 0;
  }
  if (/^[0-9a-z]+$/.test(id)) {
    const parsed = Number.parseInt(id, 36);
    if (Number.isFinite(parsed)) return parsed > 1_000_000_000_000 ? parsed : 0;
  }
  return null;
}

/** 同一毫秒内的旧序号：`m<ts>-<seq>-<rand>` / `<ts>-<seq>-<rand>` 的序号按数值比较。 */
function operationIdSequence(id: string): number | null {
  const match = /^[0-9a-z]{8}-([0-9a-z]+)-/.exec(id) ?? /^[0-9a-z]{10}-([0-9a-z]+)-/.exec(id);
  if (!match) return null;
  const parsed = Number.parseInt(match[1], 36);
  return Number.isFinite(parsed) ? parsed : null;
}

function compareOperationIds(a: string, b: string): number {
  const ta = operationIdTimestamp(a);
  const tb = operationIdTimestamp(b);
  if (ta !== null && tb !== null && ta !== tb) return ta - tb;
  if (ta !== null && tb === null) return 1;
  if (ta === null && tb !== null) return -1;
  // 同时间（含无时间旧序号）：先按数值序号，再按纯数字/字典序。
  const sa = operationIdSequence(a);
  const sb = operationIdSequence(b);
  if (sa !== null && sb !== null && sa !== sb) return sa - sb;
  if (/^\d+$/.test(a) && /^\d+$/.test(b)) return Number(a) - Number(b);
  return a < b ? -1 : a > b ? 1 : 0;
}

function appendOperationLog(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  record: BoardPreferenceOperationRecord
): boolean {
  if (!supportsOperationLog(storage)) return false;
  try {
    storage.setItem(
      `${operationLogPrefix(fingerprint)}${encodeURIComponent(record.id)}`,
      JSON.stringify(record)
    );
    return true;
  } catch {
    return false;
  }
}

/**
 * 读取本次主机的操作日志。
 *
 * **C06**：`null` 明确表示「枚举/读取失败」，与「日志为空」区分开——失败时调用方
 * 不得把未读到的日志当成已应用，也不得据此裁剪日志。
 */
function readOperationLog(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardPreferenceOperationRecord[] | null {
  // 无枚举能力 = 无日志；枚举/读取异常 = null（调用方不得当成空日志）。
  if (!supportsOperationLog(storage)) return null;
  const prefix = operationLogPrefix(fingerprint);
  const records: BoardPreferenceOperationRecord[] = [];
  try {
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      const key = storage.key?.(index);
      if (!key?.startsWith(prefix)) continue;
      const raw = storage.getItem(key);
      if (!raw) continue;
      try {
        const parsed = JSON.parse(raw) as { id?: unknown; operation?: unknown };
        const operation = sanitizeOperation(parsed.operation);
        const fallbackId = decodeURIComponent(key.slice(prefix.length));
        const id = typeof parsed.id === "string" && parsed.id !== "" ? parsed.id : fallbackId;
        if (operation) records.push({ id, operation });
      } catch {
        // 单条坏日志不影响其它独立操作。
      }
    }
  } catch {
    return null;
  }
  // C06：旧/新 ID 混排必须按真实时间序重放（ASCII 会把旧 ID 排到新 ID 之后）。
  return records.sort((a, b) => compareOperationIds(a.id, b.id));
}

/**
 * 操作式 read-merge-write：锁内重新读取当前主机记录，只应用本操作后持久化。
 * Web Locks 在同 origin 的标签页间提供真实互斥；storage 事件不承担也不冒充写锁。
 */
export async function saveBoardPreferenceOperation(
  hostFingerprint: string | null | undefined,
  operation: BoardPreferenceOperation,
  storage?: BoardPreferencesStorage,
  locks?: BoardPreferenceLockManager | null
): Promise<BoardPreferences | null> {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") return null;
  const store = storage ?? defaultStorage();
  if (!store) return null;
  const lockManager = locks === undefined ? browserPreferenceLocks() : locks;
  const canAppendLog = supportsOperationLog(store);
  // 无跨页锁且无法恢复独立日志时，不允许退化成跨页陈旧全量覆盖。
  if (!lockManager && !canAppendLog) return null;
  return enqueuePreferenceWrite(fingerprint, async () => {
    const write = () => {
      // 本次操作的日志 id（回滚与裁剪都要按它定位）。
      const operationId = nextBoardPreferenceOperationId();
      if (canAppendLog) {
        const recorded = appendOperationLog(fingerprint, store, {
          id: operationId,
          operation,
        });
        if (!recorded) return null;
      }
      // **C06 冲突重载**：发布里程碑前若发现已有更新代次（另一页先合并），
      // 说明本地基线落后——重新加载并重放日志后再发布，绝不把旧内容冠以
      // 更高代次。最多重试 3 次，仍冲突则保留日志（下次加载重放）并返回
      // 合并结果，不谎报回滚。
      for (let attempt = 0; attempt < 3; attempt += 1) {
        const loaded = loadBoardPreferencesInternal(fingerprint, store);
        // 日志读失败时 loaded.canPersist=false：本次追加的日志已落盘，但无法证明
        // 已合并进快照，不能把本次 operationId 记成已应用。
        if (!loaded.canPersist) return canAppendLog ? loaded.preferences : null;
        // 日志分支的 loaded 已恰好应用本次操作；快照只登记本次实际合并进去的
        // 操作 ID。另一标签页在其后追加的日志不在该名单中，下轮仍会重放。
        const next = canAppendLog
          ? loaded.preferences
          : applyBoardPreferenceOperation(loaded.preferences, operation);
        // **C06 有界**：应用 ID 与日志同窗。只把最近 N 条 ID 写进里程碑；更老的
        // 操作已烘进 preferences 字段，其日志在里程碑**验证成功**后才能删除。
        const allApplied = [
          ...new Set(
            canAppendLog ? loaded.appliedOperationIds : [...loaded.appliedOperationIds, operationId]
          ),
        ].sort(compareOperationIds);
        const keep = allApplied.slice(Math.max(0, allApplied.length - MAX_APPLIED_OPERATION_LOG));
        const keepSet = new Set(keep);
        const dropped = allApplied.filter((id) => !keepSet.has(id));
        // **C06 提交顺序**：先发布新代次里程碑（不可被旧写者覆盖），再写主槽
        //（派生缓存），最后才允许裁剪日志。任一步失败都不会丢失已提交操作：
        // 里程碑在 → 以它为准；里程碑失败但主槽成功 → 加载比较后取较新主槽。
        // 仅「基线冲突」值得重载重试；配额/读失败立即按日志为提交点收尾，
        // 不放大写入失败。
        // 折叠水位 = 本次成功读到并折叠的最大操作 ID：即使下面删日志失败，
        // 残留的旧日志也不会在下次加载时被重复应用。
        const foldedThroughId = allApplied.reduce<string | null>(
          (newest, id) => (newest === null || compareOperationIds(id, newest) > 0 ? id : newest),
          null
        );
        // **C06 反例二**：折叠存证 = 上份检查点存证 ∪ 本次读取时实际存在的日志 ID
        // ∪ 本次操作 ID。写后到达的「认领已久」日志不在存证里，下轮加载必须重放
        // （恰好一次）；已在存证里的残留日志（删除失败）不会重复应用。
        const foldedLogIds = [...new Set([...loaded.foldedLogIds, ...loaded.observedLogIds])].sort(
          compareOperationIds
        );
        const published = canAppendLog
          ? publishBoardMilestone(
              fingerprint,
              next,
              store,
              keep,
              loaded.baseEpoch,
              foldedThroughId,
              foldedLogIds
            )
          : null;
        if (published?.kind === "conflict") {
          continue;
        }
        const milestoneEpoch = published?.kind === "published" ? published.epoch : null;
        const wrote = writeBoardPreferences(
          fingerprint,
          next,
          store,
          canAppendLog ? keep : undefined
        );
        if (!wrote && milestoneEpoch === null) {
          // **C06 / R09**：日志追加成功 = 操作已持久提交（日志是恢复源，快照只是
          // 派生缓存）。不能删除日志冒充「回滚」，也不能谎报未保存；下次加载会
          // 从日志重放本次操作。只有日志追加本身失败才返回 null。
          if (canAppendLog) return next;
          return null;
        }
        if (
          canAppendLog &&
          typeof store.removeItem === "function" &&
          milestoneEpoch !== null &&
          dropped.length > 0
        ) {
          // 裁剪前复核：确认最新里程碑仍可读且登记着全部保留 ID。里程碑已被
          // 外部清除/写坏时不删日志（它们是唯一恢复源）。
          const verify = readMilestones(fingerprint, store)?.[0] ?? null;
          const stillRegistered =
            verify !== null &&
            verify.epoch >= milestoneEpoch &&
            keep.every((id) => verify.appliedOperationIds.includes(id));
          if (stillRegistered) {
            for (const id of dropped) {
              try {
                store.removeItem(`${operationLogPrefix(fingerprint)}${encodeURIComponent(id)}`);
              } catch {
                break;
              }
            }
          }
        }
        return next;
      }
      // 连续冲突仍发布了旧基线：日志已持久提交，返回合并结果（下次加载重放），
      // 不谎称成功写入了里程碑。
      const fallback = loadBoardPreferencesInternal(fingerprint, store);
      return canAppendLog ? fallback.preferences : null;
    };
    if (lockManager) {
      return lockManager.request(
        `${boardPreferencesStorageKey(fingerprint)}:write`,
        { mode: "exclusive" },
        write
      );
    }
    return write();
  });
}

export interface BoardPreferencesLoad {
  preferences: BoardPreferences;
  /** 当前主机指纹是否已确认且没有「属于别的主机」的记录挡路 → 允许后续写盘 */
  canPersist: boolean;
}

/** 配对主机指纹：**只认持久 hostId**；缺失返回空串 = 身份未确认。
 *
 * **C04 / R05 裁决（架构师方案 A）**：删除旧的 `name|platform` 回退。
 * 为什么必须删：
 * - `name|platform` 在两台同名同平台的机器上完全相同 → 会把 A 的偏好槽位
 *   当成 B 的，直接违反 C04「B Session 不写 A 槽位」；
 * - 后端在 DB 持久化失败时**故意**下发 `hostId: null` 以强制写门 fail-closed
 *   （`remote/mod.rs` 契约），前端回退反而把这个安全信号吃掉了。
 *
 * 空串的语义由调用方保证：
 * - 写偏好：`loadBoardPreferences("")` → `canPersist: false`；`saveBoardPreferences`
 *   与 `saveBoardPreferenceOperation` 对空指纹直接返回失败（零写入）；
 * - 换主机判定：`"" === ""` **永不**判为同机（见 `Board` 的复核逻辑）。
 *
 * 只读展示不走本函数（直接读 `host.name` / `host.version`），因此身份未确认
 * 也不影响看板正常显示。
 *
 * `bootId` 每次进程启动都会变，绝不参与身份。 */
export function boardHostFingerprint(host: {
  hostId?: string | null;
  name: string;
  platform: string;
}): string {
  return typeof host.hostId === "string" ? host.hostId.trim() : "";
}

/** F05：主机身份必须 name/platform 均为非空字符串才可确认（异常/旧版载荷不猜） */
export function isValidHostIdentity(host: unknown): host is { name: string; platform: string } {
  if (typeof host !== "object" || host === null) return false;
  const candidate = host as { name?: unknown; platform?: unknown };
  return (
    typeof candidate.name === "string" &&
    candidate.name.trim().length > 0 &&
    typeof candidate.platform === "string" &&
    candidate.platform.trim().length > 0
  );
}

/** 首次/主机未知时的内存默认值：与 T03 默认一致（按时间 + 完整卡片）。 */
export function createDefaultBoardPreferences(hostFingerprint = ""): BoardPreferences {
  return {
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint,
    view: { ...DEFAULT_BOARD_VIEW },
    pinned: {},
    projectOrder: [],
  };
}

const SORTS: readonly BoardSort[] = ["time", "project", "status"];
const DENSITIES: readonly BoardDensity[] = ["full", "compact"];

function isSort(value: unknown): value is BoardSort {
  return typeof value === "string" && (SORTS as readonly string[]).includes(value);
}

function isDensity(value: unknown): value is BoardDensity {
  return typeof value === "string" && (DENSITIES as readonly string[]).includes(value);
}

function sanitizeView(value: unknown): BoardViewMode | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const view = value as Record<string, unknown>;
  if (!isSort(view.sort) || !isDensity(view.density)) return null;
  return { sort: view.sort, density: view.density };
}

/** 置顶记录清洗：只保留有限数值；非对象整体视为损坏。 */
function sanitizePinned(value: unknown): Record<string, number> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const pinned: Record<string, number> = {};
  for (const [key, raw] of Object.entries(value as Record<string, unknown>)) {
    if (key === "" || typeof raw !== "number" || !Number.isFinite(raw)) continue;
    pinned[key] = raw;
  }
  return pinned;
}

/** 组序清洗：归一化完整目录、去空、去重（保持首次出现次序）。 */
function sanitizeProjectOrder(value: unknown): string[] | null {
  if (!Array.isArray(value)) return null;
  const seen = new Set<string>();
  const order: string[] = [];
  for (const raw of value) {
    if (typeof raw !== "string") continue;
    const path = normalizeProjectPath(raw);
    if (path === null || seen.has(path)) continue;
    seen.add(path);
    order.push(path);
  }
  return order;
}

/** 解析落盘 JSON；版本/字段非法 → null（调用方按「无有效记录」处理）。 */
function parseStoredPreferences(raw: string): BoardPreferences | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  const record = parsed as Record<string, unknown>;
  if (record.version !== BOARD_PREFERENCES_VERSION) return null;
  if (typeof record.hostFingerprint !== "string" || record.hostFingerprint === "") return null;
  const view = sanitizeView(record.view);
  const pinned = sanitizePinned(record.pinned);
  const projectOrder = sanitizeProjectOrder(record.projectOrder);
  if (!view || !pinned || !projectOrder) return null;
  return {
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint: record.hostFingerprint,
    view,
    pinned,
    projectOrder,
  };
}

/** 快照已经合并的操作身份。旧快照没有该字段，按零条处理并保持兼容。 */
function parseStoredAppliedOperationIds(raw: string): string[] {
  try {
    const parsed = JSON.parse(raw) as { appliedOperationIds?: unknown };
    if (!Array.isArray(parsed.appliedOperationIds)) return [];
    return [
      ...new Set(
        parsed.appliedOperationIds.filter((id): id is string => typeof id === "string" && id !== "")
      ),
    ];
  } catch {
    return [];
  }
}

/** **C06**：检查点里「本次提交实际观察并折叠」的日志 ID 存证。
 *  `null` = 旧格式检查点（字段缺席，升级前只写了水位）：调用方退回水位判定；
 *  数组 = 新格式（可为空数组 = 本次没有任何日志被折叠，残留旧日志必须重放）。 */
function parseStoredFoldedLogIds(raw: string): string[] | null {
  try {
    const parsed = JSON.parse(raw) as { foldedLogIds?: unknown };
    if (!Array.isArray(parsed.foldedLogIds)) return null;
    return [
      ...new Set(
        parsed.foldedLogIds.filter((id): id is string => typeof id === "string" && id !== "")
      ),
    ];
  } catch {
    return null;
  }
}

function defaultStorage(): BoardPreferencesStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/**
 * 读当前主机的偏好槽位（仅在 /host 载荷到达后由 Board 调用）：
 * - 主机指纹缺失 → 内存默认值，禁止写盘（不知道这是哪台主机）；
 * - 本主机槽位无记录 → 默认值，允许写盘（改名后的主机得到新槽位，老槽位不受影响）；
 * - 槽位损坏 JSON/版本不符/字段非法/记录指纹对不上 → 默认值，允许写盘（下次用户动作
 *   写回干净记录）；绝不读取其它指纹的槽位。
 * - 存储不可用 → 默认值，禁止写盘。
 */
export function loadBoardPreferences(
  hostFingerprint: string | null | undefined,
  storage?: BoardPreferencesStorage
): BoardPreferencesLoad {
  const { preferences, canPersist } = loadBoardPreferencesInternal(hostFingerprint, storage);
  return { preferences, canPersist };
}

interface BoardPreferencesInternalLoad extends BoardPreferencesLoad {
  /** 本次返回的 preferences 已包含的全部日志身份。 */
  appliedOperationIds: string[];
  /** 本次基线对应的最新里程碑代次（0 = 尚无里程碑，来自主槽/默认值）。 */
  baseEpoch: number;
  /** 最新检查点继承来的折叠存证（新格式才有；旧格式为空）。 */
  foldedLogIds: string[];
  /** 本次加载实际读到的日志 ID（无论是否已折叠）——供下次发布累积存证。 */
  observedLogIds: string[];
}

function loadBoardPreferencesInternal(
  hostFingerprint: string | null | undefined,
  storage?: BoardPreferencesStorage
): BoardPreferencesInternalLoad {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") {
    return {
      preferences: createDefaultBoardPreferences(""),
      canPersist: false,
      appliedOperationIds: [],
      baseEpoch: 0,
      foldedLogIds: [],
      observedLogIds: [],
    };
  }
  const defaults = createDefaultBoardPreferences(fingerprint);
  const store = storage ?? defaultStorage();
  if (!store) {
    return {
      preferences: defaults,
      canPersist: false,
      appliedOperationIds: [],
      baseEpoch: 0,
      foldedLogIds: [],
      observedLogIds: [],
    };
  }

  let raw: string | null;
  try {
    raw = store.getItem(boardPreferencesStorageKey(fingerprint));
  } catch {
    return {
      preferences: defaults,
      canPersist: false,
      appliedOperationIds: [],
      baseEpoch: 0,
      foldedLogIds: [],
      observedLogIds: [],
    };
  }

  // **C06**：优先采用最新代次的里程碑。旧写者只能写回它读到的旧代次（不可能
  // 覆盖更高代次键），因此主槽被陈旧快照覆盖也不会丢已提交操作。里程碑写入
  // 失败但主槽已更新时，主槽仍参与比较（取较新的一方）。
  const milestones = readMilestones(fingerprint, store);
  if (milestones === null) {
    return {
      preferences: defaults,
      canPersist: false,
      appliedOperationIds: [],
      baseEpoch: 0,
      foldedLogIds: [],
      observedLogIds: [],
    };
  }
  const latest = milestones[0] ?? null;
  const slot = raw === null || raw === "" ? null : parseStoredPreferences(raw);
  const slotOwns = slot !== null && slot.hostFingerprint === fingerprint;
  const slotApplied = slotOwns ? parseStoredAppliedOperationIds(raw as string) : [];
  // 主槽没有代次：只有它登记了比最新里程碑**更新**的操作时才优先（例如里程碑
  // 写失败但主槽写成功）。陈旧主槽通常包含更老的 ID，不能用「有 ID 不在里程碑
  // 保留窗」判断——那会把已裁剪的旧 ID 误当成新操作。
  const newestMilestoneId = latest?.appliedOperationIds.reduce<string | null>(
    (newest, id) => (newest === null || compareOperationIds(id, newest) > 0 ? id : newest),
    null
  );
  const newestSlotId = slotApplied.reduce<string | null>(
    (newest, id) => (newest === null || compareOperationIds(id, newest) > 0 ? id : newest),
    null
  );
  const slotHasNewer =
    newestSlotId !== null &&
    (newestMilestoneId === null || compareOperationIds(newestSlotId, newestMilestoneId) > 0);
  const useSlot = slotOwns && (latest === null || slotHasNewer);
  const base = useSlot ? slot! : (latest?.preferences ?? defaults);
  const alreadyApplied = useSlot ? slotApplied : (latest?.appliedOperationIds ?? []);
  const applied = new Set(alreadyApplied);
  // **C06 水位**：最新检查点折叠过的操作 ID 及**折叠存证**。只有确实被某份
  // 检查点观察并折叠的残留日志才跳过；「小于水位但从无存证」的日志是认领后
  // 迟到的追加，必须应用（否则操作被吞成 0 次）。旧格式检查点没有存证 → 退回
  // 水位判定（升级前只写了水位，重放旧日志才会重复应用）。
  const milestoneIds = new Set(latest?.appliedOperationIds ?? []);
  const foldedThroughId = latest?.foldedThroughId ?? null;
  const foldedEvidence =
    latest?.foldedLogIds === null || latest?.foldedLogIds === undefined
      ? null
      : new Set(latest.foldedLogIds);
  const slotFoldRaw = slotOwns ? raw : null;
  let slotFoldedThroughId: string | null = null;
  if (slotFoldRaw !== null) {
    try {
      const parsedSlot = JSON.parse(slotFoldRaw) as { foldedThroughId?: unknown };
      if (typeof parsedSlot.foldedThroughId === "string" && parsedSlot.foldedThroughId !== "") {
        slotFoldedThroughId = parsedSlot.foldedThroughId;
      }
    } catch {
      slotFoldedThroughId = null;
    }
  }
  const logRecords = readOperationLog(fingerprint, store);
  if (logRecords === null) {
    // 日志读失败：只返回已持久快照的视图，但**不**把它当成可继续写盘的安全
    // 基线（调用方若据此保存会把未读到的操作当作已应用/已丢失）。
    return {
      preferences: base,
      canPersist: false,
      appliedOperationIds: alreadyApplied,
      baseEpoch: latest?.epoch ?? 0,
      foldedLogIds: latest?.foldedLogIds ?? [],
      observedLogIds: [],
    };
  }
  const pendingRecords = logRecords.filter((record) => {
    if (applied.has(record.id)) return false;
    if (useSlot) {
      // 主槽是派生缓存；它没有水位时只按登记 ID 去重（旧格式兼容）。
      return (
        slotFoldedThroughId === null || compareOperationIds(record.id, slotFoldedThroughId) > 0
      );
    }
    if (foldedEvidence !== null) {
      // 新格式：只按「被检查点观察并折叠过」的存证跳过。水位只是诊断值——
      // 小于水位但无存证 = 认领后迟到，必须应用（恰好一次）。
      if (foldedEvidence.has(record.id)) return false;
      return !milestoneIds.has(record.id);
    }
    if (foldedThroughId !== null && compareOperationIds(record.id, foldedThroughId) <= 0) {
      // 旧格式检查点：无存证可用，退回水位判定（已被折叠的残留日志不重放）。
      return false;
    }
    return !milestoneIds.has(record.id);
  });
  const preferences = pendingRecords.reduce(
    (current, record) => applyBoardPreferenceOperation(current, record.operation),
    base
  );
  return {
    preferences,
    canPersist: true,
    appliedOperationIds: [...alreadyApplied, ...pendingRecords.map((record) => record.id)],
    baseEpoch: latest?.epoch ?? 0,
    foldedLogIds: latest?.foldedLogIds ?? [],
    observedLogIds: logRecords.map((record) => record.id),
  };
}

/**
 * 写当前主机的偏好槽位：调用方只在用户动作后调用。指纹缺失、记录指纹与当前主机
 * 不一致、槽位内已有明确属于别的主机的有效记录，或存储抛错时返回 false（不写、不抛）。
 * 只读写本主机槽位，绝不触碰其它指纹的记录。返回 true 表示确实落盘。
 */
export function saveBoardPreferences(
  hostFingerprint: string | null | undefined,
  preferences: BoardPreferences,
  storage?: BoardPreferencesStorage
): boolean {
  return writeBoardPreferences(hostFingerprint, preferences, storage);
}

function writeBoardPreferences(
  hostFingerprint: string | null | undefined,
  preferences: BoardPreferences,
  storage?: BoardPreferencesStorage,
  appliedOperationIds?: readonly string[]
): boolean {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "" || preferences.hostFingerprint !== fingerprint) return false;
  const view = sanitizeView(preferences.view);
  const pinned = sanitizePinned(preferences.pinned);
  const projectOrder = sanitizeProjectOrder(preferences.projectOrder);
  if (!view || !pinned || !projectOrder) return false;

  const store = storage ?? defaultStorage();
  if (!store) return false;
  const key = boardPreferencesStorageKey(fingerprint);

  // 槽位归属双保险：槽位里若已有明确属于别的主机的有效记录（异常/复制数据），
  // 拒绝覆盖；损坏/空槽位不挡——那是本主机可重新开始的账。
  try {
    const raw = store.getItem(key);
    if (raw !== null && raw !== "") {
      const existing = parseStoredPreferences(raw);
      if (existing !== null && existing.hostFingerprint !== fingerprint) return false;
    }
  } catch {
    return false;
  }

  const payload: BoardPreferences & { appliedOperationIds?: string[] } = {
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint: fingerprint,
    view,
    pinned,
    projectOrder,
  };
  if (appliedOperationIds !== undefined) {
    payload.appliedOperationIds = [...new Set(appliedOperationIds)];
  }
  try {
    store.setItem(key, JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

/** 把已校验的合并结果写入指定键（主槽或独立检查点）。 */
function writeBoardPreferencesToKey(
  key: string,
  fingerprint: string,
  preferences: BoardPreferences,
  storage: BoardPreferencesStorage,
  appliedOperationIds?: readonly string[],
  foldedThroughId?: string | null,
  foldedLogIds?: readonly string[]
): boolean {
  const view = sanitizeView(preferences.view);
  const pinned = sanitizePinned(preferences.pinned);
  const projectOrder = sanitizeProjectOrder(preferences.projectOrder);
  if (!view || !pinned || !projectOrder || preferences.hostFingerprint !== fingerprint) {
    return false;
  }
  const payload: BoardPreferences & { appliedOperationIds?: string[] } = {
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint: fingerprint,
    view,
    pinned,
    projectOrder,
  };
  if (appliedOperationIds !== undefined) {
    payload.appliedOperationIds = [...new Set(appliedOperationIds)];
  }
  if (foldedThroughId !== undefined) {
    (payload as BoardPreferences & { foldedThroughId?: string | null }).foldedThroughId =
      foldedThroughId;
  }
  if (foldedLogIds !== undefined) {
    (payload as BoardPreferences & { foldedLogIds?: string[] }).foldedLogIds = [
      ...new Set(foldedLogIds),
    ];
  }
  try {
    storage.setItem(key, JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

/** 该会话当前是否置顶（身份口径与看板/归档一致：`agentType:id`）。 */
export function isSessionPinned(
  pinned: Readonly<Record<string, number>>,
  session: Pick<Session, "agentType" | "id">
): boolean {
  return Object.prototype.hasOwnProperty.call(pinned, sessionIdentityKey(session));
}

/** 置顶/取消置顶：返回新记录（不改入参）。置顶时刻由调用方传事件时刻。 */
export function togglePinnedSession(
  pinned: Readonly<Record<string, number>>,
  session: Pick<Session, "agentType" | "id">,
  pinnedAtMs: number
): Record<string, number> {
  const key = sessionIdentityKey(session);
  const next = { ...pinned };
  if (Object.prototype.hasOwnProperty.call(next, key)) delete next[key];
  else next[key] = pinnedAtMs;
  return next;
}

/** 合并保存次序与当前可见组：保存过的组保持原样，新出现的可见组追加在后。 */
function mergeProjectOrder(
  projectOrder: readonly string[],
  visibleProjectPaths: readonly string[]
): string[] {
  const merged: string[] = [];
  const seen = new Set<string>();
  const push = (raw: string) => {
    const path = normalizeProjectPath(raw);
    if (path === null || seen.has(path)) return;
    seen.add(path);
    merged.push(path);
  };
  for (const path of projectOrder) push(path);
  for (const path of visibleProjectPaths) push(path);
  return merged;
}

/**
 * 把整个项目组移动到目标组的位置（键盘上移/下移与拖拽共用）。
 * `visibleProjectPaths` = 当前工具筛选/折叠下仍显示的组（显示顺序）；保存过但
 * 当前不可见的组会保留在原槽位（相对顺序不变），新组首次移动时并入完整顺序。
 */
export function moveProjectGroupTo(
  projectOrder: readonly string[],
  visibleProjectPaths: readonly string[],
  movedPath: string,
  targetPath: string
): string[] {
  const merged = mergeProjectOrder(projectOrder, visibleProjectPaths);
  const moved = normalizeProjectPath(movedPath);
  const target = normalizeProjectPath(targetPath);
  if (moved === null || target === null || moved === target) return merged;
  const from = merged.indexOf(moved);
  const to = merged.indexOf(target);
  if (from === -1 || to === -1) return merged;
  const next = [...merged];
  next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}

/**
 * F08：/host 晚到时按「动作时确定的目标方位」重放项目组移动。
 *
 * `before` 由用户动作发生时的可见组顺序算出（移到 target 之前 = true，之后 = false），
 * 重放不再按合并后的下标推断方向——旧做法在磁盘组序已满足期望时会把组反向。
 *
 * - 先以已保存组序为底；`visibleProjectPaths` 里磁盘未保存的组按可见顺序追加
 *   （磁盘已有项不覆盖、相对顺序保留）——可见组首次移序时磁盘可能为空或缺少新组；
 * - 再移除 moved（存在时）并按 before 插到 target 前/后；target 仍缺失则先追加，
 *   moved 缺失则直接插入（两者都缺失时也能落位）；
 * - 其它磁盘项（含被工具筛选/置顶隐藏、当前无会话的路径）全部保留在原相对顺序上。
 */
export function moveProjectGroupRelativeTo(
  projectOrder: readonly string[],
  visibleProjectPaths: readonly string[],
  movedPath: string,
  targetPath: string,
  before: boolean
): string[] {
  // 磁盘组序为底 + 可见但未保存的组按可见顺序追加
  const order = mergeProjectOrder(projectOrder, visibleProjectPaths);
  const moved = normalizeProjectPath(movedPath);
  const target = normalizeProjectPath(targetPath);
  if (moved === null || target === null || moved === target) return order;
  // 可见列表也没覆盖 target（例如动作时目标不可见）：先追加，给 moved 一个落点
  if (!order.includes(target)) order.push(target);
  // moved 可能不在磁盘记录也不在可见列表：存在时先移除，再按动作时方位插入
  const from = order.indexOf(moved);
  if (from !== -1) order.splice(from, 1);
  const targetIndex = order.indexOf(target);
  order.splice(before ? targetIndex : targetIndex + 1, 0, moved);
  return order;
}
