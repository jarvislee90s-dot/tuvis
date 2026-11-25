// T07：远程浏览器本地偏好的唯一权威记录。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §3.3 / §11：主题、内容字号、提示音属于**当前浏览器**的个人偏好，按已配对主机
// （origin）隔离；桌面下发的 remote_ui_config 不因手机操作改变。
//
// 记录形状有意保持最小且可版本化：
//   { version: 1, theme: "light"|"dark", fontScale: 0.5|0.75|1|1.25, sound: boolean }
//
// 兼容策略（用户既有值不丢）：
// - 新记录不存在或损坏 → 读取旧 key `tuvis-theme` / `mam-mobile-sound` 作为初值；
// - 首次写入（任一控件）落成完整新记录，此后新记录为权威——旧 key 只作镜像，
//   不再参与读取；
// - localStorage 读取/写入抛错（隐私模式 / 配额）时降级：读按默认值，写保留
//   本次会话内存态（与既有 theme/sound 容错同口径）。
//
// 订阅模型直接服务 useSyncExternalStore：getSnapshot 必须引用稳定，因此模块缓存
// 当前值，仅在字段真的变化时换引用；通知只由显式用户动作（updateRemotePreferences）
// 或测试注入 scope 触发，不做轮询。

export const REMOTE_FONT_SCALES = [0.5, 0.75, 1, 1.25] as const;

export type RemoteFontScale = (typeof REMOTE_FONT_SCALES)[number];
export type RemoteTheme = "light" | "dark";

export interface RemotePreferences {
  version: 1;
  theme: RemoteTheme;
  fontScale: RemoteFontScale;
  sound: boolean;
}

const VERSION = 1 as const;
/** 新记录 key 前缀：完整 key = 前缀 + 配对主机 origin（不同主机绝不共享） */
const KEY_PREFIX = "tuvis.mobile.remote-prefs.v1:";
/** 旧版持久化 key：仅用于迁移与兼容镜像（mobile.html 防闪脚本仍读 tuvis-theme） */
const LEGACY_THEME_KEY = "tuvis-theme";
const LEGACY_SOUND_KEY = "mam-mobile-sound";
/** 旧 key 最近一次被哪个 scope 镜像写入：避免另一主机的空记录把旧 key 当成自己的初值
 *  （用户既有值只迁移给「最先使用偏好」的那台主机；不同 scope 永不共享值）。 */
const LEGACY_OWNER_KEY = "tuvis.mobile.remote-prefs.v1:legacy-owner";

/** 测试/宿主注入 scope；null = 使用 window.location.origin */
let scopeOverride: string | null = null;
let snapshot: RemotePreferences | null = null;
let snapshotScope: string | null = null;
/** 写入失败时的内存权威值（仅当前 scope）：本次会话仍可继续切换 */
let memoryOverride: RemotePreferences | null = null;
let memoryOverrideScope: string | null = null;
const listeners = new Set<() => void>();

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

/**
 * 注入偏好 scope（测试用；生产恒用 window.location.origin）。
 * 同时清空模块快照与内存降级值——scope 切换后不得复用上一主机的值。
 */
export function setRemotePreferencesScope(scope: string | null): void {
  scopeOverride = scope;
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

function isRemoteTheme(value: unknown): value is RemoteTheme {
  return value === "light" || value === "dark";
}

/** 字号白名单校验（方向键/旧数据都可能带来非档位值，不猜） */
export function isRemoteFontScale(value: unknown): value is RemoteFontScale {
  return typeof value === "number" && (REMOTE_FONT_SCALES as readonly number[]).includes(value);
}

function parseRecord(raw: string): RemotePreferences | null {
  try {
    const value = JSON.parse(raw) as Partial<RemotePreferences>;
    if (value.version !== VERSION) return null;
    if (!isRemoteTheme(value.theme)) return null;
    if (!isRemoteFontScale(value.fontScale)) return null;
    if (typeof value.sound !== "boolean") return null;
    return {
      version: VERSION,
      theme: value.theme,
      fontScale: value.fontScale,
      sound: value.sound,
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

/** 计算当前 scope 的生效值：新记录 → 旧 key 迁移 → 默认值 */
function loadPreferences(): RemotePreferences {
  const scope = currentScope();
  try {
    const raw = localStorage.getItem(remotePreferencesKey(scope));
    if (raw !== null) {
      const parsed = parseRecord(raw);
      if (parsed !== null) return parsed;
    }
  } catch {
    // 读取不可用：继续走迁移/默认分支（迁移读取也会各自容错）
  }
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
    fontScale: 1,
    sound: legacy.sound ?? true,
  };
}

function samePreferences(a: RemotePreferences, b: RemotePreferences): boolean {
  return (
    a.version === b.version &&
    a.theme === b.theme &&
    a.fontScale === b.fontScale &&
    a.sound === b.sound
  );
}

function notify(): void {
  for (const listener of [...listeners]) listener();
}

/** 当前生效偏好（getSnapshot）：引用稳定，字段不变时返回同一对象 */
export function currentRemotePreferences(): RemotePreferences {
  const scope = currentScope();
  if (memoryOverride !== null && memoryOverrideScope === scope) return memoryOverride;
  const next = loadPreferences();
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
  return () => {
    listeners.delete(listener);
  };
}

/** 读「持久化可见」的偏好（忽略写入失败时的会话内存降级值）。
 *  仅用于启动时推导初始主题：此刻应还原到用户真正保存的状态，而不是上一次
 *  失败写入留下的临时值。 */
export function persistedRemotePreferences(): RemotePreferences {
  return loadPreferences();
}

/**
 * 显式更新本地偏好（设置页 / 看板顶栏 / 详情快捷字号共用）。
 * 只写当前 scope 的新记录；旧 key 仅作兼容镜像（主题给防闪脚本、声音给旧版本）。
 */
export function updateRemotePreferences(
  patch: Partial<Omit<RemotePreferences, "version">>
): RemotePreferences {
  const current = currentRemotePreferences();
  const next: RemotePreferences = {
    version: VERSION,
    theme: isRemoteTheme(patch.theme) ? patch.theme : current.theme,
    fontScale: isRemoteFontScale(patch.fontScale) ? patch.fontScale : current.fontScale,
    sound: typeof patch.sound === "boolean" ? patch.sound : current.sound,
  };
  if (samePreferences(current, next)) return current;

  const scope = currentScope();
  snapshot = next;
  snapshotScope = scope;
  let persisted = false;
  try {
    localStorage.setItem(remotePreferencesKey(scope), JSON.stringify(next));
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
    if (patch.theme !== undefined) localStorage.setItem(LEGACY_THEME_KEY, next.theme);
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
