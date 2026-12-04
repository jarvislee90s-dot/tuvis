// P8f 日/夜双皮肤：默认跟随系统、手动切换持久化（localStorage）
//
// 与桌面端的刻意分叉：桌面走语义 CSS token（src/index.css 的 .dark 覆盖 CSS 变量），
// 不用 dark: 前缀类；移动端样式只有 tailwind 原子类，走 dark: 前缀双态类，因此
// mobile.css 必须用 @custom-variant 把 dark 变体声明为「类策略」——Tailwind v4 默认
// 是 media 查询（跟随系统），不加声明时本模块的 classList.toggle("dark") 对手动切换
// 完全无效（P8f 手动切换成死功能）。

import {
  currentRemotePreferences,
  isRemotePreferencesPending,
  persistedRemotePreferences,
  remotePreferencesKey,
  updateRemotePreferences,
} from "./remote-preferences";

export type Theme = "light" | "dark";

/** 持久化 key：须与 mobile.html 防闪白内联脚本读取的 key 严格一致（同一字符串常量两处使用）。
 *  已知限制（T07）：该 key 与 mam-ui-config 都是全局镜像而非按配对主机隔离；同一浏览器
 *  切换到另一台主机时，首帧防闪脚本可能沿用上一主机的主题/皮肤，main.tsx 随后按当前
 *  主机（F05：origin + 已核实主机指纹）的偏好记录与三级外观回退立即校正（本任务只记录，
 *  不改防闪脚本）。 */
const KEY = "tuvis-theme";

/** 系统是否浅色偏好：matchMedia 缺失（jsdom / 旧 WebView）或抛错时按非浅色处理（回退 dark） */
function prefersLight(): boolean {
  try {
    return window.matchMedia("(prefers-color-scheme: light)").matches;
  } catch {
    return false;
  }
}

/** 初始主题优先级：按主机隔离的本地偏好记录 > 旧 key > 系统偏好 > 默认 dark。
 *  T07 起 `tuvis-theme` 只是旧 key / 兼容镜像；新记录在首次写入后为权威。 */
export function getInitialTheme(): Theme {
  try {
    return persistedRemotePreferences().theme;
  } catch {
    return prefersLight() ? "light" : "dark";
  }
}

/**
 * 应用主题但不落盘（F05 修复轮 1）：切 `.dark` 类并重新应用当前 UiConfig 的
 * data-skin/font/radius（日夜两张皮肤表不同）。供「主机身份确认」使用——主题值
 * 来自 remote-preferences 的 host 槽位，但此入口绝不写偏好/旧镜像。
 */
export function applyRemoteTheme(theme: Theme = currentRemotePreferences().theme): Theme {
  syncUiConfigScope();
  const dark = theme === "dark";
  document.documentElement.classList.toggle("dark", dark);
  applyUiAttrs(dark);
  return theme;
}

/**
 * 应用初始主题：把「读初始主题 → 设置 documentElement 类」收敛到一处，供 main.tsx 调用。
 * 默认参数即 getInitialTheme()（也可显式传入已算好的主题）；幂等，可重复调用。
 * 防闪白由 mobile.html 内联脚本负责（首帧前执行），此处是权威应用点。
 */
export function applyInitialTheme(theme: Theme = getInitialTheme()): void {
  applyRemoteTheme(theme);
}

// ============================================================
// 远程端外观配置（2026-10-05 UI 改版，spec §5/§6.2）：桌面外观配置器保存后经
// /m/api/v1/ui-config 下发；本模块把它应用到 documentElement 的 data 属性
// （mobile.css 六皮肤/字体/圆角表按属性切换），并维护 localStorage 镜像
// （mobile.html 防闪脚本首帧前读取同款值——服务器/镜像/默认三级回退）。
// 双层字体制度：这里只切 --font-ui 档位；--font-mono 恒定不随档位（见台账）
// ============================================================

export interface UiConfig {
  /** 白天皮肤（lpaper | lpure | lmist） */
  daySkin: string;
  /** 夜间皮肤（npaper | npure | ndeep） */
  nightSkin: string;
  /** 字体气质（std | term | round | serif） */
  font: string;
  /** 卡片圆角档位（8 | 12 | 18 | 22） */
  radius: number;
  /** 品牌点缀（edge | top | tint | none） */
  accent: string;
}

/**
 * 生产皮肤全集（T01 语义角色基线）：白天 3 + 夜间 3，与 mobile.css 的
 * data-skin 覆写表、桌面配置器与手机摘要共用的 skin-swatches 表严格同集。
 * 开发样板只允许消费这六套，不得新增第七套生产皮肤入口。
 */
export const DAY_SKINS = ["lpaper", "lpure", "lmist"] as const;
export const NIGHT_SKINS = ["npaper", "npure", "ndeep"] as const;
export type DaySkin = (typeof DAY_SKINS)[number];
export type NightSkin = (typeof NIGHT_SKINS)[number];
export const PRODUCTION_SKINS: readonly (DaySkin | NightSkin)[] = [...DAY_SKINS, ...NIGHT_SKINS];

/** 字体/圆角/点缀的合法值（与桌面配置器、mobile.css 覆写表同集；网页编辑控件共用） */
export const UI_FONTS = ["std", "term", "round", "serif"] as const;
export const UI_RADII = [8, 12, 18, 22] as const;
export const UI_ACCENTS = ["edge", "top", "tint", "none"] as const;
export type UiFont = (typeof UI_FONTS)[number];
export type UiRadius = (typeof UI_RADII)[number];
export type UiAccent = (typeof UI_ACCENTS)[number];

/** i18n 名称键（与桌面配置器 settings.remoteAppearance.* 同集；手机与桌面共用） */
export const FONT_NAME_KEYS: Record<string, string> = {
  std: "fontStd",
  term: "fontTerm",
  round: "fontRound",
  serif: "fontSerif",
};

export const ACCENT_NAME_KEYS: Record<string, string> = {
  edge: "a_edge",
  top: "a_top",
  tint: "a_tint",
  none: "a_none",
};

/** 无任何配置时的展示回退 = mobile.css 默认纸感对 / 标准 / 12px / 左侧彩檐 */
export const DEFAULT_UI_CONFIG: UiConfig = {
  daySkin: "lpaper",
  nightSkin: "npaper",
  font: "std",
  radius: 12,
  accent: "edge",
};

const UI_KEY = "mam-ui-config";
/** 用户显式选择层：**每标签一份**，存本标签自己的 sessionStorage。
 *
 *  为什么不用 localStorage+pageId：浏览器复制标签页/带 opener 打开会复制
 *  sessionStorage；若身份握手尚未完成就允许写，复制页可能短暂共用原页键并
 *  改/清原记录。sessionStorage 天然按标签隔离（复制标签只继承初值，此后写入
 *  互不影响），无需任何握手即可保证两页各改/各清不互删。
 *
 *  - 键：`tuvis.mobile.skin-user.v2:<scope>`（无 pageId）；
 *  - 刷新保持；关闭标签后回落 host 配置（本批验收只要求各自刷新恢复）；
 *  - 首次可从旧 v1 localStorage 共享记录只读迁移种入本标签；此后绝不写共享键；
 *  - 清除只写本标签的空 tombstone，避免刷新时再次种入 legacy。 */
const USER_UI_KEY_PREFIX = "tuvis.mobile.skin-user.v1:";
const USER_UI_TAB_KEY_PREFIX = "tuvis.mobile.skin-user.v2:";
const PENDING_UI_CONFIG_SCOPE = "pending";

type UserUiField = keyof UiConfig;
type UserUiFieldValue = UiConfig[UserUiField];
const USER_UI_FIELDS: readonly UserUiField[] = ["daySkin", "nightSkin", "font", "radius", "accent"];

interface UserUiFieldEntry {
  value: UserUiFieldValue;
}

interface UserUiFieldRecord {
  version: 2;
  fields: Partial<Record<UserUiField, UserUiFieldEntry>>;
}

/** 非主机的旧测试/兼容 scope 沿用原 key；真实 origin|hostId 使用独立槽位。 */
function currentUiConfigScope(): string {
  return isRemotePreferencesPending() ? PENDING_UI_CONFIG_SCOPE : remotePreferencesKey();
}

function mirrorKeyForScope(scope: string): string | null {
  if (scope === PENDING_UI_CONFIG_SCOPE) return null;
  return scope.includes("|") ? `${UI_KEY}:v2:${scope}` : UI_KEY;
}

/** 旧共享记录键（localStorage）：只读迁移来源，新写入一律不碰它。 */
function legacyUserKeyForScope(scope: string): string | null {
  return scope === PENDING_UI_CONFIG_SCOPE ? null : `${USER_UI_KEY_PREFIX}${scope}`;
}

/** 本标签覆盖层键（sessionStorage）：无 pageId，按标签天然隔离。 */
function tabUserKeyForScope(scope: string): string | null {
  return scope === PENDING_UI_CONFIG_SCOPE ? null : `${USER_UI_TAB_KEY_PREFIX}${scope}`;
}

function isValidFieldValue(field: UserUiField, value: unknown): value is UserUiFieldValue {
  switch (field) {
    case "daySkin":
      return typeof value === "string" && isDaySkin(value);
    case "nightSkin":
      return typeof value === "string" && isNightSkin(value);
    case "font":
      return typeof value === "string" && isUiFont(value);
    case "radius":
      return typeof value === "number" && isUiRadius(value);
    case "accent":
      return typeof value === "string" && isUiAccent(value);
  }
}

/** 记录读取结果：missing / present（含空 tombstone）/ error。clear 必须区分
 *  「读取抛错」与「确实没有记录」，否则会在读失败时假报清除成功。 */
type UserRecordRead =
  { kind: "missing" } | { kind: "present"; record: UserUiFieldRecord } | { kind: "error" };

/** 解析本标签/legacy 记录：兼容当前 `{value}`、旧分支 `{value,owner,seq}` 与更早平铺值。 */
function parseFieldRecord(raw: string): UserUiFieldRecord | null {
  const parsed = JSON.parse(raw) as unknown;
  if (typeof parsed !== "object" || parsed === null) return null;
  const asObject = parsed as Record<string, unknown>;
  const fields: Partial<Record<UserUiField, UserUiFieldEntry>> = {};
  if (asObject.version === 2 && typeof asObject.fields === "object" && asObject.fields) {
    const rawFields = asObject.fields as Record<string, unknown>;
    for (const field of USER_UI_FIELDS) {
      const entry = rawFields[field];
      if (typeof entry !== "object" || entry === null) continue;
      const candidate = entry as Record<string, unknown>;
      if (isValidFieldValue(field, candidate.value)) {
        fields[field] = { value: candidate.value };
      }
    }
    return { version: 2, fields };
  }
  // 旧版平铺记录（v1 legacy）：只读迁移输入
  for (const field of USER_UI_FIELDS) {
    const value = asObject[field];
    if (isValidFieldValue(field, value)) fields[field] = { value };
  }
  return Object.keys(fields).length > 0 ? { version: 2, fields } : null;
}

/** 读本标签覆盖层（空记录是 tombstone，表示「本页已清除、不要再次种入 legacy」）。 */
function readTabRecord(scope: string): UserRecordRead {
  const key = tabUserKeyForScope(scope);
  if (key === null) return { kind: "missing" };
  try {
    const raw = sessionStorage.getItem(key);
    if (raw === null) return { kind: "missing" };
    const record = parseFieldRecord(raw);
    return { kind: "present", record: record ?? { version: 2, fields: {} } };
  } catch {
    return { kind: "error" };
  }
}

/** 读旧共享记录（localStorage，只读；用于本标签首次种入）。 */
function readLegacyUserRecord(scope: string): UserUiFieldRecord | null {
  const key = legacyUserKeyForScope(scope);
  if (key === null) return null;
  try {
    const raw = localStorage.getItem(key);
    return raw === null ? null : parseFieldRecord(raw);
  } catch {
    return null;
  }
}

/** 写本标签覆盖层；空记录也写 tombstone（防止刷新重新种入 legacy）。 */
function writeTabRecord(scope: string, record: UserUiFieldRecord): boolean {
  const key = tabUserKeyForScope(scope);
  if (key === null) return false;
  try {
    sessionStorage.setItem(key, JSON.stringify(record));
    return true;
  } catch {
    return false;
  }
}

/** 读取本标签生效覆盖层：sessionStorage > （仅缺失时）legacy 种入 > 无。 */
function readCurrentPageOverlay(scope: string): Partial<UiConfig> | null {
  const read = readTabRecord(scope);
  if (read.kind === "error") return null;
  let record: UserUiFieldRecord | null = read.kind === "present" ? read.record : null;
  if (read.kind === "missing") {
    const legacy = readLegacyUserRecord(scope);
    if (legacy !== null && Object.keys(legacy.fields).length > 0) {
      record = legacy;
      // 只写本标签 sessionStorage；legacy 共享键保持只读
      writeTabRecord(scope, legacy);
    }
  }
  if (record === null) return null;
  const next: Partial<UiConfig> = {};
  for (const field of USER_UI_FIELDS) {
    const entry = record.fields[field];
    if (entry === undefined) continue;
    Object.assign(next, { [field]: entry.value });
  }
  return Object.keys(next).length > 0 ? next : null;
}

/** 配置来源：host = 本会话服务器下发；mirror = 最近收到/镜像配置；default = 无配置。
 *  该三值契约只描述**宿主层**；用户层是否叠加由 currentUiConfigIsUserSet() 单独暴露。 */
export type UiConfigSource = "host" | "mirror" | "default";

// 分层模型（UI-1 §11.1）：本页覆盖层 > 宿主层 > 默认。生效值 = 两层合并；
// 镜像键只保存宿主层原样，用户局部覆盖绝不写进 mam-ui-config（否则另一标签/
// 下次启动会把用户选择误当宿主下发）。
let hostUiConfig: UiConfig | null = null;
let userUiConfig: Partial<UiConfig> | null = null;
/** 最近一次写本页覆盖层失败、尚未落盘的字段（按字段追踪）。 */
const unsavedUserUiFields = new Set<UserUiField>();
/** 「恢复主机设置」尚未实际成功（读取抛错或写 tombstone 失败）；保留预览与重试。 */
let userUiConfigClearFailed = false;

// 当前生效配置（null = 两层皆无 → data 属性缺省 = mobile.css 默认纸感对/标准/12px）
let activeUiConfig: UiConfig | null = null;
let activeUiConfigSource: UiConfigSource = "default";
let activeUiConfigScope: string | null = null;

/** UiConfig 变化订阅（设置页摘要需在 /ui-config 晚到后即时刷新，无需重开页面） */
const uiConfigListeners = new Set<() => void>();
let uiConfigRevision = 0;

function notifyUiConfigChange(): void {
  uiConfigRevision += 1;
  for (const listener of [...uiConfigListeners]) listener();
}

/** useSyncExternalStore 的 subscribe：配置应用/来源变化时通知 */
export function subscribeUiConfig(listener: () => void): () => void {
  uiConfigListeners.add(listener);
  return () => {
    uiConfigListeners.delete(listener);
  };
}

/** useSyncExternalStore 的 getSnapshot：版本号（primitive，引用天然稳定） */
export function currentUiConfigRevision(): number {
  return uiConfigRevision;
}

/** 测试隔离：清空模块内 active 配置、宿主层、本页覆盖层与失败标识（生产不调用；
 *  DOM data 属性由调用方自理）。 */
export function resetUiConfigForTests(): void {
  hostUiConfig = null;
  userUiConfig = null;
  unsavedUserUiFields.clear();
  userUiConfigClearFailed = false;
  activeUiConfig = null;
  activeUiConfigSource = "default";
  activeUiConfigScope = null;
  notifyUiConfigChange();
}

/** 按当前日夜模式把配置写到 documentElement 的 data 属性。 */
function applyUiAttrs(dark: boolean): void {
  const cfg = activeUiConfig;
  const el = document.documentElement;
  if (!cfg) {
    delete el.dataset.skin;
    delete el.dataset.fontTheme;
    delete el.dataset.radius;
    return;
  }
  el.dataset.skin = dark ? cfg.nightSkin : cfg.daySkin;
  el.dataset.fontTheme = cfg.font;
  el.dataset.radius = String(cfg.radius);
}

/** 读取 localStorage 镜像（防闪脚本同 key 严格一致）；解析失败/结构非法 → null。
 *  Partial 校验：daySkin/nightSkin 缺失即视为无效（镜像不完整宁用默认，不猜） */
function readSavedUiConfig(scope: string): UiConfig | null {
  try {
    const key = mirrorKeyForScope(scope);
    if (key === null) return null;
    const raw = localStorage.getItem(key);
    if (!raw) return null;
    const v = JSON.parse(raw) as Partial<UiConfig>;
    if (typeof v.daySkin !== "string" || typeof v.nightSkin !== "string") return null;
    return {
      daySkin: v.daySkin,
      nightSkin: v.nightSkin,
      font: typeof v.font === "string" ? v.font : "std",
      radius: typeof v.radius === "number" ? v.radius : 12,
      accent: typeof v.accent === "string" ? v.accent : "edge",
    };
  } catch {
    return null;
  }
}

function isDaySkin(value: string): value is DaySkin {
  return (DAY_SKINS as readonly string[]).includes(value);
}

function isNightSkin(value: string): value is NightSkin {
  return (NIGHT_SKINS as readonly string[]).includes(value);
}

function isUiFont(value: string): value is UiFont {
  return (UI_FONTS as readonly string[]).includes(value);
}

function isUiRadius(value: number): value is UiRadius {
  return (UI_RADII as readonly number[]).includes(value);
}

function isUiAccent(value: string): value is UiAccent {
  return (UI_ACCENTS as readonly string[]).includes(value);
}

/** 合并宿主层与用户层：用户层逐字段覆盖；两层皆空 → null（走 mobile.css 默认）。
 *  用户层即使只有局部字段，也与宿主层其余字段组合出生效配置。 */
function mergeUiLayers(): UiConfig | null {
  if (hostUiConfig === null && userUiConfig === null) return null;
  const base = hostUiConfig ?? DEFAULT_UI_CONFIG;
  return { ...base, ...(userUiConfig ?? {}) };
}

/** 重算生效值并落到 DOM；来源只描述宿主层（三值契约不变）。 */
function syncEffectiveUiConfig(): void {
  if (hostUiConfig === null && userUiConfig === null) {
    activeUiConfig = null;
  } else if (hostUiConfig === null) {
    // 只有用户层：没有宿主配置可核对，来源如实为 default
    activeUiConfig = mergeUiLayers();
    activeUiConfigSource = "default";
  } else {
    activeUiConfig = mergeUiLayers();
  }
  applyUiAttrs(document.documentElement.classList.contains("dark"));
}

/** scope 切换时先隔离 active 状态；只允许读取新 scope 自己的镜像与用户层。 */
function syncUiConfigScope(): void {
  const nextScope = currentUiConfigScope();
  if (activeUiConfigScope === nextScope) return;
  activeUiConfigScope = nextScope;
  hostUiConfig = null;
  userUiConfig = null;
  unsavedUserUiFields.clear();
  userUiConfigClearFailed = false;
  activeUiConfig = null;
  activeUiConfigSource = "default";
  const saved = readSavedUiConfig(nextScope);
  if (saved) {
    hostUiConfig = saved;
    activeUiConfigSource = "mirror";
  }
  const userSaved = readCurrentPageOverlay(nextScope);
  if (userSaved) userUiConfig = userSaved;
  activeUiConfig = mergeUiLayers();
  applyUiAttrs(document.documentElement.classList.contains("dark"));
  notifyUiConfigChange();
}

/** 应用宿主层配置：写镜像 + 记 hostLayer + 重算生效值（用户层优先）。
 *  cfg=null（服务器 403/失败回退口径）：**不闪变不假清**——若本会话已应用过
 *  host/mirror 配置，保留同一宿主层并把来源降为 mirror（屏幕继续用镜像皮肤，
 *  设置页也如实显示「使用最近收到的设置」）；用户层一律不动。
 *  只有从未取得任何宿主配置时才落 default。DOM data 属性按合并结果重设。 */
function applyUiConfigInternal(cfg: UiConfig | null, source: UiConfigSource): void {
  syncUiConfigScope();
  if (!cfg) {
    // 断连：保留最后宿主层（来源降 mirror），不动用户层；
    // 从未有过宿主层时来源只能是 default（不冒充任何下发）。
    activeUiConfigSource = hostUiConfig !== null ? "mirror" : "default";
    syncEffectiveUiConfig();
    notifyUiConfigChange();
    return;
  }
  hostUiConfig = cfg;
  activeUiConfigSource = source;
  try {
    const key = mirrorKeyForScope(currentUiConfigScope());
    // 镜像只保存宿主层原样：用户局部覆盖写进镜像，会让另一标签/下次启动
    // 把用户选择误当宿主下发。
    if (key !== null) localStorage.setItem(key, JSON.stringify(cfg));
  } catch {
    // 隐私模式/配额：持久化放弃，本会话仍生效（与主题 toggle 同口径）
  }
  syncEffectiveUiConfig();
  notifyUiConfigChange();
}

/** 应用配置（服务器下发）：只写宿主层；用户显式选择优先，不被迟到响应覆盖 */
export function applyUiConfig(cfg: UiConfig | null): void {
  applyUiConfigInternal(cfg, "host");
}

/** 写入用户显式选择层（本页唯一编辑入口）：逐字段合并 → 持久化到当前 scope →
 *  重算生效值并通知。不写宿主、不发 BroadcastChannel、不触发跨页同步。
 *
 *  跨页写合并（UI-1 收口）：用户层的持久化记录是**同站点同主机共享**的覆盖层，
 *  两页并开时另一页可能在本页初始化之后写入过别的字段。写盘前必须重读持久记录，
 *  以「内存旧层 < 磁盘最新层 < 本次补丁」合并——晚写的一页不得用自己的旧内存快照
 *  把另一页的整份覆盖层写掉。内存预览仍只叠加**本页**的选择（未编辑页不因另一页
 *  写盘而闪变）；刷新时从合并后的记录恢复各页显式选择。
 *
 *  返回 { persisted }：写存储失败（配额/隐私模式）时内存预览仍生效，标识置位
 *  供设置页显示「本次预览已生效，未能保存」。 */
export function applyUserUiConfig(patch: Partial<UiConfig>): { persisted: boolean } {
  syncUiConfigScope();
  const validPatch: Partial<UiConfig> = {};
  // 白名单校验：非法值不写入用户层（不猜；避免脏值进 data 属性）
  if (patch.daySkin !== undefined && isDaySkin(patch.daySkin)) validPatch.daySkin = patch.daySkin;
  if (patch.nightSkin !== undefined && isNightSkin(patch.nightSkin))
    validPatch.nightSkin = patch.nightSkin;
  if (patch.font !== undefined && isUiFont(patch.font)) validPatch.font = patch.font;
  if (patch.radius !== undefined && isUiRadius(patch.radius)) validPatch.radius = patch.radius;
  if (patch.accent !== undefined && isUiAccent(patch.accent)) validPatch.accent = patch.accent;
  const patchedFields = USER_UI_FIELDS.filter((field) => validPatch[field] !== undefined);

  // 本页预览仍只叠加自己的选择；不把另一页写盘后的新字段吸进本页画面。
  userUiConfig = { ...(userUiConfig ?? {}), ...validPatch };

  const scope = currentUiConfigScope();
  const read = readTabRecord(scope);
  if (read.kind === "error") {
    // 读不到本标签记录就不写：避免用不完整基线覆盖未知内容。
    for (const field of patchedFields) unsavedUserUiFields.add(field);
    syncEffectiveUiConfig();
    notifyUiConfigChange();
    return { persisted: false };
  }
  let baseFields: Partial<Record<UserUiField, UserUiFieldEntry>> = {};
  if (read.kind === "present") {
    baseFields = { ...read.record.fields };
  } else {
    // 本标签尚无覆盖层：可把 legacy 共享记录种入（写入仍只进 sessionStorage）
    const legacy = readLegacyUserRecord(scope);
    if (legacy !== null) baseFields = { ...legacy.fields };
  }
  const nextRecord: UserUiFieldRecord = { version: 2, fields: baseFields };
  for (const field of patchedFields) {
    nextRecord.fields[field] = { value: validPatch[field] as UserUiFieldValue };
  }
  const persisted = patchedFields.length === 0 ? true : writeTabRecord(scope, nextRecord);
  if (patchedFields.length > 0) {
    for (const field of patchedFields) {
      if (persisted) unsavedUserUiFields.delete(field);
      else unsavedUserUiFields.add(field);
    }
  }
  syncEffectiveUiConfig();
  notifyUiConfigChange();
  return { persisted };
}

/** 当前是否叠加了用户显式选择（设置页据此显示「本页已改」；不改变来源三值语义） */
export function currentUiConfigIsUserSet(): boolean {
  return userUiConfig !== null;
}

/** 是否有用户层写入尚未落盘（按字段追踪：只改夜间成功不会清掉白天仍未保存的提示）。 */
export function currentUiConfigSaveFailed(): boolean {
  return userUiConfigClearFailed || unsavedUserUiFields.size > 0;
}

/** 「恢复主机设置」是否仍待重试（读取/写入尚未实际成功）。 */
export function currentUiConfigClearFailed(): boolean {
  return userUiConfigClearFailed;
}

/** 清除本页用户显式选择（回到宿主层/默认）。设置页「恢复主机设置」用。
 *  跨页所有权：只从共享记录里删掉 owner == 本页（或旧版无主 legacy）的字段；
 *  另一页写入的字段保留在磁盘上。内存预览清空；不读取/不复活本页旧内存。
 *  写存储失败时如实返回 false（提示保留）。 */
export function clearUserUiConfig(): { persisted: boolean } {
  syncUiConfigScope();
  const scope = currentUiConfigScope();
  const read = readTabRecord(scope);
  if (read.kind === "error") {
    // 读取抛错不等于「没有覆盖层」：不假装清除成功，保留当前预览与待清除状态。
    userUiConfigClearFailed = true;
    syncEffectiveUiConfig();
    notifyUiConfigChange();
    return { persisted: false };
  }
  // 清本标签覆盖层：写空 tombstone（不删除键，避免刷新后又种入 legacy）。
  const persisted = writeTabRecord(scope, { version: 2, fields: {} });
  if (persisted) {
    userUiConfig = null;
    unsavedUserUiFields.clear();
    userUiConfigClearFailed = false;
  } else {
    // 保留当前预览与按钮；等下一次重试，直到实际写成功。
    userUiConfigClearFailed = true;
  }
  syncEffectiveUiConfig();
  notifyUiConfigChange();
  return { persisted };
}

/** 初始应用：mobile.html 防闪脚本已按镜像先行（首帧前）；此处为权威应用点
 *  （与 applyInitialTheme 同刻执行），随后 main 流程用服务器值覆写。
 *  镜像只提供宿主层；同 scope 的用户层在其后叠加（刷新恢复本页选择）。 */
export function applyInitialUiConfig(): void {
  syncUiConfigScope();
  // applyInitialTheme 可能已同步过同一 scope；镜像在其后写入时，初始化仍需读取。
  // 只把实际存在的镜像标为 mirror；缺失时保持 host/null 与 default，不冒充主机下发。
  const scope = currentUiConfigScope();
  const saved = readSavedUiConfig(scope);
  if (saved) {
    applyUiConfigInternal(saved, "mirror");
    return;
  }
  // 无宿主镜像：本页覆盖层仍要恢复（来源保持 default，不冒充已同步）
  const userSaved = readCurrentPageOverlay(scope);
  if (userSaved) userUiConfig = { ...userSaved };
  syncEffectiveUiConfig();
  notifyUiConfigChange();
}

/** 当前生效配置（只读访问；首次服务器值到达前可能来自镜像或为 null） */
export function currentUiConfig(): UiConfig | null {
  return activeUiConfig;
}

/** 当前配置来源：host / mirror / default（设置页据此如实显示，不冒充已同步） */
export function currentUiConfigSource(): UiConfigSource {
  return activeUiConfigSource;
}

/** 品牌点缀方式（Board 消费）：edge=左彩檐 / top=顶部细线 / tint=淡底渲染 /
 *  none=无檐。无配置 → edge（默认口径） */
export function currentAccent(): string {
  return activeUiConfig?.accent ?? "edge";
}

/** 应用一个明确的主题选择（设置页日夜分段 / 看板顶栏翻转共用）：
 *  写旧 key（防闪脚本继续可读）+ 切 documentElement 类 + 重设皮肤属性 +
 *  同步按主机隔离的本地偏好记录（设置页与看板因此保持同值）。 */
export function applyTheme(theme: Theme): Theme {
  // 顺序要求：先同步偏好记录，再写旧 key/DOM。若先写 tuvis-theme，偏好模块会把
  // 它当成「无新记录时的迁移初值」，导致 update 认为值未变化而不通知设置页。
  updateRemotePreferences({ theme });
  // F05 修复轮 1：主机身份未确认时偏好只进内存，旧镜像不得落盘（否则下一次
  // 同 origin 的首帧会把 pending 的选择误当共享历史值）。
  if (!isRemotePreferencesPending()) {
    try {
      localStorage.setItem(KEY, theme);
    } catch {
      // 写失败（隐私模式/配额）：持久化放弃，DOM 与本次会话偏好仍按选择生效
    }
  }
  document.documentElement.classList.toggle("dark", theme === "dark");
  // 日夜切换后重设皮肤属性：白天/夜间消费配置里的两张不同皮肤表
  applyUiAttrs(theme === "dark");
  return theme;
}

/** 翻转主题：按当前生效态推导 next（写失败也自愈可往返），再走 applyTheme */
export function toggleTheme(): Theme {
  // next 从**当前生效态**推导（终审 Important 3）：旧实现从 getInitialTheme() 推导，
  // 写 localStorage 失败被吞后该函数恒回落系统偏好 → 连续点击恒产同一 next，
  // 单向锁死（用户永远切不回）。以 documentElement 实际类状态翻转，写失败也自愈
  const next: Theme = document.documentElement.classList.contains("dark") ? "light" : "dark";
  return applyTheme(next);
}
