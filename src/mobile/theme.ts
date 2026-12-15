// 远程主题应用与 S5 外观草稿的 DOM 接线。
// 持久化权威在配对主机；本文件不再读写浏览器外观镜像或标签页覆盖层。

import {
  currentRemoteAppearance,
  currentRemoteAppearanceScope,
  currentRemoteAppearanceState,
  currentSavedRemoteAppearance,
  fontScaleFromTextSize,
  receiveRemoteAppearance,
  refreshRemoteAppearanceEnvironment,
  remoteAppearanceIsDirty,
  resetRemoteAppearanceForTests,
  sameRemoteAppearance,
  subscribeRemoteAppearance,
  textSizeFromFontScale,
  updateRemoteAppearance,
  type DaySkin,
  type NightSkin,
  type RemoteAppearanceSnapshot,
  type UiAccent,
  type UiFont,
  type UiRadius,
} from "./remote-appearance";

export {
  REMOTE_FONT_SCALES,
  REMOTE_TEXT_SIZES,
  REMOTE_UI_SCALES,
  fontScaleFromTextSize,
  textSizeFromFontScale,
} from "./remote-appearance";
export type {
  DaySkin,
  NightSkin,
  RemoteAppearanceTheme,
  RemoteFontScale,
  RemoteTextSize,
  RemoteUiScale,
  UiAccent,
  UiFont,
  UiRadius,
} from "./remote-appearance";

export type Theme = "light" | "dark";

export interface UiConfig {
  daySkin: string;
  nightSkin: string;
  font: string;
  radius: number;
  accent: string;
}

export const DAY_SKINS = ["lpaper", "lpure", "lmist"] as const;
export const NIGHT_SKINS = ["npaper", "npure", "ndeep"] as const;
export const PRODUCTION_SKINS: readonly (DaySkin | NightSkin)[] = [...DAY_SKINS, ...NIGHT_SKINS];
export const UI_FONTS = ["std", "term", "round", "serif"] as const;
export const UI_RADII = [8, 12, 18, 22] as const;
export const UI_ACCENTS = ["edge", "top", "tint", "none"] as const;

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

export const DEFAULT_UI_CONFIG: UiConfig = {
  daySkin: "lpaper",
  nightSkin: "npaper",
  font: "std",
  radius: 12,
  accent: "edge",
};

function prefersLight(): boolean {
  try {
    return window.matchMedia("(prefers-color-scheme: light)").matches;
  } catch {
    return false;
  }
}

export function resolveRemoteTheme(snapshot = currentRemoteAppearance()): Theme {
  if (snapshot.theme === "system") return prefersLight() ? "light" : "dark";
  return snapshot.theme;
}

export function getInitialTheme(): Theme {
  return resolveRemoteTheme();
}

function applyUiAttrs(dark: boolean): void {
  const cfg = currentRemoteAppearance();
  const el = document.documentElement;
  el.dataset.skin = dark ? cfg.nightSkin : cfg.daySkin;
  el.dataset.fontTheme = cfg.font;
  el.dataset.radius = String(cfg.radius);
  el.dataset.accent = cfg.accent;
}

/** 把当前草稿应用到 DOM；不落盘、不推进 saved 基线。 */
export function applyRemoteTheme(theme: Theme = resolveRemoteTheme()): Theme {
  const dark = theme === "dark";
  document.documentElement.classList.toggle("dark", dark);
  applyUiAttrs(dark);
  return theme;
}

export function applyInitialTheme(theme: Theme = getInitialTheme()): void {
  applyRemoteTheme(theme);
}

/** 跟随系统档下监听真实 OS 明暗变化；显式日／夜选择不受影响。 */
export function startRemoteSystemThemeSync(): () => void {
  try {
    const media = window.matchMedia("(prefers-color-scheme: light)");
    const onChange = () => {
      if (currentRemoteAppearance().theme === "system") refreshRemoteAppearanceEnvironment();
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
      return () => media.removeEventListener("change", onChange);
    }
    media.addListener(onChange);
    return () => media.removeListener(onChange);
  } catch {
    return () => {};
  }
}

export type UiConfigSource = "host" | "mirror" | "default";
let source: UiConfigSource = "default";
let revision = 0;
const listeners = new Set<() => void>();

function notify(): void {
  revision += 1;
  for (const listener of [...listeners]) listener();
}

let appearanceScope = currentRemoteAppearanceScope();
subscribeRemoteAppearance(() => {
  const nextScope = currentRemoteAppearanceScope();
  if (nextScope !== appearanceScope) {
    appearanceScope = nextScope;
    source = "default";
  }
  applyRemoteTheme();
  notify();
});

export function subscribeUiConfig(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function currentUiConfigRevision(): number {
  return revision;
}

export function resetUiConfigForTests(): void {
  source = "default";
  resetRemoteAppearanceForTests();
}

/** 兼容原桌面皮肤读取调用：完整快照由 ui-config-sync 接收，旧五字段只作初值。 */
export function applyUiConfig(cfg: UiConfig | null): void {
  if (cfg === null) {
    source = source === "host" ? "mirror" : "default";
    notify();
    return;
  }
  const current = currentRemoteAppearance();
  const next: RemoteAppearanceSnapshot = {
    ...current,
    daySkin: cfg.daySkin as DaySkin,
    nightSkin: cfg.nightSkin as NightSkin,
    font: cfg.font as UiFont,
    radius: cfg.radius as UiRadius,
    accent: cfg.accent as UiAccent,
  };
  // 旧五字段读回同样不得冲掉本页后选内容；完整同步另有 revision 防乱序。
  if (!remoteAppearanceIsDirty() && receiveRemoteAppearance(next)) source = "host";
  notify();
}

/** 旧调用名保留为「编辑本页皮肤草稿」；返回的 persisted 表示内存更新已接受。 */
export function applyUserUiConfig(patch: Partial<UiConfig>): { persisted: boolean } {
  updateRemoteAppearance(patch as Partial<RemoteAppearanceSnapshot>);
  return { persisted: true };
}

export function clearUserUiConfig(): { persisted: boolean } {
  const saved = currentSavedRemoteAppearance();
  updateRemoteAppearance({
    daySkin: saved.daySkin,
    nightSkin: saved.nightSkin,
    font: saved.font,
    radius: saved.radius,
    accent: saved.accent,
  });
  return { persisted: true };
}

export function currentUiConfig(): UiConfig | null {
  const cfg = currentRemoteAppearance();
  return {
    daySkin: cfg.daySkin,
    nightSkin: cfg.nightSkin,
    font: cfg.font,
    radius: cfg.radius,
    accent: cfg.accent,
  };
}

export function currentUiConfigSource(): UiConfigSource {
  return source;
}

export function currentUiConfigIsUserSet(): boolean {
  const draft = currentRemoteAppearance();
  const saved = currentSavedRemoteAppearance();
  return !sameRemoteAppearance(
    { ...saved, theme: draft.theme, textSize: draft.textSize, uiScale: draft.uiScale },
    draft
  );
}

export function currentUiConfigSaveFailed(): boolean {
  const state = currentRemoteAppearanceState().saveState;
  return state === "error" || state === "unknown";
}

export function currentUiConfigClearFailed(): boolean {
  return false;
}

export function applyInitialUiConfig(): void {
  applyRemoteTheme();
}

export function currentAccent(): string {
  return currentRemoteAppearance().accent;
}

/** 快捷主题按钮同样只改本页草稿；主机保存只发生在设置页的显式保存按钮。 */
export function applyTheme(theme: Theme): Theme {
  updateRemoteAppearance({ theme });
  applyRemoteTheme(theme);
  return theme;
}

export function toggleTheme(): Theme {
  const next: Theme = document.documentElement.classList.contains("dark") ? "light" : "dark";
  return applyTheme(next);
}

// 保持旧偏好调用方可在迁移期从同一映射导出。
export { fontScaleFromTextSize as fontScaleForTextSize, textSizeFromFontScale as textSizeForScale };
