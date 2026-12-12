// S5：远程外观的唯一本页内存状态。
// 不写 localStorage/sessionStorage，不广播；只有显式保存成功才推进 saved 基线。

export const REMOTE_FONT_SCALES = [0.5, 0.75, 1, 1.25] as const;
export type RemoteFontScale = (typeof REMOTE_FONT_SCALES)[number];
export const REMOTE_TEXT_SIZES = ["small", "compact", "standard", "large"] as const;
export type RemoteTextSize = (typeof REMOTE_TEXT_SIZES)[number];
export const REMOTE_UI_SCALES = [90, 100, 110, 125] as const;
export type RemoteUiScale = (typeof REMOTE_UI_SCALES)[number];
export type RemoteAppearanceTheme = "light" | "dark" | "system";
export type DaySkin = "lpaper" | "lpure" | "lmist";
export type NightSkin = "npaper" | "npure" | "ndeep";
export type UiFont = "std" | "term" | "round" | "serif";
export type UiRadius = 8 | 12 | 18 | 22;
export type UiAccent = "edge" | "top" | "tint" | "none";

export interface RemoteAppearanceSnapshot {
  theme: RemoteAppearanceTheme;
  textSize: RemoteTextSize;
  uiScale: RemoteUiScale;
  daySkin: DaySkin;
  nightSkin: NightSkin;
  font: UiFont;
  radius: UiRadius;
  accent: UiAccent;
}

export type RemoteAppearanceField = keyof RemoteAppearanceSnapshot;
const REMOTE_APPEARANCE_FIELDS: readonly RemoteAppearanceField[] = [
  "theme",
  "textSize",
  "uiScale",
  "daySkin",
  "nightSkin",
  "font",
  "radius",
  "accent",
];

export type RemoteAppearanceSaveState = "idle" | "dirty" | "saving" | "saved" | "error" | "unknown";

export interface RemoteAppearanceState {
  readonly draft: RemoteAppearanceSnapshot;
  readonly saved: RemoteAppearanceSnapshot;
  readonly saveState: RemoteAppearanceSaveState;
  readonly revision: number;
}

export const DEFAULT_REMOTE_APPEARANCE: RemoteAppearanceSnapshot = {
  theme: "system",
  textSize: "standard",
  uiScale: 100,
  daySkin: "lpaper",
  nightSkin: "npaper",
  font: "std",
  radius: 12,
  accent: "edge",
};

export const REMOTE_TEXT_SIZE_SCALE: Record<RemoteTextSize, RemoteFontScale> = {
  small: 0.5,
  compact: 0.75,
  standard: 1,
  large: 1.25,
};

export function fontScaleFromTextSize(size: RemoteTextSize): RemoteFontScale {
  return REMOTE_TEXT_SIZE_SCALE[size] ?? 1;
}

export function textSizeFromFontScale(scale: RemoteFontScale): RemoteTextSize {
  const index = REMOTE_FONT_SCALES.indexOf(scale);
  return REMOTE_TEXT_SIZES[index] ?? "standard";
}

export function isRemoteTextSize(value: unknown): value is RemoteTextSize {
  return typeof value === "string" && (REMOTE_TEXT_SIZES as readonly string[]).includes(value);
}

export function isRemoteUiScale(value: unknown): value is RemoteUiScale {
  return typeof value === "number" && (REMOTE_UI_SCALES as readonly number[]).includes(value);
}

export function isRemoteFontScale(value: unknown): value is RemoteFontScale {
  return typeof value === "number" && (REMOTE_FONT_SCALES as readonly number[]).includes(value);
}

export function isRemoteAppearanceTheme(value: unknown): value is RemoteAppearanceTheme {
  return value === "light" || value === "dark" || value === "system";
}

export function sameRemoteAppearance(
  a: RemoteAppearanceSnapshot,
  b: RemoteAppearanceSnapshot
): boolean {
  return (
    a.theme === b.theme &&
    a.textSize === b.textSize &&
    a.uiScale === b.uiScale &&
    a.daySkin === b.daySkin &&
    a.nightSkin === b.nightSkin &&
    a.font === b.font &&
    a.radius === b.radius &&
    a.accent === b.accent
  );
}

function isSkin(value: unknown, values: readonly string[]): boolean {
  return typeof value === "string" && values.includes(value);
}

/** 服务端/调用方边界共用完整白名单；缺字段与额外类型漂移均拒绝。 */
export function parseRemoteAppearance(value: unknown): RemoteAppearanceSnapshot | null {
  if (typeof value !== "object" || value === null) return null;
  const v = value as Record<string, unknown>;
  if (
    !isRemoteAppearanceTheme(v.theme) ||
    !isRemoteTextSize(v.textSize) ||
    !isRemoteUiScale(v.uiScale) ||
    !isSkin(v.daySkin, ["lpaper", "lpure", "lmist"]) ||
    !isSkin(v.nightSkin, ["npaper", "npure", "ndeep"]) ||
    !isSkin(v.font, ["std", "term", "round", "serif"]) ||
    typeof v.radius !== "number" ||
    ![8, 12, 18, 22].includes(v.radius) ||
    !isSkin(v.accent, ["edge", "top", "tint", "none"])
  ) {
    return null;
  }
  return {
    theme: v.theme,
    textSize: v.textSize,
    uiScale: v.uiScale,
    daySkin: v.daySkin as DaySkin,
    nightSkin: v.nightSkin as NightSkin,
    font: v.font as UiFont,
    radius: v.radius as UiRadius,
    accent: v.accent as UiAccent,
  };
}

let scope = "pending";
let draft = { ...DEFAULT_REMOTE_APPEARANCE };
let saved = { ...DEFAULT_REMOTE_APPEARANCE };
let hostSnapshotReady = false;
let editedFields: RemoteAppearanceField[] = [];
let saveState: RemoteAppearanceSaveState = "idle";
let revision = 0;
// 仅随作用域切换、草稿编辑、主机读回或保存状态机变更递增；系统明暗刷新不递增。
let mutationVersion = 0;
// 与 publish 的通用 revision 分开记录：保存/系统明暗刷新不算一次后改。
let lastEditRevision = 0;
let saveSequence = 0;
let activeSave = 0;
let saveInFlight = false;
let stateSnapshot: RemoteAppearanceState = { draft, saved, saveState, revision };
const listeners = new Set<() => void>();

function publish(): void {
  revision += 1;
  stateSnapshot = { draft, saved, saveState, revision };
  for (const listener of [...listeners]) listener();
}

export function currentRemoteAppearanceMutationVersion(): number {
  return mutationVersion;
}

export function subscribeRemoteAppearance(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function currentRemoteAppearanceState(): RemoteAppearanceState {
  return stateSnapshot;
}

export function currentRemoteAppearance(): RemoteAppearanceSnapshot {
  return draft;
}

export function currentSavedRemoteAppearance(): RemoteAppearanceSnapshot {
  return saved;
}

export function currentRemoteAppearanceScope(): string {
  return scope;
}

export function remoteAppearanceIsDirty(): boolean {
  return !sameRemoteAppearance(draft, saved);
}

function changedRemoteAppearanceFields(
  next: RemoteAppearanceSnapshot,
  base: RemoteAppearanceSnapshot
): RemoteAppearanceField[] {
  return REMOTE_APPEARANCE_FIELDS.filter((field) => next[field] !== base[field]);
}

function sameEditedFields(
  response: RemoteAppearanceSnapshot,
  ticket: RemoteAppearanceSaveTicket
): boolean {
  return ticket.editedFields.every((field) => response[field] === ticket.snapshot[field]);
}

/** 主机/配对作用域变化必须同时丢弃旧草稿与旧已存基线。 */
export function setRemoteAppearanceScope(nextScope: string): void {
  if (scope === nextScope) return;
  scope = nextScope;
  activeSave = ++saveSequence;
  saveInFlight = false;
  draft = { ...DEFAULT_REMOTE_APPEARANCE };
  saved = { ...DEFAULT_REMOTE_APPEARANCE };
  hostSnapshotReady = false;
  editedFields = [];
  saveState = "idle";
  mutationVersion += 1;
  lastEditRevision = revision + 1;
  publish();
}

/** 本页编辑只改内存；mutationVersion 用于拒绝编辑前发起的迟到读回。 */
export function updateRemoteAppearance(patch: Partial<RemoteAppearanceSnapshot>): void {
  const merged = { ...draft, ...patch };
  const next = parseRemoteAppearance(merged);
  if (next === null || sameRemoteAppearance(next, draft)) return;
  draft = next;
  editedFields = changedRemoteAppearanceFields(draft, saved);
  mutationVersion += 1;
  lastEditRevision = revision + 1;
  // 在途保存与草稿脏态是两个事实：编辑/回退不得提前解除 saving 或放行第二笔 PUT。
  if (!saveInFlight && saveState !== "unknown") {
    saveState = remoteAppearanceIsDirty() ? "dirty" : "saved";
  }
  publish();
}

/** 仅接收仍属于当前变更代际的宿主机快照；系统明暗刷新不阻断初读，编辑/保存后的迟到读回不覆盖草稿。 */
export function receiveRemoteAppearance(
  snapshot: RemoteAppearanceSnapshot,
  expectedMutationVersion?: number
): boolean {
  if (expectedMutationVersion !== undefined && expectedMutationVersion !== mutationVersion) {
    return false;
  }
  const valid = parseRemoteAppearance(snapshot);
  if (valid === null) return false;
  saved = { ...valid };
  draft = { ...valid };
  hostSnapshotReady = true;
  editedFields = [];
  saveState = "saved";
  activeSave = ++saveSequence;
  saveInFlight = false;
  mutationVersion += 1;
  lastEditRevision = revision + 1;
  publish();
  return true;
}

/** 保存结果未知时，用户主动只读核对原主机：绑定当前 unknown 代际，更新基线且仅保留用户实际编辑字段，不自动重投。 */
export function reconcileRemoteAppearanceFromHost(
  snapshot: RemoteAppearanceSnapshot,
  expectedScope?: string,
  expectedMutationVersion?: number
): boolean {
  if (expectedScope !== undefined && expectedScope !== scope) return false;
  if (saveInFlight || saveState !== "unknown") return false;
  if (expectedMutationVersion !== undefined && expectedMutationVersion !== mutationVersion) {
    return false;
  }
  const valid = parseRemoteAppearance(snapshot);
  if (valid === null) return false;
  if (!hostSnapshotReady) {
    // 初读前发生未知保存：以主机读回为底，仅叠加用户在本页实际编辑过的字段，避免默认值覆盖主机未改字段。
    const mergedDraft = { ...valid };
    for (const field of editedFields) {
      Object.assign(mergedDraft, { [field]: draft[field] });
    }
    draft = mergedDraft;
  }
  saved = { ...valid };
  hostSnapshotReady = true;
  editedFields = changedRemoteAppearanceFields(draft, saved);
  saveState = remoteAppearanceIsDirty() ? "dirty" : "saved";
  mutationVersion += 1;
  publish();
  return true;
}

export interface RemoteAppearanceSaveTicket {
  id: number;
  scope: string;
  revision: number;
  baseKnown: boolean;
  editedFields: readonly RemoteAppearanceField[];
  snapshot: RemoteAppearanceSnapshot;
}

export function beginRemoteAppearanceSave(): RemoteAppearanceSaveTicket | null {
  if (saveInFlight || saveState === "unknown") return null;
  const ticket: RemoteAppearanceSaveTicket = {
    id: ++saveSequence,
    scope,
    revision,
    baseKnown: hostSnapshotReady,
    editedFields: [...editedFields],
    snapshot: { ...draft },
  };
  activeSave = ticket.id;
  saveInFlight = true;
  saveState = "saving";
  mutationVersion += 1;
  publish();
  return ticket;
}

/** 成功推进服务端返回的完整基线；初读前的未知基线只核对本次编辑字段。 */
export function finishRemoteAppearanceSave(
  ticket: RemoteAppearanceSaveTicket,
  result: "saved" | "error" | "unknown",
  response?: RemoteAppearanceSnapshot
): boolean {
  if (ticket.id !== activeSave || ticket.scope !== scope) return false;
  saveInFlight = false;
  let settled = result;
  if (result === "saved") {
    const returned = parseRemoteAppearance(response ?? ticket.snapshot);
    const matches =
      returned !== null &&
      (ticket.baseKnown
        ? sameRemoteAppearance(returned, ticket.snapshot)
        : sameEditedFields(returned, ticket));
    if (returned === null || !matches) {
      settled = "unknown";
    } else {
      const hasLaterEdits = lastEditRevision > ticket.revision;
      saved = { ...returned };
      hostSnapshotReady = true;
      if (hasLaterEdits) {
        // 完整回执补全初读前未知的字段，只覆盖点击后没有再次修改的草稿字段。
        const mergedDraft = { ...returned };
        for (const field of REMOTE_APPEARANCE_FIELDS) {
          if (draft[field] !== ticket.snapshot[field]) {
            Object.assign(mergedDraft, { [field]: draft[field] });
          }
        }
        draft = mergedDraft;
      } else {
        draft = { ...returned };
      }
      editedFields = changedRemoteAppearanceFields(draft, saved);
    }
  }
  saveState = settled === "saved" ? (remoteAppearanceIsDirty() ? "dirty" : "saved") : settled;
  mutationVersion += 1;
  publish();
  return true;
}

/** 系统明暗环境变化：不改主机草稿/已存值，也不递增 mutationVersion，只让本页订阅者重算生效模式。 */
export function refreshRemoteAppearanceEnvironment(): void {
  publish();
}

/** 测试重置等价于页面刷新：所有未保存内容只存在于本页内存，随之消失。 */
export function resetRemoteAppearanceForTests(): void {
  scope = "pending";
  activeSave = ++saveSequence;
  saveInFlight = false;
  draft = { ...DEFAULT_REMOTE_APPEARANCE };
  saved = { ...DEFAULT_REMOTE_APPEARANCE };
  hostSnapshotReady = false;
  editedFields = [];
  saveState = "idle";
  mutationVersion += 1;
  lastEditRevision = revision + 1;
  publish();
}
