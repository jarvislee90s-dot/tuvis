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

function nextBoardPreferenceOperationId(): string {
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

function supportsOperationLog(storage: BoardPreferencesStorage): boolean {
  try {
    return typeof storage.length === "number" && typeof storage.key === "function";
  } catch {
    return false;
  }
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

function readOperationLog(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardPreferenceOperationRecord[] {
  if (!supportsOperationLog(storage)) return [];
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
    return [];
  }
  // ASCII 码位比较（不用 localeCompare：受区域设置影响，可能给非字典序）。
  return records.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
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
      const loaded = loadBoardPreferencesInternal(fingerprint, store);
      if (!loaded.canPersist) return null;
      // 日志分支的 loaded 已恰好应用本次操作；快照只登记本次实际合并进去的
      // 操作 ID。另一标签页在其后追加的日志不在该名单中，下轮仍会重放。
      const next = canAppendLog
        ? loaded.preferences
        : applyBoardPreferenceOperation(loaded.preferences, operation);
      const wrote = writeBoardPreferences(
        fingerprint,
        next,
        store,
        canAppendLog ? loaded.appliedOperationIds : undefined
      );
      if (!wrote) {
        // **C06 / R09**：写盘失败必须**回滚**本次刚追加的日志，否则会留下
        // 一条「从未生效」的日志，下轮重放时把用户没做的操作补上去。
        if (canAppendLog && typeof store.removeItem === "function") {
          try {
            store.removeItem(
              `${operationLogPrefix(fingerprint)}${encodeURIComponent(operationId)}`
            );
          } catch {
            /* 回滚失败：日志仍在，下轮仍会尝试；不在此处静默吞掉写盘失败 */
          }
        }
        return null;
      }
      // **C06 / R09 有界窗口**：落盘成功后才裁剪——只裁**本次已合并**的记录里
      // 最旧的那些超出上限的部分（绝不重扫，避免删掉并发新到、未进本次名单的日志）。
      if (canAppendLog && typeof store.removeItem === "function") {
        const excess = loaded.appliedOperationIds.length + 1 - MAX_APPLIED_OPERATION_LOG;
        if (excess > 0) {
          const trimmable = [...loaded.appliedOperationIds, operationId].sort((a, b) =>
            a < b ? -1 : a > b ? 1 : 0
          );
          for (const id of trimmable.slice(0, excess)) {
            try {
              store.removeItem(`${operationLogPrefix(fingerprint)}${encodeURIComponent(id)}`);
            } catch {
              break;
            }
          }
        }
      }
      return next;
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
    };
  }
  const defaults = createDefaultBoardPreferences(fingerprint);
  const store = storage ?? defaultStorage();
  if (!store) return { preferences: defaults, canPersist: false, appliedOperationIds: [] };

  let raw: string | null;
  try {
    raw = store.getItem(boardPreferencesStorageKey(fingerprint));
  } catch {
    return { preferences: defaults, canPersist: false, appliedOperationIds: [] };
  }

  const parsed = raw === null || raw === "" ? null : parseStoredPreferences(raw);
  const ownsSnapshot = parsed !== null && parsed.hostFingerprint === fingerprint;
  const base = ownsSnapshot ? parsed : defaults;
  const alreadyApplied =
    raw !== null && raw !== "" && ownsSnapshot ? parseStoredAppliedOperationIds(raw) : [];
  const applied = new Set(alreadyApplied);
  const pendingRecords = readOperationLog(fingerprint, store).filter(
    (record) => !applied.has(record.id)
  );
  const preferences = pendingRecords.reduce(
    (current, record) => applyBoardPreferenceOperation(current, record.operation),
    base
  );
  return {
    preferences,
    canPersist: true,
    appliedOperationIds: [...alreadyApplied, ...pendingRecords.map((record) => record.id)],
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
