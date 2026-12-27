// T07：远程浏览器本地偏好的唯一权威记录。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §3.3 / §11：主题、内容字号、提示音属于**当前浏览器**的个人偏好，按已配对主机
// （F05 起 = origin + 已核实主机身份 `name|platform`）隔离；桌面下发的
// remote_ui_config 不因手机操作改变。
//
// 记录形状有意保持最小且可版本化：
//   { version: 1, theme: "light"|"dark", textSize: "small"|"compact"|"standard"|"large",
//     uiScale: 90|100|110|125, fontScale: 0.5|0.75|1|1.25, sound: boolean,
//     attachmentEntry: boolean, messageTime, messageTimeRange, showMessageRole }
//
// UI-2（2026-12-02）两套大小：
// - `textSize` 是**正文字号**的权威语义档（小／较小／标准／大）；
// - `uiScale` 是**界面大小**百分比（操作文字/图标/间距/控件外壳），默认 100；
// - `fontScale` 保留为 `textSize` 的派生兼容字段（旧代码/旧测试继续读），
//   0.5/0.75/1/1.25 与四档一一对应；
// - 版本仍为 1（additive 字段，与 attachmentEntry 先例一致）：旧客户端解析
//   新记录时只会忽略未知字段，继续按 fontScale 工作，不会整体判损坏；
// - 读旧记录（只有 fontScale）时按顺序映射出 textSize，uiScale 固定 100——
//   **旧阅读偏好永不迁入界面大小**；两者都存在且冲突时以 textSize 为准
//   （它是用户在新界面里的显式选择）。
//
// 兼容策略（F05 修复轮 1）：
// - 主机专属 scope 只读本主机记录（缺失/损坏 → 默认值，绝不回退旧镜像）；
// - origin-only 旧记录/全局旧 key 只在 host-map 归属确定后由迁移函数写入首个 host 槽；
// - 主机未确认的 pending scope：只读默认值、写入只进内存（不落盘、不读旧槽）；
// - localStorage 读取/写入抛错（隐私模式 / 配额）时降级：读按默认值，写保留
//   本次会话内存态（与既有 theme/sound 容错同口径）。
//
// 订阅模型直接服务 useSyncExternalStore：getSnapshot 必须引用稳定，因此模块缓存
// 当前值，仅在字段真的变化时换引用；通知只由显式用户动作（updateRemotePreferences）
// 或测试注入 scope 触发，不做轮询。

import {
  REMOTE_TEXT_SIZE_SCALE,
  currentRemoteAppearance,
  fontScaleFromTextSize,
  textSizeFromFontScale,
  isRemoteFontScale,
  isRemoteTextSize,
  isRemoteUiScale,
  setRemoteAppearanceScope,
  subscribeRemoteAppearance,
  updateRemoteAppearance,
  type RemoteFontScale,
  type RemoteTextSize,
  type RemoteUiScale,
} from "./remote-appearance";

export {
  REMOTE_FONT_SCALES,
  REMOTE_TEXT_SIZES,
  REMOTE_UI_SCALES,
  REMOTE_TEXT_SIZE_SCALE,
  fontScaleFromTextSize,
  isRemoteFontScale,
  isRemoteTextSize,
  isRemoteUiScale,
  textSizeFromFontScale,
} from "./remote-appearance";
export type { RemoteFontScale, RemoteTextSize, RemoteUiScale } from "./remote-appearance";

export type RemoteTheme = "light" | "dark";
export const DEFAULT_UI_SCALE: RemoteUiScale = 100;

export const MESSAGE_TIMES = ["off", "user", "assistant", "both"] as const;
export const MESSAGE_TIME_RANGES = ["each", "lastPerRole"] as const;
export interface MessageReadingPreferences {
  messageTime: (typeof MESSAGE_TIMES)[number];
  messageTimeRange: (typeof MESSAGE_TIME_RANGES)[number];
  showMessageRole: boolean;
}

const DEFAULT_READING: MessageReadingPreferences = {
  messageTime: "both",
  messageTimeRange: "each",
  showMessageRole: false,
};

// 旧记录或单个字段损坏时独立回退，不影响声音、附件和外观。
function readingPreferences(
  value: Partial<MessageReadingPreferences>,
  fallback = DEFAULT_READING
): MessageReadingPreferences {
  return {
    messageTime:
      value.messageTime && MESSAGE_TIMES.includes(value.messageTime)
        ? value.messageTime
        : fallback.messageTime,
    messageTimeRange:
      value.messageTimeRange && MESSAGE_TIME_RANGES.includes(value.messageTimeRange)
        ? value.messageTimeRange
        : fallback.messageTimeRange,
    showMessageRole:
      typeof value.showMessageRole === "boolean" ? value.showMessageRole : fallback.showMessageRole,
  };
}

export interface RemotePreferences extends MessageReadingPreferences {
  version: 1;
  theme: RemoteTheme;
  /** UI-2：正文字号语义档（权威） */
  textSize: RemoteTextSize;
  /** UI-2：界面大小百分比（白名单 90/100/110/125） */
  uiScale: RemoteUiScale;
  /** 兼容派生字段：=== REMOTE_TEXT_SIZE_SCALE[textSize]；旧代码继续读 */
  fontScale: RemoteFontScale;
  sound: boolean;
  /** C11：是否允许新增附件（默认开启）。只决定新附件入口；关闭不清理已有批次，
   *  也不取消在途上传。按配对主机隔离，与宿主能力/安全策略是两个事实。 */
  attachmentEntry: boolean;
}

const VERSION = 1 as const;
/** 新记录 key 前缀：完整 key = 前缀 + scope。F05 起 scope 为
 *  `<origin>|<主机指纹>`（未确认主机时为中性 `pending`），不同主机绝不共享。 */
const KEY_PREFIX = "tuvis.mobile.remote-prefs.v1:";
/** 旧版持久化 key：仅用于迁移与兼容镜像（mobile.html 防闪脚本仍读 tuvis-theme） */
const LEGACY_THEME_KEY = "tuvis-theme";
const LEGACY_SOUND_KEY = "mam-mobile-sound";
/** 旧 key 最近一次被哪个 scope 镜像写入：避免另一主机的空记录把旧 key 当成自己的初值
 *  （用户既有值只迁移给「最先使用偏好」的那台主机；不同 scope 永不共享值）。 */
const LEGACY_OWNER_KEY = "tuvis.mobile.remote-prefs.v1:legacy-owner";
/** host-map 前缀：完整 key = 前缀 + origin，值为**首个**配对主机的指纹。
 *  用途（F05）：同一 origin 换绑不同主机时，origin-only 旧记录只能迁移给首个主机；
 *  已指向 A 时 B 不得继承 A 的槽位（指纹不同 = 两台主机）。 */
const HOST_MAP_KEY_PREFIX = "tuvis.mobile.remote-prefs.v1:host-map:";

/** 主机身份未确认时的中性 scope：不读任何 origin/A 槽位，只用默认值。
 *  与 host scope（`origin|fingerprint`）不同，pending 记录不会与任何主机共享。 */
export const REMOTE_PREFERENCES_PENDING_SCOPE = "pending";

/** 测试/宿主注入 scope；null = 使用 window.location.origin */
let scopeOverride: string | null = null;
let snapshot: RemotePreferences | null = null;
let snapshotScope: string | null = null;
/** 写入失败时的内存权威值（仅当前 scope）：本次会话仍可继续切换 */
let memoryOverride: RemotePreferences | null = null;
let memoryOverrideScope: string | null = null;
const listeners = new Set<() => void>();
/** F05 修复轮 2：本进程内「某 origin 首个已见 host 指纹」——
 *  即使 host-map 因配额/隐私模式写失败，后续另一主机也不把缺失 map 当首次认领。
 *  只记在内存，不落盘；页面刷新后重新从 host-map 恢复判断。 */
const firstSeenHostByOrigin = new Map<string, string>();

/** 测试隔离：清空进程内首个已见 host 缓存（生产不调用） */
export function resetFirstSeenHostCacheForTests(): void {
  firstSeenHostByOrigin.clear();
}

function currentScope(): string {
  if (scopeOverride !== null) return scopeOverride;
  if (typeof window === "undefined") return "server";
  try {
    return window.location.origin;
  } catch {
    return "unknown";
  }
}

/** 该 scope 的持久化 key（导出供测试与诊断使用；生产调用方无需拼 key） */
export function remotePreferencesKey(scope: string = currentScope()): string {
  return `${KEY_PREFIX}${scope}`;
}

/** 某 origin 的 host-map key（导出供测试与诊断；值为首个配对主机指纹） */
export function remotePreferencesHostMapKey(origin: string): string {
  return `${HOST_MAP_KEY_PREFIX}${origin}`;
}

/** 当前是否处于「主机身份未确认」的中性 scope（偏好只进内存，不读/写任何槽位） */
export function isRemotePreferencesPending(): boolean {
  return currentScope() === REMOTE_PREFERENCES_PENDING_SCOPE;
}

/** host scope 形如 `<origin>|<fingerprint>`：只有这类 scope 走「专属记录」读取 */
function isHostScope(scope: string): boolean {
  return scope.includes("|");
}

/**
 * 计算「origin + 已核实主机身份」的偏好 scope，并做一次安全的 origin-only 迁移。
 *
 * 旧版本只按 origin 落记录（`tuvis.mobile.remote-prefs.v1:<origin>`）；主机身份
 * 到达后切到 `<origin>|<fingerprint>`。迁移规则（F05 修复轮 1）：
 * - host-map 尚不存在 = 本 origin 首次记录主机 → **先写 host-map 认领**，成功后才
 *   复制旧记录到首个 host 槽；host-map 写失败 = 不复制，避免后续 B 把 A 的迁移
 *   残影重新认领。
 * - host-map 已指向其他 fingerprint = 该 origin 曾记录过别的主机 → 不读取/复制任何
 *   旧记录，B 使用自己的空槽位/default。
 * - host-map 已指向本指纹（迁移中断恢复）：仅当 host 槽为空时补迁移。
 * - legacy 读取（origin-only 记录 / `tuvis-theme` / `mam-mobile-sound`）只发生在
 *   host-map 归属确定为本主机之后；host 槽已有记录则绝不覆盖。
 * - 存储不可用：仍返回 host scope，读取侧按默认值兜底。
 */
export function remotePreferencesHostScope(origin: string, fingerprint: string): string {
  const hostScope = `${origin}|${fingerprint}`;
  const mapKey = remotePreferencesHostMapKey(origin);
  const hadFirstSeen = firstSeenHostByOrigin.has(origin);
  try {
    const mapped = localStorage.getItem(mapKey);
    if (mapped !== null) {
      // 存储里的 host-map 是权威归属：同步进程内缓存后按归属处理
      firstSeenHostByOrigin.set(origin, mapped);
      if (
        mapped === fingerprint &&
        localStorage.getItem(remotePreferencesKey(hostScope)) === null
      ) {
        // 上一次迁移在写 host-map 后中断：归属已确定为本机，允许补迁移
        migrateLegacyIntoHost(origin, hostScope);
      }
      return hostScope;
    }
    // host-map 缺失：只有**本进程首个已见 host** 才允许认领/迁移。
    // 若 A 曾在 host-map 写失败（或读失败）后已被本进程记住，恢复存储后的 B
    // 仍不是首个 host，绝不把缺失 map 当首次认领、不复制 A 的旧 origin 记录。
    if (!hadFirstSeen) firstSeenHostByOrigin.set(origin, fingerprint);
    if (firstSeenHostByOrigin.get(origin) !== fingerprint) return hostScope;
    // 认领必须先行：写失败时后续步骤一概不执行（不留下可被 B 继承的 host 槽）
    localStorage.setItem(mapKey, fingerprint);
    migrateLegacyIntoHost(origin, hostScope);
  } catch {
    // 隐私模式 / 配额：迁移放弃，本次仍按 host scope 读取（缺失即默认值）。
    // 首个 host 的进程内记忆仍要留下——存储恢复后 B 不得重新认领。
    if (!hadFirstSeen) firstSeenHostByOrigin.set(origin, fingerprint);
  }
  return hostScope;
}

/** host-map 归属确定后，把旧 origin-only 记录或旧全局镜像迁入首个 host 槽。
 *  仅在 host 槽为空时执行；host 槽已存在 → 绝不覆盖。存储读写各自容错。 */
function migrateLegacyIntoHost(origin: string, hostScope: string): void {
  const hostKey = remotePreferencesKey(hostScope);
  try {
    if (localStorage.getItem(hostKey) !== null) return;
    // 1) 旧 origin-only 记录优先级最高（完整记录，原样复制）
    const raw = localStorage.getItem(remotePreferencesKey(origin));
    const originRecord = raw === null ? null : parseRecord(raw);
    if (originRecord !== null) {
      localStorage.setItem(hostKey, JSON.stringify(originRecord));
      return;
    }
    // 2) 旧全局镜像：只有未被其他主机认领（或归属本 origin/本主机）时才可迁移
    const legacyOwner = localStorage.getItem(LEGACY_OWNER_KEY);
    if (legacyOwner !== null && legacyOwner !== origin && legacyOwner !== hostScope) return;
    const legacy = readLegacy();
    if (legacy.theme === null && legacy.sound === null) return;
    const defaults = defaultPreferences();
    const migrated: RemotePreferences = {
      version: VERSION,
      theme: legacy.theme ?? defaults.theme,
      textSize: "standard",
      uiScale: DEFAULT_UI_SCALE,
      fontScale: 1,
      sound: legacy.sound ?? true,
      attachmentEntry: true,
      ...DEFAULT_READING,
    };
    localStorage.setItem(hostKey, JSON.stringify(migrated));
    // 迁移完成即把旧 key 归属到本主机：后续其它 origin/主机不得再读取该镜像
    localStorage.setItem(LEGACY_OWNER_KEY, hostScope);
  } catch {
    // 读/写失败：迁移放弃；host-map 已确定归属，后续 B 不会重新认领
  }
}

/**
 * 注入偏好 scope（测试用；生产由 App 按主机身份切换：未确认 = pending，
 * /host 到达后 = `origin|fingerprint`，配对失效回 pending）。
 * 同时清空模块快照与内存降级值——scope 切换后不得复用上一主机的值。
 */
export function setRemotePreferencesScope(scope: string | null): void {
  scopeOverride = scope;
  setRemoteAppearanceScope(scope ?? currentScope());
  snapshot = null;
  snapshotScope = null;
  memoryOverride = null;
  memoryOverrideScope = null;
  notify();
}

function prefersLight(): boolean {
  try {
    return window.matchMedia("(prefers-color-scheme: light)").matches;
  } catch {
    return false; // jsdom / 旧 WebView：与 theme.ts 默认口径一致（非浅色 → dark）
  }
}

/** 无任何专属记录时的默认值（主题跟随系统；不是任何主机的偏好槽） */
function defaultPreferences(): RemotePreferences {
  return {
    version: VERSION,
    theme: prefersLight() ? "light" : "dark",
    textSize: "standard",
    uiScale: DEFAULT_UI_SCALE,
    fontScale: 1,
    sound: true,
    attachmentEntry: true,
    ...DEFAULT_READING,
  };
}

/** 读某个 scope 自己的记录；不存在/损坏/读取抛错均返回 null（不猜） */
function readRecord(scope: string): RemotePreferences | null {
  try {
    const raw = localStorage.getItem(remotePreferencesKey(scope));
    return raw === null ? null : parseRecord(raw);
  } catch {
    return null;
  }
}

function isRemoteTheme(value: unknown): value is RemoteTheme {
  return value === "light" || value === "dark";
}

/** 字号白名单校验（方向键/旧数据都可能带来非档位值，不猜） */
/**
 * 解析记录里的文字大小（UI-2 迁移）：
 * - 两者都在 → **以 textSize 为准**（新界面里的显式选择）；fontScale 只作派生校验。
 * - 只有旧 fontScale → 按 0.5/0.75/1/1.25 顺序映射四档（旧 75% → 「较小」）。
 * - 只有 textSize → 用它，fontScale 由它派生。
 * - 都非法 → null（记录按损坏处理，走旧 key 迁移/默认值；不猜）。
 */
function resolveTextSize(
  textSizeValue: unknown,
  fontScaleValue: unknown
): { textSize: RemoteTextSize; fontScale: RemoteFontScale } | null {
  if (isRemoteTextSize(textSizeValue)) {
    return {
      textSize: textSizeValue,
      fontScale: fontScaleFromTextSize(textSizeValue),
    };
  }
  if (isRemoteFontScale(fontScaleValue)) {
    return {
      textSize: textSizeFromFontScale(fontScaleValue),
      fontScale: fontScaleValue,
    };
  }
  return null;
}

function parseRecord(raw: string): RemotePreferences | null {
  try {
    const value = JSON.parse(raw) as Partial<RemotePreferences>;
    if (value.version !== VERSION) return null;
    if (!isRemoteTheme(value.theme)) return null;
    const text = resolveTextSize(value.textSize, value.fontScale);
    if (text === null) return null;
    if (typeof value.sound !== "boolean") return null;
    return {
      version: VERSION,
      theme: value.theme,
      textSize: text.textSize,
      // 白名单外（手改/截断）→ 回落 100，不让任意数值进入 CSS 变量
      uiScale: isRemoteUiScale(value.uiScale) ? value.uiScale : DEFAULT_UI_SCALE,
      fontScale: text.fontScale,
      sound: value.sound,
      // v1 旧记录没有该字段：缺失/非布尔按默认开启（新开关 additive，不改版本号，
      // 避免旧记录整体作废导致用户主题/字号丢失）。
      attachmentEntry: typeof value.attachmentEntry === "boolean" ? value.attachmentEntry : true,
      ...readingPreferences(value),
    };
  } catch {
    return null; // 坏 JSON 按「记录不存在」处理（随后尝试旧 key 迁移）
  }
}

/** 读旧 key：只认合法值；读失败按全部缺失处理 */
function readLegacy(): { theme: RemoteTheme | null; sound: boolean | null } {
  let theme: RemoteTheme | null = null;
  let sound: boolean | null = null;
  try {
    const savedTheme = localStorage.getItem(LEGACY_THEME_KEY);
    if (isRemoteTheme(savedTheme)) theme = savedTheme;
    const savedSound = localStorage.getItem(LEGACY_SOUND_KEY);
    if (savedSound === "off") sound = false;
    else if (savedSound === "on") sound = true;
  } catch {
    // 隐私模式：两项都按缺失处理，走默认值
  }
  return { theme, sound };
}

/** 计算当前 scope 的生效值：
 * - pending：只用默认值，**不读任何存储**（不读 origin/A 槽，也不读旧镜像）；
 * - host scope：只读本主机专属记录（缺失/损坏 → 默认值，绝不回退旧镜像）；
 * - 旧 origin/测试 scope：保留 T07 兼容路径（记录 → 旧 key 迁移 → 默认值）。 */
function loadPreferences(): RemotePreferences {
  const scope = currentScope();
  if (scope === REMOTE_PREFERENCES_PENDING_SCOPE) return defaultPreferences();
  const record = readRecord(scope);
  if (record !== null) return record;
  if (isHostScope(scope)) return defaultPreferences();
  let legacyOwner: string | null = null;
  try {
    legacyOwner = localStorage.getItem(LEGACY_OWNER_KEY);
  } catch {
    // 读失败按「无归属」处理
  }
  // 旧 key 只迁移给归属主机（或从未被本应用镜像过的首次使用）
  const legacy =
    legacyOwner === null || legacyOwner === scope ? readLegacy() : { theme: null, sound: null };
  return {
    version: VERSION,
    theme: legacy.theme ?? (prefersLight() ? "light" : "dark"),
    textSize: "standard",
    uiScale: DEFAULT_UI_SCALE,
    fontScale: 1,
    sound: legacy.sound ?? true,
    attachmentEntry: true,
    ...DEFAULT_READING,
  };
}

function samePreferences(a: RemotePreferences, b: RemotePreferences): boolean {
  return (
    a.version === b.version &&
    a.theme === b.theme &&
    a.textSize === b.textSize &&
    a.uiScale === b.uiScale &&
    a.fontScale === b.fontScale &&
    a.sound === b.sound &&
    a.attachmentEntry === b.attachmentEntry &&
    a.messageTime === b.messageTime &&
    a.messageTimeRange === b.messageTimeRange &&
    a.showMessageRole === b.showMessageRole
  );
}

function notify(): void {
  for (const listener of [...listeners]) listener();
}

/** 当前生效偏好（getSnapshot）：引用稳定，字段不变时返回同一对象 */
export function currentRemotePreferences(): RemotePreferences {
  const scope = currentScope();
  // 写入失败只使辅助偏好留在内存，外观仍须跟随本页草稿。
  const stored =
    memoryOverride !== null && memoryOverrideScope === scope ? memoryOverride : loadPreferences();
  const appearance = currentRemoteAppearance();
  const next: RemotePreferences = {
    ...stored,
    theme: appearance.theme === "system" ? (prefersLight() ? "light" : "dark") : appearance.theme,
    textSize: appearance.textSize,
    uiScale: appearance.uiScale,
    fontScale: REMOTE_TEXT_SIZE_SCALE[appearance.textSize],
  };
  if (snapshot !== null && snapshotScope === scope && samePreferences(snapshot, next)) {
    return snapshot;
  }
  snapshot = next;
  snapshotScope = scope;
  return snapshot;
}

/** 订阅偏好变化（useSyncExternalStore 的 subscribe；只在显式写入时通知） */
export function subscribeRemotePreferences(listener: () => void): () => void {
  listeners.add(listener);
  const unsubscribeAppearance = subscribeRemoteAppearance(listener);
  return () => {
    listeners.delete(listener);
    unsubscribeAppearance();
  };
}

/**
 * UI-2：把界面大小应用到根元素（`html[data-ui-scale]`，由 mobile.css 换成
 * `--cb-ui-scale` 再缩放 rem）。只写 data 属性、不写 inline font-size：
 * 用户浏览器/系统字号基准由 CSS 的 `1rem` 继承，不被覆盖。
 * 非法值按 100 处理（白名单外数值不进入 CSS 变量）。
 */
export function applyRemoteUiScale(uiScale: number = currentRemotePreferences().uiScale): void {
  if (typeof document === "undefined") return;
  const value = isRemoteUiScale(uiScale) ? uiScale : DEFAULT_UI_SCALE;
  try {
    document.documentElement.dataset.uiScale = String(value);
  } catch {
    // 极端内核/只读 document：界面按 CSS 默认 100% 渲染
  }
}

/** 读「持久化可见」的偏好（忽略写入失败时的会话内存降级值）。
 *  仅用于启动时推导初始主题：此刻应还原到用户真正保存的状态，而不是上一次
 *  失败写入留下的临时值。pending scope 没有持久化记录 → 默认值。 */
export function persistedRemotePreferences(): RemotePreferences {
  if (currentScope() === REMOTE_PREFERENCES_PENDING_SCOPE) return defaultPreferences();
  return loadPreferences();
}

/**
 * 显式更新本地偏好（设置页 / 看板顶栏 / 详情快捷字号共用）。
 * - pending（主机未确认）：只更新本次会话内存，不写记录、不写旧镜像；
 * - host scope：只写本主机专属记录（旧 key 仅作兼容镜像）；
 * - 旧 origin/测试 scope：保留 T07 兼容路径。
 */
export function updateRemotePreferences(
  patch: Partial<Omit<RemotePreferences, "version">>
): RemotePreferences {
  const textSize = isRemoteTextSize(patch.textSize)
    ? patch.textSize
    : isRemoteFontScale(patch.fontScale)
      ? textSizeFromFontScale(patch.fontScale)
      : undefined;
  if (patch.theme !== undefined || textSize !== undefined || patch.uiScale !== undefined) {
    updateRemoteAppearance({
      ...(isRemoteTheme(patch.theme) ? { theme: patch.theme } : {}),
      ...(textSize !== undefined ? { textSize } : {}),
      ...(isRemoteUiScale(patch.uiScale) ? { uiScale: patch.uiScale } : {}),
    });
  }
  const current = currentRemotePreferences();
  const next: RemotePreferences = {
    ...current,
    ...readingPreferences(patch, current),
    sound: typeof patch.sound === "boolean" ? patch.sound : current.sound,
    attachmentEntry:
      typeof patch.attachmentEntry === "boolean" ? patch.attachmentEntry : current.attachmentEntry,
  };
  if (samePreferences(current, next)) return current;

  const scope = currentScope();
  if (scope === REMOTE_PREFERENCES_PENDING_SCOPE) {
    // 中性 pending：只进内存；切换 scope（主机确认/再失效）即自然丢弃
    snapshot = next;
    snapshotScope = scope;
    memoryOverride = next;
    memoryOverrideScope = scope;
    notify();
    return next;
  }
  snapshot = next;
  snapshotScope = scope;
  // 辅助偏好写盘只保留**此前已存**的外观字段；不得把当前未保存草稿
  // 顺带写进可跨刷新恢复的浏览器记录。next 仍供本页内存与调用方使用。
  const stored = loadPreferences();
  const storedRecord: RemotePreferences = {
    ...stored,
    sound: next.sound,
    attachmentEntry: next.attachmentEntry,
    ...readingPreferences(next),
  };
  let persisted = false;
  try {
    localStorage.setItem(remotePreferencesKey(scope), JSON.stringify(storedRecord));
    persisted = true;
  } catch {
    // 写失败：内存态仍生效（本次会话可继续切换，刷新后回落旧值/默认）
  }
  if (persisted) {
    memoryOverride = null;
    memoryOverrideScope = null;
  } else {
    memoryOverride = next;
    memoryOverrideScope = scope;
  }
  try {
    if (patch.sound !== undefined) {
      localStorage.setItem(LEGACY_SOUND_KEY, next.sound ? "on" : "off");
    }
    // 首次写入任一字段（含仅字号）即把旧 key 归属到当前 scope：迁移来的
    // theme/sound 初值随本次记录一起归属于本主机，下一主机不得再继承。
    // 已被其他 scope 认领时不抢占。
    const legacyOwner = localStorage.getItem(LEGACY_OWNER_KEY);
    if (legacyOwner === null || legacyOwner === scope) {
      localStorage.setItem(LEGACY_OWNER_KEY, scope);
    }
  } catch {
    // 兼容镜像失败不影响新记录（新记录已成功时仍是权威）
  }
  notify();
  return next;
}
