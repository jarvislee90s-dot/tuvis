// T05：工作区选择、草稿与阅读状态的分离。
//
// 远程 Web 的一个「配对主机」内，会话详情可能因返回看板 / 切换会话而卸载。草稿、
// 阅读锚点、预览目标与文件筛选属于**会话**，不属于某个展示宿主；布局（T06）只改变
// 这些状态的呈现位置。故这里提供一个纯数据层 + 极薄订阅 store：
//
// - key = `<主机 scope>|<agentType>:<id>`（sessionIdentityKey 同口径，跨工具 id 撞车不会串）
// - 状态全部可序列化（preview 不含 DOM/React 对象），本任务只保存在内存里，
//   不做 localStorage 跨刷新持久化
// - get 返回稳定快照（useSyncExternalStore 前提）；update 不可变、按 key 通知，
//   A 的写入不会改变或唤醒 B
//
// 预览目标失效校验也放在这里（纯函数）：文件/子 agent 名单变化后，调用方拿当前
// 名单验证存下来的目标；目标不存在 → 回到文件列表并带 stale 原因，绝不让无效目标
// 继续指向已不存在的文件。
import { sessionIdentityKey } from "./board-logic";
import type { Session } from "@/types/session";

/** 预览布局三态（与 PreviewModeSwitcher 的 PreviewMode 同构；此处独立声明避免
 *  数据层依赖 UI 组件，两者由类型检查保持一致） */
export type WorkspacePreviewMode = "split" | "split-h" | "fullscreen";

/** 预览 sheet 内选中态（可序列化）：none = 看板态；file/subagent = 二级内容 */
export type WorkspacePreviewOpen =
  { kind: "none" } | { kind: "file"; path: string } | { kind: "subagent"; id: string };

/** 预览区可持久化的最小状态（SessionDetail.PreviewState 的同形物）：
 *  - sheet：当前看板（文件 / 子 Agent）；
 *  - open：sheet 内选中态；
 *  - mode：布局（分屏 / 全屏）；
 *  - backToList：open 项来源（从看板进入 → 内容页头显示返回按钮）；
 *  - openSeq：显式打开计数（FilePreview 刷新键；数字，保留跨挂载语义）。 */
export interface SerializablePreview {
  sheet: "files" | "subagents";
  open: WorkspacePreviewOpen;
  mode: WorkspacePreviewMode;
  backToList: boolean;
  openSeq: number;
}

/** 单个会话的工作区状态（按 workspaceKey 存取） */
export interface WorkspaceState {
  /** 输入框草稿（MessageComposer / ZcodeControlPanel 共用同一字段） */
  draft: string;
  /** 草稿版本（F04）：每次草稿**实际变化** +1（含条件清空）。发送时冻结提交
   *  版本，回执到达时由 store 按 key 现读比对——只有版本仍相等（= 用户没在
   *  等待期间/卸载重挂后输入新内容）才允许清空。旧 composer 卸载后迟到回执
   *  不依赖任何组件内 ref，版本门写在共享 store 里跨挂载生效。 */
  draftVersion: number;
  /** 消息区滚动位置（px）；followBottom=false 时返回会话按此恢复阅读锚点 */
  scrollTop: number;
  /** 离开/刷新前是否贴底；true = 返回时仍跟随最新消息 */
  followBottom: boolean;
  /** 预览目标；null = 预览未打开 */
  preview: SerializablePreview | null;
  /** 是否已由本会话决定过预览开合：false = 首次进入按方向给默认布局；
   *  true = 即使 preview 为 null 也尊重「用户关掉了预览」。 */
  previewInitialized: boolean;
  /** 文件面板追溯档位（200 / 500 / 1000） */
  fileScope: number;
  /** 竖屏（split）文件区占比 */
  fileRatioV: number;
  /** 横屏（split-h）文件区占比 */
  fileRatioH: number;
}

/** 文件面板默认追溯档位（与详情页默认 limit 同标尺） */
export const WORKSPACE_DEFAULT_FILE_SCOPE = 200;
/** 分栏默认比例（对半分，与旧版 h-1/2 / w-1/2 观感一致） */
export const WORKSPACE_DEFAULT_FILE_RATIO = 0.5;

/** 新会话的默认工作区状态（纯函数，每次返回新对象） */
export function createWorkspaceState(overrides: Partial<WorkspaceState> = {}): WorkspaceState {
  return {
    draft: "",
    draftVersion: 0,
    scrollTop: 0,
    followBottom: true,
    preview: null,
    previewInitialized: false,
    fileScope: WORKSPACE_DEFAULT_FILE_SCOPE,
    fileRatioV: WORKSPACE_DEFAULT_FILE_RATIO,
    fileRatioH: WORKSPACE_DEFAULT_FILE_RATIO,
    ...overrides,
  };
}

/** 无选中会话时 useSyncExternalStore 的稳定空快照（模块级冻结单例） */
export const EMPTY_WORKSPACE_STATE: WorkspaceState = Object.freeze(createWorkspaceState());

/** 通用工作区 patch（**不含草稿**）：草稿写入必须经 `setDraft` /
 *  `clearDraftIfVersion` 前移 `draftVersion`，故在类型层排除 `draft` /
 *  `draftVersion`——绕开版本门的写入在编译期即被拒绝。 */
export type WorkspacePatch = Partial<Omit<WorkspaceState, "draft" | "draftVersion">>;

/** 工作区状态键：配对外层主机/来源 scope + 工具内唯一会话身份。
 *  scope 由 App 计算：F05 起为 `window.location.origin + 已核实主机身份`
 *  （`name|platform`）；主机未确认时为 `origin|unconfirmed`——同一地址换绑
 *  另一台主机或多台主机恰有相同工具/会话 ID 时，状态绝不串用。 */
export function workspaceKey(scope: string, session: Pick<Session, "agentType" | "id">): string {
  return `${scope}|${sessionIdentityKey(session)}`;
}

// ============================================================
// 预览目标有效性（纯函数）
// ============================================================

export type PreviewStaleReason = "file-missing" | "subagent-missing";

export interface PreviewValidation {
  /** 校验后的预览：目标有效时原样返回（引用不变），失效时退回文件列表 */
  preview: SerializablePreview | null;
  /** 是否发生了「目标已失效」的回退（调用方据此显示可见原因） */
  stale: boolean;
  /** stale=true 时的原因；否则 null */
  reason: PreviewStaleReason | null;
}

/**
 * 用当前文件路径 / 子 agent id 名单校验存下来的预览目标。
 * 目标不存在时：sheet 收回 files、open 收回 none、backToList=true（回到本会话
 * 文件列表的语义），并返回 stale 原因。绝不保留指向已消失对象的 target。
 */
export function validatePreview(
  preview: SerializablePreview | null,
  filePaths: Iterable<string>,
  subagentIds: Iterable<string>
): PreviewValidation {
  if (preview === null) return { preview: null, stale: false, reason: null };
  if (preview.open.kind === "none") return { preview, stale: false, reason: null };

  const exists =
    preview.open.kind === "file"
      ? new Set(filePaths).has(preview.open.path)
      : new Set(subagentIds).has(preview.open.id);
  if (exists) return { preview, stale: false, reason: null };

  return {
    preview: {
      ...preview,
      sheet: "files",
      open: { kind: "none" },
      backToList: true,
    },
    stale: true,
    reason: preview.open.kind === "file" ? "file-missing" : "subagent-missing",
  };
}

// ============================================================
// 极薄订阅 store（useSyncExternalStore 友好）
// ============================================================

export interface WorkspaceStore {
  /** 读该 key 的当前快照；未知 key 落默认状态并缓存（同 key 反复读引用稳定） */
  get(key: string): WorkspaceState;
  /** 不可变合并；无实际变化时保持快照引用且不通知。
   *  **patch 类型排除草稿**（编译期约束）：写草稿用 `setDraft` /
   *  `clearDraftIfVersion`，确保 `draftVersion` 始终前移。 */
  update(key: string, patch: WorkspacePatch): void;
  /** 草稿专用写入口（F04）：值实际变化时更新 draft 并把 draftVersion +1；
   *  同值不换引用不通知。支持函数式更新，函数基于 **store 当前值**求值（不依赖
   *  任何组件内 ref，事件里同拍连续两次函数式更新也基于最新草稿）。 */
  setDraft(key: string, value: string | ((prev: string) => string)): void;
  /** 发送回执的条件清稿（F04）：仅当该 key 当前 draftVersion === submittedVersion
   *  （= 提交后没人改过草稿）才清空 draft 并把 draftVersion 再 +1，返回 true；
   *  否则原样保留（不通知），返回 false。由 store 现读现判——旧 composer 卸载后
   *  的迟到回执也走这一层，不能依赖旧组件的本地版本 ref。 */
  clearDraftIfVersion(key: string, submittedVersion: number): boolean;
  /** 订阅该 key 的变化；返回退订函数 */
  subscribe(key: string, listener: () => void): () => void;
  /** 丢弃该 key 全部状态（回到默认）；若有人订阅仍会收到一次通知。
   *  **仅测试/显式重置使用**：当前生产路径不调用（会话离开不销毁工作区状态，
   *  正是 T05 的目的）。 */
  drop(key: string): void;
}

/** 创建一个独立的工作区 store。App 只建一个实例并在 Board/Detail 切换间持有。 */
export function createWorkspaceStore(): WorkspaceStore {
  const states = new Map<string, WorkspaceState>();
  const listeners = new Map<string, Set<() => void>>();

  const get = (key: string): WorkspaceState => {
    let state = states.get(key);
    if (state === undefined) {
      state = createWorkspaceState();
      states.set(key, state);
    }
    return state;
  };

  const notify = (key: string) => {
    for (const listener of listeners.get(key) ?? []) listener();
  };

  const update = (key: string, patch: WorkspacePatch) => {
    const current = get(key);
    const keys = Object.keys(patch) as Array<keyof WorkspacePatch>;
    if (keys.length === 0) return;
    // 同值更新不换引用、不通知：滚动/布局 effect 会频繁回写，避免无谓重渲染
    if (keys.every((field) => Object.is(current[field], patch[field]))) return;
    states.set(key, { ...current, ...patch });
    notify(key);
  };

  // F04：草稿专用写入口——实际变化才前移版本（同值一次不推进，提交版本不会被
  // 无意义作废）；函数式更新在 store 内基于当前值求值，跨挂载/同拍连续更新安全
  const setDraft = (key: string, value: string | ((prev: string) => string)) => {
    const current = get(key);
    const next = typeof value === "function" ? value(current.draft) : value;
    if (next === current.draft) return;
    states.set(key, { ...current, draft: next, draftVersion: current.draftVersion + 1 });
    notify(key);
  };

  // F04：条件清稿——版本不等 = 提交后草稿已被改写（等待期编辑 / 卸载重挂后新输入），
  // 原样保留且不通知；版本相等才清空并再前移，防止同一提交版本的回执二次命中
  const clearDraftIfVersion = (key: string, submittedVersion: number): boolean => {
    const current = get(key);
    if (current.draftVersion !== submittedVersion) return false;
    states.set(key, { ...current, draft: "", draftVersion: current.draftVersion + 1 });
    notify(key);
    return true;
  };

  const subscribe = (key: string, listener: () => void): (() => void) => {
    let set = listeners.get(key);
    if (set === undefined) {
      set = new Set();
      listeners.set(key, set);
    }
    set.add(listener);
    return () => {
      set.delete(listener);
      // 最后一个监听者退订后移除空集合，避免无限多的 key 留下空 Set
      if (set.size === 0) listeners.delete(key);
    };
  };

  const drop = (key: string): void => {
    if (!states.has(key)) return;
    states.delete(key);
    notify(key);
  };

  return { get, update, setDraft, clearDraftIfVersion, subscribe, drop };
}
