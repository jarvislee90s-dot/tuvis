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
import type { PendingAttachment } from "./attachments";
import type { ActionReceipt } from "./codexIpcApi";
import { isPairingEpochCurrent } from "./pairing-epoch";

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

/** C07：Codex 未决发送的核对身份（跨组件卸载/重挂必须保留）。
 *
 * `actionId` 是后端幂等/核对锚；`payload` 是当时实际提交的逻辑载荷（含附件标记）。
 * 只用于「检查同一动作是否送达 / 人工继续 / 报告问题」，**绝不**用于普通重投。
 */
export interface WorkspacePendingSend {
  actionId: string;
  pairingEpoch: number;
  /** 兼容旧内存夹具：缺省视为待核对。 */
  phase?: "in_flight" | "unknown";
  resumedFrom?: string | null;
  payload: string;
  /** ZCode 入队的原请求，未知时只能使用同一请求身份及载荷重试。 */
  zcodeQueue?: {
    sessionId: string;
    projectPath: string | null | undefined;
    draft: { text: string; attachments: Array<{ name: string; path: string; isImage: boolean }> };
    editedFrom?: string;
  };
  /** **C07 只读核对身份**（冻结于提交时；重挂只能按它做 guarded GET）。 */
  zcodeVerify?: {
    /** 提交时已确认的 hostId（不得在重挂时从连接重新推断）。 */
    expectedHostId: string;
    sessionId: string;
    /** 直发的原 generation（入队无此概念）。 */
    generation?: number;
    mode: "send" | "enqueue";
  };
  /** 提交时的草稿版本（送达只清原版本）。 */
  draftVersion: number;
  /** 提交时的附件批次 ID（送达只清实际提交的附件）。 */
  attachmentIds: string[];
  createdAt: number;
}

export interface WorkspaceSendOutcome {
  pairingEpoch: number;
  originalActionId: string;
  actionId: string;
  receipt: ActionReceipt | null;
  queued: boolean;
  terminal?: "accepted" | "rejected" | "cancelled";
  position?: number | null;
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
  /** C07：附件批次（含上传中/失败；跨挂载保留；uploading 在重挂时由 composer
   *  归一为「上传中断」失败态，避免永远转圈）。 */
  attachments: PendingAttachment[];
  /** 附件批次版本：每次实际增删/状态变化 +1（与 draftVersion 同口径）。 */
  attachmentVersion: number;
  /** C07：未决 Codex 发送身份；null = 无未决动作。 */
  pendingSend: WorkspacePendingSend | null;
  /** 人工继续的最新终态，跨挂载展示，下一动作开始即清除。 */
  sendOutcome: WorkspaceSendOutcome | null;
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
    attachments: [],
    attachmentVersion: 0,
    pendingSend: null,
    sendOutcome: null,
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
export type WorkspacePatch = Partial<
  Omit<
    WorkspaceState,
    "draft" | "draftVersion" | "attachments" | "attachmentVersion" | "pendingSend" | "sendOutcome"
  >
>;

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
  /** C07：附件批次专用写入口；值实际变化才前移 attachmentVersion 并通知。 */
  setAttachments(
    key: string,
    value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])
  ): void;
  /** C07：送达后只清**实际提交**的附件 ID；新加/在途附件不动。 */
  clearSubmittedAttachments(key: string, ids: readonly string[]): void;
  /** C07：设置/清空未决 Codex 发送身份；同一 actionId 重复设置不通知。 */
  setPendingSend(key: string, pending: WorkspacePendingSend | null): void;
  /** C07：只清与该 actionId 匹配的未决身份（迟到结果不误清新动作）。 */
  clearPendingSendIfAction(key: string, actionId: string): void;
  ownsPendingSend(key: string, pairingEpoch: number, actionId: string): boolean;
  beginPendingSend(key: string, pending: WorkspacePendingSend): boolean;
  beginAfterNotSent(
    key: string,
    pairingEpoch: number,
    actionId: string,
    replacement: WorkspacePendingSend
  ): boolean;
  markPendingSendUnknown(key: string, pairingEpoch: number, actionId: string): boolean;
  settlePendingSend(
    key: string,
    pairingEpoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent",
    retryActionId?: string
  ): boolean;
  transferPendingSend(
    key: string,
    pairingEpoch: number,
    actionId: string,
    successor: WorkspacePendingSend
  ): boolean;
  replacePendingSend(
    key: string,
    pairingEpoch: number,
    actionId: string,
    replacement: WorkspacePendingSend
  ): boolean;
  settleSuccessor(key: string, outcome: WorkspaceSendOutcome): boolean;
  settleQueued(key: string, epoch: number, actionId: string, position: number): boolean;
  updateQueuedPosition(
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string,
    position: number | null
  ): boolean;
  settleQueuedOutcome(
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string,
    terminal: "accepted" | "rejected" | "cancelled"
  ): boolean;
  claimOutcomeNotification(
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string
  ): boolean;
  /** 订阅该 key 的变化；返回退订函数 */
  subscribe(key: string, listener: () => void): () => void;
  /**
   * **C07 附件上传租约**（store 级、不可复用）：上传开始时原子登记。
   * 只有真实登记过的 attempt 才被视为「活上传」；没有租约的 uploading 条目
   * 是重挂残留，可安全归一为失败。两个同 store/同目标面板因此不会互相误扫。
   */
  beginAttachmentUpload(key: string, attachmentId: string, attempt: string): boolean;
  /** 上传结束（成功/失败/取消）释放租约；只释放匹配 attempt 的那一份。 */
  releaseAttachmentUpload(key: string, attachmentId: string, attempt: string): void;
  /** 该 attempt 是否仍持有活租约（用于迟到回执/中断扫描判定）。 */
  ownsAttachmentUpload(key: string, attachmentId: string, attempt: string): boolean;
  /** 该 key 当前所有活租约的 attribution（id → attempt）。 */
  liveAttachmentUploads(key: string): ReadonlyMap<string, string>;
  /** 丢弃该 key 全部状态（回到默认）；若有人订阅仍会收到一次通知。
   *  **仅测试/显式重置使用**：当前生产路径不调用（会话离开不销毁工作区状态，
   *  正是 T05 的目的）。 */
  drop(key: string): void;
}

export interface WorkspaceSendBinding {
  readonly operationScope?: string;
  owns(epoch: number, actionId: string): boolean;
  begin(pending: WorkspacePendingSend): boolean;
  beginAfterNotSent(epoch: number, actionId: string, replacement: WorkspacePendingSend): boolean;
  markUnknown(epoch: number, actionId: string): boolean;
  settle(
    epoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent",
    retryActionId?: string
  ): boolean;
  transfer(epoch: number, actionId: string, successor: WorkspacePendingSend): boolean;
  replace(epoch: number, actionId: string, replacement: WorkspacePendingSend): boolean;
  settleSuccessor(outcome: WorkspaceSendOutcome): boolean;
  settleQueued(epoch: number, actionId: string, position: number): boolean;
  updateQueuedPosition(
    epoch: number,
    originalActionId: string,
    actionId: string,
    position: number | null
  ): boolean;
  settleQueuedOutcome(
    epoch: number,
    originalActionId: string,
    actionId: string,
    terminal: "accepted" | "rejected" | "cancelled"
  ): boolean;
  claimOutcomeNotification(epoch: number, originalActionId: string, actionId: string): boolean;
  /** C07：store 级附件上传租约（跨面板并存安全）。 */
  beginAttachmentUpload(attachmentId: string, attempt: string): boolean;
  releaseAttachmentUpload(attachmentId: string, attempt: string): void;
  ownsAttachmentUpload(attachmentId: string, attempt: string): boolean;
  liveAttachmentUploads(): ReadonlyMap<string, string>;
}

// 无发送绑定的调用方仍传入工作区附件快照；用其关联 store 内的稳定身份。
export interface UntrackedSendScope {
  unknown: { pairingEpoch: number; sessionId: string; requestId: string } | null;
}
const attachmentScopes = new WeakMap<PendingAttachment[], UntrackedSendScope>();
export function untrackedSendScope(
  attachments: PendingAttachment[]
): UntrackedSendScope | undefined {
  return attachmentScopes.get(attachments);
}

const storeOperationIds = new WeakMap<WorkspaceStore, number>();
let nextStoreOperationId = 0;

export function bindWorkspaceSend(store: WorkspaceStore, key: string): WorkspaceSendBinding {
  let storeId = storeOperationIds.get(store);
  if (storeId === undefined) {
    storeId = ++nextStoreOperationId;
    storeOperationIds.set(store, storeId);
  }
  return {
    operationScope: JSON.stringify([storeId, key]),
    owns: (epoch, actionId) => store.ownsPendingSend(key, epoch, actionId),
    begin: (pending) => store.beginPendingSend(key, pending),
    beginAfterNotSent: (epoch, actionId, replacement) =>
      store.beginAfterNotSent(key, epoch, actionId, replacement),
    markUnknown: (epoch, actionId) => store.markPendingSendUnknown(key, epoch, actionId),
    settle: (epoch, actionId, outcome, retryActionId) =>
      store.settlePendingSend(key, epoch, actionId, outcome, retryActionId),
    transfer: (epoch, actionId, successor) =>
      store.transferPendingSend(key, epoch, actionId, successor),
    replace: (epoch, actionId, replacement) =>
      store.replacePendingSend(key, epoch, actionId, replacement),
    settleSuccessor: (outcome) => store.settleSuccessor(key, outcome),
    settleQueued: (epoch, actionId, position) => store.settleQueued(key, epoch, actionId, position),
    updateQueuedPosition: (epoch, originalActionId, actionId, position) =>
      store.updateQueuedPosition(key, epoch, originalActionId, actionId, position),
    settleQueuedOutcome: (epoch, originalActionId, actionId, terminal) =>
      store.settleQueuedOutcome(key, epoch, originalActionId, actionId, terminal),
    claimOutcomeNotification: (epoch, originalActionId, actionId) =>
      store.claimOutcomeNotification(key, epoch, originalActionId, actionId),
    beginAttachmentUpload: (attachmentId, attempt) =>
      store.beginAttachmentUpload(key, attachmentId, attempt),
    releaseAttachmentUpload: (attachmentId, attempt) =>
      store.releaseAttachmentUpload(key, attachmentId, attempt),
    ownsAttachmentUpload: (attachmentId, attempt) =>
      store.ownsAttachmentUpload(key, attachmentId, attempt),
    liveAttachmentUploads: () => store.liveAttachmentUploads(key),
  };
}

/** 创建一个独立的工作区 store。App 只建一个实例并在 Board/Detail 切换间持有。 */
export function createWorkspaceStore(): WorkspaceStore {
  const states = new Map<string, WorkspaceState>();
  const untrackedScopes = new Map<string, UntrackedSendScope>();
  const retryTokens = new Map<string, { pairingEpoch: number; actionId: string }>();
  const notifiedOutcomes = new WeakSet<WorkspaceSendOutcome>();
  const listeners = new Map<string, Set<() => void>>();
  /** C07：key → (attachmentId → attempt) 活上传租约，跨组件挂载存活。 */
  const attachmentUploads = new Map<string, Map<string, string>>();

  const get = (key: string): WorkspaceState => {
    let state = states.get(key);
    if (state === undefined) {
      state = createWorkspaceState();
      states.set(key, state);
    }
    let scope = untrackedScopes.get(key);
    if (scope === undefined) {
      scope = { unknown: null };
      untrackedScopes.set(key, scope);
    }
    attachmentScopes.set(state.attachments, scope);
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

  // C07：附件批次/未决发送身份同样跨挂载持有；写入口集中在这里，避免组件
  // 卸载后旧回调把旧批次写回新动作。
  const sameAttachment = (a: PendingAttachment, b: PendingAttachment): boolean =>
    a.id === b.id &&
    a.name === b.name &&
    a.isImage === b.isImage &&
    a.status === b.status &&
    a.zcodeOwner?.pairingEpoch === b.zcodeOwner?.pairingEpoch &&
    a.zcodeOwner?.sessionId === b.zcodeOwner?.sessionId &&
    a.zcodeOwner?.projectPath === b.zcodeOwner?.projectPath &&
    a.zcodeUploadAttempt === b.zcodeUploadAttempt &&
    a.path === b.path &&
    a.error === b.error &&
    a.loaded === b.loaded &&
    a.total === b.total &&
    a.rateBps === b.rateBps;

  const setAttachments = (
    key: string,
    value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])
  ) => {
    const current = get(key);
    const next = typeof value === "function" ? value(current.attachments) : value;
    if (
      next.length === current.attachments.length &&
      next.every((attachment, index) => sameAttachment(attachment, current.attachments[index]))
    ) {
      return;
    }
    const retainedIds = new Set(next.map((attachment) => attachment.id));
    const uploads = attachmentUploads.get(key);
    for (const attachment of current.attachments) {
      if (!retainedIds.has(attachment.id)) uploads?.delete(attachment.id);
    }
    if (uploads?.size === 0) attachmentUploads.delete(key);
    states.set(key, {
      ...current,
      attachments: [...next],
      attachmentVersion: current.attachmentVersion + 1,
    });
    notify(key);
  };

  const clearSubmittedAttachments = (key: string, ids: readonly string[]) => {
    if (ids.length === 0) return;
    const current = get(key);
    const remove = new Set(ids);
    const next = current.attachments.filter((attachment) => !remove.has(attachment.id));
    if (next.length === current.attachments.length) return;
    states.set(key, {
      ...current,
      attachments: [...next],
      attachmentVersion: current.attachmentVersion + 1,
    });
    notify(key);
  };

  const setPendingSend = (key: string, pending: WorkspacePendingSend | null) => {
    if (pending !== null && !isPairingEpochCurrent(pending.pairingEpoch)) return;
    const current = get(key);
    if (pending === null) {
      if (current.pendingSend === null) return;
    } else if (
      current.pendingSend !== null &&
      current.pendingSend.actionId === pending.actionId &&
      current.pendingSend.pairingEpoch === pending.pairingEpoch &&
      current.pendingSend.phase === pending.phase &&
      current.pendingSend.resumedFrom === pending.resumedFrom &&
      current.pendingSend.payload === pending.payload &&
      current.pendingSend.draftVersion === pending.draftVersion &&
      current.pendingSend.createdAt === pending.createdAt &&
      current.pendingSend.attachmentIds.length === pending.attachmentIds.length &&
      current.pendingSend.attachmentIds.every((id, index) => id === pending.attachmentIds[index])
    ) {
      return;
    }
    retryTokens.delete(key);
    states.set(key, {
      ...current,
      sendOutcome: pending === null ? current.sendOutcome : null,
      pendingSend:
        pending === null ? null : { ...pending, attachmentIds: [...pending.attachmentIds] },
    });
    notify(key);
  };

  const clearPendingSendIfAction = (key: string, actionId: string) => {
    const current = get(key);
    if (current.pendingSend?.actionId !== actionId) return;
    states.set(key, { ...current, pendingSend: null });
    notify(key);
  };

  const ownsPendingSend = (key: string, pairingEpoch: number, actionId: string): boolean => {
    const pending = states.get(key)?.pendingSend;
    return (
      isPairingEpochCurrent(pairingEpoch) &&
      pending?.pairingEpoch === pairingEpoch &&
      pending.actionId === actionId
    );
  };

  const markPendingSendUnknown = (key: string, pairingEpoch: number, actionId: string): boolean => {
    if (!ownsPendingSend(key, pairingEpoch, actionId)) return false;
    const current = states.get(key)!;
    if (current.pendingSend?.phase === "unknown") return true;
    states.set(key, { ...current, pendingSend: { ...current.pendingSend!, phase: "unknown" } });
    notify(key);
    return true;
  };

  const beginPendingSend = (key: string, pending: WorkspacePendingSend): boolean => {
    if (!isPairingEpochCurrent(pending.pairingEpoch)) return false;
    const current = get(key);
    if (current.pendingSend !== null && current.pendingSend.pairingEpoch === pending.pairingEpoch)
      return false;
    retryTokens.delete(key);
    states.set(key, {
      ...current,
      sendOutcome: null,
      pendingSend: {
        ...pending,
        attachmentIds: [...pending.attachmentIds],
        ...(pending.zcodeQueue
          ? {
              zcodeQueue: {
                ...pending.zcodeQueue,
                draft: {
                  ...pending.zcodeQueue.draft,
                  attachments: pending.zcodeQueue.draft.attachments.map((attachment) => ({
                    ...attachment,
                  })),
                },
              },
            }
          : {}),
      },
    });
    notify(key);
    return true;
  };

  const beginAfterNotSent = (
    key: string,
    pairingEpoch: number,
    actionId: string,
    replacement: WorkspacePendingSend
  ): boolean => {
    const token = retryTokens.get(key);
    if (
      !isPairingEpochCurrent(pairingEpoch) ||
      token?.pairingEpoch !== pairingEpoch ||
      token.actionId !== actionId ||
      replacement.pairingEpoch !== pairingEpoch ||
      replacement.actionId === actionId
    )
      return false;
    const current = states.get(key);
    if (!current || current.pendingSend !== null) return false;
    retryTokens.delete(key);
    states.set(key, {
      ...current,
      sendOutcome: null,
      pendingSend: { ...replacement, attachmentIds: [...replacement.attachmentIds] },
    });
    notify(key);
    return true;
  };

  const settlePendingSend = (
    key: string,
    pairingEpoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent",
    retryActionId?: string
  ): boolean => {
    if (!isPairingEpochCurrent(pairingEpoch)) return false;
    const current = states.get(key);
    const pending = current?.pendingSend;
    if (!current || pending?.pairingEpoch !== pairingEpoch || pending.actionId !== actionId)
      return false;
    if (outcome === "not_sent") {
      retryTokens.set(key, { pairingEpoch, actionId: retryActionId ?? actionId });
      states.set(key, { ...current, pendingSend: null });
    } else {
      retryTokens.delete(key);
      const clearDraft = current.draftVersion === pending.draftVersion;
      const submitted = new Set(pending.attachmentIds);
      const attachments = current.attachments.filter((attachment) => !submitted.has(attachment.id));
      states.set(key, {
        ...current,
        pendingSend: null,
        draft: clearDraft ? "" : current.draft,
        draftVersion: clearDraft ? current.draftVersion + 1 : current.draftVersion,
        attachments,
        attachmentVersion:
          attachments.length === current.attachments.length
            ? current.attachmentVersion
            : current.attachmentVersion + 1,
      });
    }
    notify(key);
    return true;
  };

  const settleQueued = (
    key: string,
    epoch: number,
    actionId: string,
    position: number
  ): boolean => {
    if (!isPairingEpochCurrent(epoch)) return false;
    const current = states.get(key);
    const pending = current?.pendingSend;
    if (!current || pending?.pairingEpoch !== epoch || pending.actionId !== actionId) return false;
    retryTokens.delete(key);
    const clearDraft = current.draftVersion === pending.draftVersion;
    const submitted = new Set(pending.attachmentIds);
    const attachments = current.attachments.filter((attachment) => !submitted.has(attachment.id));
    states.set(key, {
      ...current,
      pendingSend: null,
      sendOutcome: {
        pairingEpoch: epoch,
        originalActionId: actionId,
        actionId,
        receipt: null,
        queued: true,
        position,
      },
      draft: clearDraft ? "" : current.draft,
      draftVersion: clearDraft ? current.draftVersion + 1 : current.draftVersion,
      attachments,
      attachmentVersion:
        attachments.length === current.attachments.length
          ? current.attachmentVersion
          : current.attachmentVersion + 1,
    });
    notify(key);
    return true;
  };

  const transferPendingSend = (
    key: string,
    pairingEpoch: number,
    actionId: string,
    successor: WorkspacePendingSend
  ): boolean => {
    if (!isPairingEpochCurrent(pairingEpoch)) return false;
    const current = states.get(key);
    const pending = current?.pendingSend;
    if (
      !current ||
      pending?.pairingEpoch !== pairingEpoch ||
      pending.actionId !== actionId ||
      successor.pairingEpoch !== pairingEpoch ||
      successor.actionId === actionId
    )
      return false;
    retryTokens.delete(key);
    states.set(key, {
      ...current,
      sendOutcome: null,
      pendingSend: {
        ...successor,
        draftVersion: pending.draftVersion,
        attachmentIds: [...pending.attachmentIds],
      },
    });
    notify(key);
    return true;
  };

  const settleSuccessor = (key: string, outcome: WorkspaceSendOutcome): boolean => {
    if (
      !isPairingEpochCurrent(outcome.pairingEpoch) ||
      outcome.actionId === outcome.originalActionId
    )
      return false;
    const current = states.get(key);
    const pending = current?.pendingSend;
    if (!current || !pending || pending.pairingEpoch !== outcome.pairingEpoch) return false;
    if (
      pending.actionId !== outcome.originalActionId &&
      !(pending.actionId === outcome.actionId && pending.resumedFrom === outcome.originalActionId)
    )
      return false;
    const delivery = outcome.receipt?.delivery;
    if (outcome.receipt && outcome.receipt.actionId !== outcome.actionId) return false;
    const confirmed = outcome.queued || delivery === "accepted";
    const notSent = delivery === "not_sent" || delivery === "rejected";
    if (!confirmed && !notSent) return false;
    const clearDraft = confirmed && current.draftVersion === pending.draftVersion;
    const ids = new Set(pending.attachmentIds);
    const attachments = confirmed
      ? current.attachments.filter((item) => !ids.has(item.id))
      : current.attachments;
    if (notSent)
      retryTokens.set(key, { pairingEpoch: outcome.pairingEpoch, actionId: outcome.actionId });
    else retryTokens.delete(key);
    states.set(key, {
      ...current,
      pendingSend: null,
      sendOutcome: { ...outcome },
      draft: clearDraft ? "" : current.draft,
      draftVersion: clearDraft ? current.draftVersion + 1 : current.draftVersion,
      attachments,
      attachmentVersion:
        attachments.length === current.attachments.length
          ? current.attachmentVersion
          : current.attachmentVersion + 1,
    });
    notify(key);
    return true;
  };

  const updateQueuedPosition = (
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string,
    position: number | null
  ): boolean => {
    const current = states.get(key);
    const outcome = current?.sendOutcome;
    if (
      !isPairingEpochCurrent(epoch) ||
      !current ||
      !outcome ||
      !outcome.queued ||
      outcome.pairingEpoch !== epoch ||
      outcome.originalActionId !== originalActionId ||
      outcome.actionId !== actionId
    )
      return false;
    if (outcome.position === position) return true;
    const updated = { ...outcome, position };
    if (notifiedOutcomes.has(outcome)) notifiedOutcomes.add(updated);
    states.set(key, { ...current, sendOutcome: updated });
    notify(key);
    return true;
  };

  const settleQueuedOutcome = (
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string,
    terminal: "accepted" | "rejected" | "cancelled"
  ): boolean => {
    const current = states.get(key);
    const outcome = current?.sendOutcome;
    if (
      !isPairingEpochCurrent(epoch) ||
      !current ||
      !outcome ||
      !outcome.queued ||
      outcome.pairingEpoch !== epoch ||
      outcome.originalActionId !== originalActionId ||
      outcome.actionId !== actionId
    )
      return false;
    const updated = { ...outcome, queued: false, terminal, position: null };
    if (notifiedOutcomes.has(outcome)) notifiedOutcomes.add(updated);
    states.set(key, { ...current, sendOutcome: updated });
    notify(key);
    return true;
  };

  const claimOutcomeNotification = (
    key: string,
    epoch: number,
    originalActionId: string,
    actionId: string
  ): boolean => {
    const outcome = states.get(key)?.sendOutcome;
    if (
      !isPairingEpochCurrent(epoch) ||
      !outcome ||
      outcome.pairingEpoch !== epoch ||
      outcome.originalActionId !== originalActionId ||
      outcome.actionId !== actionId ||
      notifiedOutcomes.has(outcome)
    )
      return false;
    notifiedOutcomes.add(outcome);
    return true;
  };

  const replacePendingSend = (
    key: string,
    pairingEpoch: number,
    actionId: string,
    replacement: WorkspacePendingSend
  ): boolean => {
    if (!isPairingEpochCurrent(pairingEpoch)) return false;
    const current = states.get(key);
    const pending = current?.pendingSend;
    if (
      !current ||
      pending?.pairingEpoch !== pairingEpoch ||
      pending.actionId !== actionId ||
      replacement.pairingEpoch !== pairingEpoch ||
      replacement.actionId === actionId
    )
      return false;
    retryTokens.delete(key);
    states.set(key, {
      ...current,
      sendOutcome: null,
      pendingSend: { ...replacement, attachmentIds: [...replacement.attachmentIds] },
    });
    notify(key);
    return true;
  };

  const beginAttachmentUpload = (key: string, attachmentId: string, attempt: string): boolean => {
    let leases = attachmentUploads.get(key);
    if (leases === undefined) {
      leases = new Map();
      attachmentUploads.set(key, leases);
    }
    // 同一 attachment 已被另一 attempt 占据 → 拒绝（不可复用/不可抢占）；
    // 同 attempt 重复登记幂等。
    const existing = leases.get(attachmentId);
    if (existing !== undefined && existing !== attempt) return false;
    leases.set(attachmentId, attempt);
    return true;
  };

  const releaseAttachmentUpload = (key: string, attachmentId: string, attempt: string): void => {
    const leases = attachmentUploads.get(key);
    if (leases === undefined || leases.get(attachmentId) !== attempt) return;
    leases.delete(attachmentId);
    if (leases.size === 0) attachmentUploads.delete(key);
  };

  const ownsAttachmentUpload = (key: string, attachmentId: string, attempt: string): boolean =>
    attachmentUploads.get(key)?.get(attachmentId) === attempt;

  const liveAttachmentUploads = (key: string): ReadonlyMap<string, string> =>
    attachmentUploads.get(key) ?? new Map<string, string>();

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
    retryTokens.delete(key);
    attachmentUploads.delete(key);
    untrackedScopes.delete(key);
    states.delete(key);
    notify(key);
  };

  return {
    get,
    update,
    setDraft,
    clearDraftIfVersion,
    setAttachments,
    clearSubmittedAttachments,
    beginAttachmentUpload,
    releaseAttachmentUpload,
    ownsAttachmentUpload,
    liveAttachmentUploads,
    setPendingSend,
    clearPendingSendIfAction,
    ownsPendingSend,
    beginPendingSend,
    beginAfterNotSent,
    markPendingSendUnknown,
    settlePendingSend,
    transferPendingSend,
    replacePendingSend,
    settleSuccessor,
    settleQueued,
    updateQueuedPosition,
    settleQueuedOutcome,
    claimOutcomeNotification,
    subscribe,
    drop,
  };
}
