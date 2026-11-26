// T04 看板个人偏好：版本化 localStorage 记录 + 配对主机隔离 + 置顶/项目组序纯函数
//
// 职责边界：
// - 只存当前浏览器的个人偏好（排序/密度/置顶时刻/项目手动组序），绝不改宿主数据；
// - 每台主机（`${host.name}|${host.platform}`）一条独立槽位记录：同一端点换主机/改名
//   时各写各的槽位，互不读取、互不覆盖，旧槽位原样保留（不自动迁移）。bootId 每次
//   进程启动都会变，不作为身份；
// - 已知边界：同名同平台的两台主机共用同一指纹（当前可证明的最强身份），改名后旧偏好
//   留在旧槽位、不会自动带到新槽位；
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
}

export interface BoardPreferencesLoad {
  preferences: BoardPreferences;
  /** 当前主机指纹是否已确认且没有「属于别的主机」的记录挡路 → 允许后续写盘 */
  canPersist: boolean;
}

/** 配对主机指纹：name + platform；不含 bootId（每次应用重启都会变）。 */
export function boardHostFingerprint(host: { name: string; platform: string }): string {
  return `${host.name.trim()}|${host.platform.trim()}`;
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
  const fingerprint = typeof hostFingerprint === "string" ? hostFingerprint.trim() : "";
  if (fingerprint === "") {
    return { preferences: createDefaultBoardPreferences(""), canPersist: false };
  }
  const defaults = createDefaultBoardPreferences(fingerprint);
  const store = storage ?? defaultStorage();
  if (!store) return { preferences: defaults, canPersist: false };

  let raw: string | null;
  try {
    raw = store.getItem(boardPreferencesStorageKey(fingerprint));
  } catch {
    return { preferences: defaults, canPersist: false };
  }
  if (raw === null || raw === "") return { preferences: defaults, canPersist: true };

  const parsed = parseStoredPreferences(raw);
  if (parsed === null || parsed.hostFingerprint !== fingerprint) {
    return { preferences: defaults, canPersist: true };
  }
  return { preferences: parsed, canPersist: true };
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

  const payload: BoardPreferences = {
    version: BOARD_PREFERENCES_VERSION,
    hostFingerprint: fingerprint,
    view,
    pinned,
    projectOrder,
  };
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
 * - 以已保存组序为底：其它磁盘项（含被工具筛选/置顶隐藏、当前无会话的路径）
 *   全部保留在原相对顺序上，只移动 moved 自身；
 * - moved/target 中缺失的路径同样纳入重放：target 不在已保存组序中 → 先追加，
 *   再移除 moved（存在时）并按 before 插到 target 前/后（两者都缺失时也能落位）；
 * - 磁盘已满足该相对关系时，按 before 重插仍是同一方位（不会反向）。
 */
export function moveProjectGroupRelativeTo(
  projectOrder: readonly string[],
  movedPath: string,
  targetPath: string,
  before: boolean
): string[] {
  const order: string[] = [];
  const seen = new Set<string>();
  for (const raw of projectOrder) {
    const path = normalizeProjectPath(raw);
    if (path === null || seen.has(path)) continue;
    seen.add(path);
    order.push(path);
  }
  const moved = normalizeProjectPath(movedPath);
  const target = normalizeProjectPath(targetPath);
  if (moved === null || target === null || moved === target) return order;
  // target 未被保存过（或从视图中新出现）：先追加，给 moved 一个确定的落点
  if (!order.includes(target)) order.push(target);
  // moved 可能也不在磁盘记录中：存在时先移除，再按动作时方位插入
  const from = order.indexOf(moved);
  if (from !== -1) order.splice(from, 1);
  const targetIndex = order.indexOf(target);
  order.splice(before ? targetIndex : targetIndex + 1, 0, moved);
  return order;
}
