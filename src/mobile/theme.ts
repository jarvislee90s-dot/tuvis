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

const UI_KEY = "mam-ui-config";
const PENDING_UI_CONFIG_SCOPE = "pending";

/** 非主机的旧测试/兼容 scope 沿用原 key；真实 origin|hostId 使用独立槽位。 */
function currentUiConfigScope(): string {
  return isRemotePreferencesPending() ? PENDING_UI_CONFIG_SCOPE : remotePreferencesKey();
}

function mirrorKeyForScope(scope: string): string | null {
  if (scope === PENDING_UI_CONFIG_SCOPE) return null;
  return scope.includes("|") ? `${UI_KEY}:v2:${scope}` : UI_KEY;
}

/** 配置来源：host = 本会话服务器下发；mirror = 最近收到/镜像配置；default = 无配置 */
export type UiConfigSource = "host" | "mirror" | "default";

// 当前生效配置（null = 无配置 → data 属性缺省 = mobile.css 默认纸感对/标准/12px）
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

/** 测试隔离：清空模块内 active 配置与来源（生产不调用；DOM data 属性由调用方自理） */
export function resetUiConfigForTests(): void {
  activeUiConfig = null;
  activeUiConfigSource = "default";
  activeUiConfigScope = null;
  notifyUiConfigChange();
}

/** 按当前日夜模式把配置写到 documentElement 的 data 属性。日夜切换（toggleTheme）
 *  后必须重跑——白天/夜间用的是配置里的两张不同皮肤表 */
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
function readSavedUiConfig(): UiConfig | null {
  try {
    const scope = activeUiConfigScope ?? currentUiConfigScope();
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
    return null; // 隐私模式/坏 JSON：与主题同口径，按「无镜像」处理
  }
}

/** scope 切换时先隔离 active 状态；只允许读取新 scope 自己的镜像。 */
function syncUiConfigScope(): void {
  const nextScope = currentUiConfigScope();
  if (activeUiConfigScope === nextScope) return;
  activeUiConfigScope = nextScope;
  activeUiConfig = null;
  activeUiConfigSource = "default";
  const saved = readSavedUiConfig();
  if (saved) {
    activeUiConfig = saved;
    activeUiConfigSource = "mirror";
  }
  notifyUiConfigChange();
}

/** 应用配置（服务器值或镜像）：写镜像 + 记 active + 按当前模式设属性。幂等。
 *  cfg=null（服务器 403/失败回退口径）：**不闪变不假清**——若本会话已应用过
 *  host/mirror 配置，保留同一 active 配置并把来源降为 mirror（屏幕继续用镜像
 *  皮肤，设置页也如实显示「使用最近收到的设置」）；只有从未取得任何配置时才落
 *  default。DOM data 属性一律保持现状。
 *  T07：内部区分来源（host / mirror），公开 applyUiConfig 语义不变（服务器值 = host）。 */
function applyUiConfigInternal(cfg: UiConfig | null, source: UiConfigSource): void {
  syncUiConfigScope();
  if (!cfg) {
    activeUiConfigSource = activeUiConfig !== null ? "mirror" : "default";
    notifyUiConfigChange();
    return;
  }
  activeUiConfig = cfg;
  activeUiConfigSource = source;
  try {
    const key = mirrorKeyForScope(currentUiConfigScope());
    if (key !== null) localStorage.setItem(key, JSON.stringify(cfg));
  } catch {
    // 隐私模式/配额：持久化放弃，本会话仍生效（与主题 toggle 同口径）
  }
  applyUiAttrs(document.documentElement.classList.contains("dark"));
  notifyUiConfigChange();
}

/** 应用配置（服务器下发）：语义与旧版一致（写镜像 + 记 active + 按模式设属性） */
export function applyUiConfig(cfg: UiConfig | null): void {
  applyUiConfigInternal(cfg, "host");
}

/** 初始应用：mobile.html 防闪脚本已按镜像先行（首帧前）；此处为权威应用点
 *  （与 applyInitialTheme 同刻执行），随后 main 流程用服务器值覆写 */
export function applyInitialUiConfig(): void {
  syncUiConfigScope();
  // applyInitialTheme 可能已同步过同一 scope；镜像在其后写入时，初始化仍需读取。
  // 只把实际存在的镜像标为 mirror；缺失时保持 active/null 与 default，不冒充主机下发。
  const saved = readSavedUiConfig();
  if (saved) {
    applyUiConfigInternal(saved, "mirror");
    return;
  }
  applyUiAttrs(document.documentElement.classList.contains("dark"));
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
