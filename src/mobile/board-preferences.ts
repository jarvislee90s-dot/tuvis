// T04 看板个人偏好：版本化 localStorage 记录 + 配对主机隔离 + 置顶/项目组序纯函数
//
// 职责边界：
// - 只存当前浏览器的个人偏好（排序/密度/置顶时刻/项目手动组序），绝不改宿主数据；
// - 每台主机一条独立槽位记录：优先 `${host.hostId}`。同一端点换主机/改名时各写各的
//   槽位，互不读取、互不覆盖，旧槽位原样保留（不自动迁移）。bootId 每次进程启动都会
//   变，不作为身份；
// - 损坏 JSON / 存储不可用一律回退内存默认值，交互在本次会话内继续工作，不抛错；
// - 写入只由用户动作（置顶切换、组序移动、排序/密度切换）触发，渲染本身不写盘。
//
// **T08 跨页提交协议：IndexedDB 单事务权威**
// ----------------------------------------------------------------------------
// 无锁 localStorage 无法把「认领 / seal / cp 发布 / done / 裁剪」做成原子边界：
// 两遍稳定扫描仍可能在可变索引上漏掉 pending，HLC 跨多次读也无法保证观察到
// 已压缩的 accepted。因此权威协议迁到 IndexedDB：
//
// - 库 `tuvis-board-prefs` / 仓 `protocol`，每台主机一条记录；
// - 一次用户动作（HLC 铸 ID → 登记 pending → 查 seal → accepted/deferred →
//   seal → 压缩 cp → done → 裁剪 → 派生缓存）全部在同一个 `readwrite` 事务内
//   完成，`oncomplete` 才算提交；两页事务由 IndexedDB 串行化；
// - HLC 取样、轮集合与回执 `(height,clock)+preferences` 都来自同一次事务快照；
// - **base + delta 分层**：旧 localStorage 协议永不迁移/永不删除/永不标 migrated；
//   base 每次从旧协议完整只读视图现算（cp/h + accepted 尾部 + no-round/late）；
//   IDB 只存新 app 的 delta 操作与检查点，读取 = base 叠加 delta（delta 后写必赢）。
//   旧 pin 后来才被发现只改变 base，不会复活新版已取消的置顶；
// - IDB 不可用 / 事务失败 → 返回 null（只读/明确存储不可用），不使用 late 盲提交。
//
// 保留的协议语义：轮号尝试身份 `(round,id)`、`(round,id)` 全序、目标 versions、
// `pinFloor` 防墓碑复活、cp 纯函数候选（父 + 本轮 accepted）、done 发布线性化。
//
// 旧 localStorage 多键协议（`:op/<r>/<id>`、`:late/<id>`、`:operation:<id>`、
// `:initial`、`:cp/<r>`、seal/done 证书、`:cphead`、`:milestone`）是**只读 base**：
// 旧 app 的键永不改写/删除；生产构建（MODE !== "test"）也拒绝注入 storage 的本地
// 写路径。同步 `loadBoardPreferences` 只读 base/派生缓存；权威读由
// `loadBoardPreferencesFromAuthority` / 保存回执提供。
import { sessionIdentityKey } from "./board-logic";
import {
  DEFAULT_BOARD_VIEW,
  normalizeProjectPath,
  type BoardDensity,
  type BoardSort,
  type BoardViewMode,
} from "./board-view";
import type { Session } from "@/types/session";

/**
 * 旧 localStorage 多键协议仅为兼容测试夹具保留；生产构建（MODE !== "test"）
 * 一律走 IndexedDB 权威后端，不接受注入 storage 的本地写路径。
 */
function legacyProtocolForTestsOnly(): boolean {
  try {
    const env = (import.meta as unknown as { env?: { MODE?: string } }).env;
    return env?.MODE === "test";
  } catch {
    return false;
  }
}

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
  /** 稳定 hostId；空串 = 主机未知（仅内存态，不落盘） */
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
  /** 删除单条记录（压缩超限的已合并日志用）。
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

// ============================================================================
// 目标水位：迟到旧操作不得盖过之后保存的新偏好
// ============================================================================

/** 操作影响的「可变目标」：同一目标上的后写者覆盖先写者。 */
type PreferenceTarget = string;

/**
 * 每个目标最近一次被折叠（写进权威检查点）的操作 ID。
 * 键：`view:<field>` / `pin:<session key>` / `projectOrder`。
 */
type PreferenceVersions = Record<PreferenceTarget, string>;

function operationTarget(operation: BoardPreferenceOperation): PreferenceTarget {
  switch (operation.kind) {
    case "view":
      return `view:${operation.field}`;
    case "pin":
      return `pin:${operation.key}`;
    case "moveProject":
      // 组序是一个整体结果；所有移组共享同一水位。
      return "projectOrder";
  }
}

/**
 * 清洗落盘的 versions：只保留非空字符串值。
 * 不在解析侧截断——落盘时已按「当前置顶目标 + 最近 N 个墓碑」收敛。
 */
function sanitizeVersions(value: unknown): PreferenceVersions {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return {};
  const out: PreferenceVersions = {};
  for (const [target, raw] of Object.entries(value as Record<string, unknown>)) {
    if (target === "" || typeof raw !== "string" || raw === "") continue;
    out[target] = raw;
  }
  return out;
}

/**
 * 规范序列化：固定键序，保证同轮同字节。
 *
 * 有界策略：`view:*`、`projectOrder` 与**当前仍置顶**的 `pin:<key>` 永远保留
 * （数量随真实置顶记录，不随历史轮次增长）；已取消置顶的墓碑只保留最近 N 个。
 * 因此任何当前置顶都不会因为水位窗口被挤出而遭迟到旧取消置顶删除。
 */
function serializeVersions(
  versions: PreferenceVersions,
  preferences?: BoardPreferences
): PreferenceVersions {
  const pinnedTargets = new Set(Object.keys(preferences?.pinned ?? {}).map((key) => `pin:${key}`));
  const essential: [string, string][] = [];
  const tombstones: [string, string][] = [];
  for (const [target, id] of Object.entries(versions)) {
    if (typeof id !== "string" || id === "") continue;
    const isEssential =
      target === "projectOrder" || target.startsWith("view:") || pinnedTargets.has(target);
    (isEssential ? essential : tombstones).push([target, id]);
  }
  tombstones.sort((a, b) => compareOperationIds(a[1], b[1]));
  const kept = [...essential, ...tombstones.slice(-MAX_TARGET_VERSIONS)];
  const out: PreferenceVersions = {};
  for (const [target] of kept.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))) {
    out[target] = versions[target];
  }
  return out;
}

interface VersionState {
  versions: PreferenceVersions;
  pinFloor: string | null;
}

/**
 * 应用一条操作，但先按目标水位判定先后：
 * - 目标已有更新的写入者（ID 更大或相同）→ 迟到旧操作，不改变偏好；
 * - 目标无键级水位且是 pin 类操作、版本 ≤ pinFloor → 墓碑已淘汰也不能复活；
 * - 否则应用并把目标水位推进到本条 ID。
 *
 * pinFloor 按「已折叠的全部 pin 类操作」推进（被跳过也取最大），单调不减。
 */
function applyVersionedOperation(
  current: BoardPreferences,
  state: VersionState,
  id: string,
  operation: BoardPreferenceOperation,
  options: { ignorePinFloor?: boolean } = {}
): BoardPreferences {
  const target = operationTarget(operation);
  const prior = state.versions[target];
  const staleByVersion = prior !== undefined && compareOperationIds(id, prior) <= 0;
  // 防墓碑复活：没有键级水位且不新于 pinFloor 的 pin 一律丢弃。
  const blockedByFloor =
    !options.ignorePinFloor &&
    prior === undefined &&
    operation.kind === "pin" &&
    state.pinFloor !== null &&
    compareOperationIds(id, state.pinFloor) <= 0;
  const applied = !staleByVersion && !blockedByFloor;
  if (applied) state.versions[target] = id;
  if (operation.kind === "pin") {
    const floor = state.pinFloor;
    if (floor === null || compareOperationIds(id, floor) > 0) state.pinFloor = id;
  }
  return applied ? applyBoardPreferenceOperation(current, operation) : current;
}

// ============================================================================
// 键与通用工具
// ============================================================================

function operationLogPrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:operation:`;
}

/** 旧版里程碑代次键前缀（v2 检查点的可观察镜像也写在这里）。 */
function boardPreferencesMilestonePrefix(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:milestone:`;
}

/** 已完成/已应用 ID 的有界窗口（与旧实现一致，既有测试按 32 断言）。 */
const MAX_APPLIED_OPERATION_LOG = 32;

/** 已取消置顶目标的墓碑水位窗口（当前置顶、视图字段与组序不占这个窗口）。 */
const MAX_TARGET_VERSIONS = 64;

/** `late/<id>` 盲提交上限（永不折叠、永不删除，只按尾部重放）。 */
const MAX_LATE_COMMITS = 32;

/** cp 检查点 `legacyIds`（旧布局无轮号日志的完整覆盖集）上限。 */
const MAX_LEGACY_IDS = 128;

/** 操作 ID 的时间段（HLC 时钟）。解析失败按 0。 */
function operationClock(id: string): number {
  return operationIdTimestamp(id) ?? 0;
}

/** FNV-1a 32 位十六进制摘要（检查点自校验/父摘要，格式契约）。 */
function fnv1aHex(text: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, "0");
}

/** 稳定扫描的重试次数（两遍枚举值集合一致才采信）。 */
const STABLE_SCAN_ATTEMPTS = 6;

/** 封口后接受动作最多跳过多少个已封口轮（防异常状态下无限推进）。 */
const MAX_SEALED_ROUND_SKIPS = 8;

/** 轮号上界：到界停止接收（禁止回绕）。 */
const MAX_BOARD_ROUND = 2 ** 30;

/** 证书索引层数上界（2^30 轮全覆盖）。 */
const MAX_CERTIFICATE_LEVEL = 31;

/** localStorage 单键原子写能力判定：可枚举才能实现跨页恢复协议。 */
function supportsOperationLog(storage: BoardPreferencesStorage): boolean {
  try {
    return typeof storage.length === "number" && typeof storage.key === "function";
  } catch {
    // 枚举能力本身读取失败：按「暂不可枚举」处理，但绝不能等同于「日志为空」。
    return false;
  }
}

function readValue(storage: BoardPreferencesStorage, key: string): string | null {
  return storage.getItem(key);
}

function writeValue(storage: BoardPreferencesStorage, key: string, value: string): boolean {
  try {
    storage.setItem(key, value);
    return true;
  } catch {
    return false;
  }
}

function removeValue(storage: BoardPreferencesStorage, key: string): boolean {
  if (typeof storage.removeItem !== "function") return false;
  try {
    storage.removeItem(key);
    return true;
  } catch {
    return false;
  }
}

let operationSequence = 0;

/** 生成一条操作日志 ID。导出仅供测试构造「先取号、后落盘」的独立写者交错
 *  （C06 反例二）；生产代码只在 saveBoardPreferenceOperation 内调用一次。 */
export function nextBoardPreferenceOperationId(clock: number = Date.now()): string {
  operationSequence += 1;
  const stamp = Math.max(0, Math.floor(clock));
  // 定长补零：同毫秒内第 36 条（"10"）不能排在 "2" 之前；时间段是 HLC 时钟。
  return `${stamp.toString(36).padStart(10, "0")}-${operationSequence
    .toString(36)
    .padStart(6, "0")}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * 旧/新操作 ID 的真实时间序比较。
 *
 * 新 ID = 10 位 base36 毫秒时间戳 + 6 位序号 + 随机串；旧 ID 可能是无补零的
 * base36 序号（"2"/"10"）或旧时间戳。直接按 ASCII 排序会把新 ID（补零后以
 * 数字开头）排在旧 ID 之前，裁剪时误删最新、重放时旧动作覆盖新动作。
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

/** 检查点里「本次提交实际观察并折叠」的日志 ID 存证。
 *  `null` = 旧格式检查点（字段缺席，升级前只写了水位）：调用方退回水位判定。 */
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

/** 配对主机指纹：**只认持久 hostId**；缺失返回空串 = 身份未确认。
 *
 * `bootId` 每次进程启动都会变，绝不参与身份。 */
export function boardHostFingerprint(host: {
  hostId?: string | null;
  name: string;
  platform: string;
}): string {
  return typeof host.hostId === "string" ? host.hostId.trim() : "";
}

/** 主机身份必须 name/platform 均为非空字符串才可确认（异常/旧版载荷不猜） */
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

// ============================================================================
// 旧格式（v1）读取：供未初始化 v2 的主机与迁移冻结输入使用
// ============================================================================

interface BoardMilestone {
  epoch: number;
  preferences: BoardPreferences;
  appliedOperationIds: string[];
  /** 已折入本检查点的最大操作 ID（水位）。仅作诊断/兼容记录。 */
  foldedThroughId: string | null;
  /** 本次提交实际观察并折叠的日志存证；`null` = 旧格式（只写水位）。 */
  foldedLogIds: string[] | null;
}

function readMilestones(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardMilestone[] | null {
  if (!supportsOperationLog(storage)) return [];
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

interface BoardPreferenceOperationRecord {
  id: string;
  operation: BoardPreferenceOperation;
}

function readOperationLog(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  options: { legacyOnly?: boolean } = {}
): BoardPreferenceOperationRecord[] | null {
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
        const parsed = JSON.parse(raw) as { id?: unknown; operation?: unknown; round?: unknown };
        // v2 记录（带轮号）由协议读取负责重放；旧格式冻结只认无轮号的日志，
        // 否则同一动作会在 cp/0 与未完成轮尾部各重放一次。
        if (options.legacyOnly && typeof parsed.round === "number") continue;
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
  return records.sort((a, b) => compareOperationIds(a.id, b.id));
}

interface LegacyLoad {
  preferences: BoardPreferences;
  canPersist: boolean;
  appliedOperationIds: string[];
  baseEpoch: number;
  foldedLogIds: string[];
  observedLogIds: string[];
  /** 本次读取观察到的旧日志（含已应用/待应用），用于迁移时冻结目标水位。 */
  observedRecords: BoardPreferenceOperationRecord[];
  /** 有精确持久覆盖证据（applied/foldedLogIds/本次实际折叠）的观察 ID；可授权删除。 */
  deletableLegacyIds: string[];
}

function emptyLegacyLoad(fingerprint: string, canPersist: boolean): LegacyLoad {
  return {
    preferences: createDefaultBoardPreferences(fingerprint),
    canPersist,
    appliedOperationIds: [],
    baseEpoch: 0,
    foldedLogIds: [],
    observedLogIds: [],
    observedRecords: [],
    deletableLegacyIds: [],
  };
}

function loadLegacyPreferences(
  hostFingerprint: string | null | undefined,
  storage?: BoardPreferencesStorage
): LegacyLoad {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") return emptyLegacyLoad("", false);
  const store = storage ?? defaultStorage();
  if (!store) return emptyLegacyLoad(fingerprint, false);

  let raw: string | null;
  try {
    raw = store.getItem(boardPreferencesStorageKey(fingerprint));
  } catch {
    return emptyLegacyLoad(fingerprint, false);
  }
  const milestones = readMilestones(fingerprint, store);
  if (milestones === null) return emptyLegacyLoad(fingerprint, false);
  const latest = milestones[0] ?? null;
  const slot = raw === null || raw === "" ? null : parseStoredPreferences(raw);
  const slotOwns = slot !== null && slot.hostFingerprint === fingerprint;
  const slotApplied = slotOwns ? parseStoredAppliedOperationIds(raw as string) : [];
  // 主槽没有代次：只有它登记了比最新里程碑**更新**的操作时才优先。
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
  const base = useSlot
    ? slot!
    : (latest?.preferences ?? createDefaultBoardPreferences(fingerprint));
  const alreadyApplied = useSlot ? slotApplied : (latest?.appliedOperationIds ?? []);
  const applied = new Set(alreadyApplied);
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
  const logRecords = readOperationLog(fingerprint, store, { legacyOnly: true });
  if (logRecords === null) {
    return {
      preferences: base,
      canPersist: false,
      appliedOperationIds: alreadyApplied,
      baseEpoch: latest?.epoch ?? 0,
      foldedLogIds: latest?.foldedLogIds ?? [],
      observedLogIds: [],
      observedRecords: [],
      deletableLegacyIds: [],
    };
  }
  const pendingRecords = logRecords.filter((record) => {
    if (applied.has(record.id)) return false;
    if (useSlot) {
      return (
        slotFoldedThroughId === null || compareOperationIds(record.id, slotFoldedThroughId) > 0
      );
    }
    if (foldedEvidence !== null) {
      if (foldedEvidence.has(record.id)) return false;
      return !milestoneIds.has(record.id);
    }
    if (foldedThroughId !== null && compareOperationIds(record.id, foldedThroughId) <= 0) {
      return false;
    }
    return !milestoneIds.has(record.id);
  });
  const preferences = pendingRecords.reduce(
    (current, record) => applyBoardPreferenceOperation(current, record.operation),
    base
  );
  // 删除授权只来自精确存证：applied IDs、里程碑 applied/foldedLogIds、本次实际
  // 折叠的 pending；`foldedThroughId`/slot 水位只表示「不再重放」，不授权删除。
  const exactCovered = new Set<string>([
    ...alreadyApplied,
    ...(latest?.appliedOperationIds ?? []),
    ...(latest?.foldedLogIds ?? []),
    ...pendingRecords.map((record) => record.id),
  ]);
  const deletableLegacyIds = [
    ...new Set(logRecords.map((record) => record.id).filter((id) => exactCovered.has(id))),
  ];
  return {
    preferences,
    canPersist: true,
    appliedOperationIds: [...alreadyApplied, ...pendingRecords.map((record) => record.id)],
    baseEpoch: latest?.epoch ?? 0,
    foldedLogIds: latest?.foldedLogIds ?? [],
    observedLogIds: logRecords.map((record) => record.id),
    observedRecords: logRecords,
    deletableLegacyIds,
  };
}

// ============================================================================
// v2：round-numbered checkpoint + seal + done + 完成前缀读取
// ============================================================================

function protocolKey(hostFingerprint: string, suffix: string): string {
  return `${boardPreferencesStorageKey(hostFingerprint)}:${suffix}`;
}

/**
 * 一次尝试键：`K:op/<round>/<encodedId>`。轮号进键，因此同一逻辑操作在不同轮
 * 的重试是不同存储键，裁剪一轮不会误删另一轮已提交的动作。
 */
function attemptKey(hostFingerprint: string, round: number, id: string): string {
  return protocolKey(hostFingerprint, `op/${round}/${encodeURIComponent(id)}`);
}

/** 盲提交键：元数据不可读时的唯一提交点；永不折叠、永不删除。 */
function lateKey(hostFingerprint: string, id: string): string {
  return protocolKey(hostFingerprint, `late/${encodeURIComponent(id)}`);
}

/** `:initial` = 冻结的 cp/0（永久保留）；`:cp/<r>` = 第 1..r 轮累计检查点。 */
function checkpointKey(hostFingerprint: string, round: number): string {
  if (round === 0) return protocolKey(hostFingerprint, "initial");
  return protocolKey(hostFingerprint, `cp/${round}`);
}

function certificateKey(
  hostFingerprint: string,
  kind: "seal" | "done",
  level: number,
  index: number
): string {
  return protocolKey(hostFingerprint, `${kind}/${level}/${index}`);
}

function headKey(hostFingerprint: string): string {
  return protocolKey(hostFingerprint, "cphead");
}

type RoundAttemptState = "pending" | "accepted" | "deferred";

/** 记录来源：新尝试键 / late 盲提交 / 旧布局 operation: 键（只读参与）。 */
type RecordSource = "attempt" | "late" | "legacy";

interface RawOperationRecord extends BoardPreferenceOperationRecord {
  /** 有效轮号；null = 无轮号（late 或旧布局无轮号日志）。 */
  round: number | null;
  state: RoundAttemptState | null;
  source: RecordSource;
  /** 扫描到的精确存储键（裁剪只删自己扫到的这个键）。 */
  key: string;
  /** 操作 ID 时间段（HLC 时钟）。 */
  clock: number;
}

interface ProtocolCheckpoint {
  round: number;
  preferences: BoardPreferences;
  /** 已折叠记录中观察到的最大 HLC 时钟。 */
  clock: number;
  /** 完整旧布局无轮号日志覆盖集；null = 旧检查点缺字段。 */
  legacyIds: string[] | null;
  appliedOperationIds: string[];
  foldedThroughId: string | null;
  foldedLogIds: string[];
  /** 每个可变目标最近一次被折叠的操作 ID（迟到旧操作判定依据）。 */
  versions: PreferenceVersions;
  /** 已折叠的全部 pin 类操作最大版本（防墓碑淘汰后的迟到 pin 复活）。 */
  pinFloor: string | null;
  /** 父检查点 digest（cp/0 为 null）。 */
  parentDigest: string | null;
  /** 自身规范字节的 FNV-1a 摘要；null = 旧检查点（跳过校验）。 */
  digest: string | null;
}

interface ProtocolHead {
  round: number;
  epoch: number;
  clock: number;
  digest: string | null;
}

function recordPrefixes(fingerprint: string): {
  attempt: string;
  late: string;
  legacy: string;
} {
  return {
    attempt: protocolKey(fingerprint, "op/"),
    late: protocolKey(fingerprint, "late/"),
    legacy: operationLogPrefix(fingerprint),
  };
}

/** 单遍枚举三种记录布局的键 → 原始值。null = 读取失败。 */
function collectRecordEntries(
  storage: BoardPreferencesStorage,
  fingerprint: string
): Map<string, string> | null {
  if (!supportsOperationLog(storage)) return null;
  const prefixes = recordPrefixes(fingerprint);
  const entries = new Map<string, string>();
  try {
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      const key = storage.key?.(index);
      if (!key) continue;
      if (
        !key.startsWith(prefixes.attempt) &&
        !key.startsWith(prefixes.late) &&
        !key.startsWith(prefixes.legacy)
      ) {
        continue;
      }
      const raw = storage.getItem(key);
      if (raw !== null) entries.set(key, raw);
    }
    return entries;
  } catch {
    return null;
  }
}

function sameEntries(a: Map<string, string>, b: Map<string, string>): boolean {
  if (a.size !== b.size) return false;
  for (const [key, value] of a) if (b.get(key) !== value) return false;
  return true;
}

function parseRecordState(value: unknown): RoundAttemptState | null {
  return value === "pending" || value === "accepted" || value === "deferred" ? value : null;
}

/** 键序比较：同一轮内按操作 ID，ID 相同再按键（去重取最小键）。 */
function compareRecords(a: RawOperationRecord, b: RawOperationRecord): number {
  const byRound =
    a.round === b.round ? 0 : a.round === null ? 1 : b.round === null ? -1 : a.round - b.round;
  if (byRound !== 0) return byRound;
  const byId = compareOperationIds(a.id, b.id);
  if (byId !== 0) return byId;
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}

/**
 * 稳定扫描三种布局：连续两遍枚举（键 + 原始值）一致才采信。
 * 并发写/裁剪会让两遍不一致 → 重试；始终不稳定返回 null（发布者放弃候选）。
 */
function scanOperationRecordsStable(
  fingerprint: string,
  storage: BoardPreferencesStorage
): RawOperationRecord[] | null {
  let previous: Map<string, string> | null = null;
  for (let attempt = 0; attempt < STABLE_SCAN_ATTEMPTS; attempt += 1) {
    const current = collectRecordEntries(storage, fingerprint);
    if (current === null) return null;
    if (previous !== null && sameEntries(previous, current)) {
      const prefixes = recordPrefixes(fingerprint);
      const records: RawOperationRecord[] = [];
      for (const [key, raw] of current) {
        let parsed: unknown;
        try {
          parsed = JSON.parse(raw);
        } catch {
          continue;
        }
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
        const record = parsed as Record<string, unknown>;
        const operation = sanitizeOperation(record.operation);
        if (!operation) continue;
        const state = parseRecordState(record.state);
        if (key.startsWith(prefixes.attempt)) {
          const suffix = key.slice(prefixes.attempt.length);
          const match = /^(\d+)\/(.+)$/.exec(suffix);
          if (!match) continue;
          const round = Number.parseInt(match[1], 10);
          if (!Number.isSafeInteger(round) || round < 1) continue;
          const fallbackId = decodeURIComponent(match[2]);
          const id = typeof record.id === "string" && record.id !== "" ? record.id : fallbackId;
          if (typeof record.round === "number" && record.round !== round) continue;
          if (state === null) continue;
          records.push({
            id,
            operation,
            round,
            state,
            source: "attempt",
            key,
            clock: typeof record.clock === "number" ? record.clock : operationClock(id),
          });
          continue;
        }
        if (key.startsWith(prefixes.late)) {
          const fallbackId = decodeURIComponent(key.slice(prefixes.late.length));
          const id = typeof record.id === "string" && record.id !== "" ? record.id : fallbackId;
          // late 只有 accepted 语义；非 accepted 载荷不参与重放。
          if (state !== null && state !== "accepted") continue;
          records.push({
            id,
            operation,
            round: null,
            state: "accepted",
            source: "late",
            key,
            clock: typeof record.clock === "number" ? record.clock : operationClock(id),
          });
          continue;
        }
        // 旧布局 `operation:<id>`：只读参与。带 round = 上一版 v2 记录。
        const fallbackId = decodeURIComponent(key.slice(prefixes.legacy.length));
        const id = typeof record.id === "string" && record.id !== "" ? record.id : fallbackId;
        const round =
          typeof record.round === "number" && Number.isSafeInteger(record.round) && record.round > 0
            ? record.round
            : null;
        records.push({
          id,
          operation,
          round,
          state,
          source: "legacy",
          key,
          clock: typeof record.clock === "number" ? record.clock : operationClock(id),
        });
      }
      return records.sort(compareRecords);
    }
    previous = current;
  }
  return null;
}

/** 同轮 accepted 集合：同一 ID 只取最小 `(round, key)` 的一条（去重）。 */
function acceptedInRound(
  records: readonly RawOperationRecord[],
  round: number
): RawOperationRecord[] {
  const chosen = new Map<string, RawOperationRecord>();
  for (const record of records) {
    if (record.round !== round || record.state !== "accepted") continue;
    const existing = chosen.get(record.id);
    if (existing === undefined || compareRecords(record, existing) < 0)
      chosen.set(record.id, record);
  }
  return [...chosen.values()].sort((a, b) => compareOperationIds(a.id, b.id));
}

function recordsInRound(
  records: readonly RawOperationRecord[],
  round: number
): { accepted: RawOperationRecord[]; pending: boolean } {
  let pending = false;
  for (const record of records) {
    if (record.round === round && record.state === "pending") pending = true;
  }
  return { accepted: acceptedInRound(records, round), pending };
}

/** 某一层证书是否存在。读失败向上抛（由调用方判定视图不可用）。 */
function certificateAt(
  storage: BoardPreferencesStorage,
  fingerprint: string,
  kind: "seal" | "done",
  level: number,
  index: number
): boolean {
  return readValue(storage, certificateKey(fingerprint, kind, level, index)) !== null;
}

/**
 * 查询某轮证书：从单轮向根依次探测，任一层命中即为真。
 * `null` = 读取失败（调用方不得当成「未封口/未完成」）。
 */
function readRoundCertificate(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  kind: "seal" | "done",
  round: number
): boolean | null {
  if (!Number.isSafeInteger(round) || round < 1) return false;
  const index = round - 1;
  try {
    for (let level = 0; level <= MAX_CERTIFICATE_LEVEL; level += 1) {
      if (certificateAt(storage, fingerprint, kind, level, index >> level)) return true;
    }
    return false;
  } catch {
    return null;
  }
}

/**
 * 写单轮证书并向上合并：两个兄弟块均有证书时先写父证书，成功后才删两个子证书。
 * 已存在的证书只会被更高层接替，查询开始前已封口的轮不会返回假。
 */
function markRoundCertificate(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  kind: "seal" | "done",
  round: number
): boolean {
  if (!Number.isSafeInteger(round) || round < 1 || round > MAX_BOARD_ROUND) return false;
  if (!writeValue(storage, certificateKey(fingerprint, kind, 0, round - 1), "1")) return false;
  let level = 0;
  let index = round - 1;
  while (level < MAX_CERTIFICATE_LEVEL) {
    const sibling = index ^ 1;
    let siblingExists: boolean;
    try {
      siblingExists = certificateAt(storage, fingerprint, kind, level, sibling);
    } catch {
      break;
    }
    if (!siblingExists) break;
    const parentLevel = level + 1;
    const parentIndex = index >> 1;
    if (!writeValue(storage, certificateKey(fingerprint, kind, parentLevel, parentIndex), "1")) {
      break;
    }
    removeValue(storage, certificateKey(fingerprint, kind, level, sibling));
    removeValue(storage, certificateKey(fingerprint, kind, level, index));
    level = parentLevel;
    index = parentIndex;
  }
  return true;
}

/**
 * 完成前缀高度：`done(1..h)` 全真、`done(h+1)` 假。指数探测 + 二分。
 * `null` = 证书读取失败（视图不可用）。
 */
function completedRoundHeight(
  fingerprint: string,
  storage: BoardPreferencesStorage
): number | null {
  const doneAt = (round: number) => readRoundCertificate(fingerprint, storage, "done", round);
  const first = doneAt(1);
  if (first === null) return null;
  if (!first) return 0;
  let covered = 1;
  while (covered < MAX_BOARD_ROUND) {
    const probe = Math.min(covered * 2, MAX_BOARD_ROUND);
    const value = doneAt(probe);
    if (value === null) return null;
    if (!value) {
      let low = covered;
      let high = probe;
      while (low < high) {
        const middle = Math.ceil((low + high) / 2);
        const midValue = doneAt(middle);
        if (midValue === null) return null;
        if (midValue) low = middle;
        else high = middle - 1;
      }
      return low;
    }
    covered = probe;
  }
  return covered;
}

function parseStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((id): id is string => typeof id === "string" && id !== "");
}

function sortedIds(ids: Iterable<string>, limit: number): string[] {
  return [...new Set(ids)].sort(compareOperationIds).slice(0, limit);
}

/**
 * 检查点规范载荷（不含 digest）：固定字段序、置顶键排序、ID 排序 → 同轮同字节。
 * digest 是对本函数输出的 FNV-1a 摘要；parentDigest 指向上一个检查点的 digest。
 */
function serializeCheckpointBody(checkpoint: ProtocolCheckpoint): string {
  const pinned: Record<string, number> = {};
  for (const key of Object.keys(checkpoint.preferences.pinned).sort()) {
    pinned[key] = checkpoint.preferences.pinned[key];
  }
  return JSON.stringify({
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint: checkpoint.preferences.hostFingerprint,
    view: {
      sort: checkpoint.preferences.view.sort,
      density: checkpoint.preferences.view.density,
    },
    pinned,
    projectOrder: [...checkpoint.preferences.projectOrder],
    round: checkpoint.round,
    clock: checkpoint.clock,
    legacyIds:
      checkpoint.legacyIds === null ? null : sortedIds(checkpoint.legacyIds, MAX_LEGACY_IDS),
    appliedOperationIds: boundIds(checkpoint.appliedOperationIds, MAX_APPLIED_OPERATION_LOG),
    foldedThroughId: checkpoint.foldedThroughId,
    foldedLogIds: boundIds(checkpoint.foldedLogIds, MAX_APPLIED_OPERATION_LOG),
    versions: serializeVersions(checkpoint.versions, checkpoint.preferences),
    pinFloor: checkpoint.pinFloor,
    parentDigest: checkpoint.parentDigest,
  });
}

function checkpointDigest(checkpoint: ProtocolCheckpoint): string {
  return fnv1aHex(serializeCheckpointBody(checkpoint));
}

function serializeCheckpoint(checkpoint: ProtocolCheckpoint): string {
  const body = serializeCheckpointBody(checkpoint);
  const digest = fnv1aHex(body);
  // digest 固定为最后一个字段（格式契约）。
  const parsed = JSON.parse(body) as Record<string, unknown>;
  parsed.digest = digest;
  return JSON.stringify(parsed);
}

function parseCheckpoint(
  raw: string,
  fingerprint: string,
  expectedRound: number
): ProtocolCheckpoint | null {
  const preferences = parseStoredPreferences(raw);
  if (preferences === null || preferences.hostFingerprint !== fingerprint) return null;
  let parsed: Record<string, unknown>;
  try {
    const value = JSON.parse(raw) as unknown;
    if (!value || typeof value !== "object" || Array.isArray(value)) return null;
    parsed = value as Record<string, unknown>;
  } catch {
    return null;
  }
  const round =
    typeof parsed.round === "number" && Number.isSafeInteger(parsed.round)
      ? parsed.round
      : expectedRound;
  if (round !== expectedRound) return null;
  const legacyIds = Array.isArray(parsed.legacyIds)
    ? sortedIds(parseStringList(parsed.legacyIds), MAX_LEGACY_IDS)
    : null;
  const checkpoint: ProtocolCheckpoint = {
    round,
    preferences,
    clock:
      typeof parsed.clock === "number" && Number.isFinite(parsed.clock) && parsed.clock >= 0
        ? parsed.clock
        : 0,
    legacyIds,
    appliedOperationIds: boundIds(
      parseStringList(parsed.appliedOperationIds),
      MAX_APPLIED_OPERATION_LOG
    ),
    foldedThroughId:
      typeof parsed.foldedThroughId === "string" && parsed.foldedThroughId !== ""
        ? parsed.foldedThroughId
        : null,
    foldedLogIds: boundIds(
      Array.isArray(parsed.foldedLogIds)
        ? parseStringList(parsed.foldedLogIds)
        : parseStringList(parsed.appliedOperationIds),
      MAX_APPLIED_OPERATION_LOG
    ),
    // 旧检查点没有 versions：按空水位读取（升级窗口内仍保持原有重放行为）。
    versions: sanitizeVersions(parsed.versions),
    pinFloor:
      typeof parsed.pinFloor === "string" && parsed.pinFloor !== "" ? parsed.pinFloor : null,
    parentDigest:
      typeof parsed.parentDigest === "string" && parsed.parentDigest !== ""
        ? parsed.parentDigest
        : null,
    digest: typeof parsed.digest === "string" && parsed.digest !== "" ? parsed.digest : null,
  };
  // 新检查点自校验；旧检查点无 digest → 跳过。
  if (checkpoint.digest !== null && checkpointDigest(checkpoint) !== checkpoint.digest) return null;
  return checkpoint;
}

/** 读取并校验 cp 自身摘要 +（存在时）父检查点摘要。null = 缺键/损坏/不可验证。 */
function readCheckpoint(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  round: number
): ProtocolCheckpoint | null {
  try {
    const raw = readValue(storage, checkpointKey(fingerprint, round));
    if (raw === null || raw === "") return null;
    const checkpoint = parseCheckpoint(raw, fingerprint, round);
    if (checkpoint === null) return null;
    if (round >= 1 && checkpoint.parentDigest !== null) {
      const parentRaw = readValue(storage, checkpointKey(fingerprint, round - 1));
      if (parentRaw !== null && parentRaw !== "") {
        const parent = parseCheckpoint(parentRaw, fingerprint, round - 1);
        if (parent === null || parent.digest !== checkpoint.parentDigest) return null;
      }
      // 父检查点已被回收：跳过父摘要校验（保守允许读取最新累计值）。
    }
    return checkpoint;
  } catch {
    return null;
  }
}

function writeCheckpoint(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  checkpoint: ProtocolCheckpoint
): boolean {
  return writeValue(
    storage,
    checkpointKey(fingerprint, checkpoint.round),
    serializeCheckpoint(checkpoint)
  );
}

function readProtocolHead(
  fingerprint: string,
  storage: BoardPreferencesStorage
): { kind: "ok"; head: ProtocolHead | null } | { kind: "error" } {
  try {
    const raw = readValue(storage, headKey(fingerprint));
    if (raw === null || raw === "") return { kind: "ok", head: null };
    const parsed = JSON.parse(raw) as {
      round?: unknown;
      epoch?: unknown;
      clock?: unknown;
      digest?: unknown;
    };
    if (
      typeof parsed.round !== "number" ||
      !Number.isSafeInteger(parsed.round) ||
      typeof parsed.epoch !== "number" ||
      !Number.isFinite(parsed.epoch)
    ) {
      return { kind: "ok", head: null };
    }
    return {
      kind: "ok",
      head: {
        round: parsed.round,
        epoch: parsed.epoch,
        clock: typeof parsed.clock === "number" ? parsed.clock : 0,
        digest: typeof parsed.digest === "string" && parsed.digest !== "" ? parsed.digest : null,
      },
    };
  } catch {
    return { kind: "error" };
  }
}

/**
 * 水位写入必须单调：迟到的低轮发布不得把 cphead 回退。
 * 返回是否真的写入（被拒不代表发布失败，只是不更新水位）。
 */
function writeProtocolHead(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  head: ProtocolHead
): boolean {
  const current = readProtocolHead(fingerprint, storage);
  if (current.kind === "error") return false;
  if (current.head !== null) {
    if (head.round < current.head.round) return false;
    if (head.round === current.head.round && head.epoch <= current.head.epoch) return false;
  }
  return writeValue(storage, headKey(fingerprint), JSON.stringify(head));
}

/** 有界窗口：保留按时间序最新的 N 条。 */
function boundIds(ids: Iterable<string>, limit: number): string[] {
  return [...new Set(ids)].sort(compareOperationIds).slice(-limit);
}

function newestId(ids: Iterable<string>): string | null {
  return [...ids].reduce<string | null>(
    (newest, id) => (newest === null || compareOperationIds(id, newest) > 0 ? id : newest),
    null
  );
}

/** v2 是否已初始化（存在任何协议键）。`null` = 枚举读取失败。 */
function protocolInitialized(
  fingerprint: string,
  storage: BoardPreferencesStorage
): boolean | null {
  if (!supportsOperationLog(storage)) return null;
  const prefixes = [
    checkpointKey(fingerprint, 0),
    protocolKey(fingerprint, "cp/"),
    protocolKey(fingerprint, "seal/"),
    protocolKey(fingerprint, "done/"),
    headKey(fingerprint),
  ];
  try {
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      const key = storage.key?.(index) ?? "";
      if (prefixes.some((prefix) => key.startsWith(prefix))) return true;
    }
    return false;
  } catch {
    return null;
  }
}

interface ProtocolView {
  kind: "ok";
  preferences: BoardPreferences;
  height: number;
  /** 已定位检查点/尾部观察到最大 HLC 时钟（铸新 ID 用）。 */
  clock: number;
  /** 合成视图（权威检查点 + 本次读取重放）的已应用 ID；只用于派生缓存。 */
  appliedOperationIds: string[];
  foldedThroughId: string | null;
  /** 合成视图的折叠存证（含临时重放）；不得当作发布覆盖范围。 */
  foldedLogIds: string[];
  /** 权威检查点自己的覆盖存证（不含本次读取重放）。 */
  checkpointAppliedOperationIds: string[];
  checkpointFoldedLogIds: string[];
  /** 本次读取时临时重放的操作 ID（尚未写进权威检查点）。 */
  replayedOperationIds: string[];
  /** 权威检查点里的目标水位（临时重放会继续推进副本）。 */
  versions: PreferenceVersions;
  pinFloor: string | null;
}

type ProtocolViewResult = ProtocolView | { kind: "uninitialized" } | { kind: "unreadable" };

/** 旧检查点缺 legacyIds 时的兼容覆盖判定（上一版行为）。 */
function legacyCoveredByCheckpoint(checkpoint: ProtocolCheckpoint, id: string): boolean {
  if (checkpoint.legacyIds !== null) return checkpoint.legacyIds.includes(id);
  if (checkpoint.foldedLogIds.includes(id) || checkpoint.appliedOperationIds.includes(id)) {
    return true;
  }
  return (
    checkpoint.foldedThroughId !== null && compareOperationIds(id, checkpoint.foldedThroughId) <= 0
  );
}

/**
 * 读取视图（权威检查点 + 临时尾部）：
 *
 *   cp(h)
 *   → 轮记录：所有 accepted 且 round > h，按 (round 升序, id 升序)，同一 id 取最小
 *   → 无轮号尾部：旧布局无轮号（剔除 cp.legacyIds 覆盖）+ late/*，按 id 升序
 *
 * 无轮号记录永不进入 cp/r，因此临时重放与折叠后的相对位置一致。扫描结束后若
 * 完成前缀推进（另一页发布/回收旧 cp），重新定位后再读。
 */
function readProtocolView(
  fingerprint: string,
  storage: BoardPreferencesStorage
): ProtocolViewResult {
  const initialized = protocolInitialized(fingerprint, storage);
  if (initialized === null) return { kind: "unreadable" };
  if (!initialized) return { kind: "uninitialized" };
  let height = completedRoundHeight(fingerprint, storage);
  if (height === null) return { kind: "unreadable" };
  for (let attempt = 0; attempt < 6; attempt += 1) {
    const checkpoint = readCheckpoint(fingerprint, storage, height);
    if (checkpoint === null) {
      const retryHeight = completedRoundHeight(fingerprint, storage);
      if (retryHeight === null) return { kind: "unreadable" };
      if (retryHeight === height) return { kind: "unreadable" };
      height = retryHeight;
      continue;
    }
    const records = scanOperationRecordsStable(fingerprint, storage);
    if (records === null) {
      const retryHeight = completedRoundHeight(fingerprint, storage);
      if (retryHeight === null) return { kind: "unreadable" };
      if (retryHeight === height) return { kind: "unreadable" };
      height = retryHeight;
      continue;
    }
    const recheck = completedRoundHeight(fingerprint, storage);
    if (recheck === null) return { kind: "unreadable" };
    if (recheck !== height) {
      height = recheck;
      continue;
    }
    const baseHeight: number = height;
    // 轮记录：同一 ID 只接受最小 (round, key) 的一条。
    const roundChosen = new Map<string, RawOperationRecord>();
    for (const record of records) {
      if (record.round === null || record.round <= baseHeight) continue;
      if (record.state !== "accepted") continue;
      const existing = roundChosen.get(record.id);
      if (existing === undefined || compareRecords(record, existing) < 0) {
        roundChosen.set(record.id, record);
      }
    }
    const roundRecords = [...roundChosen.values()].sort(compareRecords);
    // 无轮号尾部：late 永不折叠；旧布局无轮号（v1 无 state / 上一版 fallback 有
    // accepted 状态）在未被 cp.legacyIds 覆盖时参与。
    const noRoundRecords = records
      .filter((record) => {
        if (record.round !== null) return false;
        if (record.source === "late") return record.state === "accepted";
        if (record.state === "pending" || record.state === "deferred") return false;
        return !legacyCoveredByCheckpoint(checkpoint, record.id);
      })
      .sort((a, b) => compareOperationIds(a.id, b.id));
    const state: VersionState = {
      versions: { ...checkpoint.versions },
      pinFloor: checkpoint.pinFloor,
    };
    const seen = new Set<string>();
    let preferences = checkpoint.preferences;
    const replayedOperationIds: string[] = [];
    let clock = checkpoint.clock;
    for (const record of [...roundRecords, ...noRoundRecords]) {
      if (seen.has(record.id)) continue;
      seen.add(record.id);
      replayedOperationIds.push(record.id);
      if (record.clock > clock) clock = record.clock;
      preferences = applyVersionedOperation(preferences, state, record.id, record.operation);
    }
    const appliedIds = [...checkpoint.appliedOperationIds, ...replayedOperationIds];
    return {
      kind: "ok",
      preferences,
      height: baseHeight,
      clock,
      appliedOperationIds: boundIds(appliedIds, MAX_APPLIED_OPERATION_LOG),
      foldedThroughId: newestId([
        ...(checkpoint.foldedThroughId === null ? [] : [checkpoint.foldedThroughId]),
        ...replayedOperationIds,
      ]),
      foldedLogIds: boundIds(
        [...checkpoint.foldedLogIds, ...replayedOperationIds],
        MAX_APPLIED_OPERATION_LOG
      ),
      checkpointAppliedOperationIds: [...checkpoint.appliedOperationIds],
      checkpointFoldedLogIds: [...checkpoint.foldedLogIds],
      replayedOperationIds,
      versions: state.versions,
      pinFloor: state.pinFloor,
    };
  }
  return { kind: "unreadable" };
}

/** 首个未封口轮。`null` = 证书读取失败或超过轮号上界。 */
function firstUnsealedRound(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  from: number
): number | null {
  let round = Math.max(1, from);
  for (let skips = 0; skips <= MAX_SEALED_ROUND_SKIPS; skips += 1) {
    if (round > MAX_BOARD_ROUND) return null;
    const sealed = readRoundCertificate(fingerprint, storage, "seal", round);
    if (sealed === null) return null;
    if (!sealed) return round;
    round += 1;
  }
  return null;
}

/**
 * 观察到的最大 HLC 时钟：已定位检查点 clock、cphead.clock、当前可见
 * op/late/旧布局记录的 ID 时钟。读取失败按已知部分降级，不阻断铸钟。
 */
function observedClock(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  height: number | null
): number {
  let observed = 0;
  const head = readProtocolHead(fingerprint, storage);
  if (head.kind === "ok" && head.head !== null) observed = Math.max(observed, head.head.clock);
  if (height !== null) {
    const checkpoint = readCheckpoint(fingerprint, storage, height);
    if (checkpoint !== null) observed = Math.max(observed, checkpoint.clock);
  }
  const records = scanOperationRecordsStable(fingerprint, storage);
  if (records !== null) {
    for (const record of records) {
      observed = Math.max(observed, record.clock, operationClock(record.id));
    }
  }
  return observed;
}

/** 铸一个 HLC 时钟：`max(Date.now(), observed+1)`；同页动作严格递增。 */
function mintOperationClock(observed: number): number {
  return Math.max(Date.now(), Math.floor(observed) + 1);
}

type AcceptResult = { ok: true; round: number } | { ok: false; reason: "metadata" | "write" };

/**
 * 登记 → 查封口 → accepted。
 *
 * - 轮号进键：`op/<round>/<id>`；封口后才登记者原地写 deferred，并用同一逻辑
 *   ID 在下一轮换新键重试（不会覆盖/误删另一轮的尝试）。
 * - 写 pending 在查封口之前：任何会 accept 到 r 的动作，其 pending 在 seal(r)
 *   写入前已可见，发布者扫描到 pending 即放弃该轮。
 */
function acceptProtocolOperation(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  id: string,
  clock: number,
  operation: BoardPreferenceOperation
): AcceptResult {
  const height = completedRoundHeight(fingerprint, storage);
  if (height === null) return { ok: false, reason: "metadata" };
  let round = firstUnsealedRound(fingerprint, storage, height + 1);
  if (round === null) return { ok: false, reason: "metadata" };
  for (let attempt = 0; attempt <= MAX_SEALED_ROUND_SKIPS; attempt += 1) {
    const current: number = round;
    const key = attemptKey(fingerprint, current, id);
    const pending = JSON.stringify({ id, operation, round: current, state: "pending", clock });
    if (!writeValue(storage, key, pending)) return { ok: false, reason: "write" };
    const sealed = readRoundCertificate(fingerprint, storage, "seal", current);
    if (sealed === null) return { ok: false, reason: "metadata" };
    if (sealed) {
      // 原地终态 deferred；重试换新轮新键，旧键留待完成前缀裁剪。
      writeValue(
        storage,
        key,
        JSON.stringify({ id, operation, round: current, state: "deferred", clock })
      );
      const next: number = current + 1;
      if (next > MAX_BOARD_ROUND) return { ok: false, reason: "metadata" };
      round = next;
      continue;
    }
    const accepted = JSON.stringify({ id, operation, round: current, state: "accepted", clock });
    if (!writeValue(storage, key, accepted)) return { ok: false, reason: "write" };
    // 批量窗口 = 单动作：本轮已有 accepted，立即封口。封口失败不影响提交，
    // 只会延后压缩（读取仍按 cp(h) + 轮尾重放）。
    markRoundCertificate(fingerprint, storage, "seal", current);
    return { ok: true, round: current };
  }
  return { ok: false, reason: "metadata" };
}

/** 里程碑代次：毫秒时间戳 ×1000 + 进程内序号；保证严格递增。 */
let milestoneSequence = 0;

function nextMilestoneEpoch(existingMax: number): number {
  milestoneSequence = (milestoneSequence + 1) % 1000;
  const now = Date.now() * 1000 + milestoneSequence;
  return Math.max(now, existingMax + 1);
}

function currentEpochFloor(fingerprint: string, storage: BoardPreferencesStorage): number {
  const milestones = readMilestones(fingerprint, storage);
  const milestoneMax = milestones === null ? 0 : (milestones[0]?.epoch ?? 0);
  const head = readProtocolHead(fingerprint, storage);
  const headMax = head.kind === "ok" && head.head !== null ? head.head.epoch : 0;
  return Math.max(milestoneMax, headMax);
}

/** 写旧版可观察检查点（`:milestone:<epoch>`）：内容来自 cp/r，字段与旧格式兼容。 */
function writeObservableMilestone(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  checkpoint: ProtocolCheckpoint,
  epoch: number
): boolean {
  return writeValue(
    storage,
    `${boardPreferencesMilestonePrefix(fingerprint)}${String(epoch).padStart(16, "0")}`,
    JSON.stringify({
      version: BOARD_PREFERENCES_VERSION,
      hostFingerprint: fingerprint,
      view: {
        sort: checkpoint.preferences.view.sort,
        density: checkpoint.preferences.view.density,
      },
      pinned: checkpoint.preferences.pinned,
      projectOrder: [...checkpoint.preferences.projectOrder],
      round: checkpoint.round,
      appliedOperationIds: boundIds(checkpoint.appliedOperationIds, MAX_APPLIED_OPERATION_LOG),
      foldedThroughId: checkpoint.foldedThroughId,
      foldedLogIds: boundIds(checkpoint.foldedLogIds, MAX_APPLIED_OPERATION_LOG),
      versions: serializeVersions(checkpoint.versions, checkpoint.preferences),
    })
  );
}

/** 写主槽（派生缓存）：偏好字段 + 有界已应用 ID。 */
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
    payload.appliedOperationIds = boundIds(appliedOperationIds, MAX_APPLIED_OPERATION_LOG);
  }
  return writeValue(store, key, JSON.stringify(payload));
}

interface StorageSnapshot {
  values: Map<string, string>;
  keys: string[];
}

/** 稳定快照：连续两遍枚举整槽（主槽 + 全部前缀键）的键/值一致才采信。 */
function collectStorageSnapshotStable(
  fingerprint: string,
  storage: BoardPreferencesStorage
): StorageSnapshot | null {
  if (!supportsOperationLog(storage)) return null;
  const slot = boardPreferencesStorageKey(fingerprint);
  let previous: StorageSnapshot | null = null;
  for (let attempt = 0; attempt < STABLE_SCAN_ATTEMPTS; attempt += 1) {
    const values = new Map<string, string>();
    const keys: string[] = [];
    try {
      const length = storage.length ?? 0;
      for (let index = 0; index < length; index += 1) {
        const key = storage.key?.(index);
        if (!key) continue;
        if (key !== slot && !key.startsWith(`${slot}:`)) continue;
        const raw = storage.getItem(key);
        if (raw === null) continue;
        values.set(key, raw);
        keys.push(key);
      }
    } catch {
      return null;
    }
    if (previous !== null && sameSnapshot(previous, { values, keys })) {
      return { values, keys };
    }
    previous = { values, keys };
  }
  return null;
}

function sameSnapshot(a: StorageSnapshot, b: StorageSnapshot): boolean {
  return sameEntries(a.values, b.values);
}

/** 快照上的只读存储视图（迁移输入扫描后不再回读真实存储）。 */
function snapshotStorage(snapshot: StorageSnapshot): BoardPreferencesStorage {
  const keys = [...snapshot.keys];
  return {
    getItem: (key) => snapshot.values.get(key) ?? null,
    setItem: () => undefined,
    removeItem: () => undefined,
    get length() {
      return keys.length;
    },
    key: (index) => keys[index] ?? null,
  };
}

interface FrozenInitial {
  preferences: BoardPreferences;
  appliedOperationIds?: readonly string[];
  foldedThroughId?: string | null;
  foldedLogIds?: readonly string[];
  versions?: PreferenceVersions;
  pinFloor?: string | null;
  clock?: number;
}

/**
 * 迁移/首次写：把旧格式（主槽 + 里程碑 + 残余日志）冻结成 cp/0。
 *
 * 无丢失约束（L5）：
 * 1. 输入先做稳定快照；候选只从快照计算；
 * 2. **扫描后重查**：initial 已存在 → 采用；或出现任何 cp/seal/done/cphead →
 *    放弃写 cp/0（说明别的页已完成首轮）；
 * 3. 建 cp/0 **不删除任何旧日志**；删除只在 done(r≥1) 的持久检查点
 *    `legacyIds` 完整覆盖后发生。
 */
function initializeProtocol(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  frozen?: FrozenInitial
): boolean {
  const existing = readValueSafe(storage, checkpointKey(fingerprint, 0));
  if (existing !== null && existing !== "") return true;

  const snapshot = collectStorageSnapshotStable(fingerprint, storage);
  if (snapshot === null) return false;
  const view = snapshotStorage(snapshot);
  const legacy = loadLegacyPreferences(fingerprint, view);
  if (!legacy.canPersist && legacy.observedRecords.length === 0) {
    // 快照读到主槽但日志读失败：允许只用主槽冻结（未知日志留待恢复后重放）。
    const slotOnly = loadLegacySlotOnly(fingerprint, view);
    if (slotOnly === null) return false;
    legacy.preferences = slotOnly;
  }

  // 扫描后重查：并发初始化者已经写了 cp/0，或已出现更高协议证据 → 本次放弃写入。
  const initialNow = readValueSafe(storage, checkpointKey(fingerprint, 0));
  if (initialNow !== null && initialNow !== "") return true;
  const evidence = protocolInitialized(fingerprint, storage);
  if (evidence === null) return false;
  if (evidence) return true;

  const useFrozen = frozen !== undefined && legacy.observedRecords.length === 0;
  let preferences: BoardPreferences;
  let applied: readonly string[];
  let foldedThroughId: string | null;
  let folded: readonly string[];
  let versions: PreferenceVersions = {};
  let pinFloor: string | null = null;
  let clock = 0;
  let legacyIds: string[] = [];

  if (useFrozen) {
    preferences = frozen.preferences;
    applied = frozen.appliedOperationIds ?? [];
    foldedThroughId = frozen.foldedThroughId ?? null;
    folded = frozen.foldedLogIds ?? [];
    versions = { ...(frozen.versions ?? {}) };
    pinFloor = frozen.pinFloor ?? null;
    clock = frozen.clock ?? 0;
  } else {
    preferences = legacy.preferences;
    applied = legacy.appliedOperationIds;
    const observed = legacy.observedRecords;
    legacyIds = sortedIds(
      observed.map((record) => record.id),
      MAX_LEGACY_IDS
    );
    foldedThroughId = newestId(observed.map((record) => record.id));
    folded = boundIds(
      observed.map((record) => record.id),
      MAX_APPLIED_OPERATION_LOG
    );
    for (const record of observed) {
      versions[operationTarget(record.operation)] = record.id;
      clock = Math.max(clock, operationClock(record.id));
      if (record.operation.kind === "pin") {
        if (pinFloor === null || compareOperationIds(record.id, pinFloor) > 0) {
          pinFloor = record.id;
        }
      }
    }
    // 已被旧槽/里程碑应用但日志已裁掉的 ID 也要抬高观察时钟（HLC 因果）。
    for (const id of applied) clock = Math.max(clock, operationClock(id));
    versions = sanitizeVersions(versions);
  }

  const checkpoint: ProtocolCheckpoint = {
    round: 0,
    preferences: {
      ...preferences,
      hostFingerprint: fingerprint,
    },
    clock,
    legacyIds,
    appliedOperationIds: boundIds(applied, MAX_APPLIED_OPERATION_LOG),
    foldedThroughId,
    foldedLogIds: boundIds(folded, MAX_APPLIED_OPERATION_LOG),
    versions,
    pinFloor,
    parentDigest: null,
    digest: null,
  };
  if (!writeCheckpoint(fingerprint, storage, checkpoint)) return false;
  // 回读采用：若持久字节与本次候选不同（并发初始化），以持久 cp/0 为准，不重写。
  const readback = readValueSafe(storage, checkpointKey(fingerprint, 0));
  if (readback === null || readback === "") return false;
  const persisted = parseCheckpoint(readback, fingerprint, 0);
  return persisted !== null;
}

function readValueSafe(storage: BoardPreferencesStorage, key: string): string | null {
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

/** 快照读取全部不可用时的本地降级视图（主槽 → 默认值）。 */
function safeLocalView(fingerprint: string, storage: BoardPreferencesStorage): BoardPreferences {
  const fromSlot = loadLegacySlotOnly(fingerprint, storage);
  return fromSlot ?? createDefaultBoardPreferences(fingerprint);
}

/** 只从主槽读偏好（日志不可用时的迁移降级）。null = 主槽不可读。 */
function loadLegacySlotOnly(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardPreferences | null {
  try {
    const raw = storage.getItem(boardPreferencesStorageKey(fingerprint));
    const slot = raw === null || raw === "" ? null : parseStoredPreferences(raw);
    if (slot !== null && slot.hostFingerprint === fingerprint) return slot;
    return createDefaultBoardPreferences(fingerprint);
  } catch {
    return null;
  }
}

/**
 * 发布 cp/r 并通过写后复查后的唯一删除入口。
 *
 * - 新布局 `op/<a>/<id>`：pending 永不删；`a < r` 可删（完成前缀证明该轮
 *   accepted 已进 cp）；`a == r` 且 ID 在覆盖窗口内且已终态可删；`a > r` 不删。
 *   只删**扫描到的精确键**，因此 deferred 重试的新轮键不会被误删（B1）。
 * - `late/<id>` 永不删。
 * - 旧布局 `operation:<id>` 永不删（滚动升级期旧写者仍可能改写）。
 * - 旧布局无轮号日志：只有持久 cp 的完整 `legacyIds` 覆盖时才删；删除失败
 *   保留（legacyIds 永久覆盖，读取端跳过，不重复应用）。
 */
function pruneCoveredRecords(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  checkpoint: ProtocolCheckpoint
): void {
  const records = scanOperationRecordsStable(fingerprint, storage);
  if (records === null) return;
  const height = checkpoint.round;
  const coverage = new Set([...checkpoint.foldedLogIds, ...checkpoint.appliedOperationIds]);
  for (const record of records) {
    if (record.state === "pending") continue;
    if (record.source === "late") continue;
    if (record.source === "legacy") {
      if (record.round !== null) continue;
      const authorized =
        checkpoint.legacyIds !== null
          ? checkpoint.legacyIds.includes(record.id)
          : legacyCoveredByCheckpoint(checkpoint, record.id);
      if (!authorized) continue;
      // 删除失败保留：legacyIds 永久覆盖，读取端不会重复应用。
      removeValue(storage, record.key);
      continue;
    }
    // 新尝试键：精确键删除。
    if (record.round === null) continue;
    if (record.round < height) {
      removeValue(storage, record.key);
      continue;
    }
    if (record.round === height && coverage.has(record.id)) {
      removeValue(storage, record.key);
    }
  }
}

/**
 * 检查点/里程碑回收：新检查点持久后删除更早的累计检查点与旧里程碑。
 *
 * - `:initial` 永久保留；`:cp/` 只保留最近两个（并发发布者仍可读前一轮，
 *   读取侧缺键时会按完成前缀重新定位）。
 * - `:milestone:` 只保留最新代次（旧读取方按最大 epoch 读取）。
 * - 删除失败只留下死键，不影响读取正确性；下次发布继续尝试回收。
 */
function collectProtocolGarbage(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  round: number
): void {
  if (!supportsOperationLog(storage)) return;
  const height = completedRoundHeight(fingerprint, storage);
  const keepRound = Math.max(round, height ?? round);
  const prefix = `${boardPreferencesStorageKey(fingerprint)}:`;
  const checkpointPrefix = `${prefix}cp/`;
  const milestonePrefix = `${prefix}milestone:`;
  const keys: string[] = [];
  try {
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      const key = storage.key?.(index);
      if (key?.startsWith(checkpointPrefix) || key?.startsWith(milestonePrefix)) keys.push(key);
    }
  } catch {
    return;
  }
  let latestMilestoneEpoch = -1;
  for (const key of keys) {
    if (!key.startsWith(milestonePrefix)) continue;
    const epoch = Number.parseInt(key.slice(milestonePrefix.length), 10);
    if (Number.isSafeInteger(epoch) && epoch > latestMilestoneEpoch) {
      latestMilestoneEpoch = epoch;
    }
  }
  for (const key of keys) {
    if (key.startsWith(checkpointPrefix) && !key.startsWith(milestonePrefix)) {
      const suffix = key.slice(checkpointPrefix.length);
      if (!/^\d+$/.test(suffix)) continue;
      const checkpointRound = Number.parseInt(suffix, 10);
      if (!Number.isSafeInteger(checkpointRound) || checkpointRound <= 0) continue;
      // 保留 keepRound 与 keepRound-1；更早的累计检查点已被完成前缀取代。
      if (checkpointRound <= keepRound - 2) removeValue(storage, key);
      continue;
    }
    if (key.startsWith(milestonePrefix)) {
      const epoch = Number.parseInt(key.slice(milestonePrefix.length), 10);
      if (Number.isSafeInteger(epoch) && epoch < latestMilestoneEpoch) {
        removeValue(storage, key);
      }
    }
  }
}

/**
 * 纯函数折叠：`cp/r = fold(cp/h, accepted(r) 按 id 升序)`。
 *
 * 不读取调用方传入的 legacy 集合；无轮号记录不进入 cp/r（固定排在所有轮之后）。
 * `legacyIds` 原样继承；`versions/pinFloor/clock` 由 fold 更新；`parentDigest`
 * 指向父检查点 digest。
 */
function foldRoundCheckpoint(
  parent: ProtocolCheckpoint,
  round: number,
  accepted: readonly RawOperationRecord[]
): ProtocolCheckpoint {
  const state: VersionState = {
    versions: { ...parent.versions },
    pinFloor: parent.pinFloor,
  };
  let preferences = parent.preferences;
  let clock = parent.clock;
  const ids: string[] = [];
  const seen = new Set<string>();
  for (const record of accepted) {
    if (seen.has(record.id)) continue;
    seen.add(record.id);
    ids.push(record.id);
    clock = Math.max(clock, record.clock);
    preferences = applyVersionedOperation(preferences, state, record.id, record.operation);
  }
  const checkpoint: ProtocolCheckpoint = {
    round,
    preferences,
    clock,
    // 旧检查点缺 legacyIds：把可读覆盖窗口带入新检查点（无法证明的旧日志
    // 继续留尾部重放，保守不丢）。
    legacyIds:
      parent.legacyIds === null
        ? sortedIds([...parent.foldedLogIds, ...parent.appliedOperationIds], MAX_LEGACY_IDS)
        : [...parent.legacyIds],
    appliedOperationIds: boundIds(
      [...parent.appliedOperationIds, ...ids],
      MAX_APPLIED_OPERATION_LOG
    ),
    foldedThroughId: newestId([
      ...(parent.foldedThroughId === null ? [] : [parent.foldedThroughId]),
      ...ids,
    ]),
    foldedLogIds: boundIds([...parent.foldedLogIds, ...ids], MAX_APPLIED_OPERATION_LOG),
    // 与落盘序列化同一有界策略：当前置顶/视图/组序 essential + 最近 64 墓碑。
    versions: serializeVersions(state.versions, preferences),
    pinFloor: state.pinFloor,
    parentDigest: parent.digest,
    digest: null,
  };
  checkpoint.digest = checkpointDigest(checkpoint);
  return checkpoint;
}

interface CompressResult {
  height: number;
  published: number;
}

/**
 * 压缩：从完成前缀的下一轮起，逐轮要求 sealed、稳定扫描无 pending、纯函数折叠、
 * 写 cp、写后复查（done 与父摘要）、再写 done（唯一发布线性化点）、裁剪。
 */
function compressProtocol(fingerprint: string, storage: BoardPreferencesStorage): CompressResult {
  let height = completedRoundHeight(fingerprint, storage) ?? 0;
  let published = 0;
  for (let guard = 0; guard < 512; guard += 1) {
    const round = height + 1;
    if (round > MAX_BOARD_ROUND) break;
    const sealed = readRoundCertificate(fingerprint, storage, "seal", round);
    if (sealed === null || !sealed) break;
    const records = scanOperationRecordsStable(fingerprint, storage);
    if (records === null) break;
    if (recordsInRound(records, round).pending) break;
    const previous = readCheckpoint(fingerprint, storage, height);
    if (previous === null) {
      const advanced = completedRoundHeight(fingerprint, storage);
      if (advanced === null || advanced <= height) break;
      height = advanced;
      continue;
    }
    // 发布前复核：更晚的检查点已发布 → 重新定位，不覆盖。
    const doneNow = readRoundCertificate(fingerprint, storage, "done", round);
    if (doneNow === null) break;
    if (doneNow) {
      const advanced = completedRoundHeight(fingerprint, storage);
      if (advanced === null || advanced <= height) break;
      height = advanced;
      continue;
    }
    const result = publishRound(fingerprint, storage, round, records, previous);
    if (result === "published") {
      height = round;
      published += 1;
      continue;
    }
    if (result === "conflict") {
      const advanced = completedRoundHeight(fingerprint, storage);
      if (advanced !== null && advanced > height) {
        height = advanced;
        continue;
      }
    }
    break;
  }
  return { height, published };
}

// ============================================================================
// 公开读写 API
// ============================================================================

export interface BoardPreferencesLoad {
  preferences: BoardPreferences;
  /** 当前主机指纹是否已确认且没有「属于别的主机」的记录挡路 → 允许后续写盘 */
  canPersist: boolean;
  /** IDB 权威视图的 token（旧 localStorage 兼容读没有）。 */
  height?: number;
  clock?: number;
}

/**
 * 读当前主机的偏好槽位（仅在 /host 载荷到达后由 Board 调用）：
 * - 主机指纹缺失 → 内存默认值，禁止写盘；
 * - 已初始化 v2 → 完成前缀 + 未完成轮重放；
 * - 未初始化 → 旧格式（主槽 + 里程碑 + 日志）读取，保持升级兼容。
 */
export function loadBoardPreferences(
  hostFingerprint: string | null | undefined,
  storage?: BoardPreferencesStorage
): BoardPreferencesLoad {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") {
    return { preferences: createDefaultBoardPreferences(""), canPersist: false };
  }
  if (storage === undefined) {
    // 同步读派生缓存（IDB 是权威；缓存可能滞后，Board 后续改用回执/异步读）。
    const cached = readIdbCache(fingerprint);
    const available = idbAvailable();
    if (cached) {
      return {
        preferences: cached.preferences,
        canPersist: available,
        height: cached.height,
        clock: cached.clock,
      };
    }
    // 无缓存：同步返回旧 app 的只读 base；delta 由异步权威读/保存回执补齐。
    const base = readLegacyBase(fingerprint);
    if (base === null) {
      // 旧 base 读取失败 ≠ 空 base：不返回可写权威视图，保留调用方上次可信视图。
      return { preferences: createDefaultBoardPreferences(fingerprint), canPersist: false };
    }
    return {
      preferences: base.preferences,
      canPersist: available,
      height: 0,
      clock: base.clock,
    };
  }
  if (!legacyProtocolForTestsOnly()) {
    // 生产只允许 IDB 权威/派生缓存读取；注入 storage 的旧协议仅供测试夹具。
    return { preferences: createDefaultBoardPreferences(fingerprint), canPersist: false };
  }
  const store = storage;
  if (!store) {
    return { preferences: createDefaultBoardPreferences(fingerprint), canPersist: false };
  }
  const view = readProtocolView(fingerprint, store);
  if (view.kind === "ok") {
    return {
      preferences: view.preferences,
      canPersist: true,
      height: view.height,
      clock: view.clock,
    };
  }
  if (view.kind === "uninitialized") {
    return loadUninitializedPreferences(fingerprint, store);
  }
  // 检查点损坏/读取失败：保留调用方上次可信视图是调用方职责；这里保守报不可写。
  return { preferences: createDefaultBoardPreferences(fingerprint), canPersist: false };
}

/**
 * 写当前主机的偏好槽位：调用方只在用户动作后调用。指纹缺失、记录指纹与当前主机
 * 不一致、槽位内已有明确属于别的主机的有效记录，或存储抛错时返回 false。
 */
export function saveBoardPreferences(
  hostFingerprint: string | null | undefined,
  preferences: BoardPreferences,
  storage?: BoardPreferencesStorage
): boolean {
  // 生产不提供直写 localStorage 的入口（仅测试夹具与迁移输入使用）。
  if (!legacyProtocolForTestsOnly()) return false;
  return writeBoardPreferences(hostFingerprint, preferences, storage);
}

export interface BoardPreferenceSaveReceipt {
  preferences: BoardPreferences;
  /** 已定位的完成前缀高度（回执 token 第一维）。 */
  height: number;
  /** 本次动作铸出的 HLC 时钟（回执 token 第二维）。 */
  clock: number;
}

/** 已存在但未初始化 v2 时的视图：旧格式基础 + 旧布局轮记录 + late 尾部。 */
interface LegacyBaseView {
  preferences: BoardPreferences;
  height: number;
  clock: number;
  versions: PreferenceVersions;
  pinFloor: string | null;
}

/** 旧 v1/uninitialized 视图（主槽/里程碑 + 旧轮记录 + late），含旧水位。 */
function readLegacyUninitializedView(
  fingerprint: string,
  storage: BoardPreferencesStorage
): LegacyBaseView & { canPersist: boolean } {
  const legacy = loadLegacyPreferences(fingerprint, storage);
  if (!legacy.canPersist) {
    return {
      preferences: legacy.preferences,
      height: 0,
      clock: 0,
      versions: {},
      pinFloor: null,
      canPersist: false,
    };
  }
  const state: VersionState = { versions: {}, pinFloor: null };
  let clock = 0;
  for (const record of legacy.observedRecords) {
    state.versions[operationTarget(record.operation)] = record.id;
    if (record.operation.kind === "pin") {
      if (state.pinFloor === null || compareOperationIds(record.id, state.pinFloor) > 0) {
        state.pinFloor = record.id;
      }
    }
    clock = Math.max(clock, operationClock(record.id));
  }
  for (const id of legacy.appliedOperationIds) clock = Math.max(clock, operationClock(id));
  const records = scanOperationRecordsStable(fingerprint, storage);
  if (records === null) {
    // 旧日志枚举不可读：base 不完整，不能当「空 base」。
    return {
      preferences: legacy.preferences,
      height: 0,
      clock,
      versions: state.versions,
      pinFloor: state.pinFloor,
      canPersist: false,
    };
  }
  const roundChosen = new Map<string, RawOperationRecord>();
  for (const record of records) {
    if (record.round === null || record.state !== "accepted") continue;
    const existing = roundChosen.get(record.id);
    if (existing === undefined || compareRecords(record, existing) < 0) {
      roundChosen.set(record.id, record);
    }
  }
  const rounds = [...roundChosen.values()].sort(compareRecords);
  const late = records
    .filter((record) => record.source === "late" && record.state === "accepted")
    .sort((a, b) => compareOperationIds(a.id, b.id));
  const seen = new Set<string>();
  let preferences = legacy.preferences;
  for (const record of [...rounds, ...late]) {
    if (seen.has(record.id)) continue;
    seen.add(record.id);
    clock = Math.max(clock, record.clock);
    preferences = applyVersionedOperation(preferences, state, record.id, record.operation);
  }
  return {
    preferences,
    height: 0,
    clock,
    versions: state.versions,
    pinFloor: state.pinFloor,
    canPersist: true,
  };
}

function loadUninitializedPreferences(
  fingerprint: string,
  storage: BoardPreferencesStorage
): BoardPreferencesLoad {
  const view = readLegacyUninitializedView(fingerprint, storage);
  return { preferences: view.preferences, canPersist: view.canPersist };
}

/** 旧 app 的完整只读 base：初始化旧协议用 cp/h + 尾部；否则 v1 规则。 */
function readLegacyBaseView(
  fingerprint: string,
  storage: BoardPreferencesStorage
): LegacyBaseView | null {
  const initialized = protocolInitialized(fingerprint, storage);
  if (initialized === null) return null;
  if (initialized) {
    const view = readProtocolView(fingerprint, storage);
    if (view.kind !== "ok") return null;
    return {
      preferences: view.preferences,
      height: view.height,
      clock: view.clock,
      versions: view.versions,
      pinFloor: view.pinFloor,
    };
  }
  const uninitialized = readLegacyUninitializedView(fingerprint, storage);
  if (!uninitialized.canPersist) return null;
  return {
    preferences: uninitialized.preferences,
    height: 0,
    clock: uninitialized.clock,
    versions: uninitialized.versions,
    pinFloor: uninitialized.pinFloor,
  };
}

/** late 键计数；枚举不可用 → null。 */
function lateRecordCount(fingerprint: string, storage: BoardPreferencesStorage): number | null {
  if (!supportsOperationLog(storage)) return null;
  const prefix = protocolKey(fingerprint, "late/");
  try {
    let count = 0;
    const length = storage.length ?? 0;
    for (let index = 0; index < length; index += 1) {
      if (storage.key?.(index)?.startsWith(prefix)) count += 1;
    }
    return count;
  } catch {
    return null;
  }
}

/** 盲提交：元数据不可读时的唯一提交点；上限 32，超限返回 false（不假装已存）。 */
function commitLateOperation(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  id: string,
  clock: number,
  operation: BoardPreferenceOperation
): boolean {
  const count = lateRecordCount(fingerprint, storage);
  if (count === null || count >= MAX_LATE_COMMITS) return false;
  return writeValue(
    storage,
    lateKey(fingerprint, id),
    JSON.stringify({ id, state: "accepted", operation, clock })
  );
}

function buildReceipt(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  operation: BoardPreferenceOperation,
  clock: number,
  heightFallback: number
): BoardPreferenceSaveReceipt {
  const view = readProtocolView(fingerprint, storage);
  if (view.kind === "ok") {
    return { preferences: view.preferences, height: view.height, clock };
  }
  const uninitialized = loadUninitializedPreferences(fingerprint, storage);
  const base = uninitialized.canPersist
    ? uninitialized.preferences
    : safeLocalView(fingerprint, storage);
  return {
    preferences: applyBoardPreferenceOperation(base, operation),
    height: heightFallback,
    clock,
  };
}

/**
 * 带 `(height, clock)` 回执的操作式提交：accepted（或 late）写成功是唯一提交点。
 * 返回 null 只表示「没有提交」；提交后派生读取失败仍返回已提交视图。
 */
export async function saveBoardPreferenceOperationWithReceipt(
  hostFingerprint: string | null | undefined,
  operation: BoardPreferenceOperation,
  storage?: BoardPreferencesStorage,
  locks?: BoardPreferenceLockManager | null
): Promise<BoardPreferenceSaveReceipt | null> {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") return null;
  // 生产路径（不注入 storage）= IndexedDB 单事务权威后端；注入 storage 仅用于
  // 旧 localStorage 协议兼容测试与迁移输入。
  if (storage === undefined) {
    return saveBoardPreferenceOperationIdb(fingerprint, operation);
  }
  if (!legacyProtocolForTestsOnly()) return null;
  const store = storage;
  if (!store) return null;
  const lockManager = locks === undefined ? browserPreferenceLocks() : locks;
  const canAppendLog = supportsOperationLog(store);
  if (!lockManager && !canAppendLog) return null;
  return enqueuePreferenceWrite(fingerprint, async () => {
    const write = (): BoardPreferenceSaveReceipt | null => {
      if (!canAppendLog) {
        // 精简 stub（无枚举）：沿用旧的有锁 read-merge-write。
        const operationId = nextBoardPreferenceOperationId();
        const loaded = loadLegacyPreferences(fingerprint, store);
        if (!loaded.canPersist) return null;
        const next = applyBoardPreferenceOperation(loaded.preferences, operation);
        if (
          !writeBoardPreferences(fingerprint, next, store, [
            ...loaded.appliedOperationIds,
            operationId,
          ])
        ) {
          return null;
        }
        return { preferences: next, height: 0, clock: operationClock(operationId) };
      }

      const initialized = initializeProtocol(fingerprint, store);
      const height = completedRoundHeight(fingerprint, store);
      const observed = observedClock(fingerprint, store, height);
      const clock = mintOperationClock(observed);
      const operationId = nextBoardPreferenceOperationId(clock);

      if (!initialized) {
        // 迁移/初始化不可读：仅当 setItem 仍可用时盲提交；否则不假装已存。
        if (!commitLateOperation(fingerprint, store, operationId, clock, operation)) return null;
        return buildReceipt(fingerprint, store, operation, clock, height ?? 0);
      }

      const accepted = acceptProtocolOperation(fingerprint, store, operationId, clock, operation);
      if (!accepted.ok) {
        if (
          accepted.reason === "metadata" &&
          commitLateOperation(fingerprint, store, operationId, clock, operation)
        ) {
          return buildReceipt(fingerprint, store, operation, clock, height ?? 0);
        }
        return null;
      }
      compressProtocol(fingerprint, store);
      const view = readProtocolView(fingerprint, store);
      if (view.kind !== "ok") {
        // 提交已成立；派生视图暂不可读 → 返回本地可解释视图（下次加载重放）。
        return buildReceipt(fingerprint, store, operation, clock, accepted.round);
      }
      writeBoardPreferences(fingerprint, view.preferences, store, view.appliedOperationIds);
      return { preferences: view.preferences, height: view.height, clock };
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

/** 兼容旧入口：返回合并后的偏好；失败 null。 */
export async function saveBoardPreferenceOperation(
  hostFingerprint: string | null | undefined,
  operation: BoardPreferenceOperation,
  storage?: BoardPreferencesStorage,
  locks?: BoardPreferenceLockManager | null
): Promise<BoardPreferences | null> {
  const receipt = await saveBoardPreferenceOperationWithReceipt(
    hostFingerprint,
    operation,
    storage,
    locks
  );
  return receipt?.preferences ?? null;
}

type MilestonePublishResult =
  | { kind: "published"; epoch: number }
  /** 基线落后/发布竞争失败：先重载重放，不覆盖、不裁剪。 */
  | { kind: "conflict" }
  /** 真实写入失败（配额/存储错误）：重试无意义，保留日志即可。 */
  | { kind: "write_failed" }
  /** 无法读取现有检查点/证书：保守放弃发布（日志仍是提交点）。 */
  | { kind: "unreadable" };

type RoundPublishResult = "published" | "conflict" | "write_failed" | "unreadable";

/**
 * 单轮发布（纯函数候选 + 写后复查 + done 唯一线性化点 + 裁剪）。
 *
 * 1. `cp/r = fold(cp/(r−1), accepted(r))`，不接受调用方 legacy 集合；
 * 2. 写 cp/r；
 * 3. 写后复查：刚写字节、父摘要、done(r)。失败 → 不写 done、不裁剪；
 * 4. 写 done(r)（第 1..r 轮已发布的唯一线性化点），再裁剪/回收；
 * 5. cphead/milestone 只由最新完成前缀推进（单调）。
 */
function publishRound(
  fingerprint: string,
  storage: BoardPreferencesStorage,
  round: number,
  records: readonly RawOperationRecord[],
  previous: ProtocolCheckpoint
): RoundPublishResult {
  const roundState = recordsInRound(records, round);
  if (roundState.pending) return "conflict";
  const checkpoint = foldRoundCheckpoint(previous, round, roundState.accepted);
  const cpKey = checkpointKey(fingerprint, round);
  const bytes = serializeCheckpoint(checkpoint);
  if (!writeValue(storage, cpKey, bytes)) return "write_failed";
  const writtenRaw = readValueSafe(storage, cpKey);
  if (writtenRaw !== bytes) {
    collectProtocolGarbage(
      fingerprint,
      storage,
      Math.max(round, completedRoundHeight(fingerprint, storage) ?? round)
    );
    return "conflict";
  }
  const parentRaw = readValueSafe(storage, checkpointKey(fingerprint, round - 1));
  if (parentRaw !== null && parentRaw !== "") {
    const parentNow = parseCheckpoint(parentRaw, fingerprint, round - 1);
    if (parentNow === null || parentNow.digest !== checkpoint.parentDigest) {
      collectProtocolGarbage(
        fingerprint,
        storage,
        Math.max(round, completedRoundHeight(fingerprint, storage) ?? round)
      );
      return "conflict";
    }
  }
  const doneAfter = readRoundCertificate(fingerprint, storage, "done", round);
  if (doneAfter === null) return "unreadable";
  if (!markRoundCertificate(fingerprint, storage, "done", round)) return "write_failed";
  // done 是发布线性化点；先裁剪，再按单调规则写可观察水位/里程碑。
  pruneCoveredRecords(fingerprint, storage, checkpoint);
  const heightNow = completedRoundHeight(fingerprint, storage);
  if (heightNow !== null && round >= heightNow) {
    const epoch = nextMilestoneEpoch(currentEpochFloor(fingerprint, storage));
    if (
      writeProtocolHead(fingerprint, storage, {
        round,
        epoch,
        clock: checkpoint.clock,
        digest: checkpoint.digest,
      })
    ) {
      writeObservableMilestone(fingerprint, storage, checkpoint, epoch);
    }
  }
  collectProtocolGarbage(fingerprint, storage, round);
  return "published";
}

/**
 * 发布一次带日志的合并结果（兼容旧签名）。
 *
 * `preferences/appliedOperationIds/foldedLogIds` 只作 cp/0 冻结提示：仅在没有任何
 * 旧布局日志时用于首次初始化；cp/r 候选始终是扫描到的 `(parent, accepted(r))`
 * 纯函数结果。发布前重查 done/head，写后复查 done 与父摘要。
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
  const headEntry = readProtocolHead(fingerprint, storage);
  if (headEntry.kind === "error") return { kind: "unreadable" };
  if (headEntry.head !== null && headEntry.head.epoch > baseEpoch) return { kind: "conflict" };
  if (!legacyProtocolForTestsOnly()) return { kind: "unreadable" };
  if (
    !initializeProtocol(fingerprint, storage, {
      preferences,
      appliedOperationIds,
      foldedThroughId,
      foldedLogIds,
    })
  ) {
    return { kind: "write_failed" };
  }
  const height = completedRoundHeight(fingerprint, storage);
  if (height === null) return { kind: "unreadable" };
  const round = height + 1;
  if (round > MAX_BOARD_ROUND) return { kind: "write_failed" };
  if (!markRoundCertificate(fingerprint, storage, "seal", round)) {
    return { kind: "write_failed" };
  }
  const records = scanOperationRecordsStable(fingerprint, storage);
  if (records === null) return { kind: "unreadable" };
  const roundState = recordsInRound(records, round);
  if (roundState.pending) return { kind: "conflict" };
  const previous = readCheckpoint(fingerprint, storage, height);
  if (previous === null) {
    const advanced = completedRoundHeight(fingerprint, storage);
    if (advanced !== null && advanced > height) return { kind: "conflict" };
    return { kind: "unreadable" };
  }
  // 发布前复核：done(r) 已成立或 head 已推进 → 丢弃候选。
  const doneNow = readRoundCertificate(fingerprint, storage, "done", round);
  if (doneNow === null) return { kind: "unreadable" };
  if (doneNow) return { kind: "conflict" };
  const headAfter = readProtocolHead(fingerprint, storage);
  if (headAfter.kind === "error") return { kind: "unreadable" };
  if (headAfter.head !== null && headAfter.head.epoch > baseEpoch) return { kind: "conflict" };

  const result = publishRound(fingerprint, storage, round, records, previous);
  if (result !== "published") {
    return result === "conflict"
      ? { kind: "conflict" }
      : result === "unreadable"
        ? { kind: "unreadable" }
        : { kind: "write_failed" };
  }
  return { kind: "published", epoch: currentEpochFloor(fingerprint, storage) };
}

// ============================================================================
// IndexedDB 权威后端（单事务）
// ============================================================================
//
// 无锁 localStorage 无法把「认领 / seal / cp 发布 / done / 裁剪」做成原子边界。
// 权威 delta 在 IndexedDB：每主机一条 `protocol` 记录，读改写在同一 `readwrite`
// 事务内完成，`oncomplete` 才算提交。localStorage 只用于：
// - 旧 app 的只读 base（cp/h + accepted 尾部 + no-round/late，每次现算，永不改写）；
// - 新版派生展示缓存（同步 `loadBoardPreferences` 用）与 IDB 不可用能力判定。
// 读取 = base 叠加 delta；旧键永不迁移/删除。IDB 不可用/事务失败返回 null。

const IDB_DATABASE_NAME = "tuvis-board-prefs";
const IDB_STORE_NAME = "protocol";

interface IdbAttemptRecord {
  id: string;
  round: number;
  state: RoundAttemptState;
  operation: BoardPreferenceOperation;
  clock: number;
}

interface IdbDeltaOperation {
  id: string;
  round: number;
  operation: BoardPreferenceOperation;
  clock: number;
}

interface IdbHostState {
  version: 1;
  hostFingerprint: string;
  clock: number;
  attempts: IdbAttemptRecord[];
  /** 新版操作（delta）：view/pin 每目标压成最新一条；move 每 movedPath 最新一条。 */
  deltaOps: IdbDeltaOperation[];
  /** 新版 move 的最终项目顺序（含 base 路径与首次引入的新路径）；null=未改组序。 */
  deltaProjectOrder: string[] | null;
  /** 最近一次新版 move 的 ID；用于识别迁移后更晚出现的 legacy 组序后写者。 */
  deltaProjectOrderId: string | null;
  /** 新版 pin 最终状态（按会话目标合并）；unpin 的 at 是 HLC 裁剪时刻。 */
  deltaPinStates: Record<string, { pinned: boolean; at: number }>;
  /** 已被裁剪淘汰的 unpin 墓碑最大 HLC 水位（O(1) 持久化，防止裁剪后迟到旧 legacy pin 操作日志复活）。 */
  deltaPinTombstoneFloorClock: number;
  /** 连续封口高度（IDB 事务内逐轮封口，无空洞）→ O(1) 存储。 */
  sealedThrough: number;
  /** 连续完成前缀高度 → O(1) 存储。 */
  doneThrough: number;
  /** 保留 cp/0 与最近两个累计检查点（delta 检查点，仅用于高度/摘要）。 */
  checkpoints: Record<string, ProtocolCheckpoint>;
  head: ProtocolHead | null;
  milestone: { epoch: number; checkpoint: ProtocolCheckpoint } | null;
}

let boardIdbPromise: Promise<IDBDatabase> | null = null;
const idbMemoryCache = new Map<string, BoardPreferenceSaveReceipt>();

function idbAvailable(): boolean {
  try {
    return typeof indexedDB !== "undefined" && indexedDB !== null;
  } catch {
    return false;
  }
}

function openBoardPreferenceDatabase(): Promise<IDBDatabase> {
  if (!idbAvailable()) return Promise.reject(new Error("indexeddb-unavailable"));
  if (boardIdbPromise === null) {
    boardIdbPromise = new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open(IDB_DATABASE_NAME, 1);
      request.onupgradeneeded = () => {
        const database = request.result;
        if (!database.objectStoreNames.contains(IDB_STORE_NAME)) {
          database.createObjectStore(IDB_STORE_NAME);
        }
      };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error ?? new Error("indexeddb-open-failed"));
      request.onblocked = () => reject(new Error("indexeddb-blocked"));
    }).catch((error: unknown) => {
      boardIdbPromise = null;
      throw error;
    });
  }
  return boardIdbPromise;
}

function normalizeIdbState(value: unknown, hostFingerprint: string): IdbHostState | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const state = value as Partial<IdbHostState> & Record<string, unknown>;
  if (state.version !== 1 || state.hostFingerprint !== hostFingerprint) return null;
  if (!Array.isArray(state.attempts)) return null;
  // **本 IDB 格式只存在于本轮未提交工作，从未交付用户：不提供升级兼容。**
  // 旧格式记录（无 deltaOps）按「无 IDB delta」处理，从旧 base 重新开始；
  // 不从旧 checkpoint 恢复 sort/density/pin/组序（旧 IDB 可能漏已提交/取消置顶）。
  if (!Array.isArray(state.deltaOps)) {
    return createEmptyDeltaState(hostFingerprint);
  }
  for (const field of [
    "legacyRounds",
    "legacyNoRound",
    "late",
    "pendingLegacyCleanup",
    "legacyImportComplete",
    "legacyImportedIds",
    "legacyNonDeletableIds",
    "legacySourceDoneHeight",
    "legacyExactCoveredIds",
    "migrated",
    "doneRounds",
    "sealedRounds",
  ]) {
    delete state[field];
  }
  if (typeof state.doneThrough !== "number") state.doneThrough = 0;
  if (typeof state.sealedThrough !== "number") state.sealedThrough = state.doneThrough;
  if (!Array.isArray(state.deltaProjectOrder)) state.deltaProjectOrder = null;
  if (typeof state.deltaProjectOrderId !== "string" || state.deltaProjectOrderId === "") {
    state.deltaProjectOrderId = null;
  }
  if (
    !state.deltaPinStates ||
    typeof state.deltaPinStates !== "object" ||
    Array.isArray(state.deltaPinStates)
  ) {
    state.deltaPinStates = {};
  }
  if (
    typeof state.deltaPinTombstoneFloorClock !== "number" ||
    !Number.isFinite(state.deltaPinTombstoneFloorClock) ||
    state.deltaPinTombstoneFloorClock < 0
  ) {
    state.deltaPinTombstoneFloorClock = 0;
  }
  delete state.deltaProjectIntroduced;
  return state as IdbHostState;
}

/** 全新 delta 状态：不含任何旧 localStorage 内容；旧视图作为只读 base 每次合成。 */
function createEmptyDeltaState(fingerprint: string): IdbHostState {
  const initial: ProtocolCheckpoint = {
    round: 0,
    preferences: createDefaultBoardPreferences(fingerprint),
    clock: 0,
    legacyIds: [],
    appliedOperationIds: [],
    foldedThroughId: null,
    foldedLogIds: [],
    versions: {},
    pinFloor: null,
    parentDigest: null,
    digest: null,
  };
  initial.digest = checkpointDigest(initial);
  return {
    version: 1,
    hostFingerprint: fingerprint,
    clock: 0,
    attempts: [],
    deltaOps: [],
    deltaProjectOrder: null,
    deltaProjectOrderId: null,
    deltaPinStates: {},
    deltaPinTombstoneFloorClock: 0,
    sealedThrough: 0,
    doneThrough: 0,
    checkpoints: { "0": initial },
    head: null,
    milestone: null,
  };
}

function idbStateRequest<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("indexeddb-request-failed"));
  });
}

/** 只读打开并返回当前状态（不创建）。 */
async function readIdbState(fingerprint: string): Promise<IdbHostState | null> {
  if (!idbAvailable()) return null;
  const database = await openBoardPreferenceDatabase();
  const transaction = database.transaction(IDB_STORE_NAME, "readonly");
  const request = transaction.objectStore(IDB_STORE_NAME).get(fingerprint);
  const raw = await idbStateRequest(request);
  const state = normalizeIdbState(raw, fingerprint);
  if (raw !== undefined && state === null) throw new Error("idb-state-corrupt");
  return state;
}

/**
 * 单事务读改写：get → 内存变更 → put，`oncomplete` 才 resolve。
 * 任何异常都会 abort，调用方按「未提交」处理。
 */
async function mutateIdbState(
  fingerprint: string,
  mutate: (state: IdbHostState) => IdbHostState
): Promise<IdbHostState> {
  const database = await openBoardPreferenceDatabase();
  return new Promise<IdbHostState>((resolve, reject) => {
    const transaction = database.transaction(IDB_STORE_NAME, "readwrite");
    const store = transaction.objectStore(IDB_STORE_NAME);
    let result: IdbHostState | null = null;
    let failure: unknown = null;
    const get = store.get(fingerprint);
    get.onsuccess = () => {
      try {
        const existing = normalizeIdbState(get.result, fingerprint);
        if (get.result !== undefined && existing === null) {
          throw new Error("idb-state-corrupt");
        }
        const state = existing ?? createEmptyDeltaState(fingerprint);
        result = mutate(state);
        store.put(result, fingerprint);
      } catch (error) {
        failure = error;
        try {
          transaction.abort();
        } catch {
          // ignore
        }
      }
    };
    get.onerror = () => {
      failure = get.error;
      try {
        transaction.abort();
      } catch {
        // ignore
      }
    };
    transaction.oncomplete = () => {
      if (result === null) {
        reject(failure ?? new Error("indexeddb-empty-transaction"));
        return;
      }
      resolve(result);
    };
    transaction.onerror = () =>
      reject(failure ?? transaction.error ?? new Error("indexeddb-transaction-failed"));
    transaction.onabort = () =>
      reject(failure ?? transaction.error ?? new Error("indexeddb-transaction-aborted"));
  });
}

function idbDoneHeight(state: IdbHostState): number {
  return Math.max(0, Math.min(state.doneThrough, MAX_BOARD_ROUND));
}

function idbFirstUnsealedRound(state: IdbHostState, from: number): number | null {
  const round = Math.max(Math.max(1, from), state.sealedThrough + 1);
  for (let skips = 0; skips <= MAX_SEALED_ROUND_SKIPS; skips += 1) {
    if (round + skips > MAX_BOARD_ROUND) return null;
    if (round + skips > state.sealedThrough) return round + skips;
  }
  return null;
}

function idbAcceptedRecords(state: IdbHostState, round: number): RawOperationRecord[] {
  const records: RawOperationRecord[] = [];
  for (const attempt of state.attempts) {
    if (attempt.round !== round || attempt.state !== "accepted") continue;
    records.push({
      id: attempt.id,
      operation: attempt.operation,
      round: attempt.round,
      state: attempt.state,
      source: "attempt",
      key: `op/${attempt.round}/${attempt.id}`,
      clock: attempt.clock,
    });
  }
  const chosen = new Map<string, RawOperationRecord>();
  for (const record of records) {
    const existing = chosen.get(record.id);
    if (existing === undefined || compareRecords(record, existing) < 0)
      chosen.set(record.id, record);
  }
  return [...chosen.values()].sort((a, b) => compareOperationIds(a.id, b.id));
}

function idbPruneState(state: IdbHostState, checkpoint: ProtocolCheckpoint): void {
  const coverage = new Set([...checkpoint.foldedLogIds, ...checkpoint.appliedOperationIds]);
  state.attempts = state.attempts.filter((attempt) => {
    if (attempt.state === "pending") return true;
    if (attempt.round < checkpoint.round) return false;
    if (attempt.round === checkpoint.round && coverage.has(attempt.id)) return false;
    return true;
  });
}

function idbEpochFloor(state: IdbHostState): number {
  const milestoneEpoch = state.milestone?.epoch ?? 0;
  const headEpoch = state.head?.epoch ?? 0;
  return Math.max(milestoneEpoch, headEpoch);
}

/** 事务内压缩：所有已 sealed 且无 pending 的轮依次发布（纯函数候选）。 */
function idbCompress(state: IdbHostState): void {
  let height = idbDoneHeight(state);
  for (let guard = 0; guard < 512; guard += 1) {
    const round = height + 1;
    if (round > MAX_BOARD_ROUND) return;
    if (round > state.sealedThrough) return;
    if (state.attempts.some((attempt) => attempt.round === round && attempt.state === "pending")) {
      return;
    }
    const parent = state.checkpoints[String(height)];
    if (!parent) return;
    const checkpoint = foldRoundCheckpoint(parent, round, idbAcceptedRecords(state, round));
    state.checkpoints[String(round)] = checkpoint;
    state.doneThrough = Math.max(state.doneThrough, round);
    idbPruneState(state, checkpoint);
    // cp 回收：0 + 最近两个。
    for (const key of Object.keys(state.checkpoints)) {
      const value = Number.parseInt(key, 10);
      if (value > 0 && value <= round - 2) delete state.checkpoints[key];
    }
    const epoch = nextMilestoneEpoch(idbEpochFloor(state));
    state.head = {
      round,
      epoch,
      clock: checkpoint.clock,
      digest: checkpoint.digest,
    };
    state.milestone = { epoch, checkpoint };
    height = round;
  }
}

function idbCacheKey(fingerprint: string): string {
  return `${boardPreferencesStorageKey(fingerprint)}:idb-cache`;
}

function compareCacheToken(
  a: { height: number; clock: number },
  b: { height: number; clock: number }
): number {
  if (a.height !== b.height) return a.height - b.height;
  return a.clock - b.clock;
}

/** 写派生缓存；返回是否被接受（防止慢事务用旧高度覆盖新缓存）。 */
function writeIdbCache(fingerprint: string, receipt: BoardPreferenceSaveReceipt): boolean {
  const store = defaultStorage();
  const previous = store ? readIdbCache(fingerprint) : (idbMemoryCache.get(fingerprint) ?? null);
  if (previous !== null && compareCacheToken(previous, receipt) > 0) return false;
  idbMemoryCache.set(fingerprint, receipt);
  if (!store) return true;
  return writeValue(
    store,
    idbCacheKey(fingerprint),
    // 与主槽/parseStoredPreferences 同一平铺格式（缓存读取不依赖嵌套对象）。
    JSON.stringify({
      ...receipt.preferences,
      hostFingerprint: fingerprint,
      height: receipt.height,
      clock: receipt.clock,
    })
  );
}

function readIdbCache(fingerprint: string): BoardPreferenceSaveReceipt | null {
  const store = defaultStorage();
  if (!store) return idbMemoryCache.get(fingerprint) ?? null;
  try {
    const raw = store.getItem(idbCacheKey(fingerprint));
    if (raw === null || raw === "") {
      // 持久缓存被清空（例如测试/用户清理站点数据）时，内存镜像也失效。
      idbMemoryCache.delete(fingerprint);
      return null;
    }
    const parsed = JSON.parse(raw) as {
      hostFingerprint?: unknown;
      height?: unknown;
      clock?: unknown;
      preferences?: unknown;
    };
    const nested = parsed.preferences as unknown;
    let preferences = parseStoredPreferences(raw);
    if (preferences === null && nested && typeof nested === "object") {
      preferences = parseStoredPreferences(
        JSON.stringify({
          ...(nested as Record<string, unknown>),
          hostFingerprint: fingerprint,
        })
      );
    }
    if (
      preferences === null ||
      preferences.hostFingerprint !== fingerprint ||
      parsed.hostFingerprint !== fingerprint ||
      typeof parsed.height !== "number" ||
      typeof parsed.clock !== "number"
    ) {
      return null;
    }
    const receipt = {
      preferences,
      height: parsed.height,
      clock: parsed.clock,
    };
    idbMemoryCache.set(fingerprint, receipt);
    return receipt;
  } catch {
    return null;
  }
}

/**
 * 合成组序时比较同一目标的真实操作 ID。delta 通常后写优先；若 legacy base
 * 在 delta 之后产生了更新的 move，则已存在路径采用 base 新顺序，同时保留
 * delta 首次引入的路径，避免整份静态顺序把真实的迁移后重排永久盖住。
 */
function mergeLegacyAndDeltaProjectOrder(base: LegacyBaseView, state: IdbHostState): string[] {
  const baseOrder = base.preferences.projectOrder;
  if (state.deltaProjectOrder === null) return [...baseOrder];
  const baseId = base.versions.projectOrder;
  const deltaId = state.deltaProjectOrderId;
  const baseIsNewer =
    baseId !== undefined && deltaId !== null && compareOperationIds(baseId, deltaId) > 0;
  return baseIsNewer
    ? mergeProjectOrder(baseOrder, state.deltaProjectOrder)
    : mergeProjectOrder(state.deltaProjectOrder, baseOrder);
}

/** 当前有效置顶永久保留；仅把不抑制 legacy base 置顶的 unpin 墓碑压到固定窗口，并推进淘汰 HLC 水位防迟到复活。 */
function pruneDeltaPinTombstones(state: IdbHostState, base: LegacyBaseView): void {
  const tombstones = Object.entries(state.deltaPinStates).filter(
    ([key, value]) =>
      !value.pinned && !Object.prototype.hasOwnProperty.call(base.preferences.pinned, key)
  );
  const excess = tombstones.length - MAX_TARGET_VERSIONS;
  if (excess <= 0) return;
  // 推进全局墓碑淘汰水位前，先把当时已在 legacy base 中生效且带操作版本的合法置顶固化进
  // deltaPinStates（无版本的初始快照置顶本来就不受水位影响），确保水位只压制裁剪之后才迟到冒出的
  // 旧 legacy pin 日志，绝不误删裁剪前已生效的带版本置顶。
  for (const [key, pinnedAt] of Object.entries(base.preferences.pinned)) {
    if (
      !Object.prototype.hasOwnProperty.call(state.deltaPinStates, key) &&
      base.versions[`pin:${key}`] !== undefined
    ) {
      state.deltaPinStates[key] = { pinned: true, at: pinnedAt };
    }
  }
  tombstones.sort((a, b) => a[1].at - b[1].at || (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  for (const [key, value] of tombstones.slice(0, excess)) {
    if (value.at > state.deltaPinTombstoneFloorClock) {
      state.deltaPinTombstoneFloorClock = value.at;
    }
    delete state.deltaPinStates[key];
  }
}

/** 记录一条新版操作（delta）：view 每目标只留最新；move 只留最终组序；pin 只留最终状态。 */
function recordDeltaOperation(
  state: IdbHostState,
  id: string,
  round: number,
  clock: number,
  operation: BoardPreferenceOperation,
  base: LegacyBaseView
): void {
  if (state.deltaOps.some((entry) => entry.id === id)) return;
  if (operation.kind === "moveProject") {
    // 组序 delta 只保存「最终项目顺序 + 后写者 ID」：每次移动在合成顺序上应用，
    // 不保存每条 move 的 visibleProjectPaths，也不随动作数线性增长。
    const currentOrder = mergeLegacyAndDeltaProjectOrder(base, state);
    state.deltaProjectOrder = moveProjectGroupRelativeTo(
      currentOrder,
      operation.visibleProjectPaths,
      operation.movedPath,
      operation.targetPath,
      operation.before
    );
    state.deltaProjectOrderId = id;
    return;
  }
  if (operation.kind === "pin") {
    // unpin 不消费用户可见的 at；改存 HLC 以按真实后写顺序裁掉最老墓碑。
    state.deltaPinStates[operation.key] = {
      pinned: operation.pinned,
      at: operation.pinned ? operation.at : clock,
    };
    pruneDeltaPinTombstones(state, base);
    state.deltaOps = state.deltaOps.filter((entry) => entry.operation.kind !== "pin");
    return;
  }
  const target = operationTarget(operation);
  state.deltaOps = state.deltaOps.filter(
    (entry) => entry.operation.kind !== "moveProject" && operationTarget(entry.operation) !== target
  );
  state.deltaOps.push({ id, round, clock, operation });
}

/**
 * base（旧 app 只读视图）+ delta（新版操作）合成。
 *
 * pin/view delta 永远叠加在 base 之后且不受 base 版本约束：旧 pin 后来才被枚举
 * 发现只会改变 base；新版 unpin/pin/view 仍按 delta 操作顺序最后生效。move 按
 * projectOrder 目标的真实操作 ID 选择后写者，迁移后更新的 legacy 重排不被静态 delta 吞掉。
 */
function composeLegacyWithDelta(base: LegacyBaseView, state: IdbHostState): ProtocolView {
  const versionState: VersionState = {
    versions: { ...base.versions },
    pinFloor: base.pinFloor,
  };
  const ops = [...state.deltaOps].sort((a, b) => compareOperationIds(a.id, b.id));
  let preferences = base.preferences;
  if (state.deltaProjectOrder !== null) {
    preferences = {
      ...preferences,
      projectOrder: mergeLegacyAndDeltaProjectOrder(base, state),
    };
  }
  if (Object.keys(state.deltaPinStates).length > 0 || state.deltaPinTombstoneFloorClock > 0) {
    const pinned = { ...preferences.pinned };
    if (state.deltaPinTombstoneFloorClock > 0) {
      for (const key of Object.keys(pinned)) {
        if (Object.prototype.hasOwnProperty.call(state.deltaPinStates, key)) continue;
        const baseOpId = base.versions[`pin:${key}`];
        const baseTs = baseOpId !== undefined ? operationIdTimestamp(baseOpId) : null;
        if (baseTs !== null && baseTs <= state.deltaPinTombstoneFloorClock) {
          delete pinned[key];
        }
      }
    }
    for (const [key, value] of Object.entries(state.deltaPinStates)) {
      if (value.pinned) pinned[key] = value.at;
      else delete pinned[key];
    }
    preferences = { ...preferences, pinned };
  }
  let clock = Math.max(base.clock, state.clock);
  const applied: string[] = [];
  const seen = new Set<string>();
  for (const entry of ops) {
    if (entry.operation.kind === "moveProject" || entry.operation.kind === "pin") continue;
    if (seen.has(entry.id)) continue;
    seen.add(entry.id);
    applied.push(entry.id);
    clock = Math.max(clock, entry.clock);
    preferences = applyBoardPreferenceOperation(preferences, entry.operation);
    const target = operationTarget(entry.operation);
    versionState.versions[target] = entry.id;
  }
  return {
    kind: "ok",
    preferences: { ...preferences, hostFingerprint: state.hostFingerprint },
    height: state.doneThrough,
    clock,
    appliedOperationIds: boundIds(applied, MAX_APPLIED_OPERATION_LOG),
    foldedThroughId: newestId(applied),
    foldedLogIds: boundIds(applied, MAX_APPLIED_OPERATION_LOG),
    checkpointAppliedOperationIds: [],
    checkpointFoldedLogIds: [],
    replayedOperationIds: applied,
    versions: versionState.versions,
    pinFloor: versionState.pinFloor,
  };
}

function emptyLegacyBase(fingerprint: string): LegacyBaseView {
  return {
    preferences: createDefaultBoardPreferences(fingerprint),
    height: 0,
    clock: 0,
    versions: {},
    pinFloor: null,
  };
}

function readLegacyBase(fingerprint: string): LegacyBaseView | null {
  const store = defaultStorage();
  if (!store) return null;
  try {
    return readLegacyBaseView(fingerprint, store);
  } catch {
    return null;
  }
}

function requireLegacyBase(fingerprint: string): LegacyBaseView {
  return readLegacyBase(fingerprint) ?? emptyLegacyBase(fingerprint);
}

async function saveBoardPreferenceOperationIdb(
  fingerprint: string,
  operation: BoardPreferenceOperation
): Promise<BoardPreferenceSaveReceipt | null> {
  if (!idbAvailable()) return null;
  let receiptView: ProtocolView | null = null;
  let state: IdbHostState;
  try {
    state = await mutateIdbState(fingerprint, (current) => {
      const base = readLegacyBase(fingerprint);
      if (base === null) throw new Error("legacy-base-unreadable");
      const observed = Math.max(
        base.clock,
        current.clock,
        ...current.attempts.map((record) => record.clock),
        ...current.deltaOps.map((record) => record.clock)
      );
      const clock = Math.max(Date.now(), observed + 1);
      const id = nextBoardPreferenceOperationId(clock);
      let round = idbFirstUnsealedRound(current, idbDoneHeight(current) + 1);
      if (round === null) throw new Error("round-exhausted");
      let accepted = false;
      for (let attempt = 0; attempt <= MAX_SEALED_ROUND_SKIPS; attempt += 1) {
        if (round === null || round > MAX_BOARD_ROUND) throw new Error("round-exhausted");
        const existing = current.attempts.find(
          (record) => record.round === round && record.id === id
        );
        const pending: IdbAttemptRecord = { id, round, state: "pending", operation, clock };
        if (existing) Object.assign(existing, pending);
        else current.attempts.push(pending);
        if (round <= current.sealedThrough) {
          const deferred = current.attempts.find(
            (record) => record.round === round && record.id === id
          );
          if (deferred) deferred.state = "deferred";
          round = idbFirstUnsealedRound(current, round + 1);
          continue;
        }
        const target = current.attempts.find(
          (record) => record.round === round && record.id === id
        );
        if (target) target.state = "accepted";
        current.sealedThrough = Math.max(current.sealedThrough, round);
        recordDeltaOperation(current, id, round, clock, operation, base);
        accepted = true;
        break;
      }
      if (!accepted) throw new Error("accept-failed");
      current.clock = Math.max(current.clock, clock, base.clock);
      idbCompress(current);
      receiptView = composeLegacyWithDelta(base, current);
      current.clock = Math.max(current.clock, receiptView.clock);
      return current;
    });
  } catch {
    return null;
  }
  if (receiptView === null)
    receiptView = composeLegacyWithDelta(requireLegacyBase(fingerprint), state);
  const receipt = {
    preferences: receiptView.preferences,
    height: receiptView.height,
    clock: receiptView.clock,
  };
  try {
    writeIdbCache(fingerprint, receipt);
  } catch {
    // 派生缓存失败不影响已提交回执。
  }
  return receipt;
}

export async function loadBoardPreferencesFromAuthority(
  hostFingerprint: string | null | undefined
): Promise<BoardPreferencesLoad | null> {
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") return null;
  return loadIdbAuthority(fingerprint);
}

async function loadIdbAuthority(fingerprint: string): Promise<BoardPreferencesLoad | null> {
  if (!idbAvailable()) return null;
  try {
    const state = await readIdbState(fingerprint);
    const base = readLegacyBase(fingerprint);
    if (base === null) {
      // delta 已提交也不把残缺 base 合成结果当权威；返回 null 让调用方保留可信视图。
      return null;
    }
    const view = composeLegacyWithDelta(base, state ?? createEmptyDeltaState(fingerprint));
    // base-only 读取（无 delta 记录）不写派生缓存：首开/渲染保持零写。
    if (state !== null) {
      writeIdbCache(fingerprint, {
        preferences: view.preferences,
        height: view.height,
        clock: view.clock,
      });
    }
    return {
      preferences: view.preferences,
      canPersist: true,
      height: view.height,
      clock: view.clock,
    };
  } catch {
    return null;
  }
}

// ============================================================================
// 纯函数：置顶与项目组序
// ============================================================================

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
 * - 先以已保存组序为底；`visibleProjectPaths` 里磁盘未保存的组按可见顺序追加；
 * - 再移除 moved（存在时）并按 before 插到 target 前/后；
 * - 其它磁盘项（含被工具筛选/置顶隐藏、当前无会话的路径）全部保留在原相对顺序。
 */
export function moveProjectGroupRelativeTo(
  projectOrder: readonly string[],
  visibleProjectPaths: readonly string[],
  movedPath: string,
  targetPath: string,
  before: boolean
): string[] {
  const order = mergeProjectOrder(projectOrder, visibleProjectPaths);
  const moved = normalizeProjectPath(movedPath);
  const target = normalizeProjectPath(targetPath);
  if (moved === null || target === null || moved === target) return order;
  if (!order.includes(target)) order.push(target);
  const from = order.indexOf(moved);
  if (from !== -1) order.splice(from, 1);
  const targetIndex = order.indexOf(target);
  order.splice(before ? targetIndex : targetIndex + 1, 0, moved);
  return order;
}
