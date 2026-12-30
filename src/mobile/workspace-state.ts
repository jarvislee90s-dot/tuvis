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
import type { PendingAttachment } from "./attachments";
import type { ActionReceipt } from "./codexIpcApi";
import type { ArtifactAddress } from "./artifact-links";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";

/** 预览布局三态（与 PreviewModeSwitcher 的 PreviewMode 同构；此处独立声明避免
 *  数据层依赖 UI 组件，两者由类型检查保持一致） */
export type WorkspacePreviewMode = "split" | "split-h" | "fullscreen";

/** 预览 sheet 内选中态（可序列化）：none = 看板态；file/subagent = 二级内容 */
export type WorkspacePreviewOpen =
  | { kind: "none" }
  | { kind: "file"; path: string; mediaRefId?: string; stagedAttachmentId?: string }
  | { kind: "subagent"; id: string };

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
  /** 打开时冻结的完整地址与配对代际；旧快照可缺省。 */
  address?: ArtifactAddress | null;
  openFrom?: "message" | "tree";
  /** 逐窗点击的完整读取身份，仅保留在本页内存工作区。 */
  fileOwner?: string;
  pairingEpoch?: number;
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
  /** **T05**：提交时冻结的已证目标（host / session / generation）。
   *  ZCode 通道可从 `zcodeVerify` 派生；其它通道由调用方显式给出。 */
  target?: { hostId: string | null; sessionId: string | null; generation: number | null };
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
export function workspaceKey(
  scope: string,
  session: Parameters<typeof sessionIdentityKey>[0]
): string {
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

/** B2.4 待核对提交（修复轮 4：只保留可证明值）：
 *  - `submissionId` / `draftVersion` / `attachmentIds` 同前；
 *  - `confirmFloorTs`：后端严格读取后给出的可比较发送边界。
 *    `null` = 不可证明 → 永不清稿；
 *  - `confirmBody`：本次**实际注入体**（签名开关已在入队时冻结）。晚到匹配只做
 *    `message.content === confirmBody` 全等；前端不剥任何尾签、不做归一化。 */
export interface PendingSubmittedDraft {
  submissionId: number;
  draftVersion: number;
  fingerprint: string;
  releaseWarning?: string;
  confirmFloorTs: number | null;
  confirmBody: string | null;
  attachmentIds: readonly string[];
}

interface TerminalPending {
  items: PendingSubmittedDraft[];
  ambiguous: ReadonlySet<string>;
  ambiguousOverflow: boolean;
}

// 不写浏览器持久存储。旧挂载的异步回执与当前挂载通过同一份快照对账。
export function createTerminalReceipts() {
  const listeners = new Set<() => void>();
  let sequence = 0;
  let state: { pending: TerminalPending; unknown: string | null } = {
    pending: { items: [], ambiguous: new Set(), ambiguousOverflow: false },
    unknown: null,
  };
  function publish(next: typeof state) {
    state = next;
    for (const listener of listeners) listener();
  }
  return {
    snapshot: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    nextId: () => ++sequence,
    updatePending(update: (previous: TerminalPending) => TerminalPending) {
      publish({ ...state, pending: update(state.pending) });
    },
    setUnknown(unknown: string | null) {
      publish({ ...state, unknown });
    },
  };
}
type TerminalReceipts = ReturnType<typeof createTerminalReceipts>;

export interface WorkspaceStore {
  terminalReceipts(key: string, target: string, epoch: number): TerminalReceipts;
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
  /** **C-5 / T05**：跨页面持久原子认领（首次 POST 前的唯一写权来源）。
   *
   *  内部先做本标签内存 CAS（同 `beginPendingSend` 语义），再在 IndexedDB 的
   *  **单个 readwrite 事务**里完成「读 → 判定 → 条件写」（跨页面原子）。
   *  只有返回 `ok` 才能 POST；其它结果一律零 POST。 */
  claimPersistentSend(
    key: string,
    pending: WorkspacePendingSend,
    transition?: PersistentClaimTransition
  ): Promise<SendSlotClaimResult>;
  /** **C-5**：持久槽结算（confirmed / not_sent 释放；unknown 不动）。
   *  返回槽事务是否真的提交（false = abort/ID 失配/存储不可用）。 */
  releasePersistentSend(
    key: string,
    pairingEpoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent"
  ): Promise<boolean>;
  /** **C-5**：后继动作接管原槽（人工继续等显式关联动作）。
   *  同一事务内比较原 ID 后原子提交完整后继核对身份；调用方必须等待结果。 */
  replacePersistentAction(
    key: string,
    pairingEpoch: number,
    actionId: string,
    successor: PersistentSuccessorIdentity
  ): Promise<SlotReplaceResult>;
  /** **C-5**：该未决动作的草稿是否归本页（store 内部登记的原认领者）。
   *  跨页恢复的待核动作只结算槽，不按旧版本清现页草稿/附件。 */
  ownsDraftOf(key: string, pending: WorkspacePendingSend): boolean;
  /** **C-5**：从持久槽恢复未决动作到内存（刷新/新标签只读核对入口）。
   *  返回被恢复的记录；没有可恢复项时返回 null。**绝不**据此自动重投。 */
  hydratePersistentSend(key: string): Promise<PersistentSendSlot | null>;
  /** **C-5**：读当前持久槽（只读诊断/核对；不认领）。 */
  peekPersistentSend(key: string): Promise<PersistentSendSlot | null>;
  /** **C-5**：最近一次持久槽失败原因（null = 无失败）。 */
  lastSendSlotError(): WorkspaceSendError | null;
}

export interface WorkspaceSendBinding {
  terminalReceipts?(target: string, epoch: number): TerminalReceipts;
  readonly operationScope?: string;
  /** 工作区键里的**主机分区段**（`<origin>|<host>|...` 的第二段）。生产 scope 的
   *  该段就是已证 hostId；`local`/无 origin 的合成键返回空串（绝不当主机）。
   *  只用于合成键（独立渲染/夹具）补全核对身份；生产始终用 `expectedHostId`。 */
  readonly hostPartition: string;
  owns(epoch: number, actionId: string): boolean;
  begin(pending: WorkspacePendingSend): boolean;
  /** **C-5**：最近一次 `begin`/`beginAfterNotSent`/`transfer`/`replace` 的持久槽
   *  失败原因（null = 无失败）。写入口据此**说明原因并保留草稿**。 */
  lastSendSlotError(): WorkspaceSendError | null;
  /** **C-5**：首次 POST 之前的跨标签持久原子认领。
   *
   *  与 `begin`（单标签内存 CAS）不同，它会先在同源持久层的**单一原子边界**
   *  （IndexedDB 单事务 / 无锁时的内存串行队列）里写入/核对原动作身份，再允许
   *  写请求。两个标签因此竞争同一目标槽，只有一个能拿到写权。
   *
   *  - `ok`：可以 POST（`reusedActionId` 存在时表示必须沿用该原 ID，绝不换新）；
   *  - `pending_original`：该目标已有未决原动作（可能已写出）→ 只读核对；
   *  - `slot_busy`：另一标签正在同一目标上认领/POST；
   *  - `stale_view`：本标签的视图早于该目标上更新的动作 → 先刷新；
   *  - `storage_unavailable` / `storage_failed`：持久层不可用 → **零 POST**。 */
  claimPersistent(
    pending: WorkspacePendingSend,
    transition?: PersistentClaimTransition
  ): Promise<SendSlotClaimResult>;
  /** **C-5**：持久槽结算（confirmed/not_sent 释放写权；unknown 保持未决）。 */
  releasePersistent(
    pairingEpoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent"
  ): Promise<boolean>;
  /** **C-5**：原动作被后继动作替换时同步持久槽的原 ID 与完整核对身份。
   *  返回 `replaced` 才允许切换内存身份；失败保留原身份与锁。 */
  replacePersistentAction(
    pairingEpoch: number,
    actionId: string,
    successor: PersistentSuccessorIdentity
  ): Promise<SlotReplaceResult>;
  /** **C-5**：该未决动作的草稿/附件批次是否归本页（跨页恢复只结算槽）。 */
  ownsDraftOf(pending: WorkspacePendingSend): boolean;
  /** **C-5**：挂载时从持久槽恢复未决动作（刷新/新标签只读复核，不自动重投）。 */
  hydratePendingSend(): void;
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

// ============================================================
// C-5 / T05：跨标签／跨刷新／跨页面的持久原子发送槽（IndexedDB 单事务）
// ============================================================
//
// 缺陷本体（C-5）：`beginPendingSend` 只在**单标签内存**里做 CAS。两个标签各持
// 一份 `states` Map，所以同时点击时两边都自认为拿到写权，各自 POST 一次；首个
// ACK 丢失后刷新页面，新实例内存里没有任何未决痕迹，再点即第二条 POST。
//
// 修复要点（T05 返修后的最终形态）：
// 1. **固定同源库名**：槽库叫 `tuvis-mobile-send-slot`，不含任何「安装身份」派生
//    后缀。库名不依赖 localStorage 或 Web Locks——同源所有页面/标签只有这一个库，
//    事务 scope 冲突由浏览器串行化，`get → 判定 → 条件 put` 因此在跨页面意义上
//    是原子的。旧版按安装身份命名的分库只在首次打开时**保守归并**未决记录。
// 2. **未决只读**：`in_flight` / `unknown` 记录绝不会被同 claimant、同 actionId、
//    更高 pairingEpoch、更晚时间或更旧/更新的草稿版本越过——认领一律返回
//    `pending_original`，调用方只能按原 ID 只读核对。
// 3. **已结算墓碑只挡同版本重投**：`settled` 记录对同一目标、同一草稿版本（或更旧
//    视图）返回只读；只有用户显式改稿（draftVersion 前进）或「结算之后才创建的
//    页面」重新输入，才允许新认领。墓碑与未决的判定顺序固定：先看 phase，再看目标。
// 4. **认领绑定已证目标与原动作**：槽记录冻结 host／tool（key 内 agentType）／
//    session 与 generation、原 actionId、草稿版、附件批次与只读核对身份；正文只留
//    不可逆指纹。未证目标（hostId=null）不得覆盖已证目标的墓碑。
// 5. **结算只由原属主完成**：释放/替换都在事务内按 `actionId` 条件写，且只在
//    事务 **commit** 后报成功；abort/error 一律失败。未知绝不释放。
// 6. **存储不可用 = 零 POST**：无 IndexedDB / open 失败 → `storage_unavailable`。
// 7. **提示缓存只做优化**：localStorage 里的「可能有槽」提示只决定挂载时要不要读
//    IDB；提示丢失时，认领命中 `pending_original` 仍会从权威记录恢复只读身份。

/** 载荷指纹：持久层只存哈希 + 长度，不落用户正文。
 *  用途仅限「同 key 同载荷重按 = 运输重试」的判等，不需要可逆。 */
export function sendPayloadFingerprint(payload: string): string {
  // FNV-1a 64 位（BigInt）：跨环境确定、无依赖。碰撞在「同 key 同长度不同文」时
  // 只会导致一次多余的后端 action_conflict 拒绝，不会造成重复投递。
  let hash = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (let index = 0; index < payload.length; index += 1) {
    hash ^= BigInt(payload.charCodeAt(index));
    hash = (hash * prime) & mask;
  }
  return `${hash.toString(16)}:${payload.length}`;
}

/** 持久层失败原因（用于向用户说明「为什么没发」）。 */
export type WorkspaceSendError =
  | "storage_unavailable" // 无 IndexedDB / 库打不开 / 被判为不支持
  | "storage_quota" // 配额耗尽
  | "storage_failed"; // 其它读写/序列化失败

/** 持久槽认领结果（`ok` 之外都是「不可写」）。 */
export type SendSlotClaimResult =
  | {
      kind: "ok";
      actionId: string;
      /** 历史字段：T05 返修后同一 actionId 不再授予写权，恒为 false。 */
      reusedActionId: boolean;
    }
  | { kind: "pending_original"; record: PersistentSendSlot }
  | { kind: "slot_busy"; record: PersistentSendSlot }
  | { kind: "stale_view"; record: PersistentSendSlot }
  | { kind: "rejected"; error: WorkspaceSendError };

/** 认领时对**内存未决身份**的显式转移意图（插槽判定不看它；只用于内存 CAS）：
 *  - 缺省：全新动作（要求当前无未决动作）；
 *  - `replace`：人工继续——用后继动作替换原动作（原动作已确认无写出权）；
 *  - `retry`：明确未送达后的重试——沿原动作建立后继（`allowSettledRetry` 时）。 */
export type PersistentClaimTransition =
  | { kind: "replace"; predecessorActionId: string }
  | { kind: "retry"; predecessorActionId: string; allowSettledRetry: boolean };

/** **T05**：提交时冻结的已证目标（host / session / generation）。
 *  认领只在槽内记录与本次目标一致时成立；核对原 ID 也必须按它，不从重挂后的
 *  连接重新推断（工具维度由 key 内的 `agentType` 绑定）。 */
export interface PersistentSendTarget {
  /** 提交时已确认的 host 身份；未证明为 null（绝不冒充已证）。 */
  hostId: string | null;
  /** 工具内唯一会话身份；未证明为 null。 */
  sessionId: string | null;
  /** 直发冻结的原 generation（入队/非 ZCode 通道为 null）。 */
  generation: number | null;
}

/** **T05**：原动作的只读核对身份（刷新/新标签只能按它 GET 原 ID）。 */
export interface PersistentSendVerify {
  hostId: string;
  sessionId: string;
  generation: number | null;
  mode: "send" | "enqueue";
}

/** 持久槽记录（跨标签/跨刷新唯一身份；字段全部可序列化）。 */
export interface PersistentSendSlot {
  /** 目标 key = `<主机 scope>|<agentType>:<id>`（既是分区键也是记录键）。 */
  key: string;
  /** 原动作 ID：后端按它去重；**不再**因同 ID 授予第二次写权。 */
  actionId: string;
  /** 动作模式：直发 / 入队（两者竞争同一槽）。 */
  mode: "send" | "enqueue";
  /** 提交时冻结的配对代际（只作诊断；**不是**跨页身份证明）。 */
  pairingEpoch: number;
  /** 提交时冻结的草稿版本：迟到回执只清这一版。 */
  draftVersion: number;
  /** 提交时冻结的附件批次：迟到回执只清这一批。 */
  attachmentIds: string[];
  /** 载荷指纹：同 key 同载荷判等（不落正文）。 */
  payload: string;
  /** **T05**：提交时冻结的已证目标。 */
  target: PersistentSendTarget;
  /** **T05**：原动作的只读核对身份（null = 该通道没有按原 ID 核对的接口）。 */
  verify: PersistentSendVerify | null;
  /** 阶段：in_flight（认领中/正在发）/ unknown（等只读核对）/ settled（已结算墓碑）。 */
  phase: "in_flight" | "unknown" | "settled";
  /** 认领者标识（store 级随机 id）：结算后用于区分同页版本与跨页旧稿，不能越过未决。 */
  claimant: string;
  /** 认领时间（仅用于陈旧展示，不作身份）。 */
  claimedAt: number;
  /** 认领者页面（store 实例）创建时刻。只用于区分「结算后新建的页面」与
   *  「结算时已经开着的旧视图」——前者允许重新输入后的新认领，后者只读。 */
  pageStartedAt: number;
  /** 结算时刻（仅 `settled` 墓碑有意义；0 = 未结算/旧记录）。 */
  settledAt: number;
}

/** 后继动作接管原槽的结果（调用方必须等待并据此决定是否切换内存身份）。 */
export type SlotReplaceResult = "replaced" | "mismatch" | "error";

/** 后继动作的完整核对身份：与原 ID 在**同一个事务**里原子提交。 */
export interface PersistentSuccessorIdentity {
  actionId: string;
  target: PersistentSendTarget;
  verify: PersistentSendVerify | null;
}

/** **T05**：持久槽物理位置。
 *
 *  - 库名固定（同源一个库）：不依赖 localStorage / Web Locks / 安装身份；
 *  - 一个 object store（`keyPath: "key"`），key 本身已按 host/tool/session 分区；
 *  - 旧版 `tuvis-mobile-send-slot-*` 分库在首次打开时保守归并未决记录。 */
const SEND_SLOT_DB_NAME = "tuvis-mobile-send-slot";
const SEND_SLOT_DB_VERSION = 4;
const SEND_SLOT_OBJECT_STORE = "slots";
const SEND_SLOT_META_STORE = "meta";
/** **T05**：迁移冲突的旧动作暂存（只读核对入口，每目标一条）。 */
const SEND_SLOT_ORPHAN_STORE = "orphans";
const SEND_SLOT_LEGACY_PREFIX = "tuvis-mobile-send-slot-";
const SEND_SLOT_MIGRATION_PREFIX = "migration:v1:";
const SEND_SLOT_HINT_PREFIX = "tuvis.mobile.slot.hint.v1:";

/** 旧分库迁移日志（持久在固定库 `meta` 里）。
 *
 *  - `status: "complete"` = 该旧库已逐条对账并原子记录下来（含 mergedIds）；
 *  - `mergedIds` = 已归并或已判定「新库已有事实」的 legacy actionId。重跑时这些
 *    动作即使在新库已被结算删除，也**绝不重新导入**（防止结算后复活）。 */
interface SlotMigrationJournal {
  id: string;
  /** complete = 该旧库全部未决都已**真正**归并或被新库已结算事实取代；partial =
   *  仍有「因目标被占而未归并」的未决（不得声称完成）。 */
  status: "complete" | "partial";
  /** 已真正写入固定库（或已被新库结算事实取代）的 legacy actionId。 */
  mergedIds: string[];
  /** 因目标键冲突（其它**不同 ID** 的未决/墓碑）而未归并的 legacy 动作。 */
  pending: Array<{ actionId: string; key: string }>;
  at: number;
}

/** 生成一个 store 级认领者标识（生产里每页恰好一个 App store）。
 *  只用于诊断与草稿归属，**不是**业务身份，也不再用于越过未决。 */
function newTabClaimant(): string {
  try {
    return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  } catch {
    return "tab";
  }
}

/** 孤儿记录主键：同一目标可有多条冲突旧动作（按 actionId 区分）。 */
function orphanId(key: string, actionId: string): string {
  return `${key}\u0000${actionId}`;
}

function asOrphanRecord(record: PersistentSendSlot): PersistentSendSlot & { id: string } {
  return { ...record, id: orphanId(record.key, record.actionId) };
}

function slotHintKey(key: string): string {
  return `${SEND_SLOT_HINT_PREFIX}${encodeURIComponent(key)}`;
}

/** 「该目标可能存在待恢复的槽」提示（本地缓存，**不参与任何判定**）。
 *  为什么需要：挂载即读 IDB 会给每个会话详情开一次事务（并留下一个 macrotask）；
 *  有提示才读，普通会话零代价。提示丢失的最坏结果只是少一次恢复展示——认领命中
 *  未决时仍会从权威记录恢复只读身份（见 `claimPersistentSend`）。 */
function readSlotHint(key: string): boolean {
  try {
    if (typeof localStorage === "undefined" || localStorage === null) return false;
    return localStorage.getItem(slotHintKey(key)) === "1";
  } catch {
    return false;
  }
}

function writeSlotHint(key: string, present: boolean): void {
  try {
    if (typeof localStorage === "undefined" || localStorage === null) return;
    if (present) localStorage.setItem(slotHintKey(key), "1");
    else localStorage.removeItem(slotHintKey(key));
  } catch {
    /* 提示是缓存：写失败只影响下次挂载是否多读一次 IDB */
  }
}

/** 固定库连接缓存（同源一个库；测试重置时由 `resetPersistentSendSlotForTests` 关闭）。 */
let slotDbPromise: Promise<IDBDatabase> | null = null;
/** 旧分库迁移结论：
 *  - `global` = 无法枚举/打开/读取旧库（不知道影响哪些键）→ 所有认领拒绝；
 *  - `keys` = 已知的「因目标键冲突而未归并」的键 → 只拒绝这些键的认领（其余
 *    目标仍可正常写）。两者都是「迁移未证明完整」的 fail-closed 表现。 */
let migrationBlock: { global: boolean; keys: Set<string> } = { global: false, keys: new Set() };

function openSlotDatabase(): Promise<IDBDatabase> {
  if (slotDbPromise !== null) return slotDbPromise;
  const promise = new Promise<IDBDatabase>((resolve, reject) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(SEND_SLOT_DB_NAME, SEND_SLOT_DB_VERSION);
    } catch (error) {
      reject(error);
      return;
    }
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(SEND_SLOT_OBJECT_STORE))
        db.createObjectStore(SEND_SLOT_OBJECT_STORE, { keyPath: "key" });
      if (!db.objectStoreNames.contains(SEND_SLOT_META_STORE))
        db.createObjectStore(SEND_SLOT_META_STORE, { keyPath: "id" });
      const transaction = request.transaction;
      if (db.objectStoreNames.contains(SEND_SLOT_ORPHAN_STORE)) {
        // v4：同一目标可有多条冲突旧动作（A/B/C 依次核对）。旧的 keyPath "key"
        // 店无法容纳多条 → 升级事务内**逐条搬到新主键**；迁移日志**原样保留**
        // （清日志会让旧分库把 v3 已核对删除的动作重新列为未决而复活）。
        // 旧店读失败 → abort 整个升级（open 失败 → 认领零 POST），不静默丢数据。
        const existing = transaction?.objectStore(SEND_SLOT_ORPHAN_STORE);
        if (existing !== undefined && existing.keyPath !== "id") {
          let read: IDBRequest;
          try {
            read = existing.getAll();
          } catch {
            try {
              transaction?.abort();
            } catch {
              /* 已回滚 */
            }
            return;
          }
          read.onerror = () => {
            // 旧店读失败 → abort 整个升级（open 失败 → 认领零 POST），不静默丢数据。
            try {
              transaction?.abort();
            } catch {
              /* 已回滚 */
            }
          };
          read.onsuccess = () => {
            const carried = (Array.isArray(read.result) ? read.result : [])
              .map((entry) => parsePersistentSlot(entry))
              .filter((entry): entry is PersistentSendSlot => entry !== null);
            db.deleteObjectStore(SEND_SLOT_ORPHAN_STORE);
            const orphans = db.createObjectStore(SEND_SLOT_ORPHAN_STORE, { keyPath: "id" });
            orphans.createIndex("key", "key", { unique: false });
            for (const record of carried) orphans.put(asOrphanRecord(record));
          };
          return;
        }
      }
      if (!db.objectStoreNames.contains(SEND_SLOT_ORPHAN_STORE)) {
        const orphans = db.createObjectStore(SEND_SLOT_ORPHAN_STORE, { keyPath: "id" });
        orphans.createIndex("key", "key", { unique: false });
      } else {
        const orphans = transaction?.objectStore(SEND_SLOT_ORPHAN_STORE);
        if (orphans !== undefined && !orphans.indexNames.contains("key"))
          orphans.createIndex("key", "key", { unique: false });
      }
    };
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => {
        db.close();
        if (slotDbPromise === promise) slotDbPromise = null;
      };
      resolve(db);
    };
    request.onerror = () => reject(request.error ?? new Error("send_slot_open_failed"));
    // onblocked：旧连接仍持有旧版本时等它关闭，不主动失败（失败会误报无能力）。
  }).then(async (db) => {
    migrationBlock = await migrateLegacySlotDatabases(db);
    return db;
  });
  slotDbPromise = promise;
  promise.catch(() => {
    if (slotDbPromise === promise) slotDbPromise = null;
  });
  return promise;
}

/** 打开旧版分库（存在则按当前版本打开；不存在返回 null）。 */
function openLegacySlotDatabase(name: string): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(name);
    } catch {
      resolve(null);
      return;
    }
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
}

/** 读旧库全部槽记录；失败必须显式返回 ok=false（不能当空库）。 */
function readLegacySlotRecords(
  db: IDBDatabase
): Promise<{ ok: boolean; records: PersistentSendSlot[] }> {
  return new Promise((resolve) => {
    if (!db.objectStoreNames.contains(SEND_SLOT_OBJECT_STORE)) {
      // 没有 slots 店 = 该库从未写过槽（等价空库，不是失败）。
      resolve({ ok: true, records: [] });
      return;
    }
    let transaction: IDBTransaction;
    try {
      transaction = db.transaction(SEND_SLOT_OBJECT_STORE, "readonly");
    } catch {
      resolve({ ok: false, records: [] });
      return;
    }
    let records: PersistentSendSlot[] = [];
    transaction.oncomplete = () => resolve({ ok: true, records });
    transaction.onabort = () => resolve({ ok: false, records: [] });
    transaction.onerror = () => resolve({ ok: false, records: [] });
    const read = transaction.objectStore(SEND_SLOT_OBJECT_STORE).getAll();
    read.onsuccess = () => {
      const raw = Array.isArray(read.result) ? read.result : [];
      records = raw
        .map((entry) => parsePersistentSlot(entry))
        .filter((entry): entry is PersistentSendSlot => entry !== null);
    };
    read.onerror = () => {
      records = [];
    };
  });
}

/** 读某旧库的迁移日志（读失败返回 null = 未证明完成）。 */
function readMigrationJournal(
  db: IDBDatabase,
  legacyName: string
): Promise<SlotMigrationJournal | null> {
  return new Promise((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = db.transaction(SEND_SLOT_META_STORE, "readonly");
    } catch {
      resolve(null);
      return;
    }
    let journal: SlotMigrationJournal | null = null;
    transaction.oncomplete = () => resolve(journal);
    transaction.onabort = () => resolve(null);
    transaction.onerror = () => resolve(null);
    const read = transaction
      .objectStore(SEND_SLOT_META_STORE)
      .get(`${SEND_SLOT_MIGRATION_PREFIX}${legacyName}`);
    read.onsuccess = () => {
      const value = read.result as SlotMigrationJournal | undefined;
      if (
        value !== undefined &&
        value !== null &&
        (value.status === "complete" || value.status === "partial") &&
        Array.isArray(value.mergedIds) &&
        Array.isArray(value.pending)
      ) {
        journal = value;
      }
    };
    read.onerror = () => {
      journal = null;
    };
  });
}

/**
 * 把一个旧库的全部记录在**单个事务**里归并进固定库，并在同一事务内重读/更新
 * 迁移日志。
 *
 * 为什么日志必须在事务内重读：两个页面同时冷启动时，页面 A 导入旧未决 A 并随后
 * 结算删除它；页面 B 若在事务外读到「无日志」，就会拿旧记录再导入一次（复活）。
 * 事务内重读让后到的事务看到先到者写下的 `mergedIds/status`，从而跳过或只处理
 * 仍未归并的条目。
 *
 * 冲突语义：
 * - 目标键已存在**未决**记录（另一旧库/本页动作）→ 本条**不归并**，记入
 *   `pendingIds`，日志 `partial`（绝不声称完成——否则前一条被结算后本条就消失）；
 * - 目标键已存在**已结算墓碑** → 新库事实更权威（上一轮裁决：旧未决不得覆盖新
 *   结算事实）→ 记入 `mergedIds`（已对账/已取代），不导入。
 */
function mergeLegacySlots(
  db: IDBDatabase,
  legacyName: string,
  records: PersistentSendSlot[]
): Promise<{ status: "complete" | "partial" | "error"; pendingKeys: string[] }> {
  return new Promise((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = db.transaction(
        [SEND_SLOT_OBJECT_STORE, SEND_SLOT_META_STORE, SEND_SLOT_ORPHAN_STORE],
        "readwrite"
      );
    } catch {
      resolve({ status: "error", pendingKeys: [] });
      return;
    }
    let failed = false;
    let outcome: "complete" | "partial" | "error" = "error";
    let pendingKeys: string[] = [];
    const fail = () => {
      if (failed) return;
      failed = true;
      try {
        transaction.abort();
      } catch {
        /* 已回滚 */
      }
    };
    transaction.oncomplete = () => resolve({ status: outcome, pendingKeys });
    transaction.onabort = () => resolve({ status: "error", pendingKeys: [] });
    transaction.onerror = () => resolve({ status: "error", pendingKeys: [] });
    const slots = transaction.objectStore(SEND_SLOT_OBJECT_STORE);
    const meta = transaction.objectStore(SEND_SLOT_META_STORE);
    const orphans = transaction.objectStore(SEND_SLOT_ORPHAN_STORE);
    const journalId = `${SEND_SLOT_MIGRATION_PREFIX}${legacyName}`;
    // 事务内重读日志（跨页交错时以先到者写下的进度为准）。
    const readJournal = meta.get(journalId);
    readJournal.onerror = fail;
    readJournal.onsuccess = () => {
      const raw = readJournal.result as SlotMigrationJournal | undefined;
      const merged = new Set<string>(Array.isArray(raw?.mergedIds) ? raw.mergedIds : []);
      if (raw?.status === "complete") {
        outcome = "complete";
        return;
      }
      const pending = new Map<string, string>();
      for (const entry of Array.isArray(raw?.pending) ? raw.pending : []) {
        if (entry !== null && typeof entry === "object") pending.set(entry.actionId, entry.key);
      }
      const unresolved = records.filter(
        (record) => record.phase !== "settled" && !merged.has(record.actionId)
      );
      let remaining = unresolved.length;
      const finish = () => {
        const status = pending.size === 0 ? "complete" : "partial";
        const write = meta.put({
          id: journalId,
          status,
          mergedIds: [...merged],
          pending: [...pending.entries()].map(([actionId, key]) => ({ actionId, key })),
          at: Date.now(),
        });
        write.onerror = fail;
        write.onsuccess = () => {
          outcome = status;
          pendingKeys = [...pending.values()];
        };
      };
      if (remaining === 0) {
        finish();
        return;
      }
      for (const record of unresolved) {
        const read = slots.get(record.key);
        read.onerror = fail;
        read.onsuccess = () => {
          const existing = parsePersistentSlot(read.result);
          if (existing === null) {
            const write = slots.put(record);
            write.onerror = fail;
            merged.add(record.actionId);
            pending.delete(record.actionId);
          } else if (existing.actionId === record.actionId) {
            // **同 ID**（无论未决还是墓碑）才是该动作已被对账/结算的证据。
            merged.add(record.actionId);
            pending.delete(record.actionId);
          } else {
            // 不同 ID 的未决/墓碑都不能证明这条旧动作。**每一条**都放进 orphans
            // （按 actionId 唯一）交给用户按原 ID 依次只读核对——A/B/C 三旧库不会
            // 互相挤掉，也不占用迁移 pending（pending 只留给真正无法暂存的情况）。
            const write = orphans.put(
              asOrphanRecord({ ...record, phase: "unknown", settledAt: 0 })
            );
            write.onerror = fail;
            write.onsuccess = () => writeSlotHint(record.key, true);
            merged.add(record.actionId);
            pending.delete(record.actionId);
          }
          remaining -= 1;
          if (remaining === 0) finish();
        };
      }
    };
  });
}

/**
 * 旧分库 → 固定库的保守归并（打开固定库时执行一次；幂等、不删旧库）。
 *
 * 返回 `complete` 仅当：枚举成功、每个旧库都成功打开/读取、且每个旧库的归并事务
 * 都以 `complete` 提交（没有「因冲突未归并」的未决）。任何一步失败 = `incomplete`
 * → 认领一律拒绝（只读），下一次打开再重试。没有 `indexedDB.databases()` 的环境
 * 无法证明「没有旧库」→ 同样按未证明处理。
 */
async function migrateLegacySlotDatabases(
  db: IDBDatabase
): Promise<{ global: boolean; keys: Set<string> }> {
  const blocked = { global: false, keys: new Set<string>() };
  const enumerate = indexedDB.databases;
  if (typeof enumerate !== "function") return { global: true, keys: blocked.keys };
  let list: IDBDatabaseInfo[];
  try {
    list = await enumerate.call(indexedDB);
  } catch {
    return { global: true, keys: blocked.keys };
  }
  for (const info of list) {
    const name = info.name ?? "";
    if (name === SEND_SLOT_DB_NAME || !name.startsWith(SEND_SLOT_LEGACY_PREFIX)) continue;
    // 事务外预读仅用于跳过已完成的库（省一次旧库读）；权威判定在事务内。
    const preflight = await readMigrationJournal(db, name);
    if (preflight?.status === "complete") continue;
    const legacy = await openLegacySlotDatabase(name);
    if (legacy === null) {
      blocked.global = true;
      continue;
    }
    const read = await readLegacySlotRecords(legacy);
    legacy.close();
    if (!read.ok) {
      blocked.global = true;
      continue;
    }
    const merged = await mergeLegacySlots(db, name, read.records);
    if (merged.status === "error") blocked.global = true;
    for (const key of merged.pendingKeys) blocked.keys.add(key);
  }
  return blocked;
}

/** **仅测试**：关闭缓存连接但不删库——模拟「同一个库、新页面（新 JS 上下文）」，
 *  用于验证迁移日志在跨页重开时不会把已结算的旧动作重新导入。 */
export async function reopenPersistentSendSlotForTests(): Promise<void> {
  const pending = slotDbPromise;
  slotDbPromise = null;
  migrationBlock = { global: false, keys: new Set() };
  if (pending !== null) {
    try {
      (await pending).close();
    } catch {
      /* 打开失败的缓存无需关闭 */
    }
  }
}

/** 打开持久槽库；任何不可用都折成可展示的失败原因（调用方零 POST）。 */
async function slotDatabase(): Promise<
  { ok: true; db: IDBDatabase } | { ok: false; error: WorkspaceSendError }
> {
  if (typeof indexedDB === "undefined" || indexedDB === null)
    return { ok: false, error: "storage_unavailable" };
  try {
    return { ok: true, db: await openSlotDatabase() };
  } catch (error) {
    return { ok: false, error: classifyStorageError(error) };
  }
}

function classifyStorageError(error: unknown): WorkspaceSendError {
  const name =
    typeof error === "object" && error !== null && "name" in error
      ? String((error as { name?: unknown }).name ?? "")
      : "";
  const message = error instanceof Error ? error.message : String(error ?? "");
  if (name === "QuotaExceededError" || /quota/i.test(message)) return "storage_quota";
  if (
    name === "SecurityError" ||
    name === "InvalidStateError" ||
    name === "NotSupportedError" ||
    name === "UnknownError"
  )
    return "storage_unavailable";
  return "storage_failed";
}

function parsePersistentSlot(raw: unknown): PersistentSendSlot | null {
  if (raw === null || raw === undefined || typeof raw !== "object") return null;
  try {
    const value = raw as Partial<PersistentSendSlot>;
    if (typeof value.key !== "string" || value.key === "") return null;
    if (typeof value.actionId !== "string" || value.actionId === "") return null;
    if (value.mode !== "send" && value.mode !== "enqueue") return null;
    if (typeof value.pairingEpoch !== "number") return null;
    if (typeof value.draftVersion !== "number") return null;
    if (!Array.isArray(value.attachmentIds)) return null;
    if (typeof value.payload !== "string") return null;
    if (value.phase !== "in_flight" && value.phase !== "unknown" && value.phase !== "settled")
      return null;
    if (typeof value.claimant !== "string") return null;
    if (typeof value.claimedAt !== "number") return null;
    const rawTarget = value.target as Partial<PersistentSendTarget> | null | undefined;
    const rawVerify = value.verify as Partial<PersistentSendVerify> | null | undefined;
    return {
      key: value.key,
      actionId: value.actionId,
      mode: value.mode,
      pairingEpoch: value.pairingEpoch,
      draftVersion: value.draftVersion,
      attachmentIds: value.attachmentIds.filter((id): id is string => typeof id === "string"),
      payload: value.payload,
      target: {
        hostId:
          rawTarget !== null && rawTarget !== undefined && typeof rawTarget.hostId === "string"
            ? rawTarget.hostId
            : null,
        sessionId:
          rawTarget !== null && rawTarget !== undefined && typeof rawTarget.sessionId === "string"
            ? rawTarget.sessionId
            : null,
        generation:
          rawTarget !== null && rawTarget !== undefined && typeof rawTarget.generation === "number"
            ? rawTarget.generation
            : null,
      },
      verify:
        rawVerify !== null &&
        rawVerify !== undefined &&
        typeof rawVerify.hostId === "string" &&
        rawVerify.hostId !== "" &&
        typeof rawVerify.sessionId === "string" &&
        rawVerify.sessionId !== ""
          ? {
              hostId: rawVerify.hostId,
              sessionId: rawVerify.sessionId,
              generation: typeof rawVerify.generation === "number" ? rawVerify.generation : null,
              mode: rawVerify.mode === "enqueue" ? "enqueue" : "send",
            }
          : null,
      phase: value.phase,
      claimant: value.claimant,
      claimedAt: value.claimedAt,
      pageStartedAt: typeof value.pageStartedAt === "number" ? value.pageStartedAt : 0,
      settledAt: typeof value.settledAt === "number" ? value.settledAt : 0,
    };
  } catch {
    return null;
  }
}

/** 同一目标的已证身份是否一致（host / session / generation）。 */
function sameSlotTarget(a: PersistentSendTarget, b: PersistentSendTarget): boolean {
  return a.hostId === b.hostId && a.sessionId === b.sessionId && a.generation === b.generation;
}

/** 目标是否有**已证**主机身份（未证 = null/空串，不得冒充已证）。 */
function isHostProven(target: PersistentSendTarget): boolean {
  return typeof target.hostId === "string" && target.hostId !== "";
}

/** 工作区键的 scope 是否明示「主机身份未确认」（App 的 `origin|unconfirmed` 约定）。
 *  生产里确认前的 scope 恒为 `unconfirmed`；确认后是已证 hostId。 */
function keyScopeMarksUnconfirmed(key: string): boolean {
  const parts = key.split("|");
  return parts.length >= 3 && parts[1] === "unconfirmed";
}

/** 从工作区键解析可信目标身份：`<scope>|<agentType>:<sessionId>`。
 *  - tool/session 取最后一段（必须含 `:`）；scope 是它前面的全部内容（生产里
 *    含 origin 与已证 hostId）；
 *  - 键不含身份段（独立渲染的合成键）→ 返回 null，由调用方退回记录自身身份。 */
/** 键里的主机分区段：`<origin>|<host>|<agentType>:<sessionId>` 的第二段。
 *  要求 origin 是 URL（含 `://`）——`local|...`、纯合成键一律返回空串，
 *  绝不把整个 scope 或 `local` 当成 hostId。 */
function hostPartitionOfKey(key: string): string {
  const parts = key.split("|");
  if (parts.length < 3) return "";
  if (!parts[0].includes("://")) return "";
  const host = parts[1] ?? "";
  return host === "unconfirmed" ? "" : host;
}

function parseKeyIdentity(
  key: string
): { tool: string; sessionId: string; scopeHost: string } | null {
  const parts = key.split("|");
  const identity = parts[parts.length - 1] ?? "";
  const colon = identity.indexOf(":");
  if (colon <= 0 || colon === identity.length - 1) return null;
  return {
    tool: identity.slice(0, colon),
    sessionId: identity.slice(colon + 1),
    scopeHost: parts.slice(0, -1).join("|"),
  };
}

/**
 * **T05 / Blocker 3**：认领目标是否已证（host / tool / session 一致且齐全）。
 *
 * - 未证分区（生产 `origin|unconfirmed|...`）→ 拒绝；
 * - 键里有身份段时，记录冻结的 sessionId（target/verify）必须与键一致；
 * - host：记录 target / verify / scope 三者之一非空才算已证（生产 scope 含已证
 *   hostId；未证目标不得因「槽是空的」取得写权）；
 * - 带 generation 的直发（ZCode 通道）必须带**完整核对身份**：verify 存在、
 *   hostId/sessionId 非空、mode 与记录一致、generation 是数字；
 * - 入队同样必须有核对身份（原 requestId 的只读通道）。
 */
function claimTargetProven(record: PersistentSendSlot, key: string): boolean {
  if (keyScopeMarksUnconfirmed(key)) return false;
  const identity = parseKeyIdentity(key);
  const partition = hostPartitionOfKey(key);
  if (identity !== null) {
    if (record.target.sessionId !== null && record.target.sessionId !== identity.sessionId)
      return false;
    if (record.verify !== null && record.verify.sessionId !== identity.sessionId) return false;
  }
  const sessionId = record.target.sessionId ?? record.verify?.sessionId ?? identity?.sessionId;
  if (sessionId === null || sessionId === undefined || sessionId === "") return false;
  // 主机必须来自**明确冻结**的来源（target/verify）；键里的主机分区只做一致性
  // 比对与合成键兜底，绝不把整个 scope 当 hostId，也不把「scope 非空」当证明。
  const frozenHost = record.target.hostId ?? record.verify?.hostId ?? "";
  // 键里没有可解析的目标身份时，必须由记录冻结完整目标（host+session）；合成键
  // 不能仅凭「恰好带了个 session」获得写权。
  if (identity === null && frozenHost === "") return false;
  if (frozenHost !== "" && partition !== "" && frozenHost !== partition) return false;
  if (frozenHost === "") {
    // 需要**持久认领**的 Codex 同样必须有已证主机（生产由 /host 冻结；写边界
    // 的 expectedHostId 与槽记录同源）——standalone/合成键不能凭空主机拿写权。
    if (
      partition !== "" ||
      identity?.tool === "zcode" ||
      identity?.tool === "codex" ||
      record.mode === "enqueue"
    )
      return false;
  }
  if (record.verify !== null) {
    if (record.verify.hostId === "") return false;
    if (record.verify.mode !== record.mode) return false;
    if (record.verify.mode === "send" && typeof record.verify.generation !== "number") return false;
  } else if (
    record.mode === "enqueue" ||
    typeof record.target.generation === "number" ||
    identity?.tool === "zcode"
  ) {
    return false;
  }
  return true;
}

/** 认领判定（纯函数；在 IndexedDB 事务的 `get` 回调里**同步**求值）。 */
type SlotClaimDecision =
  { kind: "write"; record: PersistentSendSlot } | { kind: "keep"; result: SendSlotClaimResult };

/**
 * 同目标槽的认领判定（顺序固定：先 phase，后目标）：
 *
 * 1. 无记录 → 写入本动作；
 * 2. **未决（in_flight/unknown）→ 一律 `pending_original`（只读）**。同 claimant、
 *    同 actionId、更高 pairingEpoch、草稿版本、时间先后都不授权第二次写；
 * 3. 已结算墓碑（settled）：
 *    - 目标不一致：墓碑只挡「已证目标」被「未证目标」覆盖；其余目标不同 = 不是
 *      本次动作的水位 → 可写；
 *    - 同目标：草稿版本只在本页递增。结算后新建的页面从零开始，不能与旧页比大小。
 *      已打开的其它页面即使版本更大，也要有结算后的改稿证据。
 *
 * 注意：`pairingEpoch` 只是页面内计数，**不再**参与任何跨越未决的判定。
 */
function decidePersistentClaim(
  record: PersistentSendSlot,
  current: PersistentSendSlot | null,
  draftEditedAt: number
): SlotClaimDecision {
  if (current === null) return { kind: "write", record };
  if (current.phase !== "settled")
    return { kind: "keep", result: { kind: "pending_original", record: current } };
  if (!sameSlotTarget(current.target, record.target)) {
    if (isHostProven(current.target) && !isHostProven(record.target))
      return { kind: "keep", result: { kind: "stale_view", record: current } };
    return { kind: "write", record };
  }
  if (record.draftVersion > current.draftVersion) {
    if (
      record.claimant !== current.claimant &&
      record.pageStartedAt < current.settledAt &&
      draftEditedAt <= current.settledAt
    )
      return { kind: "keep", result: { kind: "stale_view", record: current } };
    return { kind: "write", record };
  }
  if (record.draftVersion < current.draftVersion) {
    if (current.settledAt > 0 && record.pageStartedAt > current.settledAt)
      return { kind: "write", record };
    return { kind: "keep", result: { kind: "stale_view", record: current } };
  }
  // 页面创建时刻与结算时刻可能落在同一毫秒（同一 tick 内 new store + settle）：
  // 用 >= 让「结算后新建的页面」在最坏情况下也能新认领；结算前就存在的慢页
  // 其 pageStartedAt 严格早于 settledAt，仍被挡。
  if (record.pageStartedAt >= current.settledAt) return { kind: "write", record };
  return { kind: "keep", result: { kind: "stale_view", record: current } };
}

/**
 * 在**单个 readwrite 事务**内完成「读 → 判定 → 条件写」，事务提交后返回判定。
 *
 * 事务 scope 冲突时浏览器把同源其它页面的事务排在后面，所以两个标签的
 * 「读-比较-写」不会交错——这就是跨页面原子认领。
 * `decide` 在 `get` 的 success 回调里同步执行（此时事务仍 active），写请求与读
 * 请求属于同一事务；只有事务 **commit** 后才返回 `ok`。
 */
function runSlotClaimTransaction(
  db: IDBDatabase,
  key: string,
  canWrite: boolean,
  decide: (current: PersistentSendSlot | null) => SlotClaimDecision
): Promise<SendSlotClaimResult> {
  return new Promise<SendSlotClaimResult>((resolve) => {
    let settled = false;
    const finish = (result: SendSlotClaimResult) => {
      if (settled) return;
      settled = true;
      resolve(result);
    };
    let transaction: IDBTransaction;
    try {
      // **T05（第七轮）**：孤儿资格检查与槽写入必须在**同一个**覆盖 slots+orphans
      // 的 readwrite 事务里——分开读会因孤儿读失败被当成「空槽」而绕过未核对的 B。
      transaction = db.transaction([SEND_SLOT_OBJECT_STORE, SEND_SLOT_ORPHAN_STORE], "readwrite");
    } catch (error) {
      finish({ kind: "rejected", error: classifyStorageError(error) });
      return;
    }
    let decided: SlotClaimDecision | null = null;
    let outcome: SendSlotClaimResult | null = null;
    let wrote = false;
    let failure: unknown = null;
    transaction.oncomplete = () => {
      if (failure !== null || (outcome === null && decided === null)) {
        finish({ kind: "rejected", error: classifyStorageError(failure) });
        return;
      }
      if (outcome !== null) {
        finish(outcome);
        return;
      }
      if (decided === null || (decided.kind === "write" && !wrote)) {
        finish({ kind: "rejected", error: "storage_failed" });
        return;
      }
      finish(
        decided.kind === "write"
          ? { kind: "ok", actionId: decided.record.actionId, reusedActionId: false }
          : decided.result
      );
    };
    transaction.onabort = () =>
      finish({ kind: "rejected", error: classifyStorageError(transaction.error ?? failure) });
    transaction.onerror = () =>
      finish({ kind: "rejected", error: classifyStorageError(transaction.error ?? failure) });
    const slots = transaction.objectStore(SEND_SLOT_OBJECT_STORE);
    const orphans = transaction.objectStore(SEND_SLOT_ORPHAN_STORE);
    let orphanRead: IDBRequest;
    try {
      orphanRead = orphans.index("key").getAll(key);
    } catch (error) {
      finish({ kind: "rejected", error: classifyStorageError(error) });
      return;
    }
    orphanRead.onerror = () => {
      failure = orphanRead.error;
    };
    orphanRead.onsuccess = () => {
      // 任何未收敛的迁移孤儿都优先只读核对（先于槽内墓碑的水位判定）。
      const unresolved = (Array.isArray(orphanRead.result) ? orphanRead.result : [])
        .map((entry) => parsePersistentSlot(entry))
        .filter((entry): entry is PersistentSendSlot => entry !== null && entry.phase !== "settled")
        .sort((a, b) => a.claimedAt - b.claimedAt || a.actionId.localeCompare(b.actionId));
      if (unresolved.length > 0) {
        outcome = { kind: "pending_original", record: unresolved[0] };
        return;
      }
      let slotRead: IDBRequest;
      try {
        slotRead = slots.get(key);
      } catch (error) {
        failure = error;
        try {
          transaction.abort();
        } catch {
          /* 已回滚 */
        }
        return;
      }
      slotRead.onerror = () => {
        failure = slotRead.error;
      };
      slotRead.onsuccess = () => {
        try {
          decided = decide(parsePersistentSlot(slotRead.result));
          if (decided.kind === "keep") return;
          if (!canWrite) {
            // 迁移未证明完整（全局或该键冲突）→ 只读，不写。
            decided = null;
            outcome = { kind: "rejected", error: "storage_unavailable" };
            return;
          }
          const write = slots.put(decided.record);
          write.onsuccess = () => {
            wrote = true;
          };
          write.onerror = () => {
            failure = write.error;
          };
        } catch (error) {
          failure = error;
          try {
            transaction.abort();
          } catch {
            /* 已在回滚流程里 */
          }
        }
      };
    };
  });
}

/**
 * 结算原槽（**只由原属主完成**）：事务内按 `actionId` 条件写，**只在 commit 后
 * 报成功**（abort/error 一律 false）。重复释放收敛：槽已空或已是同 ID 墓碑 → true。
 *
 * - `confirmed`：写一条 `settled` 墓碑（保留草稿版本水位与 settledAt）；
 * - `not_sent`（`rejected`/确证零写）：删除记录 = 解锁。
 *
 * actionId 不匹配（迟到回执 / 已被后继替换）→ 一个字节都不改，返回 false。
 */
async function settlePersistentSlot(
  key: string,
  actionId: string,
  outcome: "confirmed" | "not_sent"
): Promise<boolean> {
  const database = await slotDatabase();
  if (!database.ok) return false;
  return new Promise<boolean>((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = database.db.transaction(
        [SEND_SLOT_OBJECT_STORE, SEND_SLOT_ORPHAN_STORE],
        "readwrite"
      );
    } catch {
      resolve(false);
      return;
    }
    let converged = false;
    // 事务内**只计算**「该目标是否已无任何未决」；清提示必须等 `oncomplete`
    // （提交成功）之后再做：事务回滚时提示必须保留，否则刷新后不再读权威槽，
    // 未决动作会从页面上「消失」。
    let clean = false;
    transaction.oncomplete = () => {
      if (converged && clean) writeSlotHint(key, false);
      resolve(converged);
    };
    transaction.onabort = () => resolve(false);
    transaction.onerror = () => resolve(false);
    const store = transaction.objectStore(SEND_SLOT_OBJECT_STORE);
    const orphans = transaction.objectStore(SEND_SLOT_ORPHAN_STORE);
    const verifyClean = (slotStillUnresolved: boolean) => {
      const check = orphans.index("key").getAll(key);
      check.onerror = () => {
        /* 检查失败：保留提示（宁可多读一次） */
      };
      check.onsuccess = () => {
        const remaining = (Array.isArray(check.result) ? check.result : [])
          .map((entry) => parsePersistentSlot(entry))
          .filter(
            (entry): entry is PersistentSendSlot => entry !== null && entry.phase !== "settled"
          );
        clean = !slotStillUnresolved && remaining.length === 0;
      };
    };
    const read = store.get(key);
    read.onsuccess = () => {
      const current = parsePersistentSlot(read.result);
      if (current !== null && current.actionId === actionId) {
        if (current.phase === "settled") {
          converged = true;
          verifyClean(false);
          return;
        }
        if (outcome === "not_sent") {
          const request = store.delete(key);
          request.onsuccess = () => {
            converged = true;
            verifyClean(false);
          };
          return;
        }
        const request = store.put({
          ...current,
          phase: "settled",
          // 保留原 claimant：同页清稿也会推进版本，切回原项目时可继续发送剩余附件。
          claimedAt: Date.now(),
          settledAt: Date.now(),
        });
        request.onsuccess = () => {
          converged = true;
          verifyClean(false);
        };
        return;
      }
      // 槽不匹配（或为空）：按原 ID 结算迁移冲突暂存的孤儿（同一事务）；删除后
      // 若该目标还有其它孤儿/未决槽，保留提示，不提前清。
      const orphanRead = orphans.get(orphanId(key, actionId));
      orphanRead.onsuccess = () => {
        const orphan = parsePersistentSlot(orphanRead.result);
        if (orphan === null) {
          // 两端都没有该动作：重复释放/槽本就为空。
          converged = current === null;
          if (converged) verifyClean(current !== null && current.phase !== "settled");
          return;
        }
        if (orphan.actionId !== actionId) return;
        const request = orphans.delete(orphanId(key, actionId));
        request.onsuccess = () => {
          converged = true;
          verifyClean(current !== null && current.phase !== "settled");
        };
      };
    };
  });
}

/**
 * 后继动作接管原槽（人工继续 / 明确的关联新动作）：同一事务内比较原 ID 后，
 * **原子提交完整后继核对身份**（actionId + target + verify，含 generation）。
 *
 * 调用方必须 `await` 并按结果决定是否切换内存身份：失败时保留原身份与锁。
 */
async function replacePersistentSlotAction(
  key: string,
  actionId: string,
  successor: PersistentSuccessorIdentity
): Promise<SlotReplaceResult> {
  const database = await slotDatabase();
  if (!database.ok) return "error";
  return new Promise<SlotReplaceResult>((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = database.db.transaction(SEND_SLOT_OBJECT_STORE, "readwrite");
    } catch {
      resolve("error");
      return;
    }
    let result: SlotReplaceResult = "mismatch";
    transaction.oncomplete = () => resolve(result);
    transaction.onabort = () => resolve("error");
    transaction.onerror = () => resolve("error");
    const store = transaction.objectStore(SEND_SLOT_OBJECT_STORE);
    const read = store.get(key);
    read.onsuccess = () => {
      const current = parsePersistentSlot(read.result);
      if (current === null || current.actionId !== actionId) return;
      if (current.phase === "settled") return;
      const write = store.put({
        ...current,
        actionId: successor.actionId,
        target: successor.target,
        verify: successor.verify,
        claimedAt: Date.now(),
      });
      write.onsuccess = () => {
        result = "replaced";
      };
    };
  });
}

/**
 * **统一提示清理入口（提交后生效）**：在一个覆盖 `slots` + `orphans` 的事务里
 * 重新确认该目标已无任何未决（槽或孤儿），只有事务**提交成功**后才清恢复提示。
 *
 * 与 `settlePersistentSlot` 共用同一判据：两处都不是「顺手清一下」，而是以权威
 * 库为准；回滚/读失败时提示保留（下次挂载仍会读库核对）。
 */
async function clearSlotHintWhenTargetClean(key: string): Promise<void> {
  const database = await slotDatabase();
  if (!database.ok) return;
  return new Promise<void>((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = database.db.transaction(
        [SEND_SLOT_OBJECT_STORE, SEND_SLOT_ORPHAN_STORE],
        "readwrite"
      );
    } catch {
      resolve();
      return;
    }
    let clean = false;
    transaction.oncomplete = () => {
      if (clean) writeSlotHint(key, false);
      resolve();
    };
    transaction.onabort = () => resolve();
    transaction.onerror = () => resolve();
    const orphans = transaction.objectStore(SEND_SLOT_ORPHAN_STORE);
    const store = transaction.objectStore(SEND_SLOT_OBJECT_STORE);
    const readSlot = store.get(key);
    readSlot.onerror = () => {
      /* 读失败 → clean 保持 false（保留提示） */
    };
    readSlot.onsuccess = () => {
      const slot = parsePersistentSlot(readSlot.result);
      const slotUnresolved = slot !== null && slot.phase !== "settled";
      const readOrphans = orphans.index("key").getAll(key);
      readOrphans.onerror = () => {
        /* 读失败 → clean 保持 false（保留提示） */
      };
      readOrphans.onsuccess = () => {
        const remaining = (Array.isArray(readOrphans.result) ? readOrphans.result : [])
          .map((entry) => parsePersistentSlot(entry))
          .filter(
            (entry): entry is PersistentSendSlot => entry !== null && entry.phase !== "settled"
          );
        clean = !slotUnresolved && remaining.length === 0;
      };
    };
  });
}

/** 读该目标全部未收敛的迁移孤儿（只读事务；失败返回 error，绝不按「无孤儿」）。 */
async function readUnresolvedOrphans(
  key: string
): Promise<{ records: PersistentSendSlot[]; error: WorkspaceSendError | null }> {
  const database = await slotDatabase();
  if (!database.ok) return { records: [], error: database.error };
  return new Promise((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = database.db.transaction(SEND_SLOT_ORPHAN_STORE, "readonly");
    } catch (error) {
      resolve({ records: [], error: classifyStorageError(error) });
      return;
    }
    let records: PersistentSendSlot[] = [];
    let failure: unknown = null;
    transaction.oncomplete = () =>
      resolve(
        failure === null
          ? { records, error: null }
          : { records: [], error: classifyStorageError(failure) }
      );
    transaction.onabort = () =>
      resolve({ records: [], error: classifyStorageError(transaction.error ?? failure) });
    transaction.onerror = () =>
      resolve({ records: [], error: classifyStorageError(transaction.error ?? failure) });
    let read: IDBRequest;
    try {
      read = transaction.objectStore(SEND_SLOT_ORPHAN_STORE).index("key").getAll(key);
    } catch (error) {
      try {
        transaction.abort();
      } catch {
        /* 已回滚 */
      }
      resolve({ records: [], error: classifyStorageError(error) });
      return;
    }
    read.onsuccess = () => {
      records = (Array.isArray(read.result) ? read.result : [])
        .map((entry) => parsePersistentSlot(entry))
        .filter((entry): entry is PersistentSendSlot => entry !== null && entry.phase !== "settled")
        .sort((a, b) => a.claimedAt - b.claimedAt || a.actionId.localeCompare(b.actionId));
    };
    read.onerror = () => {
      failure = read.error;
    };
  });
}

/** 读一槽（只读事务；损坏记录按空槽处理，不改写）。 */
async function readPersistentSlot(
  key: string
): Promise<{ record: PersistentSendSlot | null; error: WorkspaceSendError | null }> {
  const database = await slotDatabase();
  if (!database.ok) return { record: null, error: database.error };
  return new Promise((resolve) => {
    let transaction: IDBTransaction;
    try {
      transaction = database.db.transaction(SEND_SLOT_OBJECT_STORE, "readonly");
    } catch (error) {
      resolve({ record: null, error: classifyStorageError(error) });
      return;
    }
    let record: PersistentSendSlot | null = null;
    let failure: unknown = null;
    transaction.oncomplete = () =>
      resolve(
        failure === null
          ? { record, error: null }
          : { record: null, error: classifyStorageError(failure) }
      );
    transaction.onabort = () =>
      resolve({ record: null, error: classifyStorageError(transaction.error ?? failure) });
    transaction.onerror = () =>
      resolve({ record: null, error: classifyStorageError(transaction.error ?? failure) });
    const read = transaction.objectStore(SEND_SLOT_OBJECT_STORE).get(key);
    read.onsuccess = () => {
      record = parsePersistentSlot(read.result);
    };
    read.onerror = () => {
      failure = read.error;
    };
  });
}

/** **仅测试**：关闭并删除固定槽库，让下一个用例从空库开始（生产不调用）。
 *  固定库名意味着同源全浏览器共享一份槽；测试用例之间必须显式清库。 */
export async function resetPersistentSendSlotForTests(): Promise<void> {
  if (typeof indexedDB === "undefined" || indexedDB === null) return;
  const pending = slotDbPromise;
  slotDbPromise = null;
  migrationBlock = { global: false, keys: new Set() };
  if (pending !== null) {
    try {
      (await pending).close();
    } catch {
      /* 打开失败的缓存无需关闭 */
    }
  }
  await new Promise<void>((resolve) => {
    try {
      const request = indexedDB.deleteDatabase(SEND_SLOT_DB_NAME);
      request.onsuccess = () => resolve();
      request.onerror = () => resolve();
      request.onblocked = () => resolve();
    } catch {
      resolve();
    }
  });
  try {
    if (typeof localStorage !== "undefined" && localStorage !== null) {
      const stale: string[] = [];
      for (let index = 0; index < localStorage.length; index += 1) {
        const key = localStorage.key(index);
        if (key !== null && key.startsWith(SEND_SLOT_HINT_PREFIX)) stale.push(key);
      }
      for (const key of stale) localStorage.removeItem(key);
    }
  } catch {
    /* 提示缓存清理失败无妨 */
  }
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
    terminalReceipts: (target, epoch) => store.terminalReceipts(key, target, epoch),
    operationScope: JSON.stringify([storeId, key]),
    hostPartition: hostPartitionOfKey(key),
    owns: (epoch, actionId) => store.ownsPendingSend(key, epoch, actionId),
    begin: (pending) => store.beginPendingSend(key, pending),
    lastSendSlotError: () => store.lastSendSlotError(),
    ownsDraftOf: (pending) => store.ownsDraftOf(key, pending),
    claimPersistent: (pending, transition) => store.claimPersistentSend(key, pending, transition),
    releasePersistent: (epoch, actionId, outcome) =>
      store.releasePersistentSend(key, epoch, actionId, outcome),
    replacePersistentAction: (epoch, actionId, successor) =>
      store.replacePersistentAction(key, epoch, actionId, successor),
    hydratePendingSend: () => {
      void store.hydratePersistentSend(key);
    },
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
  const draftEditedAt = new Map<string, number>();
  const terminalScopes = new Map<
    string,
    { target: string; epoch: number; receipts: TerminalReceipts }
  >();
  const terminalReceipts = (key: string, target: string, epoch: number) => {
    const entry = terminalScopes.get(key);
    if (entry && entry.epoch === epoch && entry.target === target) return entry.receipts;
    const receipts = createTerminalReceipts();
    terminalScopes.set(key, { target, epoch, receipts });
    return receipts;
  };
  const untrackedScopes = new Map<string, UntrackedSendScope>();
  const retryTokens = new Map<string, { pairingEpoch: number; actionId: string }>();
  const notifiedOutcomes = new WeakSet<WorkspaceSendOutcome>();
  const listeners = new Map<string, Set<() => void>>();
  /** C07：key → (attachmentId → attempt) 活上传租约，跨组件挂载存活。 */
  const attachmentUploads = new Map<string, Map<string, string>>();
  /** C-5：本 store（= 本标签）的认领者标识。生产里每标签只有一个 App store。
   *  用于草稿归属及结算后的同页版本判断，不能越过未决槽。 */
  const tabClaimant = newTabClaimant();
  /** 页面（store 实例）创建时刻：生产里 store 生命周期 = 页面生命周期。
   *  只用于「结算之后才创建的页面」判定（重新输入后新认领），不是身份。 */
  const pageStartedAt = Date.now();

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
    draftEditedAt.set(key, Date.now());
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
    if (pending !== null) rememberDraftOwner(key, pending.actionId, tabClaimant);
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

  /** 本 store 已结算过的动作（`key\0actionId`）。
   *  为什么需要：槽释放是异步事务，而挂载时的 `hydratePersistentSend` 也是异步读。
   *  若结算先清掉内存未决、槽墓碑却尚未落盘，迟到的 hydrate 会把**刚结算完**的
   *  原动作重新恢复成未决（复活）。刷新/重开（新 store）不受影响——新实例没有
   *  这份记录，仍会按槽恢复未决动作。 */
  const settledActions = new Set<string>();
  const settledActionId = (key: string, actionId: string) => `${key}\u0000${actionId}`;
  /** **T05 / Major 4**：未决动作的草稿归属（`key\0actionId` → 认领者）。
   *  为什么单独存而不是塞进 pending：`WorkspacePendingSend` 是对外载荷（写回、
   *  核对、测试夹具都按它判等），归属是 store 内部事实，不该改变其形状。
   *  只有同一认领者才允许按原版本/原批次清草稿与附件；跨页恢复的记录归属原作者。 */
  const draftOwners = new Map<string, string>();
  const rememberDraftOwner = (key: string, actionId: string, owner: string) => {
    draftOwners.set(settledActionId(key, actionId), owner);
  };
  const forgetDraftOwner = (key: string, actionId: string) => {
    draftOwners.delete(settledActionId(key, actionId));
  };
  const ownsDraftAction = (key: string, actionId: string): boolean =>
    draftOwners.get(settledActionId(key, actionId)) === tabClaimant;

  /** 终态结算时异步释放持久槽（单点，覆盖所有调用方）。
   *  confirmed 与 not_sent 都结束未决状态；unknown 绝不释放（仍可能已写出）。
   *  释放事务只按 `actionId` 条件改写：迟到回执碰不到后继动作。 */
  const releaseSlotForSettledAction = (
    key: string,
    actionId: string,
    outcome: "confirmed" | "not_sent"
  ) => {
    settledActions.add(settledActionId(key, actionId));
    // 提示的清理**只**在 `settlePersistentSlot` 事务**提交后**发生（事务内由
    // `verifyClean` 计算「无剩余未决」，`oncomplete` 里才写提示缓存）：
    // 事务里同时复查槽与全部孤儿，确认该目标没有任何剩余未决且提交成功才清。
    // 外层「本次结算成功就清」会让 B 结算后仍有 A/C 未决时重开页面跳过自动恢复。
    void settlePersistentSlot(key, actionId, outcome);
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
      // **T05 / Major 4**：草稿/附件只在**同一认领者**（本页提交）时才按原版本/
      // 原批次清理。跨页恢复的原动作（刷新/新标签）无法证明是同一份稿 → 只结算槽。
      const ownsDraft = ownsDraftAction(key, actionId);
      const clearDraft = ownsDraft && current.draftVersion === pending.draftVersion;
      const submitted = new Set(pending.attachmentIds);
      const attachments = ownsDraft
        ? current.attachments.filter((attachment) => !submitted.has(attachment.id))
        : current.attachments;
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
    forgetDraftOwner(key, actionId);
    releaseSlotForSettledAction(key, actionId, outcome);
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
    // **T05 / Major 4**：入队回执同样只清「本页提交」的原版本/原批次。
    const ownsDraft = ownsDraftAction(key, actionId);
    const clearDraft = ownsDraft && current.draftVersion === pending.draftVersion;
    const submitted = new Set(pending.attachmentIds);
    const attachments = ownsDraft
      ? current.attachments.filter((attachment) => !submitted.has(attachment.id))
      : current.attachments;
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
    releaseSlotForSettledAction(key, actionId, "confirmed");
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
    // **T05 / Major 4**：草稿归属随后继迁移（A → B）。否则 B 的受理/核对会
    // 找不到 owner，留下本应清掉的原稿。
    const predecessorOwner = draftOwners.get(settledActionId(key, actionId));
    if (predecessorOwner !== undefined) {
      forgetDraftOwner(key, actionId);
      rememberDraftOwner(key, successor.actionId, predecessorOwner);
    }
    states.set(key, {
      ...current,
      sendOutcome: null,
      pendingSend: {
        ...successor,
        // 后继继承原动作的草稿版本与附件批次（归属已在上方迁移）。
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
    // **T05 / Major 4**：后继终态按**当前未决**（可能是后继）的认领者归属清理。
    const ownsDraft = ownsDraftAction(key, pending.actionId);
    const clearDraft = confirmed && ownsDraft && current.draftVersion === pending.draftVersion;
    const ids = new Set(pending.attachmentIds);
    const attachments =
      confirmed && ownsDraft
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
    // **T05 / Major 5**：按**当前持久身份**（可能是已替换的后继 B）条件结算；
    // 用前驱 A 去释放会因 ID 失配而把槽留在 B（刷新后又恢复 B 的未决）。
    // 后继**明确未送达**（not_sent/rejected）= 确证零写 → 删槽解锁；
    // 只有后继受理/入队才留 confirmed 墓碑。
    releaseSlotForSettledAction(key, pending.actionId, confirmed ? "confirmed" : "not_sent");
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

  // ===== C-5 / T05：跨标签持久原子发送槽（IndexedDB 单事务） =====
  /** 最近一次持久槽失败原因（写入口据此说明「为什么没发」）。 */
  let lastSlotError: WorkspaceSendError | null = null;

  const toPersistentRecord = (
    key: string,
    pending: WorkspacePendingSend,
    phase: PersistentSendSlot["phase"]
  ): PersistentSendSlot => ({
    key,
    actionId: pending.actionId,
    mode: pending.zcodeVerify?.mode ?? (pending.zcodeQueue ? "enqueue" : "send"),
    pairingEpoch: pending.pairingEpoch,
    draftVersion: pending.draftVersion,
    // 快照数组：绝不把调用方的可变数组引用写进持久层
    attachmentIds: [...pending.attachmentIds],
    // payload 是用户正文。持久层只留**指纹 + 长度**，不落原文：
    //  - 同一逻辑动作的「同载荷重按」只需判等，哈希足够；
    //  - 浏览器持久层会长期留在设备上，正文不应在那里留档。
    payload: sendPayloadFingerprint(pending.payload),
    // T05：已证目标（host/tool/session/generation）随原动作一起冻结。
    // 工具维度由 key 内的 `agentType` 绑定；这里再冻结 host/session/generation，
    // 让「同 scope 但目标变了」的旧记录不会被当成同一原动作。
    target: {
      hostId: pending.zcodeVerify?.expectedHostId ?? pending.target?.hostId ?? null,
      sessionId: pending.zcodeVerify?.sessionId ?? pending.target?.sessionId ?? null,
      generation: pending.zcodeVerify?.generation ?? pending.target?.generation ?? null,
    },
    verify: pending.zcodeVerify
      ? {
          hostId: pending.zcodeVerify.expectedHostId,
          sessionId: pending.zcodeVerify.sessionId,
          generation: pending.zcodeVerify.generation ?? null,
          mode: pending.zcodeVerify.mode,
        }
      : null,
    phase,
    claimant: tabClaimant,
    claimedAt: Date.now(),
    // 页面创建时刻随认领冻结：结算后新建的页面才可能在同版本下重新输入。
    pageStartedAt,
    settledAt: 0,
  });

  /** 从权威槽记录恢复「只读待核对」身份（hydrate 与认领命中未决共用）。
   *
   *  - 不改写槽、不派发、不清稿；
   *  - 跨配对代际的记录同样恢复（它是该目标上的既成事实），内存 pending 的代际
   *    归到当前代际，好让 settle/release 仍按 `actionId` 条件收敛；
   *  - 草稿归属登记原认领者：跨页恢复后不得据此清本页草稿/附件。 */
  const restorePendingFromRecord = (key: string, record: PersistentSendSlot): void => {
    if (record.phase === "settled") return;
    if (settledActions.has(settledActionId(key, record.actionId))) return;
    const current = get(key);
    if (current.pendingSend !== null) {
      // 内存里已有同一个原动作、但代际是旧的（重配对后重挂）：把它归到当前代际，
      // 让发送闸与核对入口按「未决事实」工作；actionId 不变，settle 仍按 ID 收敛。
      if (
        current.pendingSend.actionId === record.actionId &&
        !isPairingEpochCurrent(current.pendingSend.pairingEpoch)
      ) {
        rememberDraftOwner(key, record.actionId, record.claimant);
        states.set(key, {
          ...current,
          pendingSend: {
            ...current.pendingSend,
            pairingEpoch: currentPairingEpoch(),
          },
        });
        notify(key);
      }
      return;
    }
    const restored: WorkspacePendingSend = {
      actionId: record.actionId,
      pairingEpoch: isPairingEpochCurrent(record.pairingEpoch)
        ? record.pairingEpoch
        : currentPairingEpoch(),
      phase: "unknown",
      payload: "", // 正文不落持久层；核对只按 actionId + 冻结身份
      draftVersion: record.draftVersion,
      attachmentIds: [...record.attachmentIds],
      createdAt: record.claimedAt,
      target: { ...record.target },
      // 原动作的只读核对身份：刷新/新标签/命中未决后只能按原 ID 再查一次 GET。
      ...(record.verify !== null
        ? {
            zcodeVerify: {
              expectedHostId: record.verify.hostId,
              sessionId: record.verify.sessionId,
              ...(record.verify.generation !== null
                ? { generation: record.verify.generation }
                : {}),
              mode: record.verify.mode,
            },
          }
        : {}),
    };
    // 恢复未决身份但**不**抹掉已收敛的终态回执：终态是独立证据，重挂后必须仍在。
    rememberDraftOwner(key, record.actionId, record.claimant);
    states.set(key, { ...current, pendingSend: restored });
    notify(key);
  };

  const claimPersistentSend = async (
    key: string,
    pending: WorkspacePendingSend,
    transition?: PersistentClaimTransition
  ): Promise<SendSlotClaimResult> => {
    lastSlotError = null;
    if (!isPairingEpochCurrent(pending.pairingEpoch)) {
      // 旧代际的残影：不进持久槽，也不允许 POST（上层会按未拿到写权处理）。
      return { kind: "rejected", error: "storage_failed" };
    }
    // 在首个 await 前冻结，不能用认领期间的新编辑替旧稿取得写权。
    const editedAt =
      get(key).draftVersion === pending.draftVersion ? (draftEditedAt.get(key) ?? 0) : 0;
    const database = await slotDatabase();
    if (!database.ok) {
      lastSlotError = database.error;
      return { kind: "rejected", error: database.error };
    }
    const pendingWithOwner: WorkspacePendingSend = pending;
    // 槽键 = 工作区键（含主机身份分区）；目标身份另冻结在记录里。
    const claimRecord = toPersistentRecord(key, pendingWithOwner, "in_flight");
    // **T05 / Blocker 3**：写权同时要求「迁移已证明完整」与「目标已证」。
    // 这两条只门住**新写**；读取已有待核对动作（槽内/迁移孤儿）不受影响——否则
    // 冲突旧动作永远没有核对入口（第七轮裁决）。
    const canWrite =
      !migrationBlock.global &&
      !migrationBlock.keys.has(key) &&
      claimTargetProven(claimRecord, key);
    if (!canWrite) lastSlotError = "storage_unavailable";
    // **跨页面原子认领**：孤儿资格 + 槽 get→decide→put 全在这一个覆盖
    // slots+orphans 的 readwrite 事务里（任一读失败 → 拒绝，不按空槽放行）。
    const result = await runSlotClaimTransaction(database.db, key, canWrite, (current) =>
      decidePersistentClaim(claimRecord, current, editedAt)
    );
    if (result.kind === "pending_original") {
      // 命中未决：提示缓存可能已丢失，必须从权威记录恢复只读身份（下方核对入口
      // 依赖 pendingSend 上的原 ID 与核对身份）。
      writeSlotHint(key, true);
      restorePendingFromRecord(key, result.record);
      return result;
    }
    if (result.kind !== "ok") {
      if (result.kind === "rejected") lastSlotError = result.error;
      return result;
    }
    // 持久层拿到写权后，本标签内存也必须接受这个动作（单标签内只有一个未决动作）。
    const acceptedByMemory =
      transition === undefined
        ? beginPendingSend(key, pendingWithOwner)
        : transition.kind === "replace"
          ? replacePendingSend(
              key,
              pendingWithOwner.pairingEpoch,
              transition.predecessorActionId,
              pendingWithOwner
            )
          : beginAfterNotSent(
              key,
              pendingWithOwner.pairingEpoch,
              transition.predecessorActionId,
              pendingWithOwner
            );
    if (!acceptedByMemory) {
      // 同页另一入口已持有未决动作：按原 actionId 条件撤销刚写入的新动作。
      // （槽只可能在空槽/墓碑上被写入，撤销不会删掉别人的未决。）
      await settlePersistentSlot(key, pendingWithOwner.actionId, "not_sent");
      return { kind: "pending_original", record: claimRecord };
    }
    // 本页提交的未决登记本页草稿归属（结算时据此决定是否清稿）。
    rememberDraftOwner(key, pendingWithOwner.actionId, tabClaimant);
    // 槽里现在有未决动作：写入恢复提示（下一次挂载/刷新才需要读 IDB）。
    writeSlotHint(key, true);
    return result;
  };

  const ownsDraftOf = (key: string, pending: WorkspacePendingSend): boolean =>
    ownsDraftAction(key, pending.actionId);

  const releasePersistentSend = async (
    key: string,
    pairingEpoch: number,
    actionId: string,
    outcome: "confirmed" | "not_sent"
  ): Promise<boolean> => {
    if (!isPairingEpochCurrent(pairingEpoch)) return false;
    // confirmed：原动作已到达（留墓碑）；not_sent：已确证零写（删记录解锁）。
    // 事务内按 actionId 条件写，且只在 commit 后算成功：迟到回执/abort 不改槽。
    // **T05 / Major 5**：把真实提交结果回给调用方——失败不得让调用方当作已解锁。
    return settlePersistentSlot(key, actionId, outcome);
  };

  const replacePersistentAction = async (
    key: string,
    pairingEpoch: number,
    actionId: string,
    successor: PersistentSuccessorIdentity
  ): Promise<SlotReplaceResult> => {
    if (!isPairingEpochCurrent(pairingEpoch)) return "mismatch";
    const result = await replacePersistentSlotAction(key, actionId, successor);
    if (result === "replaced") writeSlotHint(key, true);
    return result;
  };

  const hydratePersistentSend = async (key: string): Promise<PersistentSendSlot | null> => {
    // 没有「可能存在未决槽」的提示 → 不读 IDB（普通会话零事务、零 macrotask）。
    if (!readSlotHint(key)) return null;
    // 与认领同一优先级：**迁移孤儿先于槽内记录**（A 未决 + B/C 孤儿时，页面与
    // 发送入口看到的是同一条待核对动作）。
    const orphans = await readUnresolvedOrphans(key);
    if (orphans.error !== null) {
      // 读失败不得当成「没有待核对动作」：保留提示，下次再读。
      lastSlotError = orphans.error;
      return null;
    }
    const nextOrphan = orphans.records.find(
      (candidate) => !settledActions.has(settledActionId(key, candidate.actionId))
    );
    if (nextOrphan !== undefined) {
      restorePendingFromRecord(key, nextOrphan);
      return nextOrphan;
    }
    const read = await readPersistentSlot(key);
    if (read.error !== null) {
      lastSlotError = read.error;
      return null;
    }
    const record = read.record;
    if (record === null || record.phase === "settled") {
      // 统一清理入口：内部以 slots+orphans 的提交结果为准，只有确认干净才清提示。
      await clearSlotHintWhenTargetClean(key);
      return null;
    }
    if (settledActions.has(settledActionId(key, record.actionId))) return null;
    restorePendingFromRecord(key, record);
    return record;
  };

  const peekPersistentSend = async (key: string): Promise<PersistentSendSlot | null> => {
    const read = await readPersistentSlot(key);
    if (read.error !== null) lastSlotError = read.error;
    return read.record;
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
    terminalScopes.delete(key);
    if (!states.has(key)) return;
    retryTokens.delete(key);
    attachmentUploads.delete(key);
    untrackedScopes.delete(key);
    states.delete(key);
    draftEditedAt.delete(key);
    notify(key);
  };

  return {
    terminalReceipts,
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
    claimPersistentSend,
    ownsDraftOf,
    releasePersistentSend,
    replacePersistentAction,
    hydratePersistentSend,
    peekPersistentSend,
    lastSendSlotError: () => lastSlotError,
    subscribe,
    drop,
  };
}
