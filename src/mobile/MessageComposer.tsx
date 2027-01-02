// 移动端会话输入区（M7 Task 7，W4）：挂在 SessionDetail 对话区之下（非预览分支）。
// - 可用性：挂载拉取一次 /session-send-info；不可注入 → 输入区禁用 + reason 展示；
//   拉取失败（网络异常等）静默不渲染——详情页正文照常（与 fetchSessionFiles
//   静默降级同一惯例），403 设备失效同语境（上层会回配对页）；
// - 发送：POST /session-send 回执 chip——delivered 绿「已送达终端」/ submitted 灰
//   「已尝试投递，尚未确认送达」（D7/T3 中性回执，验收
//   问题 #5：注入 Ok + 戳未中 + 屏读无滞留草稿 = 已被 TUI 收进内部队列，非失败
//   **不提供重试**，重试 = 双发且 TUI 那份无法撤回）；**B2.4 起 submitted 保留
//   草稿 + 待核对横幅**，由 `recentUserMessages` 晚到对账收敛：用户未再编辑 →
//   自动清稿并转为已确认；已编辑 → 只消退旧横幅、绝不覆盖新输入（版本 + 指纹
//   双重校验，见 `pendingSubmissions` 与对账 effect）；queued 黄
//   「排队中 第 N 位」+ [立即发送][撤回] / failed 红「发送失败：…」（重按发送即重试）
//   / blocked 中性 slate（丁T3 接入②：分流拦截——无注入尝试、无重试语义，文案是指路）；
//   await 全程另有「投递中…」chip（灰3：慢消费者长文投递可达分钟级，界面不空白，
//   完成后被结果 chip 覆盖）；正文上限与后端 MAX_SEND_CHARS 对齐（10000，双保险）；
// - 多列队列表（D8，验收问题 #6）：完整渲染 /session-queue——挂载拉一次（进入会话
//   即见桌面端/他端排的既有队列）+ 复用 3s 轮询通道（有排队回执或列表非空即持续，
//   列表变空即停）；逐条 = 预览（剥 [mobile 设备名] **尾**签名、附件标记替换 [附件]、
//   截前 12 字符）+ 位次（position=0 容忍口径不变）+ 立即发送/修改/撤回三钮（按条
//   id 走既有端点，不限本端发送的条目）；底部「空闲时将按序自动发送」说明。
//   「排队中 第 N 位」chip 从回执槽移除（由列表取代）；queued 回执仍内部存在——
//   发送后到列表刷新之间的即时反馈靠行乐观 upsert，失败对账（reconcileQueued）
//   与 3s 轮询仍以它驱动；单回执槽只保留最近一次发送的送达/中性/失败终态；
// - 排队列 3s 轮询 /session-queue（unmount 清理定时器）；我方条目从队列消失
//   （已被 flush 送达 / 他端撤回）→ 回执收敛留痕 + 行随权威列表移除；
// - **普通队列投递结果未知（Task 7a）**：POST /session-send 或 /session-queue/jump
//   返回 `{status:"unknown", itemId, error}` 时，按 itemId 渲染「投递结果未知，待
//   核对」行——不是失败/排队/已送达，不提供重试，jump/edit/retract 全部禁用（动作
//   可能已提交，任何重投都可能是双投）。没有合法 itemId（缺失/0/超安全整数）时
//   不伪造行，只落中性 unknown 回执，但原提交仍按草稿指纹防重。
//   后端为防裸 SID 泄露已撤回逐行 `deliveryState`：重挂后只有显式 `ready` 可操作，
//   OpenCode/未知工具缺省或非法状态一律只读；旧 CLI 按架构师 D8 旧契约保持。
//   本页内存登记只做即时反馈与合并兜底；轮询/旧快照缺字段/该条缺失/查询失败时
//   一律保持未知（绝不降回可操作）；同一会话内一旦得知 unknown 即粘性只读，晚到
//   的显式 `ready` 也不解除（当前 API 无修订号/原动作核对结果）。未知行只保留
//   无正文待核对标记，不缓存 GET 返回的他设备正文。未知发送保留草稿（不假清），
//   但「原样再按发送」被草稿指纹闸拦截；不同内容的独立动作**真正发出**后才解除
//   旧锁（被审批/问答/存储检查拦截的候选草稿不解锁），不按全会话历史正文永久
//   封禁同文；
// - 插队/撤回失败对账（M9R P2-7）：忙时失败 / 网络异常先 fetchQueue 复核——条目
//   仍在 pending → 恢复排队视图（刷新队位、按钮保留，可重试）；确认不在队 →
//   中性收敛文案（gone chip，评审裁决：忙时失败的守卫方正是正在投递的 flush 循环，
//   条目不在队大概率=已送达，落 failed「可重试」会诱发重复注入）；复核自身网络
//   失败 → 保守恢复排队视图（队位沿用旧值，3s 轮询随后自愈）——拿不到「真不在队」
//   的证据就不落终态，避免按钮丢失后排队条目在 UI 上失控；
// - 撤回按联合返回值分流（评审必须1）：{ok:true} 服务端确认已撤 → 免复核直接收敛；
//   200 {status:"failed"}（忙时拒收、条目仍在队）→ 复核——不得丢弃返回值直接复核，
//   否则「忙时 + 复核也失败」双失败会让条目实际在队而 UI 永久失控；
// - sending 期间插队/撤回按钮加闸（disabled=busy||sending，评审必须3）：与发送
//   回执的 last-write-wins 竞态防线（按钮可见不可点，保持「不失联」意图）；
// - 修改重发只入队（D6，验收问题 #4）：「修改」确认出队后置 queueOnlyNext 标志，
//   下一次发送携带 queueOnly=true 强制入队——防「文件说闲、TUI 实忙」窗口把
//   修改后的重发直发出去（变相插队）；入队后的放行节奏：会话转闲跃迁后事件臂
//   即时放行，已空闲且无跃迁时由 60s 周期兜底放行（可达分钟级），行为收敛；
// - 多行原样上行（textarea 天然换行，不做回车发送），归一在服务端入队时一次完成；
// - **卡片在场分流（丁T3 接入②，§2.4 裁3 的安全面；丁T6 复评按契约补齐「转向」）**：
//   终端上有待决对话框时，自由文本被 TUI 当成键盘输入理解——多选对话框里
//   **Enter = 切换高亮项**（问题 6 实锤：composer 打自由文本 → 选项 1 被勾选/反勾）、
//   审批对话框里更可能被读成选项（kimi 误批准实锤）。本组件挂载/状态跃迁时探测两类
//   卡片的在场（与两张卡自己拉的是同两个端点），在场则按**四态**分流：
//   - **`questionFreeText`（问答在场 + answerable + 单题 + 非多选 + 工具已验）** →
//     **不再作为第二个作答入口**：问答卡是唯一可操作表单（UI-3，设计 §9.1
//     「审批和提问沿原待办只挂一份可操作表单」）。普通 composer 只说明去问答案卡
//     作答、保留草稿，发送主位禁用且零问答/正文 POST；
//   - **`questionBlocked`（未验工具 / 多题 / 多选）** → 拦截（不假装能发：
//     未验不出键；多题只读卡 §2.3；多选屏自由作答行判据不匹配，后端恒 409）；
//   - **审批卡 / 计划待确认在场（`approve`）** → 拦截 + 「终端等待审批，请用卡片按钮」；
//   - **`none`** → 原 `sessionSend` 路径不变。
//   四态都只影响「本输入框能否发送」；任何在场卡片的作答/审批动作只在卡片上发生。
//   **发送时刻再探一次**（快照可能陈旧：挂载后对话框才出现）——探针本身是前端
//   尽力而为的第二道闸，**权威守卫**在后端注入时刻的屏读（接入①覆盖控制类；
//   普通消息的屏读守卫不在本任务范围，见未覆盖面申报）。
//   探针失败（网络异常）→ 按「不在场」放行（能力缺失不阻断，与后端
//   `blocks_control_injection` 同裁决）；代价是弱网下退化为无分流，如实申报。
//
// - **D24 逐回合派发（T13-T，2026-11-26）**：本组件的通用队列视图**只读**——
//   3s 轮询仅 GET /session-queue，挂载/回执/定时器都不自动派发任何条目（派发权在
//   服务端 `inject::queue::flush_one_auto` 的逐回合闸门：一个自然终态只派一条）。
//   逐项状态按接口契约如实呈现「待发送」（/session-queue 只返回 pending 行；
//   sent/failed/unknown 不在契约内，不伪造状态、不提供重试）。
//   **未迁移到共享 `QueuedMessageActions`（迁移缺口登记）**：共享组件要求宿主提供
//   `steer: native|interrupt|unsupported` 路径与 `running` 回合态，并按 pending/
//   sent/failed/unknown 四态渲染；通用终端队列的宿主契约只有裸 `queueJump`（不是
//   已验证的原生 steer）且本组件拿不到回合运行态/逐项终态，直接换组件会改写
//   立即发送/撤回/编辑的既有边界。本批保留 legacy 列表，共享组件的生产接线留给
//   按来源核验的后续批次（与 CodexQueuePanel 的 T12 迁移边界同一处置）。
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { formatInvokeError } from "@/lib/invokeError";
import i18n from "@/i18n";
import {
  windowsCodexTextPresentationCopy,
  windowsCodexTextReasonCopy,
} from "@/lib/codex-windows-text-status";
import type { ClipboardEvent as ReactClipboardEvent } from "react";
import { hash } from "fast-sha256";
import { DshSendReceipt, useDshSendReceipts } from "./DshSendReceipt";
import { Plus } from "lucide-react";
import {
  ApiError,
  currentConfirmedHostId,
  currentHostPlatform,
  rememberedAgentTypeFor,
  dshReasonCopy,
  fetchApproveOptions,
  fetchChannel,
  fetchQueue,
  fetchSendInfo,
  fetchSessionQuestion,
  isPositiveQueueItemId,
  queueJump,
  queueRetract,
  resolveSessionTargetIdentity,
  sessionSend,
  uploadAttachment,
  type ChannelInfo,
  type QueueItemView,
  type SendInfo,
  type SendResult,
} from "./api";
import { ChannelBwNote } from "./FilePanel";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import {
  attachmentMarkup,
  attachmentMime,
  isImageFile,
  newAttachmentId,
  type PendingAttachment,
} from "./attachments";
import { etaRemainingText, formatBytes, transferRateBps, type TransferSample } from "./board-logic";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
// Codex APP 原生发送（Desktop IPC）：actionId 生成与回执 DTO
import {
  fetchCodexQueue,
  fetchCodexAction,
  newActionId,
  reconcileCodexQueuedReceipt,
  type ActionReceipt,
  type CodexActionView,
  type CodexSuccessorSend,
} from "./codexIpcApi";
import {
  digestNqText,
  findNativeQueueThreadScopeKey,
  isNativeQueueTerminalVariant,
  NATIVE_QUEUE_MANUAL_TIMEOUT_MS,
  NATIVE_QUEUE_POLL_MAX_MS,
  NATIVE_QUEUE_POLL_MS,
  NATIVE_QUEUE_RANK,
  nativeQueueActionAnchorKey,
  nativeQueueReasonCopy,
  nativeQueueRecoveryKey,
  nativeQueueScopeParts,
  nativeQueueTicketSettled,
  nativeQueueVariant,
  newNativeQueueOwnerToken,
  persistNativeQueueSettledTicket,
  readNativeQueueAnchor,
  readNativeQueueAnchorByAction,
  readNativeQueueScopeAnchors,
  recordNativeQueueAdmission,
  removeNativeQueueAnchor,
  nativeQueueAnchorRecency,
  type NativeQueueAnchor,
  type NativeQueueVariant,
} from "./codexNativeQueueHelpers";
// S5：发送结果待确认面板（30 秒截止后的接管呈现；核对/人工继续出口）
import CodexSendRecoveryPanel from "./CodexSendRecovery";
// T05：页面共享停止控制器的契约（实例由 SessionDetail 持有传入；本组件不自行创建）
import type { CodexTurnControl } from "./useCodexTurnControl";
// P4：正文预览共享词法（剥尾签名 + 附件占位）单源模块（队列面板行预览共用）
import { previewBody, stripMobileSignature } from "./messagePreview";
// S5：统一报告入口（R5 前身）——payload 只含安全引用
import { reportIssue, reportIssueSummary, type ReportIssueRef } from "@/lib/reportIssue";
// T08：会话选项槽（终端来源：fetchSessionMode / sessionModeSwitch，仅改选项）
import { TerminalSessionOptions } from "./SessionOptions";
// UI-3：输入区共享状态区（详情与两套 composer 同一结构化呈现/去重/收拢）
import InputStatusArea, { type InputStatusEntry } from "./input-status";
// T11：共享发送／终止主位（视觉与结构单点；发送/终止门仍由本组件提供）
import ComposerPrimaryAction, {
  derivePrimaryAction,
  type PrimaryActionResult,
} from "./ComposerPrimaryAction";
import type { SessionStatus } from "@/types/session";
import {
  untrackedSendScope,
  createTerminalReceipts,
  type PendingSubmittedDraft,
} from "./workspace-state";
import type {
  PersistentSuccessorIdentity,
  WorkspacePendingSend,
  WorkspaceSendBinding,
  WorkspaceSendOutcome,
} from "./workspace-state";
// 任务 9：OpenCode 原生交互区（原生路由下**取代**整条旧终端写链）
import OpenCodeNativePanel, { type NativeDeclineInfo } from "./OpenCodeNativePanel";
import type { NativeProcessFold } from "./message-fold";
// 评审 R-2：显式「重新进入原生交互」（退回旧路径后不得被刷新自动撤销）
import {
  enterOpenCodeNative,
  newOpenCodeCreateRequestId,
  readOpenCodeReselectReceipt,
  OPENCODE_RESELECT_POST_TIMEOUT_MS,
  fetchOpenCodeView,
  isOwnershipRefusalCode,
  nativeErrorKey,
  OC_RESPONSE_INVALID_MARKER,
  previewOpenCodeCandidate,
  type PublicNativeView,
} from "./opencodeNativeApi";

export interface ComposerDraftRequest {
  sessionId: string;
  actionId: string;
  text: string;
  sourceDraftRevision?: number;
  queueOnly?: boolean;
}

import { useClaudeStop } from "./useClaudeStop";
import type { DshTurnControl } from "./useDshTurnControl";

interface MessageComposerProps {
  expectedHostId?: string;
  editDraft?: ComposerDraftRequest | null;
  editDraftKey?: string;
  onEditDraftConsumed?: (actionId: string) => void;
  queueOnlyBySession?: boolean;
  onQueueOnlyChange?: (value: boolean) => void;
  onPreviewAttachment?: (path: string, stagedAttachmentId?: string) => void;
  draftText?: string;
  onDraftTextChange?: (value: import("react").SetStateAction<string>) => void;
  /** F04：共享工作区草稿版本（store 维护，每次草稿实际变化 +1）。发送时冻结为
   *  submittedDraftVersion；成功回执清稿由 store 按 key 现读比对——旧 composer
   *  卸载后迟到回执不能清掉重挂后输入的新草稿。缺省 = 独立用法，退回组件内
   *  draftVersionRef 的本地版本门。 */
  draftVersion?: number;
  /** F04：条件清稿（参数 = 提交时冻结的草稿版本）。共享 store 在场时由 store
   *  现读现判（跨挂载保护）；未提供时退回组件内本地版本门（独立用法）。 */
  onClearSubmittedDraft?: (submittedVersion: number) => void;
  /** C07：共享工作区附件批次（跨卸载重挂）；缺省 = 组件内本地 state。 */
  attachments?: PendingAttachment[];
  /** C07：附件批次版本（store 每次实际变化 +1；用于重挂时归一 uploading）。 */
  attachmentVersion?: number;
  /** **C07 / I9：附件区只读**（外部批次非空但缺写入口 → 无法在送达后按批次
   *  清理，复用会重复携带）。只读时禁新增/删除/粘贴/拖放，并禁发；已有批次
   *  照常显示。 */
  attachmentsReadOnly?: boolean;
  onAttachmentsChange?: (
    value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])
  ) => void;
  /** C07：送达后只清实际提交的附件 ID（新加/在途附件不动）。 */
  onClearSubmittedAttachments?: (ids: readonly string[]) => void;
  /** C07：未决 Codex 发送身份（跨卸载重挂核对同一 actionId）。 */
  pendingSend?: WorkspacePendingSend | null;
  sendOutcome?: WorkspaceSendOutcome | null;
  onPendingSendChange?: (pending: WorkspacePendingSend | null) => void;
  workspaceSendBinding?: WorkspaceSendBinding;
  /** 上报正文或附件草稿是否存在，供 CodexQueuePanel 在撤回取回前保护现场。 */
  onDraftPresenceChange?: (hasDraft: boolean) => void;
  conversationTarget?: HTMLElement | null;
  onNativeSnapshot?: (view: PublicNativeView) => void;
  showConversation?: boolean;
  nativeProcessFold?: NativeProcessFold;
  /** 发送回执触发的队列刷新信号（2026-10-20 复审 P2）：本地队列可见性不依赖
   *  Desktop 必须产生新帧——queued / desktop_ipc 回执都会让队列视图变化。 */
  onQueueChanged?: () => void;
  /** S5：发送静态门结论上报（send-info 是 send_gate_static 的展示面单点）——
   *  SessionDetail 据此驱动能力横幅（可尝试时不再宣称「暂不能远程发送」）。
   *  判据：injectable=true，或 reasonCode 非两能力码（native_pending 等非能力
   *  拒绝不算「不能发送」的能力结论）。拉取失败不回调（横幅维持原状，不猜）。 */
  onSendGate?: (attemptable: boolean) => void;
  onSendInfo?: (info: SendInfo | null) => void;
  onSendHistoryRefresh?: () => void;
  allowLocalDraft?: boolean;
  /** T06 修复：发送区当前是否处于「需要用户处理」的阻断态（不可注入 / 发送失败 /
   *  结果未知 / 被分流拦截）。工作区据此在乙隐藏时强调「进入对话」入口；未提供时
   *  行为不变。sendInfo 尚未就绪或拉取失败时不猜测阻断（回调 false）。 */
  onAttentionChange?: (attention: boolean) => void;
  /** F8：send-info 外部刷新信号（单调递增 tick；0 = 尚无信号不拉）。触发源 =
   *  同页打断受理/恢复队列（队列暂停态可能翻转）与投影能力档位翻转（设置页
   *  关闭/重开自动适配）——事件驱动重拉，不做时刻轮询、不引 Tauri channel。 */
  refreshSendInfoSignal?: number;
  codexDisconnected?: boolean;
  /** 会话（本组件只消费 id；结构化类型，完整 Session 可直接传入） */
  session: {
    id: string;
    /** T08：会话选项 Sheet 的工具/会话归属展示（缺省按 /session-mode 的 tool 回退） */
    agentType?: string;
    pid?: number;
    dshInstanceId?: string;
    windowIdentity?: string;
    /** 进程形态（CLI / APP）：只用于「Claude 终端来源」的主位分流——App 形态
     *  永不走终端降级分支（其停止由 turnControl 真值表负责）。缺省 undefined
     *  = 未知，按非 App 处理（与 SessionDetail 传完整 Session 时一致）。 */
    form?: "cli" | "app";
    title?: string | null;
    projectName?: string;
    /** F03：会话状态（wire 串）——用于「运行中插队需确认打断」判定，以及
     *  **Claude 终端来源**「投影运行 + 空稿」主位的运行态来源（见主位真值表分支）。
     *  缺省 undefined = 未知 → 不显示打断确认、不进入终端主位降级（保持既有直达路径） */
    status?: SessionStatus;
  };
  /** **B2.4：会话流里最近的用户消息**（可选；由 SessionDetail 稳定切片传入）。
   *  提交返回 `submitted`（已注入未确认）时草稿保留 + 待核对横幅；随后本列表
   *  刷出与本次提交正文指纹匹配的**新**用户消息（晚到对账）后：用户未再编辑 →
   *  自动清稿并收敛为已确认；用户已编辑 → 只消退旧横幅，绝不覆盖新输入。
   *  只消费 content（`id`/`seq` 仅作「是否为提交后新消息」的身份键）。 */
  recentUserMessages?: readonly RecentUserMessage[];
  /** 会话页是否截断；截断时候选集不完整，不自动对账清稿。 */
  recentUserMessagesTruncated?: boolean;
  /** **B2.4 修复轮 1（Important 5）**：`submitted` 后请求宿主**立即重读一次**
   *  会话消息（复用 SessionDetail 既有 `refreshTick` 读取链，不新增轮询协议）。
   *  composer 会触发一次立即刷新 + 一次 3 秒后补拉，让 2–5 秒晚到可见；
   *  未提供时静默（独立用法零行为变化）。 */
  onRefreshMessages?: () => void;
  /** T08：是否在输入区工具带挂载「会话选项」槽（生产入口由 SessionDetail 开启；
   *  缺省 false 保持旧嵌入方零新增请求/零布局变化）。 */
  sessionOptionsSlot?: React.ReactNode;
  showSessionOptions?: boolean;
  /** F09：会话选项工具带可用性透传（仅在 showSessionOptions 挂载工具带时有效）。
   *  SessionDetail 据此决定工具带不可用/无选项时是否回退旧 ModeBar。 */
  onSessionOptionsAvailabilityChange?: (available: boolean) => void;
  /** F09 修复轮 1：会话选项最近一次非操作性状态透传（失败/未知/已提交待核对），
   *  SessionDetail 在手机收起 Sheet 后仍于 status-row 保留提示。 */
  onSessionOptionsNoticeChange?: (notice: string | null) => void;
  /** F09 修复轮 5：会话级同步信号（旧 ModeBar 成功切档后递增）——工具带据此重拉
   *  /session-mode，让摘要/放宽提示跟随权威值，不新增第二套操作入口。 */
  sessionOptionsSyncSignal?: number;
  /** H12：Desktop(App) 形态禁用终端审批/问答探针（App 发送期间零 TUI 请求）。 */
  disableTerminalProbes?: boolean;
  /** T05：页面共享停止控制器（SessionDetail 持有单例，composer/队列面板共用——
   *  stopping 期间多入口互斥，不会各发一次打断）。未提供 = 非 Codex App 会话，
   *  无停止面（行为与既有版本完全一致）。 */
  turnControl?: CodexTurnControl;
  /** 任务 9：交互路由上报（send-info 的 `interactionRoute`，null = 旧流程）——
   *  SessionDetail 据此卸下旧写控件（QuestionCard / ApproveCard / ModeBar），
   *  路由的真实来源仍是服务端，本回调只是把已读到的事实同步给同页。 */
  onInteractionRoute?: (route: "opencode_native" | "legacy" | null) => void;
  dshTurnControl?: DshTurnControl;
}

/** 待发附件条目（组件内态）：status=uploading → ready/failed；
 *  path = 服务端落盘后的绝对路径（仅 ready 有）；
 *  loaded/total = 上行进度（Task 10 §C5，仅 uploading 且收到过进度事件才有——
 *  total 未知（事件未到/事件报 0）→ null，chip 只显示已传字节，不编假百分比） */
// 三轮 C：附件条目形状/引用约定抽到 ./attachments 共享（ZcodeControlPanel 同源
// 接入同一上传管线）；本组件保留编排（速率估算/排队语义不外移）。

/** 回执条状态（与 SendResult 对应 + 网络层 ApiError 归入 failed；
 *  gone = 中性收敛（评审裁决）：条目经复核确认已离开队列——大概率已被送达，
 *  不标失败红色、不带「（可重试）」，防止用户重发造成重复注入） */
type Receipt =
  | {
      kind: "delivered";
      /** 已送达但终端控制台复位失败的独立警告（终态仍是 delivered） */
      releaseWarning?: string;
    }
  | {
      /** D7/T3 中性回执（验收问题 #5）：已投递未确认——消息已被 TUI 收进内部
       *  队列，非失败、无重试入口（重试 = 双发且 TUI 那份无法撤回）。
       *  B2.4：`submissionId` 标识本次提交（晚到对账只允许同名记录收敛，旧记录
       *  不得把新提交的横幅改成 delivered）；`note="ambiguous"` = 同文多提交
       *  归属歧义（保持待核对，不自动清稿）。队列消费路径无提交身份，缺省。 */
      kind: "submitted";
      submissionId?: number;
      note?: "ambiguous";
      /** 已写入但终端控制台复位失败的独立警告（中性终态不变） */
      releaseWarning?: string;
    }
  | {
      kind: "queued";
      itemId: number;
      position: number;
      /** 排队正文（2026-09-20「修改」按钮）：发送时就在手上，随回执携带——
       *  「修改」确认出队后据此放回输入框，零额外请求。条目内容在队内不可变 */
      content: string;
    }
  | {
      kind: "failed";
      error: string;
      /** 第十轮复审 Important 3：插队失败的**已写阶段**（draft/enqueued/final_key）
       *  与独立复位警告——结构化字段，不被错误码本地化压平。 */
      writtenStage?: string | null;
      releaseWarning?: string | null;
    }
  | { kind: "gone"; message: string }
  | {
      /** **F03 未执行/不可用**（插队未证实原回合已停止/目标已变）：正文未注入、
       *  队列行保留。与 failed 分列——没有可「重试」的失败语义（自动重试被明确
       *  禁止；用户可稍后手动再点），与 delivered/submitted 分列——绝不能显示
       *  「已发送」。reason = 后端稳定原因码，渲染时映射 i18n 文案。 */
      kind: "unavailable";
      itemId: number;
      reason: string;
      /** **R01 修复轮 4**：该条目是否已在权威列表里出现过。
       *
       *  放在**回执状态里**而不是旁挂 ref：`setReceipt` 的更新函数在 StrictMode 下
       *  会被重放（React 18 开发模式 double-invoke），副作用式改 ref 会丢状态——
       *  表现为「明明见过却判成从未见过」，进而永远不收敛。纯数据字段则天然幂等。
       *
       *  语义：false = 仍在等权威列表覆盖到它（空列表不是证据）；true = 见过，
       *  此后消失即视为他端处置 → 收敛 gone 并停轮询。 */
      seen: boolean;
    }
  | {
      /** Task 7a：普通队列投递结果未知但**没有可定位的条目身份**（itemId 缺失/
       *  非正整数）。中性 chip 如实呈现「待核对」，无重试语义；正常路径的未知
       *  按 itemId 落队列行（见 queueUnknown 行渲染），不走本回执。 */
      kind: "unknown";
      message: string;
    }
  | {
      /** 丁T3 接入②：**被分流拦截**（终端卡片在场，本轮未发送）。与 failed 分列
       *  的理由：拦截不是失败——没有任何注入尝试、没有「可重试」语义（重按发送
       *  在同一形态下仍会被拦），文案是**指路**（去卡片按钮 / 去卡片输入框）。
       *  渲染配色同 gone（中性 slate），避免红 chip 暗示「操作出错」。 */
      kind: "blocked";
      message: string;
    }
  | {
      /** **Desktop IPC 原生回执**（Codex APP）：按 delivery 分诊渲染。
       *  unknown_delivery 显示「投递结果未知，请在 Desktop 核对」，**无重试语义**
       *  （S5：不确定结果绝不重试；文本已清空防双投）。
       *  S5：`retriedFrom` = 本动作由「明确未送达后的重试」创建时的原动作 ID
       *  （安全引用，展示前 8 位）——重试创建关联的新动作，不永远重放原失败。 */
      kind: "codex";
      receipt: ActionReceipt;
      retriedFrom?: string | null;
      resumed?: boolean;
    }
  | {
      /** S5：**发送结果待确认**（设计 §5.2 第五分类）——已可能写出但未取得足够
       *  证据（30 秒截止 / 网络层失败）。结束转圈、保留可见消息和原动作，由
       *  CodexSendRecoveryPanel 接管（检查是否送达 / 报告问题 / 人工继续）；
       *  **绝不**渲染普通重试（结果未知重试 = 双投窗口）。 */
      kind: "codexUnknown";
      actionId: string;
      /** 原文（人工继续的后继重发就是原消息——服务器权威核验） */
      text: string;
      /** 进入面板时的已知理由码（网络异常 → null） */
      reasonCode: string | null;
      /** true = 30 秒前台预算到期呈现 */
      deadline?: boolean;
      /** W2：本动作是原动作人工继续创建的后继时携带原动作 ID（父子关系展示，
       *  面板据此渲染「原动作 → 本后继」关联行） */
      resumedFrom?: string | null;
    }
  | {
      /** **macOS AX 直写回执**（阶段一）：五档互不替代，除 delivered 外一律保留草稿。 */
      kind: "desktopAx";
      variant:
        "delivered" | "notTouched" | "touchedNotSubmitted" | "maybeSubmitted" | "unavailable";
      actionId?: string;
      text: string;
      reasonCode?: string;
      desktopViewMayHaveChanged?: boolean;
    }
  | {
      /** **Windows 官方 Codex App 原生队列回执**（独立 `desktop_native_queue`）。 */
      kind: "desktopNativeQueue";
      scopeKey: string;
      hostGenerationDigest?: string;
      actionId: string;
      variant: "pending" | "queued" | "observed" | "replied" | "not_sent" | "unknown";
      reasonCode?: string;
      text: string;
    }
  | {
      /** **兼容通道回执**（Codex APP 兼容发送）：后端 headless 封套原样透出。 */
      kind: "headless";
      status: "ok" | "queued" | "failed" | "cancelled";
      reason?: string;
    }
  | { kind: "codexUntracked" }
  | {
      kind: "codexQueueTerminal";
      actionId: string;
      terminal: "accepted" | "rejected" | "cancelled";
    }
  | {
      /** **忙 Thread 留队**（宪法 R2.3）：中性回执带队位；队列查看/撤回由
       *  CodexQueuePanel 承担（本组件不重复渲染队列，也无插队入口）。
       *  actionId 是对账锚（2026-10-22 B1）：轮询对齐 codex 队列视图真值，
       *  动作离开队列（派发/撤回）→ chip 收敛清除，不再常驻误导。 */
      kind: "codexQueued";
      position: number | null;
      actionId: string;
      /** W2：本动作是原动作人工继续创建的后继时携带原动作 ID（父子关联展示） */
      resumedFrom?: string | null;
    }
  | null;

function desktopAxCopy(variant: string, reasonCode: string | undefined): string {
  const byReason: Record<string, string> = {
    ax_draft_present: "mobile.codex.composer.desktopAx_reason_draftPresent",
    ax_action_unresolved: "mobile.codex.composer.desktopAx_reason_unresolved",
    ax_session_busy: "mobile.codex.composer.desktopAx_reason_busy",
    ax_action_id_reused_with_different_payload_or_target:
      "mobile.codex.composer.desktopAx_reason_idReused",
    ax_queue_only_unsupported: "mobile.codex.composer.desktopAx_reason_queueOnly",
    ax_not_trusted: "mobile.codex.composer.desktopAx_reason_noPermission",
    ax_target_not_current: "mobile.codex.composer.desktopAx_reason_targetNotCurrent",
  };
  if (reasonCode !== undefined && byReason[reasonCode] !== undefined) {
    return i18n.t(byReason[reasonCode]);
  }
  return i18n.t(`mobile.codex.composer.desktopAx_${variant}`);
}

/** 未知投递的草稿指纹（正文 + ready 附件路径）：仅用于识别「原样再按发送」的
 *  重复风险。正文或附件任一变化即视为新的用户动作——不阻塞真正的新操作。 */
function queueSendFingerprint(body: string, attachmentPaths: string[]): string {
  return `${body}\u0000${[...attachmentPaths].sort().join("\u0000")}`;
}

/** 排队列 3s 轮询间隔（毫秒）：有排队项时刷新队位（与看板轮询同量级） */
const QUEUE_POLL_MS = 3000;

/** 旧 CLI 队列契约白名单（架构师 D8 裁决）：这些工具的 `/session-queue` 在
 *  后端未提供逐行 `deliveryState` 时仍按历史契约可操作。OpenCode（原生路由）与
 *  未知工具**不得**猜 ready——缺省/非法状态一律只读未知。后端为避免裸 SID 泄露
 *  已撤回 `deliveryState`，可信范围接口就绪前，严格工具的重挂只能保守展示。 */
const LEGACY_QUEUE_CONTRACT_TOOLS = new Set([
  "claude",
  "codex",
  "dsh",
  "openclaw",
  "kimi",
  "zcode",
]);

function hasLegacyQueueContract(agentType: string | undefined): boolean {
  return agentType !== undefined && LEGACY_QUEUE_CONTRACT_TOOLS.has(agentType);
}

/** 逐行投递态归一：显式 ready/unknown 直接采信；缺省/非法值只在旧 CLI 契约下
 *  按 D8 视为 ready，其余（OpenCode/未知工具）保守为 unknown。 */
function queueDeliveryState(item: QueueItemView, legacyContract: boolean): "ready" | "unknown" {
  if (item.deliveryState === "unknown") return "unknown";
  if (item.deliveryState === "ready") return "ready";
  return legacyContract ? "ready" : "unknown";
}

/** 未知行的最小标记：**不缓存正文**（GET 按裸 SID 仍可能返回他设备条目，
 *  设备授权缺口在后端修复前不在客户端复制正文），只保留可定位 id 与只读态。 */
function bodylessUnknownMarker(item: Pick<QueueItemView, "id">): QueueItemView {
  return {
    id: item.id,
    content: "",
    enqueuedAt: 0,
    position: 0,
    deliveryState: "unknown",
  };
}

/** S3 前台统一预算的前台面（30 秒）：前端本地单调计时——从点击发送起算，到期
 *  强制结束转圈（不依赖服务端时钟同步）；此后按服务端动作 stage/核对结果呈现
 *  五分类之一。只作用于 Codex APP 路径（Desktop IPC 的统一预算概念；终端注入
 *  路径的慢消费者可达分钟级，不受此约束）。 */
const FRONT_DEADLINE_MS = 30_000;

/** 正文长度上限：与后端 MAX_SEND_CHARS 对齐（服务端超限 400 拒收，前端
 *  maxLength 截断是第一道防线，onChange slice 为 jsdom/旧内核兜底的双保险） */
const MAX_SEND_CHARS = 10000;

/** B2.4：`submitted` 后一次性补拉会话消息的延迟（毫秒）——覆盖「2–5 秒晚到」；
 *  不是轮询（只拉一次），10 秒既有轮询仍兜底。 */
const SUBMITTED_REFRESH_DELAY_MS = 3000;

/** B2.4 晚到对账的最近用户消息条目：`ts` 是**稳定源位置**（修复轮 2 Critical 2）；
 *  `id`/`seq` 仅作渲染 key，**不参与「是否新消息」判定**；`content` 参与正文全等。 */
export interface RecentUserMessage {
  id?: string;
  seq?: number;
  /** epoch 毫秒；缺失/null = 位置不可比（不自动清稿） */
  ts?: number | null;
  content: string;
}

/** 未决提交列表上限（有界）。 */
const PENDING_SUBMISSIONS_LIMIT = 10;
/** 同文歧义正文集合独立容量上限（淘汰最旧）。 */
const AMBIGUOUS_BODIES_LIMIT = 20;

/** 歧义正文集合更新结果：overflow=true = 曾因容量淘汰成员（无法安全遗忘，
 *  此后一律保守不清稿）。 */
export interface AmbiguousBodiesUpdate {
  bodies: ReadonlySet<string>;
  overflow: boolean;
}

/** 追加歧义正文（独立容量上限；Set 插入序即「最旧」序）。
 *  修复轮 5：按**成员变化**判断是否更新（新增/淘汰都算变化），不能只看 size
 *  （替换成员时 size 相同）；一旦淘汰过成员 → overflow 永久置位。 */
export function withAmbiguousBodies(
  current: ReadonlySet<string>,
  bodies: Iterable<string>,
  overflow: boolean
): AmbiguousBodiesUpdate {
  const next = new Set(current);
  let changed = false;
  let overflowed = overflow;
  for (const body of bodies) {
    if (next.has(body)) continue;
    next.add(body);
    changed = true;
  }
  while (next.size > AMBIGUOUS_BODIES_LIMIT) {
    const oldest = next.values().next().value;
    if (oldest === undefined) break;
    next.delete(oldest);
    changed = true;
    overflowed = true;
  }
  return { bodies: changed ? next : current, overflow: overflowed };
}

/** 晚到匹配（修复轮 4）：必须同时满足
 *  - floor 与 body 都是可证明值（null → 不清稿）；
 *  - `message.ts > confirmFloorTs`（严格）；
 *  - `message.content === confirmBody`（**全等，不剥签不归一**）；
 *  - 该 ts 在页内唯一。
 *  返回 `"hit"` / `"ambiguous"`（同文多条落盘候选）/ `null`。 */
function matchLateSubmission(
  pending: PendingSubmittedDraft,
  messages: readonly RecentUserMessage[]
): "hit" | "ambiguous" | null {
  const { confirmFloorTs, confirmBody } = pending;
  if (confirmFloorTs === null || confirmBody === null) return null;
  const tsCounts = new Map<number, number>();
  for (const message of messages) {
    if (typeof message.ts === "number" && Number.isFinite(message.ts)) {
      tsCounts.set(message.ts, (tsCounts.get(message.ts) ?? 0) + 1);
    }
  }
  let matches = 0;
  for (const message of messages) {
    if (message.content !== confirmBody) continue;
    if (typeof message.ts !== "number" || !Number.isFinite(message.ts)) return "ambiguous";
    if (message.ts <= confirmFloorTs) continue;
    if (tsCounts.get(message.ts) !== 1) return "ambiguous";
    matches += 1;
  }
  if (matches === 0) return null;
  return matches === 1 ? "hit" : "ambiguous";
}

/** gone 收敛文案定稿（评审裁决，中性、不带「可重试」）：jump 条目可能已送达
 *  （守卫方 flush 循环刚把队首投出）；retract 只需告知不在队。M5 起存 i18n 键，
 *  消费点经 i18n.t 现取（语言切换后新产生的回执跟随生效语言）。 */
/** **R01 修复轮 4（Important 2）：`unavailable` 回执的统一对账（纯函数）**。
 *
 *  主动 GET（`/session-send` 回 unavailable 后的即刻重拉）与周期 GET 必须走**同一
 *  判据**——两处各写一遍就会漂移（一处收敛、一处仍在等，或反之）。
 *
 *  纯函数 + 无副作用是硬要求：`setReceipt` 的更新函数在 StrictMode 下会被重放，
 *  在它里面改 ref 会丢状态（React 18 开发模式 double-invoke），表现为「明明见过却
 *  判成从未见过」→ 永不收敛。把 `seen` 放进回执本身，重放天然幂等。
 *
 *  三态：
 *  - 列表里有该条目 → 标记 `seen: true`（之后消失才算离队）；
 *  - 列表里没有、但 `seen` 已为 true → 他端撤回/已派发 → `gone`（停轮询）；
 *  - 列表里没有、`seen` 仍为 false → 权威列表尚未覆盖到它，继续等
 *    （**空列表不是「不存在」的证据**：首次拉取失败/延迟都会返回空）。 */
function reconcileUnavailable<T extends { kind: "unavailable"; itemId: number; seen: boolean }>(
  receipt: T,
  items: QueueItemView[]
): T | { kind: "gone"; message: string } {
  if (items.some((i) => i.id === receipt.itemId)) {
    return receipt.seen ? receipt : { ...receipt, seen: true };
  }
  if (receipt.seen) {
    return { kind: "gone", message: GONE_POLL_CONSUMED_MESSAGE };
  }
  return receipt;
}

const GONE_JUMP_MESSAGE = "mobile.composer.goneJump";
const GONE_RETRACT_MESSAGE = "mobile.composer.goneRetract";
/** 轮询发现条目消失（2026-09-20）：此前静默清空回执——用户实测「桌面端插队后，
 *  手机端排队提示无声消失」。队列会话级共享、无归属标记，移动端无法区分被送达
 *  还是被其他端处理，故给中性提示留痕；真实归属需后端审计回传，边缘场景不做 */
const GONE_POLL_CONSUMED_MESSAGE = "mobile.composer.gonePollConsumed";

/** D8 队列预览截断长度（字符）：逐条预览只给「前十余字符」一眼可辨的量 */
const PREVIEW_MAX_CHARS = 12;

/** 终端卡片在场态（丁T3 接入②，§2.4 裁3；丁T6 复评扩为**四态**——原三态
 *  `"none" | "question" | "approve"` 丢失了「这个问答卡能不能收自由文本」的信息，
 *  导致所有问答在场都被拦截、composer 永远无法按裁3 走「同一个作答出口」）。
 *
 *  - `approve`：审批卡或计划待确认在场（/session-approve-options 的 `available=true`，
 *    含 planPending 形态——那是「等一个计划确认」，放行自由文本在 kimi 上会被读成
 *    批准）。**拦截**（裁3 安全面）。
 *  - `questionFreeText`：问答在场 **且可远程自由作答**——即 `answerable === true`
 *    **且** `freeText === true`（E4-E6 起四家定案，见 api.ts 的 `QuestionInfoView.freeText`）
 *    **且** `questions.length === 1`（多题只读卡，§2.3）**且** `!multiSelect`
 *    （多选屏的自由作答行带勾选框，判据不匹配 → 后端恒 409，见
 *    `question::free_text_shape_supported`）。**UI-3 起 composer 不再转向
 *    `sessionQuestionAnswer`**：问答卡是唯一可操作表单，本框只说明去处并禁用发送。
 *  - `questionBlocked`：问答在场但**不能**走自由作答（工具未验 / 多题 / 多选）。
 *    **拦截**（不假装能发，引导去终端或卡片按钮）。
 *  - `none`：都不在场（或探针不可用）。原 `sessionSend` 路径。
 */
type TerminalCardPresence = "none" | "questionFreeText" | "questionBlocked" | "approve";

/** 分流文案（丁T3 §2.4 裁3；UI-3 改写为「单一可操作表单」）：
 *  - 问答在场（无论能否自由作答）：本框都不是作答入口——placeholder 与状态条
 *    说明去问答卡作答、草稿保留；零问答/正文 POST；
 *  - 审批在场：裁3 的安全面——此类对话框**没有自由作答语义**，放行=误触选项
 *    （kimi 误批准实锤），故拦截并指路卡片按钮。
 */
const QUESTION_FREETEXT_PLACEHOLDER = "mobile.composer.questionFreePlaceholder";
const QUESTION_BLOCKED_RECEIPT = "mobile.composer.questionBlockedReceipt";
const APPROVE_PRESENT_RECEIPT = "mobile.composer.approvePresent";
/** 问答待答时普通 composer 的去处说明（草稿保留，不发送）。 */
const QUESTION_REDIRECT_RECEIPT = "mobile.composer.questionRedirect";

/** 队列条目预览（D8）：剥尾部 [mobile …] 签名 → 附件标记替换 [附件] → 截前 12 字符
 *  （不足则全显）。仅用于展示；「修改」放回正文只剥签名、保留附件标记行。
 *  签名/附件正则与剥离占位逻辑单源于 ./messagePreview（P4 抽出，队列面板行预览
 *  共用同一份正则，两处口径不得漂移）。 */
function queueItemNeedsReview(item: QueueItemView): boolean {
  const state = item.deliveryState === "unknown" ? "unknown" : (item.state ?? "pending");
  return state === "reserved" || state === "unknown" || item.reason === "sent_persist_failed";
}

function queueItemPreview(content: string): string {
  const body = previewBody(content);
  return body.length > PREVIEW_MAX_CHARS ? `${body.slice(0, PREVIEW_MAX_CHARS)}…` : body;
}

/** S5：NotSent 理由码（S2 枚举单源的移动端词表）→ 用户可读文案。词表内给**出口
 *  指引**（不只是「失败，请重试」）；词表外返回 null → 回落 {{reason}} 模板（不猜，
 *  绝不渲染 raw i18n 键）。 */
function notSentReasonCopy(reasonCode: string | null): string | null {
  switch (reasonCode) {
    case "queue_paused":
      return i18n.t("mobile.codex.composer.reasonQueuePaused");
    case "grant_consumed":
      return i18n.t("mobile.codex.composer.reasonGrantConsumed");
    case "native_pending":
      return i18n.t("mobile.codex.composer.reasonNativePending");
    case "capability_unverified":
      return i18n.t("mobile.codex.composer.reasonCapabilityUnverified");
    case "capability_unavailable":
      return i18n.t("mobile.codex.composer.reasonCapabilityUnavailable");
    default:
      return null;
  }
}

/** R01 修复轮 1：`unavailable` 的本地行状态映射（与后端 `state` 语义同源）。
 *  - `sent_persist_failed` → unknown（正文可能已写入，绝不能重发）；
 *  - `dispatch_reserved` → reserved（占位中，等占位结算）；
 *  - 其余（stop_* / steer_unverified / interrupt_not_confirmed / esc_write_failed /
 *    input_line_residue / reserve_persist_failed / held_persist_failed …）→ held
 *    （正文确定未写入，用户可显式重试）。
 *  未知码保守落 held：那是「未发送 + 需人工处置」的最小断言。 */
function localStateForUnavailable(reason: string): QueueItemView["state"] {
  switch (reason) {
    case "sent_persist_failed":
    case "delivery_uncertain":
      return "unknown";
    // 失败状态也写不进库：行既非 sent 也非 failed，真实状态未知 → unknown
    // （绝不能落 held：held 暗示「可显式重试」，而这条可能已经被尝试过）
    case "failed_persist_failed":
      return "unknown";
    // R02 修复轮次 1：正文已写入但接力屏障提交失败——行仍保留派发占位
    // （dispatch_reserved_at 非空），重启后队首仍是它。真实状态未知 → unknown
    // （同样不能落 held：held 会让用户以为可以安全重试，实际正文可能已在终端里）
    case "barrier_persist_failed":
      return "unknown";
    case "dispatch_reserved":
      return "reserved";
    default:
      return "held";
  }
}

/** F03：后端 Held 原因码 → 用户可读文案（i18n 中英同键；码表外回落通用说明）。
 *  文案必须说明「未发送 + 行仍在队列 + 不自动重试」，不得带「重试」失败语义。 */
function jumpUnavailableCopy(reason: string): string {
  switch (reason) {
    case "steer_unverified":
      return i18n.t("mobile.composer.jumpUnavailableSteerUnverified");
    case "interrupt_not_confirmed":
      return i18n.t("mobile.composer.jumpUnavailableInterruptNotConfirmed");
    case "turn_snapshot_unavailable":
      return i18n.t("mobile.composer.turnSnapshotUnavailable");
    case "terminal_input_unverified":
      return i18n.t("mobile.composer.terminalInputUnverified");
    case "terminal_accessibility_required":
      return i18n.t("mobile.composer.terminalAccessibilityRequired");
    case "terminal_write_unavailable":
      return i18n.t("mobile.composer.terminalWriteUnavailable");
    case "stop_unverifiable":
    // 历史原因码（round 0 可能落库的 held 行）：同义文案，避免旧行显示通用兜底
    // falls through
    case "stop_criterion_unavailable":
      return i18n.t("mobile.composer.jumpUnavailableStopUnverifiable");
    case "esc_write_failed":
      return i18n.t("mobile.composer.jumpUnavailableEscWriteFailed");
    case "stop_unconfirmed":
      return i18n.t("mobile.composer.jumpUnavailableStopUnconfirmed");
    case "target_changed":
      return i18n.t("mobile.composer.jumpUnavailableTargetChanged");
    case "input_line_residue":
      return i18n.t("mobile.composer.jumpUnavailableInputLineResidue");
    case "held_persist_failed":
      return i18n.t("mobile.composer.jumpUnavailableHeldPersistFailed");
    case "reserve_persist_failed":
      return i18n.t("mobile.composer.jumpUnavailableReservePersistFailed");
    case "dispatch_reserved":
      return i18n.t("mobile.composer.jumpUnavailableDispatchReserved");
    case "sent_persist_failed":
      return i18n.t("mobile.composer.jumpUnavailableSentPersistFailed");
    case "delivery_uncertain":
      return i18n.t("errors.deliveryUnknown");
    case "failed_persist_failed":
      return i18n.t("mobile.composer.jumpUnavailableFailedPersistFailed");
    case "barrier_persist_failed":
      return i18n.t("mobile.composer.jumpUnavailableBarrierPersistFailed");
    default:
      return i18n.t("mobile.composer.jumpUnavailable");
  }
}

/** 运行中三态（与后端 `inject::queue::is_running` 同口径）：只有这些状态才有
 *  「打断当前回合」的问题，才需要插队前确认；Waiting/Idle/Finished 无回合可打断。 */
function isSessionRunning(status: SessionStatus | undefined): boolean {
  return status === "processing" || status === "thinking" || status === "compacting";
}
function nativeActionTicket(
  info: SendInfo | null
): { actionId: string; actionTicket: string } | null {
  if (!info?.actionId?.trim() || !info.actionTicket?.trim()) return null;
  return { actionId: info.actionId, actionTicket: info.actionTicket };
}

function isAxRoute(info: SendInfo | null): boolean {
  return info?.route === "desktop_ax";
}

function isNativeQueueRoute(info: SendInfo | null): boolean {
  return info?.route === "desktop_native_queue";
}

function m2WindowsTextQualified(info: SendInfo | null): boolean {
  const presentation = info?.codexWindowsText?.presentation;
  return (
    presentation === "native_ready" ||
    presentation === "native_queue_busy_local" ||
    presentation === "ipc_compat"
  );
}

/** T3：不可发送原因的可读文案——DSH 机器码走 `errors.*` 双语词表
 *  （dshReasonCopy，每码一句准确原因），其余回落服务端 reason / 通用文案。 */
function sendDisabledCopy(info: SendInfo): string {
  const m2 = info.codexWindowsText;
  if (m2) {
    const presentation = windowsCodexTextPresentationCopy(m2);
    const reason = windowsCodexTextReasonCopy(m2.reasonCode ?? info.reasonCode);
    if (presentation) {
      return reason && reason !== presentation ? `${presentation}（${reason}）` : presentation;
    }
    if (reason) return reason;
  }
  const mapped = info.reasonCode ? dshReasonCopy(info.reasonCode) : null;
  return mapped ?? info.reason ?? i18n.t("mobile.composer.sendDisabledFallback");
}

/** T3：DSH 发送失败的回执文案——已知 DSH 码给按码映射的可操作文案（词表外
 *  原样显示机器码，不猜）；DSH_ACTION_WRITE_GATED 保留既有专属文案。 */
function dshSendFailureCopy(dshCode: string): string {
  if (dshCode === "DSH_ACTION_WRITE_GATED") {
    return i18n.t("mobile.composer.dshWriteGated");
  }
  return dshReasonCopy(dshCode) ?? dshCode;
}

/** 行按 id upsert（乐观插入/更新共用的收敛入口）：命中替换、未命中尾部追加——
 *  发送入队的即时反馈与复核保守恢复都经它把行放回列表，3s 轮询随后以服务端
 *  权威列表整表覆盖 */
function upsertQueueItem(items: QueueItemView[], item: QueueItemView): QueueItemView[] {
  const idx = items.findIndex((i) => i.id === item.id);
  if (idx < 0) return [...items, item];
  const next = items.slice();
  next[idx] = item;
  return next;
}

/** F04 修复轮 1：30 秒预算到期后，晚到的**明确成功/受理**回执仍应执行条件清稿
 *  （仅版本门副作用；UI 回执与待确认面板一律不改）。unknown_delivery / rejected /
 *  not_sent / failed / 其他非终态不属于明确成功——晚到也不清稿。 */
function isConfirmedSuccess(res: SendResult): boolean {
  switch (res.status) {
    case "delivered":
    case "submitted":
    case "queued":
    case "codex_queued":
      return true;
    case "desktop_ipc":
      return res.receipt.delivery === "accepted";
    case "headless":
      return res.receipt.status === "ok" || res.receipt.status === "queued";
    default:
      return false;
  }
}
/** 原生路由「退回旧输入区」的事实（每个会话只记一次；换会话即失效）。 */
interface RouteFallback {
  sessionId: string;
  kind: "declined" | "returned";
  code: string | null;
  reason: string | null;
  /** 仅 `returned` 有意义：本次显式 force 作废的动作条数。 */
  abandoned: number;
}

/** 上报给同页的**有效**路由（评审 Blocker 1）：本会话已退回旧输入区时一律报 `legacy`
 *  ——否则同页会按「候选/已归原生」继续卸下旧写控件，而输入区已经回到旧路径。 */
function effectiveRouteFor(
  sessionId: string,
  fallback: RouteFallback | null,
  route: "opencode_native" | "legacy" | null | undefined
): "opencode_native" | "legacy" | null {
  if (fallback !== null && fallback.sessionId === sessionId) return "legacy";
  return route ?? null;
}

/** 退回提示文案（一次；受控码走本地化句，后端 reason 只做兜底）。 */
function fallbackNotice(f: RouteFallback | null): string | null {
  if (f === null) return null;
  if (f.kind === "returned") {
    return f.abandoned > 0
      ? i18n.t("mobile.openCodeNative.route.abandonedNotice", { n: f.abandoned })
      : i18n.t("mobile.openCodeNative.route.returnedNotice");
  }
  // 评审 R-2：`returned_to_legacy` = 该会话已被（本端或另一台设备）显式交回。
  // 这不是「不可用」，而是「用户退回过」——必须如实说，并按退回态给出重入口。
  if (f.code === "returned_to_legacy") {
    return i18n.t("mobile.openCodeNative.route.declinedReturned");
  }
  // B1 同实例归属未证：不能复用“发送、答题、审批与队列派发已暂停”的原生面板文案——
  // 本提示出现在**旧输入区已恢复**的分支，旧通道按既有规则仍可能可发送。
  // 只说明「原生写入被暂停」，并保留「已回到旧输入区」的上下文。
  if (f.code === "OC_INSTANCE_OWNERSHIP_UNVERIFIED") {
    return i18n.t("mobile.openCodeNative.route.declinedNotice", {
      reason: i18n.t("mobile.openCodeNative.route.declinedOwnership"),
    });
  }
  // H05 小补丁④：其余归属未证族码（`OC_GATE_*` / `OC_INSTANCE_AMBIGUOUS` /
  // `OC_DESKTOP_BINDING_REQUIRED`）经 opencodeNativeApi 的 nativeErrorKey 单点
  // 映射出门码专属短语——同一阻断只解释一处，不落「不可用」通用句、机器串不上屏
  // （与上方 OC_INSTANCE 分支同一呈现槽：declinedNotice 模板 + 本地化 reason）。
  if (isOwnershipRefusalCode(f.code)) {
    const mapped = nativeErrorKey(f.code);
    if (mapped !== null) {
      return i18n.t("mobile.openCodeNative.route.declinedNotice", { reason: i18n.t(mapped) });
    }
  }
  const reason =
    f.code === "legacy_pending"
      ? i18n.t("mobile.openCodeNative.route.declinedPending")
      : (f.reason ?? i18n.t("mobile.openCodeNative.route.declinedUnavailable"));
  return i18n.t("mobile.openCodeNative.route.declinedNotice", { reason });
}

function digestDshSend(value: string): string {
  return Array.from(hash(new TextEncoder().encode(value)), (byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
}

export default function MessageComposer({
  session,
  recentUserMessages,
  recentUserMessagesTruncated = false,
  onRefreshMessages,
  expectedHostId,
  onQueueChanged,
  conversationTarget,
  onNativeSnapshot,
  showConversation,
  nativeProcessFold,
  onSendGate,
  onSendInfo,
  onSendHistoryRefresh,
  allowLocalDraft = false,
  onAttentionChange,
  onInteractionRoute,
  refreshSendInfoSignal = 0,
  codexDisconnected = false,
  disableTerminalProbes = false,
  turnControl,
  dshTurnControl,
  editDraft,
  editDraftKey,
  onEditDraftConsumed,
  queueOnlyBySession,
  onQueueOnlyChange,
  onPreviewAttachment,
  draftText,
  onDraftTextChange,
  draftVersion,
  onClearSubmittedDraft,
  attachments: sharedAttachments,
  attachmentVersion = 0,
  onAttachmentsChange,
  attachmentsReadOnly = false,
  onClearSubmittedAttachments,
  pendingSend,
  sendOutcome,
  onPendingSendChange,
  workspaceSendBinding,
  onDraftPresenceChange,
  sessionOptionsSlot,
  showSessionOptions = false,
  onSessionOptionsAvailabilityChange,
  onSessionOptionsNoticeChange,
  sessionOptionsSyncSignal = 0,
}: MessageComposerProps) {
  // OpenCode 策略未知时保留原生入口，旧工具等待 send-info。
  const tool =
    session.agentType ??
    rememberedAgentTypeFor(expectedHostId ?? currentConfirmedHostId(), session.id);
  const [sendInfo, setSendInfo] = useState<SendInfo | null>(null);
  const sendInfoRef = useRef<SendInfo | null>(null);
  useLayoutEffect(() => {
    sendInfoRef.current = sendInfo;
  }, [sendInfo]);
  const unmountedRef = useRef(false);
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
    };
  }, []);
  const [sendInfoScope, setSendInfoScope] = useState<string | null>(null);
  const currentSendInfoScope = JSON.stringify([
    session.id,
    session.agentType ?? null,
    session.form ?? null,
    session.dshInstanceId,
    session.windowIdentity,
  ]);
  /** 完整目标身份（工具 + SID + 实例/窗口）：同 SID 跨工具/跨实例必须整体区分。
   *  身份变化在布局阶段（DOM 提交后、浏览器事件/微任务之前）**同步**推进代际；
   *  所有异步回写与 finally 收尾先校验自己发起时的代际，旧目标的迟到响应不得
   *  污染或清理新目标。 */
  const nonFormTargetIdentity = JSON.stringify([
    expectedHostId,
    session.id,
    session.agentType ?? null,
    session.dshInstanceId ?? null,
    session.windowIdentity ?? null,
  ]);
  const targetIdentity = JSON.stringify([
    expectedHostId,
    session.id,
    session.agentType ?? null,
    session.form ?? null,
    session.dshInstanceId ?? null,
    session.windowIdentity ?? null,
  ]);
  /** 代际的权威值：身份切换时在布局阶段前移，异步闭包/事件入口只读它做归属校验。 */
  const targetGenerationRef = useRef(0);
  const codexDisconnectedRef = useRef(codexDisconnected);
  useLayoutEffect(() => {
    if (codexDisconnectedRef.current !== codexDisconnected) {
      codexDisconnectedRef.current = codexDisconnected;
      if (
        !isAxRoute(sendInfo) &&
        !isNativeQueueRoute(sendInfo) &&
        !m2WindowsTextQualified(sendInfo)
      ) {
        targetGenerationRef.current += 1;
      }
    }
  }, [codexDisconnected, sendInfo]);
  const [infoReady, setInfoReady] = useState(false);
  const [localSendInfoTick, setLocalSendInfoTick] = useState(0);
  const transitionRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    return () => {
      if (transitionRefreshTimerRef.current !== null) {
        clearTimeout(transitionRefreshTimerRef.current);
        transitionRefreshTimerRef.current = null;
      }
    };
  }, [session.id]);
  const sendInfoRequestRef = useRef(0);
  const seenSendInfoSignalsRef = useRef({
    external: refreshSendInfoSignal,
    local: 0,
    route: 0,
    sessionId: session.id,
    instanceId: session.dshInstanceId,
    windowIdentity: session.windowIdentity,
  });
  const [localText, setLocalText] = useState("");
  const text = draftText ?? localText;
  const setText = onDraftTextChange ?? setLocalText;
  /** 仅未退役且明确授权的 Windows 保留旧链；缺字段不能作为授权。 */
  const routing = sendInfo?.openCodeRouting;
  const windowsReadOnly = routing?.platform === "windows" && routing.connection === "read_only";
  const nativeOnly =
    session.agentType === "opencode" &&
    (session.windowIdentity !== undefined ||
      !(routing?.platform === "windows" && routing.policy === "legacy_compatible"));

  /** 原生面板「交回旧路径」成功后的 send-info 重拉信号（路由以服务端为准） */
  const [routeReloadTick, setRouteReloadTick] = useState(0);
  /** 原生面板「退回旧输入区」的事实（每个会话只记一次）：
   *  - `declined`：候选被拒（旧队列未清等）或不可恢复错误 → 立刻恢复旧输入区 + 原因；
   *  - `returned`：用户显式交回成功（`abandoned` = 本次作废条数，0 = 普通交回）。 */
  const [routeFallback, setRouteFallback] = useState<RouteFallback | null>(null);
  /** 「重新进入原生交互」的在途/失败态（成功则重拉 send-info，路由以服务端为准） */
  const [reentry, setReentry] = useState<"idle" | "pending" | "failed" | "unconfirmed">("idle");
  const [reentryBinding, setReentryBinding] = useState<{
    /** 完整目标身份（SID+工具+实例/窗口）：同 SID 换实例/窗口后旧绑定不得沿用 */
    targetIdentity: string;
    token: string;
    routeVersion: number;
  } | null>(null);
  const reentryRequestRef = useRef<{
    requestId: string;
    bindingToken: string;
    windowIdentity?: string;
  } | null>(null);
  const reentryBusyRef = useRef(false);
  const reentryEpochRef = useRef(0);
  // 布局阶段推进重入代际：目标切换的提交一完成就隔离旧目标在途回执（早于
  // 被动 effect 与 Promise 微任务），同 SID 换实例/窗口同样适用。
  const releaseNqSendInFlightRef = useRef<() => void>(() => undefined);
  useLayoutEffect(() => {
    reentryEpochRef.current += 1;
    reentryBusyRef.current = false;
    reentryRequestRef.current = null;
    // 目标切换（含同 SID 换实例/窗口）：旧目标在途重入的迟到回执已被 epoch 隔离；
    // 展示态也必须复位，否则新目标的按钮被上一目标的 pending 卡死、提示跨目标遗留。
    setReentry("idle");
    targetGenerationRef.current += 1;
    releaseNqSendInFlightRef.current();
    return () => {
      reentryEpochRef.current += 1;
    };
  }, [targetIdentity]);
  const fallenBack = routeFallback !== null && routeFallback.sessionId === session.id;
  const useLegacyRoute =
    !nativeOnly &&
    !windowsReadOnly &&
    routing?.legacyAllowed === true &&
    !routing.nativeOwned &&
    (sendInfo?.interactionRoute !== "opencode_native" || fallenBack);
  const uiRoute =
    session.agentType === "opencode"
      ? useLegacyRoute
        ? "legacy"
        : "opencode_native"
      : effectiveRouteFor(session.id, routeFallback, sendInfo?.interactionRoute);
  const nativeRoute = uiRoute === "opencode_native";
  const routeReturned = sendInfo?.routeState === "draining" && !nativeRoute;
  const nativeCandidate = nativeRoute && sendInfo?.interactionRouteCandidate === true;
  useEffect(() => {
    onInteractionRoute?.(uiRoute);
  }, [uiRoute, onInteractionRoute]);
  // 策略事件仅失效并重读；断流和迟到结果不得放行旧链。
  const routingGeneration = useRef(0);
  useEffect(() => {
    if (session.agentType !== "opencode") return;
    let events: EventSource;
    const invalidate = () => {
      routingGeneration.current += 1;
      setSendInfo(null);
      setInfoReady(false);
      setRouteFallback(null);
    };
    try {
      events = new EventSource("/m/api/v1/opencode/policy/events");
    } catch {
      return;
    }
    events.addEventListener("policy", () => {
      invalidate();
      setRouteReloadTick((t) => t + 1);
    });
    events.onerror = invalidate;
    return () => events.close();
  }, [session.id, session.agentType]);
  /** 换会话：退回事实必须失效（它属于上一个会话） */
  useEffect(() => {
    setRouteFallback(null);
  }, [session.id]);
  /** 该会话**是否可能**走原生路由：只有 OpenCode 会话会被原生接口服务（后端
   *  `not_opencode` 400）。判据只用工具名，不做任何路由猜测——它只用来决定
   *  「旧的队列/卡片探针要不要等到 send-info 回来再发」：
   *  - 不可能是原生（其他工具 / 调用方没给 agentType）→ 与历史行为完全一致（挂载即探）；
   *  - 可能是原生 → 路由未判定前一律不探，避免在原生会话上打无意义的旧链路请求（F6）。 */
  const couldBeNative = session.agentType === "opencode";
  /** 旧链路的等待条件（派生布尔量）：只有「可能是原生的会话且路由还没判定」才等。
   *  用布尔量而不是 `infoReady` 本身做依赖——否则非 OpenCode 会话也会在 send-info
   *  到达时让 effect 重跑一次（挂载期队列请求会变成两次）。 */
  const waitForRoute = couldBeNative && !infoReady;
  /** 输入框 ref：「修改」确认出队后把正文放回输入框时聚焦（移动端直接可改） */
  const inputRef = useRef<HTMLTextAreaElement>(null);
  /** 在途上传的中断器（id → controller）：上传中移除 chip 时中断传输（XHR abort） */
  const uploadCtrlsRef = useRef(new Map<string, AbortController>());
  /** 上行速率估算的首样本（id → 样本）：进度回调里取样（非渲染期，purity 纪律），
   *  供 chip「预计剩余」文案——Task 10 §C5 */
  const uploadFirstSampleRef = useRef(new Map<string, TransferSample>());
  const uploadOwnerRef = useRef(0);
  useLayoutEffect(
    () => () => {
      uploadOwnerRef.current += 1;
      for (const controller of uploadCtrlsRef.current.values()) controller.abort();
      uploadCtrlsRef.current.clear();
      uploadFirstSampleRef.current.clear();
    },
    []
  );
  /** 隐式文件选择器 ref：「+」钮 click 转发 */
  const fileInputRef = useRef<HTMLInputElement>(null);
  /** 待发附件（2026-09-20）：uploading → ready（含落盘绝对路径）/ failed；
   *  发送时仅 ready 的拼内联标记行，failed 不上送（用户裁决：不做通用美化，
   *  附件路径是给 agent 读的）。C07：共享工作区在场时由 store 持有，跨卸载重挂。 */
  const [localAttachments, setLocalAttachments] = useState<PendingAttachment[]>([]);
  const attachments = sharedAttachments ?? localAttachments;
  const setAttachments = onAttachmentsChange ?? setLocalAttachments;
  useEffect(() => {
    onDraftPresenceChange?.(text.trim() !== "" || attachments.length > 0);
  }, [text, attachments, onDraftPresenceChange]);
  useEffect(
    () => () => {
      onDraftPresenceChange?.(false);
    },
    [onDraftPresenceChange]
  );
  /** C11：浏览器端附件偏好（默认开启，按配对主机隔离）。只决定**新**附件入口：
   *  关闭时 + 隐藏、粘贴/选择文件一律不新增，但已有批次与在途上传不清理。 */
  const attachmentsEnabled = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  ).attachmentEntry;
  /** 会话无项目目录（服务端 404 no_cwd 一次即知）：禁用上传钮（与 R5 禁用口径同源） */
  const [noCwd, setNoCwd] = useState(false);
  // 通道能力（Task 10 §C5 带宽横幅，装饰）：挂载拉一次，任何失败静默 → 无横幅不
  // 阻塞输入区（与 FilePanel 同一口径与端点）。纯装饰——读 Host 推断、可被伪造、
  // 永不进任何安全判定（G1 推论③）；判据与文案由 FilePanel 导出的 ChannelBwNote
  // 统一承担（复评 I-2：附件区也要出横幅，但绝不新造第二套文案）
  const [channel, setChannel] = useState<ChannelInfo | null>(null);
  useEffect(() => {
    let alive = true;
    void fetchChannel().then((c) => {
      if (alive) setChannel(c);
    });
    return () => {
      alive = false;
    };
  }, []);
  const [sending, setSending] = useState(false);
  // 插队/撤回进行中（与发送互斥，防连点）
  const [busy, setBusy] = useState(false);
  /** **C-5**：持久发送槽的可解释结果（存储不可用/配额/被另一动作占用）。
   *  出现即表示「本次未发送、草稿已保留」。 */
  const [sendSlotNotice, setSendSlotNotice] = useState<
    "storage_unavailable" | "storage_quota" | "storage_failed" | "slot_busy" | null
  >(null);
  /** F03：运行中「立即发送」的打断确认目标（null = 无待确认）。
   *  只有 running（processing/thinking/compacting）才置位；取消即清空、零请求。 */
  const [jumpConfirmItem, setJumpConfirmItem] = useState<QueueItemView | null>(null);
  const jumpConfirmEpochRef = useRef<number | null>(null);
  /** 取回编辑的草稿替换确认目标；确认前不得调用撤回。 */
  const [recallConfirmItem, setRecallConfirmItem] = useState<QueueItemView | null>(null);
  /** F03：会话是否运行中（仅此判定决定插队前是否弹打断确认） */
  const sessionRunning = isSessionRunning(session.status);
  const [storedReceipt, setReceipt] = useState<Receipt>(null);
  const nqRouteKey = useMemo(() => nativeQueueRecoveryKey(session, sendInfo), [session, sendInfo]);
  const [confirmedNqPairing, setConfirmedNqPairing] = useState<{
    pairingScope: string;
    hostId: string;
  } | null>(null);
  useEffect(() => {
    if (!sendInfo?.pairingScope || !sendInfo.hostId) return;
    const next = { pairingScope: sendInfo.pairingScope, hostId: sendInfo.hostId };
    setConfirmedNqPairing((previous) =>
      previous && previous.pairingScope === next.pairingScope && previous.hostId === next.hostId
        ? previous
        : next
    );
  }, [sendInfo?.pairingScope, sendInfo?.hostId]);
  const nqOrphanScopeKey = useMemo(() => {
    if (nqRouteKey) return null;
    if (session.agentType !== "codex" || session.form !== "app") return null;
    const pairing = confirmedNqPairing;
    if (!pairing) return null;
    const anchorScope = findNativeQueueThreadScopeKey(session.id, pairing);
    if (anchorScope) return anchorScope;
    if (storedReceipt?.kind !== "desktopNativeQueue") return null;
    const parts = nativeQueueScopeParts(storedReceipt.scopeKey);
    return parts &&
      parts[0] === pairing.pairingScope &&
      parts[1] === pairing.hostId &&
      parts[2] === session.id
      ? storedReceipt.scopeKey
      : null;
  }, [nqRouteKey, session.agentType, session.form, session.id, storedReceipt, confirmedNqPairing]);
  const nqKey = nqRouteKey ?? nqOrphanScopeKey;
  const nqRouteActive = isNativeQueueRoute(sendInfo);
  const liveNqDigest = sendInfo?.hostGenerationDigest;
  const receipt =
    storedReceipt?.kind === "desktopNativeQueue" &&
    (storedReceipt.scopeKey !== nqKey ||
      (!!storedReceipt.hostGenerationDigest &&
        !!liveNqDigest &&
        storedReceipt.hostGenerationDigest !== liveNqDigest))
      ? null
      : storedReceipt;
  const nqReceipt = receipt?.kind === "desktopNativeQueue" ? receipt : null;
  const nqReceiptRef = useRef<Extract<Receipt, { kind: "desktopNativeQueue" }> | null>(nqReceipt);
  const nqKeyRef = useRef(nqKey);
  const [nqOwnerToken] = useState(newNativeQueueOwnerToken);
  const [nqAnchor, setNqAnchor] = useState<NativeQueueAnchor | null>(null);
  const nqAnchorRef = useRef<NativeQueueAnchor | null>(nqAnchor);
  const nqSettledRef = useRef(new Set<string>());
  const [nqSettledKeys, setNqSettledKeys] = useState<Set<string>>(() => new Set());
  const nqTerminalRef = useRef(new Set<string>());
  const [nqTerminalKeys, setNqTerminalKeys] = useState<Set<string>>(() => new Set());
  const nqStageRef = useRef<{
    actionId: string;
    scopeKey: string;
    variant: NativeQueueVariant;
    provisional: boolean;
  } | null>(null);
  const nqTicketByActionRef = useRef(new Map<string, string>());
  const nqSendInFlightRef = useRef<{
    epoch: number;
    scopeKey: string | null;
    digest?: string;
  } | null>(null);
  const [nqSendInFlightTick, setNqSendInFlightTick] = useState(0);
  const releaseNqSendInFlight = useCallback((epoch?: number) => {
    const current = nqSendInFlightRef.current;
    if (current === null) return;
    if (epoch !== undefined && current.epoch !== epoch) return;
    nqSendInFlightRef.current = null;
    if (!unmountedRef.current) setNqSendInFlightTick((tick) => tick + 1);
  }, []);
  useLayoutEffect(() => {
    nqReceiptRef.current = nqReceipt;
    nqKeyRef.current = nqKey;
    nqAnchorRef.current = nqAnchor;
    releaseNqSendInFlightRef.current = () => releaseNqSendInFlight();
  }, [nqReceipt, nqKey, nqAnchor, releaseNqSendInFlight]);
  const nqDeadlineRef = useRef<{ actionId: string; scopeKey: string; deadline: number } | null>(
    null
  );
  const nqDeadlineTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const nqEpochRef = useRef(0);
  const nqManualCheckRef = useRef<{ actionId: string; controller: AbortController } | null>(null);
  const [nqChecking, setNqChecking] = useState(false);
  const [nqDiscoveryPending, setNqDiscoveryPending] = useState(false);
  const nqGetsRef = useRef(new Set<AbortController>());
  const nqScopeKeyRef = useRef<string | null>(nqKey);
  const nqGenerationRef = useRef<string | undefined>(sendInfo?.hostGenerationDigest);
  const nqConfirmedGenerationRef = useRef<{ scopeKey: string; digest: string } | null>(null);
  const nativeQueueDeadlineExpired = useCallback((actionId: string) => {
    const entry = nqDeadlineRef.current;
    return entry !== null && entry.actionId === actionId && Date.now() >= entry.deadline;
  }, []);
  const armNativeQueueDeadline = useCallback(
    (actionId: string, scopeKey: string, storedDeadlineAt?: number) => {
      const current = nqDeadlineRef.current;
      if (current !== null && current.actionId === actionId) {
        if (storedDeadlineAt !== undefined && storedDeadlineAt < current.deadline) {
          if (nqDeadlineTimerRef.current !== null) clearTimeout(nqDeadlineTimerRef.current);
          current.deadline = storedDeadlineAt;
          const remaining = storedDeadlineAt - Date.now();
          if (remaining <= 0) {
            nqDeadlineTimerRef.current = null;
            for (const controller of nqGetsRef.current) controller.abort();
            nqGetsRef.current.clear();
            return;
          }
          nqDeadlineTimerRef.current = setTimeout(() => {
            nqDeadlineTimerRef.current = null;
            for (const controller of nqGetsRef.current) controller.abort();
            nqGetsRef.current.clear();
          }, remaining);
        }
        return;
      }
      if (nqDeadlineTimerRef.current !== null) clearTimeout(nqDeadlineTimerRef.current);
      const deadline = storedDeadlineAt ?? Date.now() + NATIVE_QUEUE_POLL_MAX_MS;
      nqDeadlineRef.current = { actionId, scopeKey, deadline };
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        nqDeadlineTimerRef.current = null;
        for (const controller of nqGetsRef.current) controller.abort();
        nqGetsRef.current.clear();
        return;
      }
      nqDeadlineTimerRef.current = setTimeout(() => {
        nqDeadlineTimerRef.current = null;
        for (const controller of nqGetsRef.current) controller.abort();
        nqGetsRef.current.clear();
      }, remaining);
    },
    []
  );
  const releaseNativeQueueDeadline = useCallback(() => {
    if (nqDeadlineTimerRef.current !== null) {
      clearTimeout(nqDeadlineTimerRef.current);
      nqDeadlineTimerRef.current = null;
    }
    nqDeadlineRef.current = null;
  }, []);
  const trackNativeQueueGet = useCallback((controller: AbortController) => {
    nqGetsRef.current.add(controller);
    return () => {
      nqGetsRef.current.delete(controller);
    };
  }, []);
  const abortNativeQueueGets = useCallback(() => {
    for (const controller of nqGetsRef.current) controller.abort();
    nqGetsRef.current.clear();
  }, []);
  const settleNativeQueueAnchor = useCallback(
    (scopeKey: string, actionId: string, actionTicket?: string) => {
      const key = JSON.stringify([scopeKey, actionId]);
      const ticket =
        (actionTicket || undefined) ??
        nqTicketByActionRef.current.get(actionId) ??
        (readNativeQueueAnchorByAction(scopeKey, actionId)?.actionTicket || undefined) ??
        "";
      const persisted = persistNativeQueueSettledTicket(scopeKey, actionId, ticket);
      nqTerminalRef.current.add(key);
      setNqTerminalKeys((previous) => {
        if (previous.has(key)) return previous;
        const next = new Set(previous);
        next.add(key);
        return next;
      });
      if (!persisted) return false;
      nqSettledRef.current.add(key);
      setNqSettledKeys((previous) => {
        if (previous.has(key)) return previous;
        const next = new Set(previous);
        next.add(key);
        return next;
      });
      removeNativeQueueAnchor(scopeKey, actionId);
      if (nqAnchorRef.current?.actionId === actionId) nqAnchorRef.current = null;
      setNqAnchor((previous) => (previous?.actionId === actionId ? null : previous));
      abortNativeQueueGets();
      releaseNativeQueueDeadline();
      return true;
    },
    [abortNativeQueueGets, releaseNativeQueueDeadline]
  );
  const nativeQueueTicketRetired = useCallback(
    (ticket: { actionId: string; actionTicket: string }) => {
      const key = nqKeyRef.current;
      if (!key) return false;
      if (nativeQueueTicketSettled(key, ticket)) return true;
      return (
        nqSettledRef.current.has(JSON.stringify([key, ticket.actionId])) ||
        nqTerminalRef.current.has(JSON.stringify([key, ticket.actionId]))
      );
    },
    []
  );
  const nqCurrentTicket = isNativeQueueRoute(sendInfo) ? nativeActionTicket(sendInfo) : null;
  const nqTicketRetiredNow =
    nqCurrentTicket !== null &&
    !!nqKey &&
    (nativeQueueTicketSettled(nqKey, nqCurrentTicket) ||
      nqSettledKeys.has(JSON.stringify([nqKey, nqCurrentTicket.actionId])) ||
      nqTerminalKeys.has(JSON.stringify([nqKey, nqCurrentTicket.actionId])));
  const clearSubmittedDraftTextRef = useRef<(submittedVersion: number) => void>(() => undefined);
  const nqAnchorUnresolved =
    !!nqAnchor &&
    !!nqKey &&
    nqAnchor.scopeKey === nqKey &&
    !nqSettledKeys.has(JSON.stringify([nqKey, nqAnchor.actionId]));
  const applyNativeQueueVariant = useCallback(
    (
      variant: NativeQueueVariant,
      facts: {
        actionId: string;
        scopeKey: string;
        reasonCode?: string | null;
        text?: string;
        provisional?: boolean;
        epoch?: number;
        hostGenerationDigest?: string;
        draftMayBeKept?: boolean;
      }
    ) => {
      if (nqKeyRef.current !== facts.scopeKey) return;
      if (facts.epoch !== undefined && facts.epoch !== nqEpochRef.current) return;
      const actionKey = JSON.stringify([facts.scopeKey, facts.actionId]);
      if (nqSettledRef.current.has(actionKey) || nqTerminalRef.current.has(actionKey)) return;
      const currentAnchor = nqAnchorRef.current;
      if (currentAnchor !== null && currentAnchor.actionId !== facts.actionId) return;
      const stage = nqStageRef.current;
      const sameStage =
        stage !== null && stage.actionId === facts.actionId && stage.scopeKey === facts.scopeKey;
      const previous = nqReceiptRef.current;
      const anchorAdmitted =
        currentAnchor !== null &&
        currentAnchor.actionId === facts.actionId &&
        currentAnchor.scopeKey === facts.scopeKey &&
        (currentAnchor.admission === "queued" || currentAnchor.admission === "observed");
      const stageAdmitted =
        sameStage && (stage.variant === "queued" || stage.variant === "observed");
      const receiptAdmitted =
        previous !== null &&
        previous.actionId === facts.actionId &&
        previous.scopeKey === facts.scopeKey &&
        (previous.variant === "queued" || previous.variant === "observed");
      if (variant === "not_sent" && (anchorAdmitted || stageAdmitted || receiptAdmitted)) {
        const hasStage = sameStage && (stage.variant === "queued" || stage.variant === "observed");
        if (!hasStage) {
          const admittedVariant: NativeQueueVariant =
            currentAnchor?.admission === "observed" || previous?.variant === "observed"
              ? "observed"
              : "queued";
          nqStageRef.current = {
            actionId: facts.actionId,
            scopeKey: facts.scopeKey,
            variant: admittedVariant,
            provisional: false,
          };
          setReceipt({
            kind: "desktopNativeQueue",
            scopeKey: facts.scopeKey,
            hostGenerationDigest: facts.hostGenerationDigest ?? previous?.hostGenerationDigest,
            actionId: facts.actionId,
            variant: admittedVariant,
            text: previous?.text ?? "",
          });
        }
        return;
      }
      const provisional = facts.provisional === true;
      const incomingTerminal = isNativeQueueTerminalVariant(variant, provisional);
      if (sameStage) {
        if (isNativeQueueTerminalVariant(stage.variant, stage.provisional)) return;
        if (!(stage.variant === "unknown" && stage.provisional) && !incomingTerminal) {
          if (NATIVE_QUEUE_RANK[variant] <= NATIVE_QUEUE_RANK[stage.variant]) return;
        }
        if (
          stage.variant === "unknown" &&
          stage.provisional &&
          variant === "unknown" &&
          provisional
        )
          return;
      }
      if (currentAnchor === null && previous !== null && previous.actionId !== facts.actionId)
        return;
      nqStageRef.current = {
        actionId: facts.actionId,
        scopeKey: facts.scopeKey,
        variant,
        provisional,
      };
      setReceipt({
        kind: "desktopNativeQueue",
        scopeKey: facts.scopeKey,
        hostGenerationDigest: facts.hostGenerationDigest ?? previous?.hostGenerationDigest,
        actionId: facts.actionId,
        variant,
        reasonCode: facts.reasonCode ?? undefined,
        text: facts.text ?? previous?.text ?? "",
      });
      if (variant === "queued" || variant === "observed") {
        const anchorNow = nqAnchorRef.current;
        if (
          anchorNow &&
          anchorNow.actionId === facts.actionId &&
          anchorNow.scopeKey === facts.scopeKey
        )
          recordNativeQueueAdmission(facts.scopeKey, facts.actionId, variant);
      }
      if (incomingTerminal) {
        nqTerminalRef.current.add(actionKey);
        setNqTerminalKeys((previous) => {
          if (previous.has(actionKey)) return previous;
          const next = new Set(previous);
          next.add(actionKey);
          return next;
        });
        abortNativeQueueGets();
        releaseNativeQueueDeadline();
      }
      if (variant === "observed" || variant === "replied") {
        onSendHistoryRefresh?.();
      }
      const clearOrdinaryOnAdmitted =
        (variant === "queued" || variant === "observed") &&
        sendInfoRef.current?.codexWindowsText?.environment === "ordinary_native";
      if (clearOrdinaryOnAdmitted || (variant === "replied" && facts.draftMayBeKept === false)) {
        const anchor = nqAnchorRef.current;
        const liveDigest = sendInfoRef.current?.hostGenerationDigest;
        const frozenDigest = facts.hostGenerationDigest;
        if (
          anchor &&
          anchor.actionId === facts.actionId &&
          anchor.scopeKey === facts.scopeKey &&
          anchor.ownerToken === nqOwnerToken &&
          (draftVersion ?? draftVersionRef.current) === anchor.draftVersion &&
          !!frozenDigest &&
          !!anchor.hostGenerationDigest &&
          !!liveDigest &&
          frozenDigest === anchor.hostGenerationDigest &&
          frozenDigest === liveDigest
        ) {
          clearSubmittedDraftTextRef.current(anchor.draftVersion);
        }
      }
      if (variant === "replied" || variant === "not_sent") {
        const anchorTicket =
          currentAnchor?.actionId === facts.actionId && currentAnchor.actionTicket
            ? currentAnchor.actionTicket
            : undefined;
        const ticket =
          anchorTicket ??
          nqTicketByActionRef.current.get(facts.actionId) ??
          readNativeQueueAnchorByAction(facts.scopeKey, facts.actionId)?.actionTicket;
        settleNativeQueueAnchor(facts.scopeKey, facts.actionId, ticket);
        setLocalSendInfoTick((tick) => tick + 1);
      }
    },
    [
      abortNativeQueueGets,
      draftVersion,
      nqOwnerToken,
      onSendHistoryRefresh,
      releaseNativeQueueDeadline,
      settleNativeQueueAnchor,
    ]
  );
  const applyNativeQueueView = useCallback(
    (
      view: CodexActionView,
      anchor: NativeQueueAnchor,
      options?: { epoch?: number; afterDeadline?: boolean; hostGenerationDigest?: string }
    ) => {
      if (options?.epoch !== undefined && options.epoch !== nqEpochRef.current) return;
      if (!options?.afterDeadline && nativeQueueDeadlineExpired(anchor.actionId)) return;
      if (anchor.scopeKey !== nqKeyRef.current) return;
      const frozenDigest = options?.hostGenerationDigest;
      const liveDigest = sendInfoRef.current?.hostGenerationDigest;
      if (frozenDigest && liveDigest && frozenDigest !== liveDigest) return;
      if (view.route !== undefined && view.route !== "desktop_native_queue") return;
      if (view.actionId !== anchor.actionId) return;
      if (view.barrierReleased === true) {
        const retired = settleNativeQueueAnchor(
          anchor.scopeKey,
          anchor.actionId,
          anchor.actionTicket || undefined
        );
        if (retired) {
          nqStageRef.current = null;
          if (
            nqReceiptRef.current?.scopeKey === anchor.scopeKey &&
            nqReceiptRef.current.actionId === anchor.actionId
          ) {
            nqReceiptRef.current = null;
            setReceipt(null);
          }
        }
        return;
      }
      const variant = nativeQueueVariant(view);
      if (variant === null) return;
      applyNativeQueueVariant(variant, {
        actionId: anchor.actionId,
        scopeKey: anchor.scopeKey,
        reasonCode: view.reasonCode ?? view.receipt?.reasonCode ?? null,
        epoch: options?.epoch,
        provisional: false,
        hostGenerationDigest: frozenDigest,
        draftMayBeKept: view.draftMayBeKept,
      });
    },
    [applyNativeQueueVariant, nativeQueueDeadlineExpired]
  );
  const applyNativeQueueViewRef = useRef(applyNativeQueueView);
  useLayoutEffect(() => {
    applyNativeQueueViewRef.current = applyNativeQueueView;
  }, [applyNativeQueueView]);

  const checkNativeQueueOnce = useCallback(() => {
    const anchor = nqAnchorRef.current;
    if (!anchor || !nqKeyRef.current || anchor.scopeKey !== nqKeyRef.current) return;
    if (nqManualCheckRef.current?.actionId === anchor.actionId) return;
    const afterDeadline = nativeQueueDeadlineExpired(anchor.actionId);
    const epoch = nqEpochRef.current;
    const frozenDigest = sendInfoRef.current?.hostGenerationDigest;
    const controller = new AbortController();
    nqManualCheckRef.current = { actionId: anchor.actionId, controller };
    setNqChecking(true);
    const release = trackNativeQueueGet(controller);
    const timeout = setTimeout(() => controller.abort(), NATIVE_QUEUE_MANUAL_TIMEOUT_MS);
    void fetchCodexAction(
      anchor.actionId,
      controller.signal,
      anchor.threadId,
      anchor.actionTicket || undefined
    )
      .then((view) => {
        if (controller.signal.aborted || unmountedRef.current) return;
        applyNativeQueueViewRef.current(view, anchor, {
          epoch,
          afterDeadline,
          hostGenerationDigest: frozenDigest,
        });
        onQueueChanged?.();
        setLocalSendInfoTick((t) => t + 1);
      })
      .catch(() => {
        /* 保持现状 */
      })
      .finally(() => {
        clearTimeout(timeout);
        release();
        if (nqManualCheckRef.current?.controller === controller) {
          nqManualCheckRef.current = null;
          setNqChecking(false);
        }
      });
  }, [nativeQueueDeadlineExpired, onQueueChanged, trackNativeQueueGet]);

  useEffect(
    () => () => {
      nqEpochRef.current += 1;
      nqManualCheckRef.current = null;
      releaseNativeQueueDeadline();
      abortNativeQueueGets();
    },
    [abortNativeQueueGets, releaseNativeQueueDeadline]
  );

  useEffect(() => {
    const scopeKey = nqKey;
    if (nqScopeKeyRef.current !== scopeKey) {
      nqScopeKeyRef.current = scopeKey;
      nqEpochRef.current += 1;
      nqManualCheckRef.current = null;
      setNqChecking(false);
      abortNativeQueueGets();
    }
    if (!scopeKey) {
      nqEpochRef.current += 1;
      nqAnchorRef.current = null;
      setNqAnchor(null);
      releaseNativeQueueDeadline();
      return;
    }
    const liveDigest = sendInfo?.hostGenerationDigest;
    if (liveDigest) nqConfirmedGenerationRef.current = { scopeKey, digest: liveDigest };
    const previousLiveDigest = nqGenerationRef.current;
    const hostGenerationChanged =
      !!liveDigest && !!previousLiveDigest && liveDigest !== previousLiveDigest;
    if (liveDigest) nqGenerationRef.current = liveDigest;
    if (hostGenerationChanged) {
      nqEpochRef.current += 1;
      nqStageRef.current = null;
      abortNativeQueueGets();
      releaseNativeQueueDeadline();
      if (nqReceiptRef.current !== null && nqReceiptRef.current.scopeKey === scopeKey) {
        nqReceiptRef.current = null;
        setReceipt(null);
      }
      const inMemoryTemp = nqAnchorRef.current;
      if (inMemoryTemp && inMemoryTemp.scopeKey === scopeKey && !inMemoryTemp.actionTicket) {
        nqAnchorRef.current = null;
        setNqAnchor(null);
      }
    }
    const anchors = readNativeQueueScopeAnchors(scopeKey);
    let chosen: NativeQueueAnchor | null = null;
    let generationChanged = false;
    for (const anchor of anchors) {
      if (anchor.threadId !== session.id) {
        removeNativeQueueAnchor(scopeKey, anchor.actionId);
        continue;
      }
      if (nativeQueueTicketSettled(scopeKey, anchor)) {
        removeNativeQueueAnchor(scopeKey, anchor.actionId);
        continue;
      }
      if (anchor.hostGenerationDigest && liveDigest && anchor.hostGenerationDigest !== liveDigest) {
        generationChanged = true;
        removeNativeQueueAnchor(scopeKey, anchor.actionId);
        if (
          nqReceiptRef.current?.scopeKey === scopeKey &&
          nqReceiptRef.current.actionId === anchor.actionId
        )
          setReceipt(null);
        if (nqAnchorRef.current?.actionId === anchor.actionId) {
          nqAnchorRef.current = null;
          setNqAnchor(null);
        }
        continue;
      }
      if (chosen === null || nativeQueueAnchorRecency(anchor) > nativeQueueAnchorRecency(chosen))
        chosen = anchor;
    }
    if (generationChanged) {
      nqEpochRef.current += 1;
      nqStageRef.current = null;
      abortNativeQueueGets();
      releaseNativeQueueDeadline();
    }
    if (chosen === null) {
      const inMemory = nqAnchorRef.current;
      if (
        inMemory !== null &&
        inMemory.scopeKey === scopeKey &&
        inMemory.threadId === session.id &&
        !inMemory.actionTicket
      ) {
        armNativeQueueDeadline(inMemory.actionId, scopeKey, inMemory.deadlineAt);
        return;
      }
      nqAnchorRef.current = null;
      setNqAnchor(null);
      releaseNativeQueueDeadline();
      return;
    }
    let anchor = chosen;
    if (anchor.deadlineAt === undefined) {
      anchor = {
        ...anchor,
        deadlineAt: (anchor.createdAt ?? Date.now()) + NATIVE_QUEUE_POLL_MAX_MS,
      };
      try {
        const encoded = JSON.stringify(anchor);
        localStorage.setItem(scopeKey, encoded);
        localStorage.setItem(nativeQueueActionAnchorKey(scopeKey, anchor.actionId), encoded);
      } catch {
        /* 内存锚仍有效 */
      }
    }
    nqTicketByActionRef.current.set(anchor.actionId, anchor.actionTicket);
    nqAnchorRef.current = anchor;
    setNqAnchor(anchor);
    armNativeQueueDeadline(anchor.actionId, scopeKey, anchor.deadlineAt);
    if (nqSendInFlightRef.current !== null) return;
    const current = nqReceiptRef.current;
    if (current && current.scopeKey === scopeKey && current.actionId === anchor.actionId) return;
    if (nativeQueueDeadlineExpired(anchor.actionId)) {
      nqStageRef.current = {
        actionId: anchor.actionId,
        scopeKey,
        variant: "unknown",
        provisional: true,
      };
      setReceipt({
        kind: "desktopNativeQueue",
        scopeKey,
        hostGenerationDigest: liveDigest,
        actionId: anchor.actionId,
        variant: "unknown",
        text: "",
      });
      const epoch = nqEpochRef.current;
      const frozenDigest = liveDigest;
      const controller = new AbortController();
      const release = trackNativeQueueGet(controller);
      let alive = true;
      void fetchCodexAction(
        anchor.actionId,
        controller.signal,
        anchor.threadId,
        anchor.actionTicket || undefined
      )
        .then((view) => {
          if (!alive || controller.signal.aborted) return;
          if (view.barrierReleased !== true) return;
          applyNativeQueueViewRef.current(view, anchor, {
            epoch,
            afterDeadline: true,
            hostGenerationDigest: frozenDigest,
          });
        })
        .catch(() => {
          /* 保持现状 */
        })
        .finally(release);
      return () => {
        alive = false;
        controller.abort();
      };
    }
    const epoch = nqEpochRef.current;
    const frozenDigest = liveDigest;
    const controller = new AbortController();
    const release = trackNativeQueueGet(controller);
    let alive = true;
    void fetchCodexAction(
      anchor.actionId,
      controller.signal,
      anchor.threadId,
      anchor.actionTicket || undefined
    )
      .then((view) => {
        if (!alive || controller.signal.aborted) return;
        applyNativeQueueViewRef.current(view, anchor, {
          epoch,
          hostGenerationDigest: frozenDigest,
        });
      })
      .catch(() => {
        if (!alive) return;
        const previous = nqReceiptRef.current;
        if (previous && previous.actionId === anchor.actionId) return;
        nqStageRef.current = {
          actionId: anchor.actionId,
          scopeKey,
          variant: "unknown",
          provisional: true,
        };
        setReceipt({
          kind: "desktopNativeQueue",
          scopeKey,
          hostGenerationDigest: liveDigest,
          actionId: anchor.actionId,
          variant: "unknown",
          text: "",
        });
      })
      .finally(release);
    return () => {
      alive = false;
      controller.abort();
    };
  }, [
    nqKey,
    session.id,
    sendInfo?.hostGenerationDigest,
    abortNativeQueueGets,
    armNativeQueueDeadline,
    nativeQueueDeadlineExpired,
    releaseNativeQueueDeadline,
    trackNativeQueueGet,
  ]);

  const nqDiscoveryAttemptRef = useRef<string | null>(null);
  const nqDiscoveryControllerRef = useRef<AbortController | null>(null);
  const nqDiscoverySeqRef = useRef(0);
  const nqDiscoveryPendingRef = useRef(false);
  const nqDiscoveryHooksRef = useRef({
    apply: applyNativeQueueVariant,
    arm: armNativeQueueDeadline,
    track: trackNativeQueueGet,
  });
  useLayoutEffect(() => {
    nqDiscoveryHooksRef.current = {
      apply: applyNativeQueueVariant,
      arm: armNativeQueueDeadline,
      track: trackNativeQueueGet,
    };
  }, [applyNativeQueueVariant, armNativeQueueDeadline, trackNativeQueueGet]);
  useEffect(() => {
    const scopeKey = nqKey;
    if (!nqRouteActive) {
      nqDiscoveryAttemptRef.current = null;
      nqDiscoveryControllerRef.current?.abort();
      nqDiscoveryControllerRef.current = null;
      nqDiscoveryPendingRef.current = false;
      if (!unmountedRef.current) setNqDiscoveryPending(false);
      return;
    }
    if (!scopeKey || !infoReady) return;
    if (!isNativeQueueRoute(sendInfoRef.current)) return;
    const confirmedDigest = (): string | undefined => {
      const confirmed = nqConfirmedGenerationRef.current;
      return confirmed?.scopeKey === scopeKey ? confirmed.digest : undefined;
    };
    const effectiveDigest = (): string | undefined =>
      sendInfoRef.current?.hostGenerationDigest ?? confirmedDigest();
    const attemptKey = JSON.stringify([scopeKey, effectiveDigest() ?? null]);
    if (nqDiscoveryAttemptRef.current === attemptKey) return;
    if (nqAnchorRef.current !== null || nqReceiptRef.current !== null) return;
    const inFlight = nqSendInFlightRef.current;
    if (inFlight !== null) {
      const authoritativeDigest = effectiveDigest();
      const oldGeneration =
        !!inFlight.digest && !!authoritativeDigest && inFlight.digest !== authoritativeDigest;
      const oldScope = inFlight.scopeKey !== scopeKey;
      if (!oldGeneration && !oldScope) return;
    }
    nqDiscoveryAttemptRef.current = attemptKey;
    const requestSeq = ++nqDiscoverySeqRef.current;
    const hooks = nqDiscoveryHooksRef.current;
    const epoch = nqEpochRef.current;
    const frozenDigest = effectiveDigest();
    const controller = new AbortController();
    nqDiscoveryControllerRef.current?.abort();
    nqDiscoveryControllerRef.current = controller;
    const release = hooks.track(controller);
    const timeout = setTimeout(() => controller.abort(), NATIVE_QUEUE_MANUAL_TIMEOUT_MS);
    const releaseOwnGate = () => {
      if (nqDiscoverySeqRef.current !== requestSeq) return;
      nqDiscoveryPendingRef.current = false;
      if (!unmountedRef.current) setNqDiscoveryPending(false);
    };
    nqDiscoveryPendingRef.current = true;
    setNqDiscoveryPending(true);
    void fetchCodexAction(undefined, controller.signal, session.id)
      .then((view) => {
        if (controller.signal.aborted || unmountedRef.current) return;
        if (nqDiscoverySeqRef.current !== requestSeq) return;
        if (nqEpochRef.current !== epoch) return;
        const authoritativeDigest = sendInfoRef.current?.hostGenerationDigest ?? confirmedDigest();
        if (frozenDigest && authoritativeDigest && frozenDigest !== authoritativeDigest) return;
        if (view.route !== undefined && view.route !== "desktop_native_queue") return;
        if (typeof view.actionId !== "string" || !view.actionId) return;
        if (view.barrierReleased === true) return;
        const variant = nativeQueueVariant(view);
        if (variant === null) return;
        if (nativeQueueTicketSettled(scopeKey, { actionId: view.actionId, actionTicket: "" }))
          return;
        const liveTicket = nativeActionTicket(sendInfoRef.current);
        if (liveTicket && liveTicket.actionId === view.actionId) {
          nqTicketByActionRef.current.set(view.actionId, liveTicket.actionTicket);
        }
        const anchor: NativeQueueAnchor = {
          actionId: view.actionId,
          actionTicket: "",
          threadId: session.id,
          scopeKey,
          draftVersion: -1,
          textVersion: -1,
          ownerToken: "",
          createdAt: Date.now(),
          deadlineAt: Date.now() + NATIVE_QUEUE_POLL_MAX_MS,
        };
        nqAnchorRef.current = anchor;
        setNqAnchor(anchor);
        hooks.arm(anchor.actionId, scopeKey, anchor.deadlineAt);
        hooks.apply(variant, {
          actionId: view.actionId,
          scopeKey,
          reasonCode: view.reasonCode ?? view.receipt?.reasonCode ?? null,
          epoch,
          provisional: false,
          hostGenerationDigest: frozenDigest,
        });
        if (
          (variant === "replied" || variant === "not_sent") &&
          nqAnchorRef.current?.actionId === view.actionId
        ) {
          nqAnchorRef.current = null;
          setNqAnchor(null);
        }
      })
      .catch(() => {
        /* 无结果 */
      })
      .finally(() => {
        clearTimeout(timeout);
        release();
        releaseOwnGate();
        if (nqDiscoveryControllerRef.current === controller)
          nqDiscoveryControllerRef.current = null;
      });
    return () => {
      const currentScope = nqKeyRef.current;
      const routeActive = isNativeQueueRoute(sendInfoRef.current);
      const authoritativeDigest = sendInfoRef.current?.hostGenerationDigest ?? confirmedDigest();
      const sameOwnership =
        !unmountedRef.current &&
        currentScope === scopeKey &&
        routeActive &&
        (!frozenDigest || !authoritativeDigest || frozenDigest === authoritativeDigest);
      if (sameOwnership) return;
      clearTimeout(timeout);
      controller.abort();
      release();
      releaseOwnGate();
      if (nqDiscoveryControllerRef.current === controller) nqDiscoveryControllerRef.current = null;
      if (nqDiscoveryAttemptRef.current === attemptKey) nqDiscoveryAttemptRef.current = null;
    };
  }, [
    nqKey,
    nqRouteActive,
    infoReady,
    session.id,
    sendInfo?.hostGenerationDigest,
    nqSendInFlightTick,
  ]);

  const nqPolling =
    nqReceipt !== null &&
    (nqReceipt.variant === "pending" ||
      nqReceipt.variant === "queued" ||
      nqReceipt.variant === "observed") &&
    nqReceipt.scopeKey === nqKey;
  useEffect(() => {
    if (!nqPolling || !nqKey) return;
    const anchor = nqAnchorRef.current;
    if (!anchor || anchor.scopeKey !== nqKey) return;
    armNativeQueueDeadline(anchor.actionId, nqKey, anchor.deadlineAt);
    if (nativeQueueDeadlineExpired(anchor.actionId)) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let controller: AbortController | null = null;
    const tick = () => {
      if (!alive) return;
      if (nativeQueueDeadlineExpired(anchor.actionId)) {
        alive = false;
        return;
      }
      const myController = new AbortController();
      controller = myController;
      const release = trackNativeQueueGet(myController);
      const tickEpoch = nqEpochRef.current;
      const tickDigest = sendInfoRef.current?.hostGenerationDigest;
      void fetchCodexAction(
        anchor.actionId,
        myController.signal,
        anchor.threadId,
        anchor.actionTicket || undefined
      )
        .then((view) => {
          if (alive && !myController.signal.aborted)
            applyNativeQueueViewRef.current(view, anchor, {
              epoch: tickEpoch,
              hostGenerationDigest: tickDigest,
            });
        })
        .catch(() => {
          /* 等下一轮 */
        })
        .finally(() => {
          release();
          if (!alive || nativeQueueDeadlineExpired(anchor.actionId)) return;
          timer = setTimeout(tick, NATIVE_QUEUE_POLL_MS);
        });
    };
    timer = setTimeout(tick, NATIVE_QUEUE_POLL_MS);
    return () => {
      alive = false;
      if (timer !== null) clearTimeout(timer);
      controller?.abort();
    };
  }, [
    nqPolling,
    nqKey,
    nqReceipt?.actionId,
    armNativeQueueDeadline,
    nativeQueueDeadlineExpired,
    trackNativeQueueGet,
  ]);
  const pairingEpoch = useSyncExternalStore(
    subscribePairingEpoch,
    currentPairingEpoch,
    currentPairingEpoch
  );
  // 普通终端回执与工作区同寿命；独立调用方仅持有当前目标的一份内存记录。
  const receipts = useMemo(
    () =>
      workspaceSendBinding?.terminalReceipts?.(targetIdentity, pairingEpoch) ??
      createTerminalReceipts(),
    [workspaceSendBinding, targetIdentity, pairingEpoch]
  );
  const terminal = useSyncExternalStore(receipts.subscribe, receipts.snapshot, receipts.snapshot);
  const pendingState = terminal.pending;
  const setPendingState = receipts.updatePending;
  const pendingSubmissions = pendingState.items;
  const ambiguousBodies = pendingState.ambiguous;
  const draftFingerprint = queueSendFingerprint(
    text,
    attachments.filter((a) => !a.uploadOnly && a.status === "ready" && a.path).map((a) => a.path!)
  );
  const unknownSameDraft = terminal.unknown === draftFingerprint;
  const scope = untrackedSendScope(attachments);
  const [localScope] = useState(() => ({
    unknown: null as { pairingEpoch: number; sessionId: string; requestId: string } | null,
  }));
  const untrackedScope = scope ?? localScope;
  const untrackedSend =
    untrackedScope.unknown?.pairingEpoch === pairingEpoch &&
    untrackedScope.unknown.sessionId === session.id;
  useEffect(() => {
    setReceipt((current) => {
      if (untrackedSend && current === null) return { kind: "codexUntracked" };
      if (!untrackedSend && current?.kind === "codexUntracked") return null;
      return current;
    });
  }, [untrackedSend, session.id, pairingEpoch]);
  const dshReceipts = useDshSendReceipts(
    session.id,
    session.dshInstanceId,
    sendInfo?.dshRetryScope
  );
  const {
    arm: armDshReceipt,
    record: recordDshReceipt,
    discardArmed: discardDshArm,
    findRetry: findDshRetry,
    releaseSettled: releaseSettledDsh,
  } = dshReceipts;
  const dshSendingRef = useRef(false);
  /** **本次用户动作的 actionId**（Codex APP 原生发送的账本锚）。
   *
   *  一次用户动作生成一次：用 ref 而非 state——双击在同一渲染帧内会两次进入
   *  handleSend，state 闭包里的旧值还是 null，两次各生成一个 ID；ref 同步读写，
   *  第二次点击必然命中第一次写入的同一个 ID（服务端按 actionId 去重 = 不双投）。
   *  生命周期：明确终态（delivered/submitted/queued/desktop_ipc/headless）即清空；
   *  unknown_delivery / 网络异常保留（结果未知的核对锚，绝不换 ID 重投）；换会话清空。 */
  const codexActionIdRef = useRef<string | null>(null);
  /** F6：核对锚对应的**逻辑发送载荷**（与 codexActionIdRef 同生命周期）——
   *  运输重试的判据从「ref 非空」收紧为「ref 非空 ∧ 载荷相同」：上一动作结果未知
   *  时，同载荷重按 = 同一次逻辑发送的运输重试（同 ID，服务端账本去重防双投）；
   *  **换了正文 = 新逻辑发送**，必须换新 ID（否则同 ID 异载荷 → 服务端
   *  action_conflict，且旧锚永不清 → 死锁）。 */
  const codexActionPayloadRef = useRef<string | null>(null);

  // C07：重挂恢复的 uploading 条目 XHR 已不存在 → **挂载时一次性**归一为 failed，
  // 避免批次永远转圈；ready/failed 原样保留。共享批次未接入时本效应不动作。
  // 只在每个 composer 实例首次运行时扫描：若跟随 attachmentVersion/attachments
  // 变化重跑，本次运行中新选的文件会在 XHR 仍在途时被误判为「上传中断」并把
  // 发送闸放行（C07 回归实测）。
  const interruptedSweepDoneRef = useRef(false);
  useEffect(() => {
    if (interruptedSweepDoneRef.current) return;
    if (onAttachmentsChange === undefined) return;
    interruptedSweepDoneRef.current = true;
    if (!attachments.some((attachment) => attachment.status === "uploading")) return;
    onAttachmentsChange((prev) =>
      prev.map((attachment) =>
        attachment.status === "uploading"
          ? { ...attachment, status: "failed", error: i18n.t("mobile.composer.uploadInterrupted") }
          : attachment
      )
    );
  }, [onAttachmentsChange, attachments, attachmentVersion]);

  useEffect(() => {
    if (!sendOutcome || !workspaceSendBinding || !onQueueChanged) return;
    if (
      workspaceSendBinding.claimOutcomeNotification(
        sendOutcome.pairingEpoch,
        sendOutcome.originalActionId,
        sendOutcome.actionId
      )
    )
      onQueueChanged();
  }, [sendOutcome, workspaceSendBinding, onQueueChanged]);

  // C07：会话工作区里还有未决 Codex 动作 → 恢复同一 actionId/载荷，并以
  // codexUnknown 回执重新挂出核对面板；绝不释放为普通重投。
  useEffect(() => {
    if (pendingSend === null || pendingSend === undefined) {
      if (workspaceSendBinding) {
        codexRecoveryOwnerRef.current = null;
        codexActionIdRef.current = null;
        codexActionPayloadRef.current = null;
        if (sendOutcome && isPairingEpochCurrent(sendOutcome.pairingEpoch)) {
          if (sendOutcome.queued) {
            setReceipt({
              kind: "codexQueued",
              actionId: sendOutcome.actionId,
              position: sendOutcome.position ?? null,
              resumedFrom:
                sendOutcome.originalActionId === sendOutcome.actionId
                  ? null
                  : sendOutcome.originalActionId,
            });
          } else if (sendOutcome.terminal) {
            setReceipt({
              kind: "codexQueueTerminal",
              actionId: sendOutcome.actionId,
              terminal: sendOutcome.terminal,
            });
          } else if (sendOutcome.receipt) {
            setReceipt({
              kind: "codex",
              receipt: sendOutcome.receipt,
              retriedFrom: sendOutcome.originalActionId,
              resumed: sendOutcome.receipt.delivery === "accepted",
            });
          }
        } else {
          setReceipt((current) => (current?.kind === "codexUnknown" ? null : current));
        }
      }
      return;
    }
    if (!isPairingEpochCurrent(pendingSend.pairingEpoch)) return;
    if (pendingSend.phase === "in_flight") {
      if (workspaceSendBinding) {
        codexRecoveryOwnerRef.current = null;
        setReceipt((current) =>
          current?.kind === "codexUnknown" ||
          current?.kind === "codexQueueTerminal" ||
          (current?.kind === "codex" && current.receipt.actionId !== pendingSend.actionId) ||
          (current?.kind === "codexQueued" && current.actionId !== pendingSend.actionId)
            ? null
            : current
        );
      }
      return;
    }
    if (codexActionIdRef.current !== pendingSend.actionId) {
      codexActionIdRef.current = pendingSend.actionId;
      codexActionPayloadRef.current = pendingSend.payload;
    }
    // C07 修复（复审 major）：重挂后必须同时恢复**结算归属**（原提交版本、附件批次、
    // 配对代际）——否则自动/手动核对确认送达时 owner 为空，原稿与原附件批次不会收口。
    if (codexRecoveryOwnerRef.current?.actionId !== pendingSend.actionId) {
      codexRecoveryOwnerRef.current = {
        actionId: pendingSend.actionId,
        epoch: sendEpochRef.current,
        pairingEpoch: pendingSend.pairingEpoch,
        draftVersion: pendingSend.draftVersion,
        localDraftVersion: draftVersionRef.current,
        attachmentIds: pendingSend.attachmentIds,
      };
    }
    setReceipt((current) => {
      if (
        current?.kind === "codexUntracked" ||
        (current?.kind === "codexUnknown" && current.actionId === pendingSend.actionId)
      )
        return current;
      return {
        kind: "codexUnknown",
        actionId: pendingSend.actionId,
        text: pendingSend.payload,
        reasonCode: null,
        resumedFrom: pendingSend.resumedFrom,
      };
    });
  }, [pendingSend, sendOutcome, workspaceSendBinding]);

  /**
   * **C-5：挂载时从持久槽恢复未决动作**（刷新/新标签/旧页恢复）。
   *
   * 刷新后新实例的内存里没有任何未决痕迹，若不恢复就会把「可能已写出」的
   * 原动作当成不存在，再点即第二条 POST。这里只恢复仍属当前配对代际的记录，
   * 并以 `unknown` 进入只读核对——绝不自动重投。
   */
  const hydratedRef = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (!workspaceSendBinding) return;
    const scopeKey = `${session.id}|${currentPairingEpoch()}`;
    if (hydratedRef.current === scopeKey) return;
    hydratedRef.current = scopeKey;
    workspaceSendBinding.hydratePendingSend();
  }, [workspaceSendBinding, session.id]);

  // C07 修复（复审 blocker）：普通发送入口必须读取**会话工作区**的未决身份，
  // 不能在组件 ref 释放后凭原稿重新分配 actionId 并覆盖核对记录。用 ref 镜像
  // pendingSend，供 handleSend 与人工继续（显式释放后）同步判断。
  const pendingSendRef = useRef<WorkspacePendingSend | null>(null);
  useEffect(() => {
    pendingSendRef.current =
      pendingSend && isPairingEpochCurrent(pendingSend.pairingEpoch) ? pendingSend : null;
  }, [pendingSend]);

  // C07：明确终态的 Codex 回执 → 清掉该 action 的未决身份；只清同 ID，迟到旧
  // 回执不误清新动作。
  useEffect(() => {
    if (
      workspaceSendBinding ||
      pendingSend === null ||
      pendingSend === undefined ||
      onPendingSendChange === undefined
    ) {
      return;
    }
    if (receipt === null || receipt.kind !== "codex") return;
    if (receipt.receipt.actionId === pendingSend.actionId) {
      onPendingSendChange(null);
    }
  }, [receipt, pendingSend, onPendingSendChange, workspaceSendBinding]);
  /** S5+F6：30 秒前台预算的**当前发送**计时器把手（{epoch, timer}；闭包内另有
   *  逐发送的本地句柄——共享 ref 只供卸载清理兜底，读写一律按 epoch 归属）。
   *  到期 = 呈现所有权移交待确认面板：此后迟到的原始回执不再覆盖面板
   *  （核对/队列视图才是权威呈现——面板自己可随时核对账本）。 */
  const deadlineTimerRef = useRef<{ epoch: number; timer: ReturnType<typeof setTimeout> } | null>(
    null
  );
  /** S5：发送代际（每次 handleSend 递增）——旧发送闭包的迟到响应/迟到回执在代际
   *  前进后一律作废（不回写新发送的回执槽；「刷新/切会话旧 promise 不回写」在
   *  发送流上的同源防线）。 */
  const sendEpochRef = useRef(0);
  /** Q2（复审 round 6）：当前恢复上下文归属快照——最近一次以「发送结果待确认」
   *  呈现的动作 {actionId, epoch, draftVersion}。人工继续的 onSuccessorResolved
   *  是**父组件回调**，不受面板按 actionId 重挂的局部状态保护：旧面板卸载后，
   *  在途的人工继续 promise 依然会调用它。回执槽建立 codexUnknown 的同一刻在此
   *  登记；回调落地先核对「当前恢复动作 + 发送代际」仍归属发起时的原动作，不一致
   *  直接作废（在**全部副作用之前**——锚释放/回执覆盖/清草稿一概不发生）。 */
  const codexRecoveryOwnerRef = useRef<{
    actionId: string;
    epoch: number;
    /** F05 修复轮 1：配对代际（换主机/重新配对后旧人工继续回执作废） */
    pairingEpoch: number;
    /** 共享工作区草稿版本（store 门；清正文用） */
    draftVersion: number;
    /** 组件本地草稿版本（正文 + 附件等本地变更；清附件用——附件不在共享 store） */
    localDraftVersion: number;
    /** 本动作实际携带的附件身份（只按 ID 清理，不按名称或全量清空） */
    attachmentIds: string[];
  } | null>(null);
  /** Q2：草稿版本号——用户编辑正文/附件即前移。后继实际提交的是原动作的原文，
   *  只有「发起人工继续后未再编辑」的草稿（= 仍是实际提交的那份）才允许被
   *  成功/入队清理；在途编辑出的新草稿绝不代清。
   *  F04：共享工作区接线后，正文版本以 `draftVersion` prop（store 维护）为权威——
   *  它跨 composer 卸载存活；本地 ref 仅服务独立用法（未接共享 store）。 */
  const draftVersionRef = useRef(0);
  /** B2.4（Important 4）：本地草稿版本的**渲染快照**——ref 不能在渲染期读
   *  （React 规则禁止「访问 refs during render」）；正文/附件每次实际变化后由
   *  effect 同步一次，供发送键禁用判定使用。共享 store 在场时以 `draftVersion`
   *  prop 为权威，本快照只服务独立用法。 */
  const [renderDraftVersion, setRenderDraftVersion] = useState(0);
  const textRef = useRef(text);
  useLayoutEffect(() => {
    textRef.current = text;
  }, [text]);
  useEffect(() => {
    setRenderDraftVersion(draftVersionRef.current);
  }, [text, attachments]);
  /** F04：清空本次已提交的草稿（所有真实成功/已受理/入队/已投递路径的唯一出口）。
   *  - 共享 store 在场：把提交时冻结的版本交给 store，由 store 按 key 现读现判——
   *    旧 composer 卸载后的迟到回执也走这一层，不依赖已卸载组件的 ref；
   *  - 独立用法：本地版本门（仅当草稿未被改写时才清）。
   *  失败/未知/未送达路径不调用本函数，草稿原样保留。 */
  const clearSubmittedDraftText = useCallback(
    (submittedVersion: number) => {
      if (onClearSubmittedDraft !== undefined) {
        onClearSubmittedDraft(submittedVersion);
        return;
      }
      if (draftVersionRef.current !== submittedVersion) return;
      draftVersionRef.current += 1;
      setText("");
    },
    [onClearSubmittedDraft, setText]
  );
  useLayoutEffect(() => {
    clearSubmittedDraftTextRef.current = clearSubmittedDraftText;
  }, [clearSubmittedDraftText]);
  const clearSubmittedAttachments = useCallback(
    (submittedIds: readonly string[]) => {
      if (submittedIds.length === 0) return;
      // C07：共享工作区在场时由 store 按 ID 条件清批次（新加/在途附件不动）。
      if (onClearSubmittedAttachments !== undefined) {
        onClearSubmittedAttachments(submittedIds);
        return;
      }
      const submitted = new Set(submittedIds);
      // 只清本动作实际携带的附件 ID；等待期新增、上传中或同名重加的新 ID 均保留。
      setAttachments((current) => current.filter((attachment) => !submitted.has(attachment.id)));
    },
    [onClearSubmittedAttachments, setAttachments]
  );

  useLayoutEffect(() => {
    setReceipt((current) =>
      current?.kind === "submitted" || current?.kind === "unknown" ? null : current
    );
  }, [receipts]);

  // 重新进入原工作区时恢复当前稿的待核对提示，不能覆盖后来产生的回执。
  useEffect(() => {
    const pending = pendingSubmissions.find(
      (item) =>
        item.draftVersion === (draftVersion ?? renderDraftVersion) &&
        item.fingerprint === draftFingerprint
    );
    setReceipt((current) => {
      if (current !== null) return current;
      if (pending)
        return {
          kind: "submitted",
          submissionId: pending.submissionId,
          releaseWarning: pending.releaseWarning,
        };
      if (unknownSameDraft)
        return { kind: "unknown", message: "mobile.composer.queueUnknownResendBlocked" };
      return null;
    });
  }, [pendingSubmissions, draftVersion, renderDraftVersion, draftFingerprint, unknownSameDraft]);

  /** **B2.4 晚到对账（修复轮 4：按正文逐条判定，可证明值才动作）**：
   *  - 编辑消退：只隐藏「属于已编辑草稿」的可见横幅；未决记录保留；
   *  - 每个正文独立成组：`ts > confirmFloorTs` 且 `content === confirmBody` 的唯一
   *    落盘消息 → 该提交收敛 delivered 并按版本门清稿；
   *  - 同 body 多未决 / 同文多条 / ambiguousBodies 命中 → 只阻止该正文，**不阻塞
   *    其他正文**（如 B 唯一仍可清 B）；
   *  - 歧义提示只附加到当前 submitted 回执（绝不新建/覆盖/复活）。 */
  useEffect(() => {
    if (pendingSubmissions.length === 0) return;
    const currentVersion = draftVersion ?? renderDraftVersion;
    setReceipt((current) => {
      if (current?.kind !== "submitted" || current.submissionId === undefined) return current;
      const record = pendingSubmissions.find(
        (pending) => pending.submissionId === current.submissionId
      );
      return record !== undefined && currentVersion !== record.draftVersion ? null : current;
    });
    // 头部截断页（活跃会话超展示尾窗上限的常态）不再整体拒绝对账：本轮新鲜
    // 消息必在文件尾部（`ts > confirmFloorTs` + ts 唯一 + 全等才能 hit），
    // 被裁掉的是最旧消息；无凭据（floor/body 为 null）仍由 matchLateSubmission
    // 拒清。`recentUserMessagesTruncated` 仅保留在 deps 中触发重跑。
    if (recentUserMessages === undefined) return;
    const groups = new Map<
      string,
      { pending: PendingSubmittedDraft; outcome: "hit" | "ambiguous" }[]
    >();
    for (const pending of pendingSubmissions) {
      const outcome = matchLateSubmission(pending, recentUserMessages);
      if (outcome === null || pending.confirmBody === null) continue;
      const list = groups.get(pending.confirmBody) ?? [];
      list.push({ pending, outcome });
      groups.set(pending.confirmBody, list);
    }
    if (groups.size === 0) return;
    const removeIds = new Set<number>();
    const ambiguousAdditions: string[] = [];
    const ambiguousNewest = new Set<number>();
    const confirmed: PendingSubmittedDraft[] = [];
    for (const [body, entries] of groups) {
      const peerCount = pendingSubmissions.filter((pending) => pending.confirmBody === body).length;
      const isAmbiguous =
        pendingState.ambiguousOverflow ||
        entries.some((entry) => entry.outcome === "ambiguous") ||
        ambiguousBodies.has(body) ||
        peerCount > 1;
      if (isAmbiguous) {
        ambiguousAdditions.push(body);
        ambiguousNewest.add(
          entries.reduce((left, right) =>
            right.pending.submissionId > left.pending.submissionId ? right : left
          ).pending.submissionId
        );
        continue;
      }
      const pending = entries[0].pending;
      removeIds.add(pending.submissionId);
      confirmed.push(pending);
    }
    if (removeIds.size > 0 || ambiguousAdditions.length > 0) {
      setPendingState((current) => {
        const update =
          ambiguousAdditions.length > 0
            ? withAmbiguousBodies(current.ambiguous, ambiguousAdditions, current.ambiguousOverflow)
            : { bodies: current.ambiguous, overflow: current.ambiguousOverflow };
        return {
          items:
            removeIds.size > 0
              ? current.items.filter((pending) => !removeIds.has(pending.submissionId))
              : current.items,
          ambiguous: update.bodies,
          ambiguousOverflow: update.overflow,
        };
      });
    }
    if (ambiguousNewest.size > 0) {
      setReceipt((current) =>
        current?.kind === "submitted" &&
        current.submissionId !== undefined &&
        ambiguousNewest.has(current.submissionId)
          ? current.note === "ambiguous"
            ? current
            : { ...current, note: "ambiguous" }
          : current
      );
    }
    for (const pending of confirmed) {
      setReceipt((current) =>
        current?.kind === "submitted" && current.submissionId === pending.submissionId
          ? { kind: "delivered" }
          : current
      );
      if (currentVersion === pending.draftVersion) {
        // 正文版本匹配才清稿；附件按提交时的 ID 清理，不动之后新增的附件。
        clearSubmittedDraftText(pending.draftVersion);
        clearSubmittedAttachments(pending.attachmentIds);
      }
    }
  }, [
    recentUserMessages,
    recentUserMessagesTruncated,
    pendingSubmissions,
    ambiguousBodies,
    pendingState.ambiguousOverflow,
    setPendingState,
    draftVersion,
    renderDraftVersion,
    attachmentVersion,
    clearSubmittedDraftText,
    clearSubmittedAttachments,
  ]);

  /** **B2.4（Important 5）**：`submitted` 后主动触发会话消息刷新——复用宿主
   *  既有读取链（SessionDetail `refreshTick`），不做新轮询协议：立即拉一次 +
   *  3 秒后一次性补拉；**2–5 秒不保证**，超时后由既有 10 秒轮询兜底。 */
  const newestPendingSubmissionId = pendingSubmissions.reduce(
    (newest, pending) => Math.max(newest, pending.submissionId),
    0
  );
  const refreshedSubmissionRef = useRef(0);
  useEffect(() => {
    if (
      newestPendingSubmissionId <= refreshedSubmissionRef.current ||
      onRefreshMessages === undefined
    )
      return;
    refreshedSubmissionRef.current = newestPendingSubmissionId;
    onRefreshMessages();
    const timer = setTimeout(onRefreshMessages, SUBMITTED_REFRESH_DELAY_MS);
    return () => clearTimeout(timer);
  }, [newestPendingSubmissionId, onRefreshMessages]);

  const [pendingEdits, setPendingEdits] = useState<ComposerDraftRequest[]>([]);
  const currentDraftRevision = draftVersion ?? renderDraftVersion;
  const editHasConflict = useCallback(
    (draft: ComposerDraftRequest) =>
      text.length > 0 ||
      (draft.sourceDraftRevision !== undefined &&
        draft.sourceDraftRevision !== currentDraftRevision),
    [text, currentDraftRevision]
  );
  const pendingEdit = onEditDraftConsumed
    ? editDraft?.sessionId === session.id && editHasConflict(editDraft)
      ? editDraft
      : undefined
    : pendingEdits.find((draft) => draft.sessionId === session.id);
  const consumedEditRef = useRef<ComposerDraftRequest | null>(null);
  const consumedActionIdsRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    consumedActionIdsRef.current.clear();
    consumedEditRef.current = null;
  }, [session.id, editDraftKey]);
  useEffect(() => {
    if (
      !editDraft ||
      editDraft.sessionId !== session.id ||
      consumedEditRef.current === editDraft ||
      consumedActionIdsRef.current.has(editDraft.actionId)
    )
      return;
    consumedEditRef.current = editDraft;
    if (
      editHasConflict(editDraft) ||
      pendingEdits.some((draft) => draft.sessionId === session.id)
    ) {
      if (!onEditDraftConsumed) setPendingEdits((current) => [...current, editDraft]);
    } else {
      consumedActionIdsRef.current.add(editDraft.actionId);
      draftVersionRef.current += 1;

      setText(editDraft.text);
      onEditDraftConsumed?.(editDraft.actionId);
      inputRef.current?.focus();
    }
  }, [editDraft, session.id, editHasConflict, pendingEdits, onEditDraftConsumed, setText]);

  /** S5：重试关联——明确未送达后用户点「重试」时记录原动作 ID（安全引用，展示前 8 位） */
  const retriedFromRef = useRef<string | null>(null);
  /** S5：报告入口的「诊断服务未开启」展开态（未部署 = sink 恒 null → 如实呈现） */
  const [reportUnavailable, setReportUnavailable] = useState(false);
  /** S5：最近一次报告请求的安全引用（复制摘要出口用；只含引用不含正文） */
  const [lastReportRef, setLastReportRef] = useState<{
    errorCode: string | null;
    actionId: string | null;
  } | null>(null);
  /** D8 完整队列表（/session-queue 的 items）：逐条渲染的数据源——不限本端发送
   *  的条目（桌面端/他端排的队同样可见可操作）。乐观行（发送即时反馈/复核保守
   *  恢复）与权威列表（挂载拉取/3s 轮询）都收敛到这里 */
  const [queueItems, setQueueItems] = useState<QueueItemView[]>([]);
  /** 本地队列认知最近一次翻转的时刻（T4 复评 I1/M1 时序防御）：发送乐观入队、
   *  插队送达、撤回确认/404、复核三分支任一落地即前移。tick 快照若**发起**早于
   *  该时刻，说明它反映的是翻转前的服务端视图——既不可整表覆盖（会抹乐观行 /
   *  复活已确认出队的幽灵行），也不可据其判 gone（会把「刚入队」误判成已送达，
   *  唯一条目时更会停摆轮询 → 用户重发 = 重复注入，本项目头号禁忌）。作废一份
   *  快照的代价 ≤ 3s 自愈，方向一律保守（同毫秒按更旧处理，用 <=） */
  const queueMutatedAtRef = useRef(0);
  // F03：确认框指向的条目若已离开队列（他端撤回/派发/轮询收敛）→ 收起悬空确认，
  // 绝不自动执行（与 QueuedMessageActions 的 pendingConfirm 清理同口径）
  useEffect(() => {
    const jumpCurrent = queueItems.find((item) => item.id === jumpConfirmItem?.id);
    if (
      jumpConfirmItem !== null &&
      (jumpCurrent === undefined || queueItemNeedsReview(jumpCurrent))
    ) {
      setJumpConfirmItem(null);
    }
    const recallCurrent = queueItems.find((item) => item.id === recallConfirmItem?.id);
    if (
      recallConfirmItem !== null &&
      (recallCurrent === undefined || queueItemNeedsReview(recallCurrent))
    ) {
      setRecallConfirmItem(null);
    }
  }, [queueItems, jumpConfirmItem, recallConfirmItem]);
  /** 本会话已知「投递结果未知」条目（id → **无正文**待核对标记）。**仅本页内存
   *  乐观认知，不是跨刷新的持久证据**：后端为防裸 SID 泄露已撤回 `deliveryState`，
   *  可信范围接口就绪前不能在重挂后假装恢复可操作。同一会话内一旦得知某条
   *  unknown 就保持只读——旧并发快照/晚到的显式 ready 不得解除（当前 API 没有
   *  修订号/原动作核对结果，无法证明 ready 快照晚于 unknown）；快照缺该字段、
   *  该条缺失或查询失败时同样保持 unknown，绝不降回可操作。 */
  const unknownQueueRef = useRef(new Map<number, QueueItemView>());
  /** 「修改」确认出队后回填到输入框的队列条 {itemId, text}：若后续对账快照把
   *  该条判为 unknown，且输入框仍是这份**未改动**的回填正文，立即清空——
   *  unknown 原条目可能已投出，保留这份正文再发送会造成双投。用户已编辑出的
   *  新稿不代清（不同内容 = 新的独立动作，由草稿指纹闸另行判断）。 */
  const restoredEditRef = useRef<{ itemId: number; text: string } | null>(null);
  /** 完整目标身份切换时的 UI 现场复位（代际已在渲染期同步推进）。旧闭包的迟到
   *  回执由代际校验丢弃；这里只保证新目标从干净状态开始，且旧 finally 不会清理
   *  新目标的状态。 */
  const resetTargetRef = useRef(targetIdentity);
  const resetNonFormTargetRef = useRef(nonFormTargetIdentity);
  const [activeTargetIdentity, setActiveTargetIdentity] = useState(targetIdentity);
  useLayoutEffect(() => {
    const formOnlyChange =
      resetTargetRef.current !== targetIdentity &&
      resetNonFormTargetRef.current === nonFormTargetIdentity;
    if (resetTargetRef.current === targetIdentity) return;
    resetTargetRef.current = targetIdentity;
    resetNonFormTargetRef.current = nonFormTargetIdentity;
    setActiveTargetIdentity(targetIdentity);
    codexActionIdRef.current = null;
    codexActionPayloadRef.current = null;
    codexRecoveryOwnerRef.current = null;
    retriedFromRef.current = null;
    // 同步推进代际（布局阶段，早于浏览器事件与微任务）；所有异步闭包在发起时
    // 捕获该值、回写前比对权威 ref。UI 复位与代际前移同点完成。
    targetGenerationRef.current += 1;
    if (!formOnlyChange) {
      sendEpochRef.current += 1;
      setReceipt(null);
    }
    dshSendingRef.current = false;
    if (deadlineTimerRef.current !== null) {
      clearTimeout(deadlineTimerRef.current.timer);
      deadlineTimerRef.current = null;
    }
    setSending(false);
    setBusy(false);
    setQueueItems([]);
    unknownQueueRef.current.clear();
    restoredEditRef.current = null;
    queueMutatedAtRef.current = 0;
    // 旧目标的在途附件上传：中断传输并清空 chip——旧会话的落盘路径/进度/完成
    // 回调不得写入新目标的附件区（异步回写另有代际校验，这里是同步止血）。
    for (const ctrl of uploadCtrlsRef.current.values()) ctrl.abort();
    uploadCtrlsRef.current.clear();
    uploadFirstSampleRef.current.clear();
    setLocalAttachments([]);
    setNoCwd(false);
    setRouteFallback(null);
    setSendInfo(null);
    setInfoReady(false);
  }, [targetIdentity]);
  /** 队列快照合并（Task 7a 单点）——服务端逐行 `deliveryState` 与本地未知登记
   *  的保守合并：
   *  1. 显式 `unknown` 或（严格工具下）缺失/非法状态 → 只读未知；正文不落地，
   *     仅保留无正文待核对标记（GET 裸 SID 设备授权缺口不在客户端复制正文）；
   *  2. 本地已知未知 **永远保持只读**（同一会话内不因显式 ready/旧快照/缺字段
   *     解除——当前 API 无修订号可证明快照更新）；
   *  3. 快照缺该条 → 保留本地未知标记（空快照不是「已离队/已送达」证据）；
   *  4. 其余条目按服务端快照展示。缺省/非法 `deliveryState` 只在旧 CLI 契约
   *     （D8）下按 ready 兼容；OpenCode/未知工具一律不猜 ready。
   *  注意：GET /session-queue 当前按裸 SID 返回多设备队列，尚未做原设备授权与
   *  一致快照；本函数不把 deliveryState 的存在当作授权证明，仅用它禁止重投。 */
  const mergeQueueSnapshot = useCallback(
    (snapshot: QueueItemView[]): QueueItemView[] => {
      const legacyContract = hasLegacyQueueContract(tool);
      const next: QueueItemView[] = [];
      const seen = new Set<number>();
      for (const item of snapshot) {
        // 队列主键必须是正安全整数；畸形容器不落卡（也不能冒认其它条目）
        if (!isPositiveQueueItemId(item.id)) continue;
        seen.add(item.id);
        if (queueDeliveryState(item, legacyContract) === "unknown") {
          const marker = bodylessUnknownMarker(item);
          unknownQueueRef.current.set(item.id, marker);
          next.push(marker);
          continue;
        }
        const localUnknown = unknownQueueRef.current.get(item.id);
        if (localUnknown) {
          // 本会话已知未知：即使本次快照显式 ready 也保持只读（晚到旧快照防御）；
          // 只保留本地无正文标记，不把服务端正文再拉进内存
          next.push({ ...localUnknown, deliveryState: "unknown" });
          continue;
        }
        next.push(item);
      }
      // 快照缺失的本地未知行：保守保留（查询成功但为空 ≠ 已结算证据；查询失败
      // 走 catch 分支，同样不清）
      for (const [id, item] of unknownQueueRef.current) {
        if (!seen.has(id)) next.push({ ...item, deliveryState: "unknown" });
      }
      return next;
    },
    [tool]
  );
  /** 把一条队列项原子落为「未知」：登记无正文标记、前移认知时刻（作废旧在途
   *  快照）、更新行并清掉可重试/已送达回执槽。非法 id 零副作用。 */
  const markQueueItemUnknown = useCallback((item: QueueItemView) => {
    if (!isPositiveQueueItemId(item.id)) return;
    const marker = bodylessUnknownMarker(item);
    unknownQueueRef.current.set(item.id, marker);
    queueMutatedAtRef.current = Date.now();
    setQueueItems((prev) => upsertQueueItem(prev, marker));
    setReceipt(null);
  }, []);
  /** codexQueued 回执最近一次设置/更换的时刻（2026-10-22 复审 Important-1，与
   *  queueMutatedAtRef 同款 I1 时序防御）：忙线程连发时新 receipt 以新 actionId
   *  原子换入，此前发起的 /codex/queue tick 快照必不含新锚——若放行会把「刚入队」
   *  误判成已离队，清掉新 chip 且停摆轮询（无自愈）。tick 快照若发起早于该时刻
   *  一律作废（同毫秒按更旧处理，用 <=），作废一份 ≤ 3s 自愈，方向保守 */
  const codexReceiptSetAtRef = useRef(0);
  /** 修改重发只入队标志（D6）：「修改」确认出队后置 true，下一次发送携带
   *  queueOnly=true 并清除（消费即清——失败重试不再带标志，回归普通发送语义）。
   *  保守语义：修改后的重发一律入队，用户手动改字不清除标志。入队后的放行节奏：
   *  会话转闲跃迁后事件臂即时放行；已空闲且无跃迁时由 60s 周期兜底放行（可达
   *  分钟级）。队列存储不携带该标志（后端仅影响入队决策，flush 循环对
   *  queueOnly 项与普通队列项同权） */
  const [localQueueOnlyNext, setLocalQueueOnlyNext] = useState(false);
  const queueOnlyNext = queueOnlyBySession ?? localQueueOnlyNext;
  const setQueueOnlyNext = onQueueOnlyChange ?? setLocalQueueOnlyNext;
  /** 对账/轮询快照把「修改」回填行判为 unknown：输入框若仍是那份**未改动**的
   *  回填正文，立即清空——unknown 的原条目可能已投出，保留正文会诱导重发双投。
   *  用户已编辑出的新稿不代清（不同内容 = 新的独立动作，由草稿指纹闸另行判断）。
   *  本 effect 只看当前渲染的 queueItems/text，不做异步回写，故不需要代际。 */
  useEffect(() => {
    const restored = restoredEditRef.current;
    if (restored === null) return;
    const item = queueItems.find((row) => row.id === restored.itemId);
    if (item === undefined || item.deliveryState !== "unknown") return;
    restoredEditRef.current = null;
    if (text !== restored.text) return;
    // 回填正文被撤下：这次「修改再发」的入队意图也一并作废，避免用户随后
    // 手打的新草稿被 queueOnly 标志强制入队。
    setQueueOnlyNext(false);
    clearSubmittedDraftText(draftVersion ?? draftVersionRef.current);
  }, [queueItems, text, draftVersion, clearSubmittedDraftText]);
  /** 终端卡片在场态（丁T3 接入②）：挂载/换会话拉一次 + **发送时刻复探**（快照会
   *  陈旧——对话框可能在挂载之后才出现，而复探是发送前的最后一道前端闸）。
   *  探针失败 = 不在场（能力缺失不阻断，与后端同裁决；见文件头注释）。 */
  const [cardPresence, setCardPresence] = useState<TerminalCardPresence>("none");

  /** 探测两类卡片在场（两张卡自己拉的是同两个端点——ApproveCard 的
   *  `available`（含 planPending）/ QuestionCard 的 `available`）。二者并行，
   *  任一失败按不在场处理（单点失败不连坐另一路）。
   *
   *  **丁T6 复评：问答在场细分两态**（原实现只回 `"question"`，丢失了「能不能远程
   *  自由作答」这层信息——见 `TerminalCardPresence` 的设计注）。判据**与后端同源**
   *  （不前端自造规则）：三个字段全来自同一份 `fetchSessionQuestion` 载荷，
   *  后端 `session_question_answer` 的 `action_supported` 门用的是同一组判据
   *  （`free_text_supported(tool)` × `free_text_shape_supported(q)` × 单题）。
   *
   *  四条判据（全部满足才算 `questionFreeText`）：
   *  1. `answerable !== false`（缺省按 true——旧后端兼容，见 api.ts:610 注释）；
   *  2. `freeText === true`（批次戊 E4-E6 起四家定案：claude Type something /
   *     codex Tab 备注 / kimi Other 行 / opencode own answer——各走各家阶段机；
   *     缺省/旧后端按 false 处理，不假装能发）；
   *  3. `questions.length === 1`（多题只读卡，§2.3：翻页键序未测，后端同样 409）；
   *  4. `!questions[0].multiSelect`（多选屏的自由作答行带勾选框，定位判据不匹配 →
   *     后端恒 409，见 `question::free_text_shape_supported` 的实机证据）。 */
  const probeCardPresence = useCallback(
    async (strict = false): Promise<TerminalCardPresence> => {
      // H12：App 形态 = 投影/原生端点唯一来源，**零终端探针**（含发送前复探）。
      if (disableTerminalProbes || session.agentType === "dsh" || session.agentType === "opencode")
        return "none";
      const [approve, question] = await Promise.all([
        fetchApproveOptions(session.id).catch((error) => {
          if (strict) throw error;
          return null;
        }),
        fetchSessionQuestion(session.id).catch((error) => {
          if (strict) throw error;
          return null;
        }),
      ]);
      // 审批优先（裁3 的安全面更重：审批框放行自由文本 = 误触选项/误批准）
      if (approve?.available === true) return "approve";
      if (question?.available !== true) return "none";
      // 防御：旧后端/异常载荷可能没有 questions 数组（类型是必填，运行时仍设防——
      // 本函数在挂载 effect 的 `.then` 里跑，抛异常会变成未处理的 rejection）
      const q = question.questions ?? [];
      const canFreeText =
        question.answerable !== false &&
        question.freeText === true &&
        q.length === 1 &&
        !q[0].multiSelect;
      return canFreeText ? "questionFreeText" : "questionBlocked";
    },
    [session.id, session.agentType, disableTerminalProbes]
  );

  // 挂载拉取一次输入区可用性；任何失败静默保持隐藏
  const composerSessionRef = useRef(session.id);
  const sendInfoSequenceRef = useRef(0);
  const sendInfoAppliedRef = useRef(0);
  const sendInfoInvalidEpochRef = useRef<number | null>(null);
  const [sendInfoInvalidEpoch, setSendInfoInvalidEpoch] = useState<number | null>(null);
  const sendInfoLifecycleRef = useRef(0);
  useLayoutEffect(() => {
    const lifecycle = ++sendInfoLifecycleRef.current;
    return () => {
      if (sendInfoLifecycleRef.current === lifecycle) sendInfoLifecycleRef.current += 1;
    };
  }, [targetIdentity]);
  useEffect(() => {
    let alive = true;
    const sequence = ++sendInfoSequenceRef.current;
    const pairingEpoch = currentPairingEpoch();
    setInfoReady(false);
    // 会话切换才清理上一会话的遗愿；**首帧不清理**——组件是新建的，且 C07 的
    // pendingSend 恢复 effect 先于本 effect 写入 actionId/owner（声明顺序在前），
    // 首帧再清会把刚恢复的核对身份/结算归属抹掉（复审 major）。
    const sessionChanged = composerSessionRef.current !== session.id;
    composerSessionRef.current = session.id;
    if (sessionChanged) {
      // 换会话即弃修改重发标志（D6）：queueOnlyNext 是上一个会话「修改」的遗愿，
      // 不得泄漏到新会话的首发（保守方向虽无害，语义上仍属错位）
      setQueueOnlyNext(false);
      // C04：「本条先发送」越队标志已随按钮移除；报告展开态同属上一会话的遗愿，一并清
      setReportUnavailable(false);
      // actionId 同理——一次用户动作不跨会话，切换即清（下一条消息是新动作）
      codexActionIdRef.current = null;
      codexActionPayloadRef.current = null;
      retriedFromRef.current = null;
      // Q2：恢复归属快照同属上一会话的现场，一并清
      codexRecoveryOwnerRef.current = null;
      if (deadlineTimerRef.current !== null) {
        clearTimeout(deadlineTimerRef.current.timer);
        deadlineTimerRef.current = null;
      }
    }
    const generation = routingGeneration.current;
    const request = ++sendInfoRequestRef.current;
    fetchSendInfo(session.id, session.dshInstanceId, session.windowIdentity, session.agentType)
      .then((info) => {
        if (
          !alive ||
          generation !== routingGeneration.current ||
          !isPairingEpochCurrent(pairingEpoch)
        )
          return;
        if (info === null) {
          sendInfoInvalidEpochRef.current = pairingEpoch;
          setSendInfoInvalidEpoch(pairingEpoch);
          setSendInfo(null);
          onSendInfo?.(null);
          setInfoReady(false);
          return;
        }
        if (
          sendInfoInvalidEpochRef.current === pairingEpoch ||
          (session.agentType === "opencode" && request !== sendInfoRequestRef.current) ||
          sequence < sendInfoAppliedRef.current
        )
          return;
        sendInfoAppliedRef.current = sequence;
        setSendInfo(info);
        onSendInfo?.(info);
        setSendInfoScope(
          JSON.stringify([
            session.id,
            session.agentType ?? null,
            session.form ?? null,
            session.dshInstanceId,
            session.windowIdentity,
          ])
        );
        setInfoReady(info !== null);
        // S5：静态门结论上报（能力横幅的「可尝试」唯一来源）
        if (info !== null) {
          onSendGate?.(sendGateAttemptable(info));
        }
      })
      .catch(() => {
        if (
          !alive ||
          !isPairingEpochCurrent(pairingEpoch) ||
          generation !== routingGeneration.current ||
          request !== sendInfoRequestRef.current
        )
          return;
        setInfoReady(false);
        // 原生策略未知时保持禁旧；这里只决定入口，不宣称原生已经认领。
        setSendInfo(null);
      });
    return () => {
      alive = false;
    };
  }, [
    session.id,
    session.dshInstanceId,
    session.windowIdentity,
    session.agentType,
    session.form,
    onSendGate,
    onInteractionRoute,
  ]);

  // F8：外部信号（同页打断受理 / 恢复队列 / 投影能力档位翻转）→ 事件驱动重拉
  // send-info（队列暂停态、静态门结论都可能已变）。失败静默——下一次信号或重挂
  // 自愈；403（设备失效）返回 null 跳过（全局判废通道处理）。
  // 任务 9：`routeReloadTick` 与之同一条重拉通道——原生面板「交回旧路径」成功后
  // 推一次，路由翻转的唯一权威仍是服务端 send-info（前端不自行改判）。
  useEffect(() => {
    const previous = seenSendInfoSignalsRef.current;
    const targetChanged =
      previous.sessionId !== session.id ||
      previous.instanceId !== session.dshInstanceId ||
      previous.windowIdentity !== session.windowIdentity;
    seenSendInfoSignalsRef.current = {
      external: refreshSendInfoSignal,
      local: localSendInfoTick,
      route: routeReloadTick,
      sessionId: session.id,
      instanceId: session.dshInstanceId,
      windowIdentity: session.windowIdentity,
    };
    if (
      targetChanged ||
      (previous.external === refreshSendInfoSignal &&
        previous.local === localSendInfoTick &&
        previous.route === routeReloadTick)
    )
      return;
    // 同一目标可并发刷新。只有较新的成功结果淘汰旧成功；403 始终使本配对失效。
    // 原生路由还必须核对策略代际和最新请求，不能用旧许可恢复写通道。
    const lifecycle = sendInfoLifecycleRef.current;
    const pairingEpoch = currentPairingEpoch();
    const generation = routingGeneration.current;
    const sequence = ++sendInfoSequenceRef.current;
    const request = ++sendInfoRequestRef.current;
    fetchSendInfo(session.id, session.dshInstanceId, session.windowIdentity, session.agentType)
      .then((info) => {
        if (
          lifecycle !== sendInfoLifecycleRef.current ||
          !isPairingEpochCurrent(pairingEpoch) ||
          generation !== routingGeneration.current
        )
          return;
        if (info === null) {
          sendInfoInvalidEpochRef.current = pairingEpoch;
          setSendInfoInvalidEpoch(pairingEpoch);
          setInfoReady(false);
          setSendInfo(null);
          onSendInfo?.(null);
          return;
        }
        if (
          sendInfoInvalidEpochRef.current === pairingEpoch ||
          (session.agentType === "opencode" && request !== sendInfoRequestRef.current) ||
          sequence < sendInfoAppliedRef.current
        )
          return;
        sendInfoAppliedRef.current = sequence;
        setSendInfo(info);
        onSendInfo?.(info);
        setSendInfoScope(
          JSON.stringify([
            session.id,
            session.agentType ?? null,
            session.form ?? null,
            session.dshInstanceId,
            session.windowIdentity,
          ])
        );
        setInfoReady(true);
        onSendGate?.(sendGateAttemptable(info));
      })
      .catch(() => {
        /* 单次刷新失败静默 */
      });
  }, [
    refreshSendInfoSignal,
    routeReloadTick,
    localSendInfoTick,
    session.dshInstanceId,
    session.id,
    session.windowIdentity,
    session.agentType,
    onSendGate,
    onInteractionRoute,
  ]);

  // Task 7a：完整身份切换的未知登记/防重指纹复位由上方 useLayoutEffect 统一
  // 负责（SID 单独变化只是完整身份变化的一种）。后端撤回 deliveryState 后，重挂
  // 不再假装能持久恢复可操作；严格工具缺状态即只读。

  // D8：挂载/换会话拉一次完整队列——进入会话即见既有队列（桌面端/他端排的队也要
  // 能看到）；换会话先清列表防串台。拉取失败静默（列表留空），排队回执在场的 3s
  // 轮询通道随后自愈
  useEffect(() => {
    // 任务 9（F6）：可能走原生的会话在路由**未判定**或已归原生时不读旧本机队列——
    // 「未知路由就先打一发旧请求」会在原生会话上留下无意义的旧链路流量。
    if (nativeRoute || waitForRoute) return;
    let alive = true;
    const pairingEpoch = currentPairingEpoch();
    const myTargetGeneration = targetGenerationRef.current;
    setQueueItems([]);
    const identity =
      expectedHostId && session.agentType
        ? { expectedHostId, agentType: session.agentType }
        : undefined;
    fetchQueue(session.id, identity)
      .then((items) => {
        if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
        if (targetGenerationRef.current !== myTargetGeneration) return;
        setQueueItems(mergeQueueSnapshot(items));
      })
      .catch(() => {
        /* 挂载拉取失败静默：留空待轮询/复核自愈 */
      });
    return () => {
      alive = false;
    };
  }, [
    targetIdentity,
    session.id,
    expectedHostId,
    session.agentType,
    nativeRoute,
    waitForRoute,
    mergeQueueSnapshot,
  ]);

  // 丁T3 接入②：挂载/换会话探一次卡片在场（placeholder 分流的数据源）。
  // 成本申报：本组件因此每次挂载/换会话多打**两发** GET（/session-approve-options
  // 与 /session-question）——这两条请求**卡片自己也会打**（ApproveCard / QuestionCard
  // 各自挂载拉一次）。为什么不把在场态从 SessionDetail 传下来：那需要在 SessionDetail
  // 里把「两张卡内部各自的拉取结果」提升为共享状态（两卡目前是自拉自用、失败自隐的
  // 独立组件），改动面覆盖两张卡 + 详情页挂载门，超出 T3 范围；而自拉的代价只是
  // **每挂载两发轻量 GET**（后端都是短查询；且本组件只在 `available=true` 时改变
  // 行为，不会因多打而误判）。发送时刻另有复探（见 handleSend）——两发探针的成本
  // 换来「对话框出现后不必等重挂即被发现」。
  useEffect(() => {
    // 任务 9（F6）：原生路由不探旧终端卡片（旧写入口在该路由下本就会 409，探针只会
    // 误导占位文案；原生待处理项由 OpenCodeNativePanel 展示）；可能是原生的会话在
    // 路由判定前也不探（判定前探针 = 在原生会话上打旧链路请求）。
    if (nativeRoute || waitForRoute) return;
    let alive = true;
    let readGeneration = 0;
    const refresh = (strict = false) => {
      const generation = ++readGeneration;
      void probeCardPresence(strict)
        .then((p) => {
          if (alive && generation === readGeneration) setCardPresence(p);
        })
        .catch(() => {
          // 未核实时保留上一次拦截状态，不能把网络失败当成已退框。
        });
    };
    const onApprovalCleared = (event: Event) => {
      if ((event as CustomEvent<string>).detail === session.id) refresh(true);
    };
    setCardPresence("none");
    refresh();
    window.addEventListener("tuvis:approval-cleared", onApprovalCleared);
    return () => {
      alive = false;
      window.removeEventListener("tuvis:approval-cleared", onApprovalCleared);
    };
  }, [probeCardPresence, session.id, nativeRoute, waitForRoute]);

  // D8 排队列 3s 轮询（复用既有 3s 通道，不另起轮询）：有排队回执 **或** 列表非空
  // 即持续；列表变空（且无排队回执）→ 停轮询。依赖是布尔量而非列表本体——位次
  // 变化/整表覆盖不重建定时器。setReceipt 用函数式更新且未变时返回原引用
  //
  // **R01 修复轮 2（Important 3）**：`unavailable` 也必须在追踪集合内。后端已把
  // 该条**保留在队列**（held/reserved/unknown），但此时本地往往还没有它（我们特意
  // 不乐观造 pending 行）。若首次重拉失败或返回空，`queueItems` 仍为空 → 轮询不启动
  // → 用户既看不到这行、也点不到撤回/编辑，等于把一条真实存在的消息藏起来了。
  // 只要回执指向某条目（queued 或 unavailable），就持续轮询直到权威列表对账。
  const queueTracked =
    receipt?.kind === "queued" || receipt?.kind === "unavailable" || queueItems.length > 0;
  useEffect(() => {
    if (!queueTracked) return;
    if (nativeRoute) return; // 任务 9：原生路由不轮询旧本机队列
    // I2：换会话/停轮询触发 effect 重建时置 false——此前会话的在途 tick 响应
    // 一律作废（旧会话的行不得经无条件 setQueueItems 落入新会话，与挂载 effect
    // 的 alive 守卫同款）
    let alive = true;
    const pairingEpoch = currentPairingEpoch();
    const identity =
      expectedHostId && session.agentType
        ? { expectedHostId, agentType: session.agentType }
        : undefined;
    const myTargetGeneration = targetGenerationRef.current;
    const iv = setInterval(() => {
      if (!isPairingEpochCurrent(pairingEpoch)) return;
      // I1：先记快照发起时刻，再发 GET——响应到货时与本地认知翻转时刻比对
      const issuedAt = Date.now();
      void fetchQueue(session.id, identity)
        .then((snapshot) => {
          if (!alive || !isPairingEpochCurrent(pairingEpoch)) return; // I2：换会话/停轮询后的在途响应作废
          if (targetGenerationRef.current !== myTargetGeneration) return; // Task 7a：旧目标快照不得回写
          if (issuedAt <= queueMutatedAtRef.current) return; // I1/M1：早于本地认知翻转的旧快照整份作废（防御见 ref 声明处）
          // Task 7a：未知登记与快照逐行 deliveryState 在单点合并；本地已知未知
          // 的行即使快照缺失/旧字段/显式 ready 也保持只读
          const items = mergeQueueSnapshot(snapshot);
          setQueueItems(items);
          setReceipt((prev) => {
            // **R01 修复轮 3（Important 3）：unavailable 回执的收敛**。
            // 与 queued 的区别：unavailable 行**不保证**一开始就在本地列表里（我们
            // 特意不乐观造行），所以不能「第一次没看到就判离队」。
            if (prev?.kind === "unavailable") {
              return reconcileUnavailable(prev, items);
            }
            if (prev?.kind !== "queued") return prev;
            const mine = items.find((i) => i.id === prev.itemId);
            if (!mine) {
              // 已被 flush 送达 / 他端插队 / 他端撤回 → 回执收敛（2026-09-20 前
              // 是静默 return null，用户实测困惑；队列会话级共享、无归属标记，
              // 移动端分不清谁触发，故落中性提示留痕）；行随权威列表一并移除
              return { kind: "gone", message: GONE_POLL_CONSUMED_MESSAGE };
            }
            if (mine.deliveryState === "unknown" || unknownQueueRef.current.has(mine.id)) {
              // Task 7a：持久/本页证据为未知 → 不再用 queued 回执驱动可操作视图
              return null;
            }
            return mine.position === prev.position
              ? prev
              : {
                  ...prev,
                  position: mine.position,
                };
          });
        })
        .catch((e: unknown) => {
          if (e instanceof ApiError && e.status === 409) clearInterval(iv);
        });
    }, QUEUE_POLL_MS);
    return () => {
      alive = false;
      clearInterval(iv);
    };
  }, [
    queueTracked,
    targetIdentity,
    session.id,
    expectedHostId,
    session.agentType,
    nativeRoute,
    mergeQueueSnapshot,
  ]);

  // 列表缺席可能是 reserved，保留动作身份并继续对账。
  const queuedActionId = receipt?.kind === "codexQueued" ? receipt.actionId : null;
  const queuedOriginalId = receipt?.kind === "codexQueued" ? (receipt.resumedFrom ?? null) : null;
  useEffect(() => {
    if (!queuedActionId) return;
    let alive = true;
    let issued = 0;
    let applied = 0;
    let actionController: AbortController | null = null;
    const pairingEpoch = currentPairingEpoch();
    const unsubscribePairing = subscribePairingEpoch(() => {
      if (!isPairingEpochCurrent(pairingEpoch)) {
        actionController?.abort();
        clearInterval(iv);
      }
    });
    const iv = setInterval(() => {
      if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
      const issuedAt = Date.now();
      const sequence = ++issued;
      void fetchCodexQueue(session.id)
        .then((view) => {
          if (
            !alive ||
            !isPairingEpochCurrent(pairingEpoch) ||
            issuedAt <= codexReceiptSetAtRef.current ||
            sequence < applied ||
            view === null ||
            !Array.isArray(view.actions) ||
            !view.actions.every(
              (action) =>
                action !== null &&
                typeof action === "object" &&
                typeof action.actionId === "string" &&
                action.actionId.length > 0 &&
                action.state === "queued" &&
                (action.position === null ||
                  (Number.isInteger(action.position) && action.position > 0))
            ) ||
            new Set(view.actions.map((action) => action.actionId)).size !== view.actions.length
          )
            return;
          applied = sequence;
          const position =
            view.actions.find((action) => action.actionId === queuedActionId)?.position ?? null;
          if (
            workspaceSendBinding &&
            !workspaceSendBinding.updateQueuedPosition(
              pairingEpoch,
              queuedOriginalId ?? queuedActionId,
              queuedActionId,
              position
            )
          )
            return;
          setReceipt((prev) => {
            if (
              prev?.kind !== "codexQueued" ||
              prev.actionId !== queuedActionId ||
              (prev.resumedFrom ?? null) !== queuedOriginalId
            )
              return prev;
            return reconcileCodexQueuedReceipt(prev, view);
          });
          if (
            !view.actions.some((action) => action.actionId === queuedActionId) &&
            actionController === null
          ) {
            const controller = new AbortController();
            actionController = controller;
            const timeout = setTimeout(() => controller.abort(), 10_000);
            void fetchCodexAction(queuedActionId, controller.signal)
              .then((action) => {
                if (
                  !alive ||
                  controller.signal.aborted ||
                  !isPairingEpochCurrent(pairingEpoch) ||
                  action?.actionId !== queuedActionId
                )
                  return;
                const terminal = action.state;
                if (terminal !== "accepted" && terminal !== "rejected" && terminal !== "cancelled")
                  return;
                if (
                  workspaceSendBinding &&
                  !workspaceSendBinding.settleQueuedOutcome(
                    pairingEpoch,
                    queuedOriginalId ?? queuedActionId,
                    queuedActionId,
                    terminal
                  )
                )
                  return;
                setReceipt((prev) =>
                  prev?.kind === "codexQueued" &&
                  prev.actionId === queuedActionId &&
                  (prev.resumedFrom ?? null) === queuedOriginalId
                    ? { kind: "codexQueueTerminal", actionId: queuedActionId, terminal }
                    : prev
                );
              })
              .catch(() => {
                /* 查无记录或暂不可核对均保持追踪。 */
              })
              .finally(() => {
                clearTimeout(timeout);
                if (actionController === controller) actionController = null;
              });
          }
        })
        .catch(() => {
          /* 单次轮询失败忽略，下轮再试 */
        });
    }, QUEUE_POLL_MS);
    return () => {
      alive = false;
      clearInterval(iv);
      actionController?.abort();
      unsubscribePairing();
    };
  }, [queuedActionId, queuedOriginalId, session.id, workspaceSendBinding]);

  useEffect(() => {
    if (refreshSendInfoSignal <= 0) return;
    if (nqReceiptRef.current?.variant !== "unknown") return;
    if (!nqAnchorRef.current) return;
    checkNativeQueueOnce();
  }, [refreshSendInfoSignal, checkNativeQueueOnce]);

  // A5：ZCode 会话的只读控制面已迁移到 ZcodeControlPanel（SessionDetail 的 ZCode
  // 挂载点不再走本组件）——本组件保留的是非 ZCode 会话的既有终端注入路径。
  const axRoute = isAxRoute(sendInfo);
  const nqRoute = isNativeQueueRoute(sendInfo);
  const m2NativeReady = m2WindowsTextQualified(sendInfo);
  const isLocalQueueOnly =
    sendInfo !== null &&
    sendInfo.injectable &&
    (sendInfo.queueLocalOnly === true ||
      sendInfo.codexWindowsText?.presentation === "native_queue_busy_local");
  const nqReceiptBlocksSend =
    nqReceipt !== null &&
    (isLocalQueueOnly
      ? nqReceipt.variant === "pending" || nqReceipt.variant === "unknown"
      : nqReceipt.variant === "pending" ||
        nqReceipt.variant === "queued" ||
        nqReceipt.variant === "observed" ||
        nqReceipt.variant === "unknown");
  const nqAnchorBlocksSend =
    nqAnchorUnresolved &&
    !(
      isLocalQueueOnly &&
      nqReceipt !== null &&
      (nqReceipt.variant === "queued" || nqReceipt.variant === "observed")
    );
  const injectable =
    (axRoute || nqRoute || m2NativeReady || !codexDisconnected) &&
    sendInfo !== null &&
    sendInfo.injectable &&
    !nqAnchorBlocksSend &&
    !nqTicketRetiredNow &&
    !nqDiscoveryPending &&
    !nqReceiptBlocksSend;

  /** T06 修复：发送阻断/失败/结果未知的统一上报（只消费既有状态机，不新增判定）。
   *  - sendInfo 无法注入（含 queue_paused / 审批卡占用等操作层拒绝）→ 需要处理；
   *  - 回执 failed / blocked / codexUnknown / Desktop unknown_delivery / headless
   *    failed → 需要处理；
   *  - sendInfo 未就绪或拉取失败 → 不猜阻断（工作区仍保留中性的「进入对话」入口）。 */
  const composerAttention =
    (infoReady && sendInfo !== null && !sendInfo.injectable) ||
    receipt?.kind === "unknown" ||
    receipt?.kind === "failed" ||
    receipt?.kind === "blocked" ||
    receipt?.kind === "codexUnknown" ||
    (receipt?.kind === "headless" && receipt.status === "failed") ||
    (receipt?.kind === "codex" && receipt.receipt.delivery === "unknown_delivery");
  useEffect(() => {
    onAttentionChange?.(composerAttention);
  }, [composerAttention, onAttentionChange]);

  /** S5：发送静态门的「可尝试」判据（send-info 展示面单点的消费；不复刻能力策略
   *  ——只区分「两能力码拒绝」与「其余一切」）。native_pending / queue_paused 等
   *  拒绝是**操作层**的（处理卡片/排队即可），不是「不能远程发送」的能力结论。 */
  function sendGateAttemptable(info: SendInfo): boolean {
    if (info.injectable) return true;
    return (
      info.reasonCode !== "capability_unverified" && info.reasonCode !== "capability_unavailable"
    );
  }

  /** S5：统一报告入口。诊断出口未接线（R5 未部署）→ 如实展开「诊断服务未开启 +
     复制摘要」，绝不显示提交成功。payload 只含安全引用（无正文/日志/路径）。 */
  const handleReportIssue = useCallback(
    (errorCode: string | null, actionId: string | null) => {
      const ref: ReportIssueRef = {
        tool: "codex",
        surface: "composer_send",
        sessionId: session.id,
        actionId,
        errorCode,
        adaptSummary: null,
      };
      if (!reportIssue(ref)) {
        setLastReportRef({ errorCode, actionId });
        setReportUnavailable(true);
        return;
      }
      setReportUnavailable(false);
    },
    [session.id]
  );

  const copyReportSummary = useCallback(async () => {
    if (lastReportRef === null) return;
    const text = reportIssueSummary({
      tool: "codex",
      surface: "composer_send",
      sessionId: session.id,
      actionId: lastReportRef.actionId,
      errorCode: lastReportRef.errorCode,
      adaptSummary: null,
    });
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      /* 剪贴板不可用：静默（复制失败不伪造成功） */
    }
  }, [lastReportRef, session.id]);

  const dshRunning = dshTurnControl?.running === true;
  /** **T05**：异步持久认领在途时同步占住本页发送位（React 状态在同一 tick 内
   *  读不到新值，两次点击会并发进入认领）。 */
  const claimOwnedRef = useRef(false);

  const handleSend = useCallback(
    async (options?: {
      supersedePending?: boolean;
      predecessorActionId?: string;
      allowSettledRetry?: boolean;
    }) => {
      const body = text.trim();
      const directWriteRoute = isAxRoute(sendInfo) || isNativeQueueRoute(sendInfo);
      const m2Qualified = m2WindowsTextQualified(sendInfo);
      if (
        !body ||
        sending ||
        busy ||
        // **T05 / Blocker 2**：外部绑定不完整（partial）时禁止一切写入口——
        // 恢复面板的「重试/人工继续」也走本函数，必须在最上游统一拒绝。
        attachmentsReadOnly ||
        claimOwnedRef.current ||
        // **B2.4 Important 4**：同一草稿的 submitted 尚未核对 → 禁止再次发送
        // （防隐式重发；用户编辑后版本前移，编辑已消退旧横幅并放行）
        receipts
          .snapshot()
          .pending.items.some(
            (pending) =>
              (draftVersion ?? draftVersionRef.current) === pending.draftVersion &&
              pending.fingerprint === draftFingerprint
          ) ||
        (untrackedScope.unknown?.pairingEpoch === currentPairingEpoch() &&
          untrackedScope.unknown.sessionId === session.id) ||
        sendInfo === null ||
        (!directWriteRoute && !m2Qualified && codexDisconnected) ||
        !sendInfo.injectable
      )
        return;
      if (attachments.some((a) => !a.uploadOnly && a.status === "uploading")) return; // 上传中禁发（防消息先于落盘）
      // C07（复审 blocker）：工作区仍有未决 Codex 动作时，普通发送不得建立新动作——
      // 否则会覆盖核对身份，后端失去原 actionId 去重。唯一出口是待确认面板的核对/
      // 人工继续（人工继续显式 supersede，且先释放/转移原 pendingSend）。
      if (
        !options?.supersedePending &&
        pendingSendRef.current !== null &&
        isPairingEpochCurrent(pendingSendRef.current.pairingEpoch)
      ) {
        const pending = pendingSendRef.current;
        if (pending.phase === "in_flight") return;
        setReceipt((current) =>
          current !== null
            ? current
            : {
                kind: "codexUnknown",
                actionId: pending.actionId,
                text: pending.payload,
                reasonCode: null,
              }
        );
        return;
      }
      const dshChannel = sendInfo.channels?.includes("dsh_desktop") ?? false;
      if (dshChannel && dshSendingRef.current) return;
      const legacyQueueChannel =
        !dshChannel && !(sendInfo.channels?.some((c) => c.startsWith("headless_codex_")) ?? false);
      const replacesUnknownGuard =
        legacyQueueChannel &&
        receipts.snapshot().unknown !== null &&
        receipts.snapshot().unknown !== draftFingerprint;
      if (legacyQueueChannel && receipts.snapshot().unknown === draftFingerprint) {
        setReceipt({ kind: "unknown", message: "mobile.composer.queueUnknownResendBlocked" });
        return;
      }
      if (dshRunning || nativeRoute || waitForRoute) return;
      setSending(true);
      // F05 修复轮 1：配对代际在动作开始时冻结。换主机/重新配对后，旧动作的每个
      // await 之后都不得再发写请求，也不得把迟到回执写进新主机。
      const pairingEpochAtStart = currentPairingEpoch();
      const submittedGeneration = targetGenerationRef.current;
      const submittedDeadline = performance.now() + FRONT_DEADLINE_MS;
      // C04 / R05：目标主机在动作建立时冻结；真正发请求时不得再从可变缓存重推。
      const frozenHostId = expectedHostId ?? currentConfirmedHostId();
      const stalePairing = () =>
        !isPairingEpochCurrent(pairingEpochAtStart) ||
        (frozenHostId !== "" &&
          currentConfirmedHostId() !== "" &&
          currentConfirmedHostId() !== frozenHostId);
      // ===== F6：点击即建立 30 秒前台总预算（S3 前台统一预算的前台面）=====
      // 预算覆盖**整次编排**：前置卡片探测 + session-send 消费同一窗——此前计时器
      // 在探测之后才武装，探测挂起即可无限转圈。计时器/到期标记/回执写入全部按
      // **本次发送闭包**归属：旧发送的迟到收尾（成功/失败/finally）碰不到新动作的
      // 计时器、转圈与回执槽（finally 一并承担所有出口的计时器清理）。
      // 附件标记行与 actionId 在点击时一次算定（handleSend 闭包已把 text/attachments
      // 定格在点击帧——与探测后计算逐字等价）。
      const submittedAttachmentIds = attachments
        .filter((a) => a.status === "ready" && a.path)
        .map((a) => a.id);
      // 附件分隔符不属于用户正文，不要让终端归一把它变成字面反斜线 n。
      const separator =
        session.agentType === "claude" &&
        session.form === "cli" &&
        currentHostPlatform(frozenHostId) === "macos"
          ? " "
          : "\n";
      const markup = attachmentMarkup(attachments, separator);
      const fullText = markup ? [text, markup].filter(Boolean).join(separator) : text;
      // Q2/F04：草稿版本在**提交时点**冻结（与 fullText 同刻定格）——textarea 在发送
      // 等待期间仍可编辑，回执/计时器落地时再采样当前版本会把等待期编辑出的新稿版本
      // 记到本次动作头上，后继人工继续的版本门随之误判「草稿未变」清掉未提交的新稿。
      // handleSend 自身不动版本号（bump 全在 onChange/addFiles/removeAttachment/
      // handleEdit/共享 store 的 setDraft），此刻读到的就是提交内容对应的版本。
      // F04：共享 store 在场时以 prop（跨挂载权威）为准；独立用法退回本地 ref。
      // 四个 Unknown 登记点与所有成功清稿点一律携带本值。
      const submittedDraftVersion = draftVersion ?? draftVersionRef.current;
      // B2.4（Important 4）：本次提交的独立身份（每次提交一个——回执与晚到对账
      // 按它归属；旧记录不得收敛新提交的横幅）。
      const submissionId = receipts.nextId();
      // Q2/F04：附件等**本地草稿**变更的快照（附件不在共享 store，需单独一个本地
      // 版本面；正文+附件的本地计数器在 onChange/addFiles/removeAttachment/handleEdit
      // 各自前移）。人工继续清附件时与当前值比对——在途新增附件绝不代清。
      const localSubmittedDraftVersion = draftVersionRef.current;
      if (dshChannel) {
        // DSH 的重试身份由原生回执账本持有，不占用 Codex 的工作区动作槽。
        const generation = targetGenerationRef.current;
        const stale = () => stalePairing() || generation !== targetGenerationRef.current;
        const payload = digestDshSend(JSON.stringify({ text: fullText, queueOnly: queueOnlyNext }));
        const draft = markup || queueOnlyNext ? digestDshSend(text) : undefined;
        const retry = findDshRetry(
          payload,
          draft === undefined ? digestDshSend(text) : undefined,
          sendInfo.dshRetryScope
        );
        if (retry === null) {
          setReceipt({ kind: "blocked", message: i18n.t("mobile.composer.dshVerifyPending") });
          setSending(false);
          return;
        }
        const actionId = retry ?? newActionId();
        dshSendingRef.current = true;
        let timer: ReturnType<typeof setTimeout> | undefined;
        try {
          if (stale()) return;
          if (!armDshReceipt(actionId, payload, draft, sendInfo.dshRetryScope)) {
            setReceipt({
              kind: "blocked",
              message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
            });
            return;
          }
          const controller = new AbortController();
          const res = await Promise.race([
            sessionSend(session.id, fullText, {
              expectedHostId: frozenHostId,
              agentType: "dsh",
              instanceId: session.dshInstanceId,
              actionId,
              queueOnly: queueOnlyNext || undefined,
              signal: controller.signal,
              dshRetryScope: sendInfo.dshRetryScope,
            }),
            new Promise<never>((_, reject) => {
              timer = setTimeout(() => {
                controller.abort();
                reject(new ApiError(null, "DSH send receipt timeout"));
              }, FRONT_DEADLINE_MS);
            }),
          ]);
          if (stale()) return;
          if (res.status !== "dsh") {
            recordDshReceipt({
              actionId,
              state: "unknown_delivery",
              nativeId: null,
              reasonCode: null,
            });
            return;
          }
          setReceipt(null);
          if (actionId && res.receipt.actionId !== actionId) {
            recordDshReceipt({
              actionId,
              state: "unknown_delivery",
              nativeId: null,
              reasonCode: null,
            });
            return;
          }
          if (
            res.receipt.reasonCode !== "identity_unverified" &&
            res.receipt.state !== "unknown_delivery" &&
            res.receipt.state !== "reserved"
          ) {
            setQueueOnlyNext(false);
          }
          recordDshReceipt(
            res.receipt.reasonCode === "identity_unverified"
              ? { ...res.receipt, state: "unknown_delivery" }
              : res.receipt
          );
          if (
            res.receipt.reasonCode !== "identity_unverified" &&
            (res.receipt.state === "queued" ||
              res.receipt.state === "accepted" ||
              res.receipt.state === "running" ||
              res.receipt.state === "succeeded")
          ) {
            clearSubmittedDraftText(submittedDraftVersion);
            clearSubmittedAttachments(submittedAttachmentIds);
          }
        } catch (e) {
          if (stale()) return;
          if (e instanceof ApiError) {
            const definiteRefusal = e.status !== null && e.status < 500 && e.status !== 408;
            // HTTP 拒绝只描述当前请求。若同 ID 仍可能在受理中，保留原动作供重试。
            if (e.data?.error === "dsh_retry_scope_changed") {
              if (actionId) discardDshArm(actionId);
              setLocalSendInfoTick((tick) => tick + 1);
              setReceipt({ kind: "blocked", message: i18n.t("mobile.composer.deviceInvalid") });
              return;
            }
            const dshCode = typeof e.data?.reasonCode === "string" ? e.data.reasonCode : null;
            if (dshCode !== null) {
              setLocalSendInfoTick((tick) => tick + 1);
              if (actionId && !definiteRefusal) {
                setReceipt(null);
                recordDshReceipt({
                  actionId,
                  state: "unknown_delivery",
                  nativeId: null,
                  reasonCode: dshCode,
                });
                return;
              }
              const retrySameAction =
                e.data?.retrySameAction === true ||
                (e.status === 403 &&
                  (dshCode === "DSH_SESSION_OWNERSHIP_UNPROVEN" ||
                    dshCode === "DSH_INSTANCE_SWITCHED"));
              if (actionId) {
                if (retrySameAction) {
                  recordDshReceipt({
                    actionId,
                    state: "unknown_delivery",
                    nativeId: null,
                    reasonCode: null,
                  });
                } else discardDshArm(actionId);
              }
              setReceipt({ kind: "failed", error: dshSendFailureCopy(dshCode) });
              return;
            }
            if (actionId && !definiteRefusal) {
              setReceipt(null);
              recordDshReceipt({
                actionId,
                state: "unknown_delivery",
                nativeId: null,
                reasonCode: null,
              });
            } else {
              if (actionId) discardDshArm(actionId);
              setReceipt({ kind: "failed", error: i18n.t("mobile.composer.dshNetworkUnknown") });
            }
            return;
          }
          recordDshReceipt({
            actionId,
            state: "unknown_delivery",
            nativeId: null,
            reasonCode: null,
          });
        } finally {
          clearTimeout(timer);
          if (!stale()) {
            dshSendingRef.current = false;
            setSending(false);
          }
        }
        return;
      }
      const needsActionId =
        (sendInfo?.channels?.some((c) => c.startsWith("headless_codex_")) ?? false) ||
        sendInfo?.channels?.includes("desktop_ax") === true ||
        sendInfo?.route === "desktop_ax";
      // F6：actionId 按逻辑发送的载荷键控（见 codexActionPayloadRef 声明处）——
      // 上一动作结果未知（核对锚在 ref）时：同载荷重按 = 运输重试（同 ID）；换正文
      // = 新逻辑发送（新 ID——否则撞 action_conflict 且旧锚死锁）。
      let actionId: string | undefined;
      if (needsActionId) {
        const prevId = codexActionIdRef.current;
        if (prevId !== null && codexActionPayloadRef.current === fullText) {
          actionId = prevId;
        } else {
          actionId = newActionId();
          codexActionIdRef.current = actionId;
          codexActionPayloadRef.current = fullText;
        }
      }
      // C07：动作建立即把未决身份写入会话工作区（跨卸载重挂仍只核对同一 ID）；
      // 只有明确终态/人工选择新动作才会清掉。
      if (actionId !== undefined) {
        const pending: WorkspacePendingSend = {
          actionId,
          pairingEpoch: pairingEpochAtStart,
          phase: "in_flight",
          resumedFrom: options?.predecessorActionId ?? null,
          payload: fullText,
          // **T05**：认领槽绑定**与首次写边界同一个**冻结主机身份（`frozenHostId`
          // 与 send 请求的 expectedHostId 同源）。独立渲染/合成键才退回键里的
          // 主机分区段；绝不把整个 scope 当 hostId。
          target: {
            hostId:
              frozenHostId !== ""
                ? frozenHostId
                : workspaceSendBinding?.hostPartition !== undefined &&
                    workspaceSendBinding.hostPartition !== ""
                  ? workspaceSendBinding.hostPartition
                  : null,
            sessionId: session.id,
            generation: null,
          },
          draftVersion: submittedDraftVersion,
          attachmentIds: submittedAttachmentIds,
          createdAt: Date.now(),
        };
        if (workspaceSendBinding) {
          // **C-5 / T05**：首次 POST 之前必须拿到跨页面持久写权（直发与入队共用
          // 同一目标槽）。存储不可用/已被占用时**零 POST**，草稿与附件原样保留。
          // 认领窗口同步占位：同页另一个入口不得并发认领。
          if (claimOwnedRef.current) return;
          claimOwnedRef.current = true;
          let claimResult;
          try {
            claimResult = await workspaceSendBinding.claimPersistent(
              pending,
              options?.predecessorActionId === undefined
                ? undefined
                : options.allowSettledRetry === true
                  ? {
                      kind: "retry",
                      predecessorActionId: options.predecessorActionId,
                      allowSettledRetry: true,
                    }
                  : { kind: "replace", predecessorActionId: options.predecessorActionId }
            );
          } finally {
            claimOwnedRef.current = false;
          }
          if (claimResult.kind !== "ok") {
            setSending(false);
            if (claimResult.kind === "rejected") {
              setSendSlotNotice(claimResult.error);
            } else {
              setSendSlotNotice("slot_busy");
            }
            return;
          }
          setSendSlotNotice(null);
        } else {
          onPendingSendChange?.(pending);
        }
      }
      // 只有取得工作区所有权后才推进本组件发送代际。
      const myEpoch = ++sendEpochRef.current;
      const staleEpoch = () => sendEpochRef.current !== myEpoch;
      const stillOwns = () =>
        actionId === undefined ||
        !workspaceSendBinding ||
        workspaceSendBinding.owns(pairingEpochAtStart, actionId);
      const settleOwned = (outcome: "confirmed" | "not_sent"): boolean => {
        if (actionId === undefined) return true;
        if (workspaceSendBinding) {
          const settled = workspaceSendBinding.settle(pairingEpochAtStart, actionId, outcome);
          // **C-5**：内存结算成功才释放持久槽（失败说明归属已变，不能误释放）。
          if (settled)
            void workspaceSendBinding.releasePersistent(pairingEpochAtStart, actionId, outcome);
          return settled;
        }
        onPendingSendChange?.(null);
        return true;
      };
      // S5：Codex 路径武装标记（catch 臂可见；null = 本次发送非 Codex 路径/未武装）
      const armedCodexActionId: string | null = actionId ?? null;
      // F6：本次发送专属的 30 秒计时器（闭包归属；共享 ref 只留卸载清理把手）
      let myExpired = false;
      let myTimer: ReturnType<typeof setTimeout> | null = null;
      const clearMyDeadline = () => {
        if (myTimer !== null) {
          clearTimeout(myTimer);
          myTimer = null;
        }
        if (deadlineTimerRef.current?.epoch === myEpoch) deadlineTimerRef.current = null;
      };
      if (actionId !== undefined) {
        myTimer = setTimeout(() => {
          myTimer = null;
          if (deadlineTimerRef.current?.epoch === myEpoch) deadlineTimerRef.current = null;
          // 代际已前进（用户已开新发送）或已换配对 → 本计时器作废，不碰任何状态
          if (staleEpoch() || stalePairing()) return;
          myExpired = true;
          setSending(false);
          if (!stillOwns()) return;
          workspaceSendBinding?.markUnknown(pairingEpochAtStart, actionId);
          setReceipt({
            kind: "codexUnknown",
            actionId,
            text: fullText,
            reasonCode: null,
            deadline: true,
          });
          // Q2：待确认现场自此归属本动作（回调落地据此核对）
          codexRecoveryOwnerRef.current = {
            actionId,
            epoch: myEpoch,
            pairingEpoch: pairingEpochAtStart,
            draftVersion: submittedDraftVersion,
            localDraftVersion: localSubmittedDraftVersion,
            attachmentIds: submittedAttachmentIds,
          };
        }, FRONT_DEADLINE_MS);
        deadlineTimerRef.current = { epoch: myEpoch, timer: myTimer };
      }
      try {
        // ===== 丁T3 接入②：发送时刻**复探**卡片在场（§2.4 裁3 的安全面）=====
        // 挂载时探到的是快照；对话框可能在挂载之后才出现（模型提问/请求批准是回合
        // 内任意时刻的事），而放行自由文本的代价是**误触选项**（多选框 Enter=切换
        // 高亮项 / 审批框被读成选择），故发送前再探一次、以此刻结论为准。
        //
        // 分流矩阵（丁T6 复评按四态落地；**回执文案与卡内路径同口径**，不自编一套）：
        // - `questionFreeText`（问答在场 + answerable + 单题 + 非多选 + 工具已验）→
        //   **转向**：调 `sessionQuestionAnswer(action="freeText")`——与卡内输入框
        //   **同一条出口**（§2.4 裁3「三个入口，同一个作答序列出口」）；
        // - `questionBlocked`（问答在场但不可自由作答：未验工具 / 多题 / 多选）→
        //   **拦截**（多题只读卡 §2.3；未验不出键）——不假装能发；
        // - `approve`（审批 / 计划待确认在场）→ **拦截**（裁3 安全面：此类对话框没有
        //   自由作答语义，放行=误触选项——kimi 误批准实锤）；
        // - `none` → 原 `sessionSend` 路径（零回归）。
        //
        // 拦截时输入框内容**保留**（与 failed 态同口径：用户可复制到卡片输入框或终端）。
        const myTargetGeneration = targetGenerationRef.current;
        const presence = await probeCardPresence();
        // R7（F6 前端半边）：前探也是异步边界——恢复后先核**发送归属**（代际），
        // 再写 cardPresence 或分流。A 前探挂起、B 先开始后 A 迟到返回（真实可达：
        // api.rs:2589 审批扫描不排除 App，rollout 尾部 proposed_plan 经 plan_pending
        // 在 :2921 返回 available=true）→ A 的拦截结果不得驱动 B 的分流/回执。
        // 只核代际不核本发预算：A 自己超时（面板已接管呈现）后其发送照常继续——
        // 既有 F6 语义（f6_probe：探测晚到 → 发送照发 → 迟到回执不覆盖面板），
        // 本发预算的写状态闸在下游回执点（myExpired）。
        // F05 修复轮 1：换配对同样作废——探测返回后绝不向 B 发写请求。
        if (staleEpoch() || stalePairing() || targetGenerationRef.current !== myTargetGeneration)
          return;
        setCardPresence(presence);
        if (presence === "approve") {
          if (!settleOwned("not_sent")) return;
          setReceipt({ kind: "blocked", message: APPROVE_PRESENT_RECEIPT });
          return;
        }
        if (presence === "questionBlocked") {
          if (!settleOwned("not_sent")) return;
          setReceipt({ kind: "blocked", message: QUESTION_BLOCKED_RECEIPT });
          return;
        }
        if (presence === "questionFreeText") {
          // UI-3：问答卡是唯一可操作表单。普通 composer 不再把正文当作答案发送
          // （即使单题 + 可自由作答）：零问答 POST、零正文 POST，草稿原样保留，
          // 由状态条与 placeholder 说明去问答案卡作答。
          if (!settleOwned("not_sent")) return;
          setReceipt({ kind: "blocked", message: QUESTION_REDIRECT_RECEIPT });
          return;
        }
        // 附件标记行（文件池既有约定 <image|file path>）：拼在正文之后随消息注入，
        // agent 据路径读文件；failed 附件不拼（未落盘，拼了 agent 也读不到）
        // D6：修改重发的下一次发送带 queueOnly=true 强制入队，消费即清——本次发送
        // 失败的话，用户重试走的是普通发送语义（后端失败行已退出 pending，可重发）
        const forceQueue = queueOnlyNext;
        setQueueOnlyNext(false);
        // 多行原样上行（trim 只用于判空，不改写正文——归一在服务端）。
        // **actionId / fullText 已在点击时算定**（F6：预算与载荷键控见函数头）。
        // C04：「本条先发送」的越队授权已收敛到队列区（T06 按行两步确认）——composer
        // 发送不再携带 bypassPausedQueue。
        // F05：真正写请求前再核一次配对代际（探针/状态切换之后可能已换主机）
        if (stalePairing()) return;
        if (replacesUnknownGuard) receipts.setUnknown(null);
        const nativeQueueRoute = isNativeQueueRoute(sendInfo);
        const nqTicket = nativeQueueRoute ? nativeActionTicket(sendInfo) : null;
        const m2CompatTicket =
          sendInfo?.codexWindowsText?.presentation === "ipc_compat"
            ? nativeActionTicket(sendInfo)
            : null;
        const effectiveActionId = nqTicket?.actionId ?? m2CompatTicket?.actionId ?? actionId;
        if (nativeQueueRoute) {
          if (nqDiscoveryPendingRef.current || nqSendInFlightRef.current !== null) return;
          if (!nqKey || !nqTicket || !effectiveActionId) return;
          if (nativeQueueTicketRetired(nqTicket)) return;
          const isLocalQueueOnly =
            sendInfo.queueLocalOnly === true ||
            sendInfo.codexWindowsText?.presentation === "native_queue_busy_local";
          const canEnqueueOverActiveTurn =
            isLocalQueueOnly &&
            nqReceiptRef.current !== null &&
            (nqReceiptRef.current.variant === "queued" ||
              nqReceiptRef.current.variant === "observed");
          if (
            !canEnqueueOverActiveTurn &&
            nqAnchorRef.current !== null &&
            nqAnchorRef.current.scopeKey === nqKey &&
            !nqSettledRef.current.has(JSON.stringify([nqKey, nqAnchorRef.current.actionId]))
          )
            return;
          if (isLocalQueueOnly) {
            try {
              const res = await sessionSend(session.id, fullText, {
                actionId: effectiveActionId,
                expectedHostId: frozenHostId,
                agentType: tool ?? "",
                codexRoute: sendInfo.route,
                actionTicket: nqTicket.actionTicket,
              });
              if (stalePairing()) return;
              const reply = res as Partial<
                Extract<SendResult, { route: "desktop_native_queue" }>
              > | null;
              if (
                reply &&
                reply.route === "desktop_native_queue" &&
                (reply.status === "desktop_native_queue_local_queued" ||
                  reply.phase === "local_queued")
              ) {
                const ticketKey = JSON.stringify([nqKey, effectiveActionId]);
                nqSettledRef.current.add(ticketKey);
                nqTerminalRef.current.add(ticketKey);
                setNqSettledKeys((prev) => {
                  const next = new Set(prev);
                  next.add(ticketKey);
                  return next;
                });
                setNqTerminalKeys((prev) => {
                  const next = new Set(prev);
                  next.add(ticketKey);
                  return next;
                });
                clearSubmittedDraftText(submittedDraftVersion);
                clearSubmittedAttachments(submittedAttachmentIds);
                onQueueChanged?.();
                setLocalSendInfoTick((tick) => tick + 1);
              } else {
                setReceipt({
                  kind: "blocked",
                  message: sendDisabledCopy(sendInfo),
                });
              }
            } catch (e) {
              if (!stalePairing()) {
                setReceipt({
                  kind: "blocked",
                  message: e instanceof ApiError ? e.message : String(e),
                });
              }
            }
            return;
          }
          const createdAt = Date.now();
          const anchor: NativeQueueAnchor = {
            actionId: effectiveActionId,
            actionTicket: nqTicket.actionTicket,
            threadId: session.id,
            scopeKey: nqKey,
            draftVersion: submittedDraftVersion,
            textVersion: submittedDraftVersion,
            textDigest: digestNqText(fullText),
            hostGenerationDigest: sendInfo.hostGenerationDigest,
            ownerToken: nqOwnerToken,
            createdAt,
            deadlineAt: createdAt + NATIVE_QUEUE_POLL_MAX_MS,
          };
          try {
            const encoded = JSON.stringify(anchor);
            localStorage.setItem(nqKey, encoded);
            localStorage.setItem(nativeQueueActionAnchorKey(nqKey, effectiveActionId), encoded);
          } catch {
            try {
              if (readNativeQueueAnchor(nqKey)?.actionId === effectiveActionId)
                localStorage.removeItem(nqKey);
            } catch {
              /* ignore */
            }
            try {
              localStorage.removeItem(nativeQueueActionAnchorKey(nqKey, effectiveActionId));
            } catch {
              /* ignore */
            }
            setReceipt({
              kind: "blocked",
              message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
            });
            return;
          }
          nqAnchorRef.current = anchor;
          nqTicketByActionRef.current.set(effectiveActionId, nqTicket.actionTicket);
          nqStageRef.current = null;
          nqEpochRef.current += 1;
          const myNqEpoch = nqEpochRef.current;
          nqSendInFlightRef.current = {
            epoch: myNqEpoch,
            scopeKey: nqKey,
            digest: sendInfo.hostGenerationDigest,
          };
          armNativeQueueDeadline(effectiveActionId, nqKey, anchor.deadlineAt);
          setNqAnchor(anchor);
          const nqController = new AbortController();
          let nqTimer: ReturnType<typeof setTimeout> | undefined;
          try {
            const res = await Promise.race([
              sessionSend(session.id, fullText, {
                actionId: effectiveActionId,
                expectedHostId: frozenHostId,
                agentType: tool ?? "",
                signal: nqController.signal,
                codexRoute: sendInfo.route,
                actionTicket: nqTicket.actionTicket,
              }),
              new Promise<never>((_, reject) => {
                nqTimer = setTimeout(() => {
                  nqController.abort();
                  reject(new ApiError(null, "NQ send timeout"));
                }, FRONT_DEADLINE_MS);
              }),
            ]);
            if (stalePairing()) return;
            const reply = res as Partial<
              Extract<SendResult, { route: "desktop_native_queue" }>
            > | null;
            if (
              reply &&
              reply.route === "desktop_native_queue" &&
              (reply.status === "desktop_native_queue_local_queued" ||
                reply.phase === "local_queued")
            ) {
              nqAnchorRef.current = null;
              nqStageRef.current = null;
              nqTicketByActionRef.current.delete(effectiveActionId);
              try {
                localStorage.removeItem(nativeQueueActionAnchorKey(nqKey, effectiveActionId));
              } catch {
                /* ignore */
              }
              setNqAnchor(null);
              clearSubmittedDraftText(submittedDraftVersion);
              clearSubmittedAttachments(submittedAttachmentIds);
              onQueueChanged?.();
              return;
            }
            const variant =
              reply &&
              reply.route === "desktop_native_queue" &&
              reply.actionId === effectiveActionId
                ? nativeQueueVariant(reply)
                : null;
            applyNativeQueueVariant(variant ?? "unknown", {
              actionId: effectiveActionId,
              scopeKey: nqKey,
              reasonCode: reply?.reasonCode ?? reply?.receipt?.reasonCode ?? null,
              text: fullText,
              provisional: variant === null,
              epoch: myNqEpoch,
              hostGenerationDigest: sendInfo.hostGenerationDigest,
              draftMayBeKept: reply?.draftMayBeKept,
            });
          } catch {
            if (!stalePairing()) {
              applyNativeQueueVariant("unknown", {
                actionId: effectiveActionId,
                scopeKey: nqKey,
                reasonCode: null,
                text: fullText,
                provisional: true,
                epoch: myNqEpoch,
                hostGenerationDigest: sendInfo.hostGenerationDigest,
              });
            }
          } finally {
            clearTimeout(nqTimer);
            releaseNqSendInFlight(myNqEpoch);
          }
          return;
        }
        const res = await sessionSend(session.id, fullText, {
          queueOnly: forceQueue || undefined,
          actionId: effectiveActionId,
          expectedHostId: frozenHostId,
          agentType: tool ?? "",
          instanceId: session.dshInstanceId,
          codexRoute: sendInfo.route,
          actionTicket: m2CompatTicket?.actionTicket,
        });
        // S5：代际已前进（新发送已开）或本次预算已到期移交面板的，本响应一律
        // 作废不回写（计时器清理在 finally，按闭包归属——碰不到新动作的计时器）。
        // F05：换配对后同样作废（迟到回执不得写 B 的草稿/回执）。
        if (stalePairing()) return;
        if (staleEpoch() && !workspaceSendBinding) return;
        // 重挂后，无动作 ID 的旧通用回执不能在前台截止后替 Codex 核销或清稿。
        // 有原动作 ID 的正式 IPC / queued 回执仍由下方账本同一性校验接管。
        if (
          actionId &&
          workspaceSendBinding &&
          submittedGeneration !== targetGenerationRef.current &&
          performance.now() >= submittedDeadline &&
          (res.status === "delivered" || res.status === "submitted" || res.status === "queued")
        ) {
          workspaceSendBinding.markUnknown(pairingEpochAtStart, actionId);
          return;
        }
        if (
          res.status === "unknown" ||
          (res.status === "queued" &&
            (!isPositiveQueueItemId(res.itemId) || unknownQueueRef.current.has(res.itemId)))
        ) {
          if (staleEpoch()) return;
          receipts.setUnknown(draftFingerprint);
          if (isPositiveQueueItemId(res.itemId))
            markQueueItemUnknown(bodylessUnknownMarker({ id: res.itemId }));
          else setReceipt({ kind: "unknown", message: "mobile.composer.queueUnknownNoItem" });
          return;
        }
        if (res.status === "dsh") {
          setReceipt({ kind: "unknown", message: "mobile.composer.dshNetworkUnknown" });
          return;
        }
        if (res.status === "desktop_ipc") {
          const wireReceipt: unknown = res.receipt;
          const validReceipt =
            wireReceipt !== null &&
            typeof wireReceipt === "object" &&
            !Array.isArray(wireReceipt) &&
            "actionId" in wireReceipt &&
            wireReceipt.actionId === actionId &&
            actionId !== undefined &&
            "delivery" in wireReceipt &&
            typeof wireReceipt.delivery === "string" &&
            ["accepted", "not_sent", "rejected", "unknown_delivery"].includes(
              wireReceipt.delivery
            ) &&
            "route" in wireReceipt &&
            typeof wireReceipt.route === "string" &&
            ["desktop_ipc", "headless_compat", "none"].includes(wireReceipt.route) &&
            ["turnId", "envelopeId", "reasonCode"].every(
              (key) =>
                key in wireReceipt &&
                (wireReceipt[key as keyof typeof wireReceipt] === null ||
                  typeof wireReceipt[key as keyof typeof wireReceipt] === "string")
            );
          if (!validReceipt) {
            if (workspaceSendBinding && actionId !== undefined) {
              workspaceSendBinding.markUnknown(pairingEpochAtStart, actionId);
            } else {
              const pending = pendingSendRef.current;
              if (
                actionId !== undefined &&
                pending?.actionId === actionId &&
                pending.pairingEpoch === pairingEpochAtStart &&
                onPendingSendChange
              ) {
                onPendingSendChange({ ...pending, phase: "unknown" });
              } else {
                untrackedScope.unknown = {
                  pairingEpoch: pairingEpochAtStart,
                  sessionId: session.id,
                  requestId: newActionId(),
                };
              }
              if (!staleEpoch()) setReceipt({ kind: "codexUntracked" });
            }
            return;
          }
        }
        if (res.status === "codex_queued") {
          if (
            actionId === undefined ||
            res.actionId !== actionId ||
            !Number.isInteger(res.position) ||
            res.position < 1
          ) {
            if (workspaceSendBinding && actionId !== undefined) {
              workspaceSendBinding.markUnknown(pairingEpochAtStart, actionId);
            } else {
              const pending = pendingSendRef.current;
              if (
                actionId !== undefined &&
                pending?.actionId === actionId &&
                pending.pairingEpoch === pairingEpochAtStart &&
                onPendingSendChange
              ) {
                onPendingSendChange({ ...pending, phase: "unknown" });
              } else {
                untrackedScope.unknown = {
                  pairingEpoch: pairingEpochAtStart,
                  sessionId: session.id,
                  requestId: newActionId(),
                };
              }
              if (!staleEpoch()) setReceipt({ kind: "codexUntracked" });
            }
            return;
          }
          if (workspaceSendBinding) {
            workspaceSendBinding.settleQueued(pairingEpochAtStart, actionId, res.position);
            return;
          }
        }
        const confirmed = isConfirmedSuccess(res) || res.status === "unavailable";
        const notSent =
          res.status === "failed" ||
          (res.status === "desktop_ipc" &&
            (res.receipt.delivery === "not_sent" || res.receipt.delivery === "rejected")) ||
          (res.status === "headless" && res.receipt.stage === "refused");
        if ((confirmed || notSent) && !settleOwned(confirmed ? "confirmed" : "not_sent")) return;
        if (!confirmed && !notSent) {
          if (!stillOwns()) return;
          if (actionId !== undefined)
            workspaceSendBinding?.markUnknown(pairingEpochAtStart, actionId);
        }
        if (staleEpoch()) return;
        if (myExpired) {
          // F04 修复轮 1：30 秒预算到期后，晚到的**真实成功/受理**回执仍只做共享
          // 条件清稿（版本相等才清，等待期/重挂后的新稿保留）；UI 回执与待确认
          // 面板一律不动（面板是唯一呈现，迟到回执不得覆盖）。失败/未知/未送达
          // 不产生任何副作用。
          if (isConfirmedSuccess(res)) {
            clearSubmittedDraftText(submittedDraftVersion);
            clearSubmittedAttachments(submittedAttachmentIds);
          }
          return;
        }
        if (res.status === "delivered") {
          // F04：成功清稿走版本门（提交后输入的新稿不被迟到回执清掉）；附件仍属
          // 本地态，成功即清（不受共享草稿版本影响）
          clearSubmittedDraftText(submittedDraftVersion);
          clearSubmittedAttachments(submittedAttachmentIds);
          setReceipt({ kind: "delivered", releaseWarning: res.releaseWarning });
        } else if (res.status === "submitted") {
          // D7/T3 中性回执：注入 Ok + 无确认证据 = 已尝试投递、尚未确认送达。
          // **B2.4 起不再立即清稿**：登记未决提交（独立 submissionId + 冻结
          // 草稿版本 + **后端证明的 confirmFloorTs** + **实际注入体 confirmBody**），
          // 草稿与附件保留；随后只按 `ts > floor && content === body` 自动清稿。
          // floor/body 任一不可证明 → 永不清稿（保持待核对）。不提供重试语义
          //（重按发送 = 双发，TUI 那份无法撤回）。
          const confirmFloorTs =
            typeof res.confirmFloorTs === "number" && Number.isFinite(res.confirmFloorTs)
              ? res.confirmFloorTs
              : null;
          const confirmBody =
            typeof res.confirmBody === "string" && res.confirmBody !== "" ? res.confirmBody : null;
          const pendingRecord: PendingSubmittedDraft = {
            submissionId,
            draftVersion: submittedDraftVersion,
            fingerprint: draftFingerprint,
            releaseWarning: res.releaseWarning,
            confirmFloorTs,
            confirmBody,
            attachmentIds: submittedAttachmentIds,
          };
          setPendingState((current) => {
            const duplicateBody =
              confirmBody !== null &&
              (current.items.some((pending) => pending.confirmBody === confirmBody) ||
                current.ambiguous.has(confirmBody));
            const nextItems = [...current.items, pendingRecord];
            const keptItems = nextItems.slice(-PENDING_SUBMISSIONS_LIMIT);
            const evictedItems = nextItems.slice(
              0,
              Math.max(0, nextItems.length - PENDING_SUBMISSIONS_LIMIT)
            );
            const additions: string[] = [];
            if (duplicateBody && confirmBody !== null) additions.push(confirmBody);
            for (const pending of evictedItems) {
              if (pending.confirmBody !== null) additions.push(pending.confirmBody);
            }
            const update =
              additions.length > 0
                ? withAmbiguousBodies(current.ambiguous, additions, current.ambiguousOverflow)
                : { bodies: current.ambiguous, overflow: current.ambiguousOverflow };
            return {
              items: keptItems,
              ambiguous: update.bodies,
              ambiguousOverflow: update.overflow,
            };
          });
          if (
            (draftVersion ?? draftVersionRef.current) === submittedDraftVersion &&
            localSubmittedDraftVersion === draftVersionRef.current
          ) {
            setReceipt({
              kind: "submitted",
              submissionId,
              releaseWarning: res.releaseWarning,
            });
          }
        } else if (
          res.status === "desktop_ax_delivered" ||
          res.status === "desktop_ax_not_touched" ||
          res.status === "desktop_ax_touched_not_submitted" ||
          res.status === "desktop_ax_maybe_submitted" ||
          res.status === "desktop_ax_unavailable"
        ) {
          codexActionIdRef.current = null;
          codexActionPayloadRef.current = null;
          switch (res.status) {
            case "desktop_ax_delivered":
              clearSubmittedDraftText(submittedDraftVersion);
              clearSubmittedAttachments(submittedAttachmentIds);
              setReceipt({
                kind: "desktopAx",
                variant: "delivered",
                actionId: res.actionId,
                text: fullText,
                reasonCode: res.reasonCode,
                desktopViewMayHaveChanged: res.desktopViewMayHaveChanged,
              });
              break;
            case "desktop_ax_not_touched":
              setReceipt({
                kind: "desktopAx",
                variant: "notTouched",
                actionId: res.actionId,
                text: fullText,
                reasonCode: res.reasonCode,
                desktopViewMayHaveChanged: res.desktopViewMayHaveChanged,
              });
              break;
            case "desktop_ax_touched_not_submitted":
              setReceipt({
                kind: "desktopAx",
                variant: "touchedNotSubmitted",
                actionId: res.actionId,
                text: fullText,
                reasonCode: res.reasonCode,
                desktopViewMayHaveChanged: res.desktopViewMayHaveChanged,
              });
              break;
            case "desktop_ax_maybe_submitted":
              setReceipt({
                kind: "desktopAx",
                variant: "maybeSubmitted",
                actionId: res.actionId,
                text: fullText,
                reasonCode: res.reasonCode,
                desktopViewMayHaveChanged: res.desktopViewMayHaveChanged,
              });
              break;
            default:
              setReceipt({
                kind: "desktopAx",
                variant: "unavailable",
                actionId: res.actionId,
                text: fullText,
                reasonCode: res.reasonCode,
                desktopViewMayHaveChanged: res.desktopViewMayHaveChanged,
              });
              break;
          }
          onQueueChanged?.();
        } else if (res.status === "queued") {
          clearSubmittedDraftText(submittedDraftVersion);
          clearSubmittedAttachments(submittedAttachmentIds);
          // I1：本地「该条在队」认知自此成立——此前发起的在途 tick 快照可能不含
          // 本条，不得据此判 gone / 整表覆盖（时序防御见 queueMutatedAtRef 声明处）
          queueMutatedAtRef.current = Date.now();
          setReceipt({
            kind: "queued",
            itemId: res.itemId,
            position: res.position,
            content: fullText,
          });
          // D8 即时反馈：行乐观 upsert（发送后到列表刷新之间不上墙等 3s）；content
          // 用本端原文（此时服务端 compose 后的带签名文本尚未回拉，3s 轮询整表覆盖）
          setQueueItems((prev) =>
            upsertQueueItem(prev, {
              id: res.itemId,
              content: fullText,
              enqueuedAt: Date.now(),
              position: res.position,
            })
          );
        } else if (res.status === "unavailable") {
          // **R01 修复轮 1（Important 2）**：本次未发送、行已被服务端保留。**不得**
          // 走 queued 分支（那会乐观造一条 pending 行、显示「待发送」并可重试）。
          // 清稿（消息已交给服务端保管在队列里）、保留回执原因、**不**往本地列表
          // 插行——权威列表由挂载/轮询拉到，届时按后端 state 如实渲染。
          clearSubmittedDraftText(submittedDraftVersion);
          clearSubmittedAttachments(submittedAttachmentIds);
          queueMutatedAtRef.current = Date.now();
          // 新回执 = 新的观察对象，`seen` 从 false 起（是否已进权威列表由对账决定）
          setReceipt({
            kind: "unavailable",
            itemId: res.itemId,
            reason: res.reason,
            seen: false,
          });
          // 主动重拉一次权威列表，让刚被保留的行（held/reserved/unknown）立刻可见。
          // **R01 修复轮 4（Important 2）**：主动 GET 与周期 GET 必须走同一对账入口，
          // 否则两处判据漂移（一处收敛、一处仍在等）。
          void fetchQueue(
            session.id,
            frozenHostId && session.agentType
              ? { expectedHostId: frozenHostId, agentType: session.agentType }
              : undefined
          )
            .then((items) => {
              if (staleEpoch() || stalePairing()) return;
              setQueueItems(mergeQueueSnapshot(items));
              setReceipt((prev) =>
                prev?.kind === "unavailable" ? reconcileUnavailable(prev, items) : prev
              );
            })
            .catch(() => {
              /* 拉取失败静默：3s 轮询/下次挂载自愈 */
            });
        } else if (res.status === "desktop_ipc") {
          // **Desktop IPC 原生回执**（S5 前台五分类）：
          // - accepted = 已受理（显示「已受理/正在执行」，不宣称本轮已完成）；
          // - unknown_delivery = 发送结果待确认 → 待确认面板接管（检查是否送达 /
          //   报告问题；绝不普通重试——结果未知重试 = 双投窗口）；
          // - not_sent/rejected = 明确未送达（保留草稿；重试 = 建新动作并展示关联）。
          if (res.receipt.delivery === "accepted") {
            clearSubmittedDraftText(submittedDraftVersion);
            clearSubmittedAttachments(submittedAttachmentIds);
          }
          // 2026-10-20 复审 P2：Unknown 的「待核对动作」与「下一条新草稿」生命周期
          // 分离——保留回执里的 actionId 供核对，但**新一次发送必须生成新 ID**，
          // 不得复用旧 ID 撞 action_conflict，也绝不自动重发。
          codexActionIdRef.current = null;
          codexActionPayloadRef.current = null;
          if (res.receipt.delivery === "unknown_delivery") {
            const linkedFrom = retriedFromRef.current;
            retriedFromRef.current = null;
            setReceipt({
              kind: "codexUnknown",
              actionId: res.receipt.actionId,
              text: fullText,
              reasonCode: res.receipt.reasonCode,
              deadline: false,
              resumedFrom: linkedFrom,
            });
            // Q2：待确认现场自此归属本动作（回调落地据此核对）
            codexRecoveryOwnerRef.current = {
              actionId: res.receipt.actionId,
              epoch: myEpoch,
              pairingEpoch: pairingEpochAtStart,
              draftVersion: submittedDraftVersion,
              localDraftVersion: localSubmittedDraftVersion,
              attachmentIds: submittedAttachmentIds,
            };
          } else {
            const linkedFrom = retriedFromRef.current;
            retriedFromRef.current = null;
            setReceipt({ kind: "codex", receipt: res.receipt, retriedFrom: linkedFrom });
          }
          onQueueChanged?.();
        } else if (res.status === "codex_queued") {
          // 忙 Thread 留队：消息已进服务端 FIFO（账本锚 = actionId），由调度循环按序派发。
          // actionId 存入回执（B1）：轮询对齐 codex 队列视图真值的对账锚。
          // 先前移对账时刻（复审 Important-1）：在途旧 tick 快照不得清掉新 chip。
          codexReceiptSetAtRef.current = Date.now();
          clearSubmittedDraftText(submittedDraftVersion);
          clearSubmittedAttachments(submittedAttachmentIds);
          codexActionIdRef.current = null;
          codexActionPayloadRef.current = null;
          setReceipt({
            kind: "codexQueued",
            position: res.position,
            actionId: res.actionId,
          });
          onQueueChanged?.();
        } else if (res.status === "headless") {
          // 兼容通道回执（每回合 spawn）：ok/queued 即消息已交给 CLI；失败如实展示原因
          if (res.receipt.status === "ok" || res.receipt.status === "queued") {
            clearSubmittedDraftText(submittedDraftVersion);
            clearSubmittedAttachments(submittedAttachmentIds);
            codexActionIdRef.current = null;
            codexActionPayloadRef.current = null;
          }
          setReceipt({
            kind: "headless",
            status: res.receipt.status,
            reason: res.receipt.reason,
          });
          // 2026-10-20 复审 P2：兼容回执（含超时/失败）同样可能留下 Unknown 与
          // 屏障；revision=null 时没有新帧，必须主动刷新恢复面板，否则用户看不到
          // 「核对后继续」。
          onQueueChanged?.();
        } else {
          setReceipt({
            kind: "failed",
            error: formatInvokeError("error" in res ? res.error : "send_failed", i18n.t),
          });
        }
      } catch (e) {
        // S5/F6：代际已前进（新发送已开）或本次预算已到期移交面板的迟到异常，
        // 一律作废不回写（计时器清理解释权在 finally，按闭包归属）。
        // F05：换配对后同样作废（旧发送异常不得写 B）。
        if (
          stalePairing() ||
          (e instanceof ApiError &&
            e.status === 409 &&
            (e.data?.error === "host_changed" || e.data?.reasonCode === "host_changed"))
        )
          return;
        const staticRefusal =
          e instanceof ApiError &&
          e.status === 503 &&
          e.data?.reasonCode === "capability_unavailable";
        const definiteError =
          e instanceof ApiError &&
          ((e.status !== null && e.status < 500 && e.status !== 408) || staticRefusal);
        if (definiteError) {
          if ((staleEpoch() && !workspaceSendBinding) || !settleOwned("not_sent")) return;
        } else {
          if (!stillOwns()) return;
          if (actionId !== undefined)
            workspaceSendBinding?.markUnknown(pairingEpochAtStart, actionId);
        }
        if (staleEpoch() || myExpired) return;
        if (e instanceof ApiError) {
          // S5 分诊：Codex 路径上**非确定性失败**（网络层/5xx/408——代理可能在服务端
          // 已处理后返回错误）= 提交结果未知 → 待确认面板（沿同 ID 只读核对，绝不
          // 换 ID 重投）；确定性拒绝（4xx 状态码在响应在手）才落 failed 可重试。
          const definiteRefusal =
            staticRefusal || (e.status !== null && e.status < 500 && e.status !== 408);
          if (armedCodexActionId !== null && !definiteRefusal) {
            // 结果未知：核对锚保留（同载荷重按 = 运输重试，服务端账本去重防双投）
            setReceipt({
              kind: "codexUnknown",
              actionId: armedCodexActionId,
              text: fullText,
              reasonCode: null,
              deadline: false,
            });
            // Q2：待确认现场自此归属本动作（回调落地据此核对）
            codexRecoveryOwnerRef.current = {
              actionId: armedCodexActionId,
              epoch: myEpoch,
              pairingEpoch: pairingEpochAtStart,
              draftVersion: submittedDraftVersion,
              localDraftVersion: localSubmittedDraftVersion,
              attachmentIds: submittedAttachmentIds,
            };
            return;
          }
          // F6：确定性拒绝 = 零投递终局——核对锚让位（含 action_conflict 同 ID 异
          // 载荷撞库的形态），下一次发送取新 ID，不遗留死锁锚
          if (armedCodexActionId !== null) {
            codexActionIdRef.current = null;
            codexActionPayloadRef.current = null;
          }
          // 2026-10-20 复审 P7：已知 reasonCode 走本地化文案（后端 reason 只有中文，
          // en 界面不能原样显示）；未知码才回退服务端 reason/错误消息。
          const code = typeof e.data?.reasonCode === "string" ? e.data.reasonCode : null;
          const localized =
            code === "headless_disabled" ? i18n.t("mobile.composer.headlessDisabled") : null;
          const reason = typeof e.data?.reason === "string" ? e.data.reason : null;
          setReceipt({ kind: "failed", error: localized ?? reason ?? e.message });
        } else if (armedCodexActionId !== null) {
          // 非 ApiError 异常（网络层断开等）：Codex 路径提交结果未知 → 待确认面板
          //（核对锚保留：同载荷重按 = 运输重试，绝不换 ID 重投）
          setReceipt({
            kind: "codexUnknown",
            actionId: armedCodexActionId,
            text: fullText,
            reasonCode: null,
            deadline: false,
          });
          // Q2：待确认现场自此归属本动作（回调落地据此核对）
          codexRecoveryOwnerRef.current = {
            actionId: armedCodexActionId,
            epoch: myEpoch,
            pairingEpoch: pairingEpochAtStart,
            draftVersion: submittedDraftVersion,
            localDraftVersion: localSubmittedDraftVersion,
            attachmentIds: submittedAttachmentIds,
          };
        } else {
          setReceipt({ kind: "failed", error: String(e) });
        }
      } finally {
        // F6：计时器清理由 finally 单点承担（覆盖一切出口：探测拦截早退 / 响应 /
        // 异常），且只清**本次发送自己的**计时器（闭包句柄）——旧发送的迟到收尾
        // 碰不到新动作的计时器。sending 同理归当前发送所有：代际已前进的迟到
        // finally 不得关掉新动作的转圈。
        clearMyDeadline();
        if (!staleEpoch() && !stalePairing()) setSending(false);
      }
    },
    [
      text,
      attachments,
      sending,
      busy,
      sendInfo,
      session.id,
      session.agentType,
      session.form,
      expectedHostId,
      queueOnlyNext,
      probeCardPresence,
      onQueueChanged,
      dshRunning,
      nativeRoute,
      waitForRoute,
      findDshRetry,
      armDshReceipt,
      recordDshReceipt,
      discardDshArm,
      markQueueItemUnknown,
      mergeQueueSnapshot,
      tool,
      session.dshInstanceId,
      attachmentsReadOnly,
      untrackedScope,
      receipts,
      draftFingerprint,
      setPendingState,
      draftVersion,
      clearSubmittedDraftText,
      clearSubmittedAttachments,
      workspaceSendBinding,
      onPendingSendChange,
    ]
  );

  // S5：明确未送达后的「重试」——创建**关联的新动作**（新 actionId），不永远重放
  // 原失败动作。原动作 ID 记入 retriedFromRef（安全引用，随新回执展示前 8 位）。
  // 草稿保留在输入框中（用户可在重试前修改——改后发送的是新动作新内容）。
  // 核对锚先行让位：明确零投递已终局，同 ID 重放只会再次回到账本同一终态
  // （「永远重放原失败」正是本按钮要消灭的形态）。
  const retryNotSent = useCallback(
    (predecessorActionId: string) => {
      if (
        (!m2WindowsTextQualified(sendInfo) && codexDisconnected) ||
        sending ||
        busy ||
        attachmentsReadOnly ||
        claimOwnedRef.current
      )
        return;
      codexActionIdRef.current = null;
      codexActionPayloadRef.current = null;
      retriedFromRef.current = predecessorActionId;
      // **T05 / Blocker 1**：这条入口只在核对已给出「明确未送达」证据后出现——
      // 那正是「原动作零写」的可验证证据。必须先在**槽事务**里按原 actionId
      // 结算为 not_sent（删记录解锁），再建立新动作；槽里若仍有未决记录，新认领
      // 只会拿到只读身份（pending_original），绝不凭页内计数越过。
      const predecessorEpoch =
        pendingSendRef.current?.pairingEpoch ??
        codexRecoveryOwnerRef.current?.pairingEpoch ??
        currentPairingEpoch();
      const allowSettledRetry =
        receipt?.kind === "codex" &&
        receipt.receipt.actionId === predecessorActionId &&
        (receipt.receipt.delivery === "not_sent" || receipt.receipt.delivery === "rejected");
      if (workspaceSendBinding) {
        // **T05 / Major 4/5**：先**等待槽释放提交**；`released === true` 才结算
        // 内存并发起新认领。失败（abort/ID 失配/存储不可用）保留原核对入口。
        void (async () => {
          const released = await workspaceSendBinding.releasePersistent(
            predecessorEpoch,
            predecessorActionId,
            "not_sent"
          );
          if (!released) return;
          // 内存已无该未决（如 settleSuccessor 已结算）时 settle 返回 false，但
          // retryToken 可能已就绪——仍走认领，由内存 CAS/槽事务决定成败。
          workspaceSendBinding.settle(predecessorEpoch, predecessorActionId, "not_sent");
          void handleSend({ supersedePending: true, predecessorActionId, allowSettledRetry: true });
        })();
        return;
      }
      // 无绑定：原未决身份到此才可释放（ref 同步清，避免普通发送闸把重试挡回）。
      pendingSendRef.current = null;
      onPendingSendChange?.(null);
      void handleSend({ supersedePending: true, predecessorActionId, allowSettledRetry });
    },
    [
      sending,
      busy,
      attachmentsReadOnly,
      handleSend,
      onPendingSendChange,
      workspaceSendBinding,
      receipt,
    ]
  );

  // 自动查账或人工核对已证明原动作送达：只消解原 Unknown 与原提交批次，
  // 不为已送达原稿重新开放发送，也不清等待期的新正文/附件。
  const handleDeliveryConfirmed = useCallback(
    (actionId: string) => {
      const owner = codexRecoveryOwnerRef.current;
      if (
        owner === null ||
        owner.actionId !== actionId ||
        owner.epoch !== sendEpochRef.current ||
        !isPairingEpochCurrent(owner.pairingEpoch)
      ) {
        return;
      }
      if (workspaceSendBinding) {
        if (!workspaceSendBinding.settle(owner.pairingEpoch, actionId, "confirmed")) return;
        void workspaceSendBinding.releasePersistent(owner.pairingEpoch, actionId, "confirmed");
      } else if (!attachmentsReadOnly) {
        // **T05 / Blocker 2**：partial 下核对确认只读——没有写入主权，不得清稿。
        clearSubmittedDraftText(owner.draftVersion);
        clearSubmittedAttachments(owner.attachmentIds);
        onPendingSendChange?.(null);
      }
      codexActionIdRef.current = null;
      codexActionPayloadRef.current = null;
      codexRecoveryOwnerRef.current = null;
      setReceipt({ kind: "delivered" });
    },
    [
      clearSubmittedDraftText,
      clearSubmittedAttachments,
      onPendingSendChange,
      workspaceSendBinding,
      attachmentsReadOnly,
    ]
  );

  // W2（复审 round 5）：人工继续后继的真实结果按五分类接管。resumed 响应的
  // `send` 字段表明后继是否受理 / 未送达 / 未知 / 排队——**绝不凭「后继已创建」
  // 宣称已发**。原动作锚在人工继续事实成立时一律释放（此后同文重按 = 全新发送，
  // 不沿已被撤销写出权的原 ID 重投）。Accepted 由面板保留「已重新发送」呈现
  //（此处只释放锚）；无 send 信息（already_resumed / 旧后端）由面板呈现「待查」。
  const handleSuccessorResolved = useCallback(
    (info: {
      originalActionId: string;
      successorActionId: string;
      text: string;
      send: CodexSuccessorSend | null;
    }): boolean | Promise<boolean> => {
      // ===== Q2（复审 round 6）：归属守卫——全部副作用之前 =====
      // 本回调是父组件回调，不受面板按 actionId 重挂的局部状态保护：旧面板卸载
      // 后，在途的人工继续 promise 依然会调用它。落地第一件事核对「当前恢复动作
      // + 发送代际」仍归属发起时的原动作 A；不一致 = 响应迟到（用户已发送 B /
      // 恢复现场已切到别的动作）→ 一律作废：不释放锚、不覆盖回执、不清草稿。
      //（不只保护 setReceipt——Accepted/空 send 路径的锚释放同在守卫之后。）
      const owner = codexRecoveryOwnerRef.current;
      if (owner === null || !isPairingEpochCurrent(owner.pairingEpoch)) return false;
      const r = info.send?.receipt;
      if (r && r.actionId !== info.successorActionId) return false;
      const pendingSuccessor =
        info.send === null ||
        (info.send.receipt === undefined && info.send.queued !== true) ||
        r?.delivery === "unknown_delivery";
      if (workspaceSendBinding && !pendingSuccessor) {
        // 后继已拿到明确终态：结算成功才算「锚已释放」，否则面板保留原核对入口。
        return workspaceSendBinding.settleSuccessor({
          pairingEpoch: owner.pairingEpoch,
          originalActionId: info.originalActionId,
          actionId: info.successorActionId,
          receipt: r ?? null,
          queued: info.send?.queued === true,
          position: info.send?.position ?? undefined,
        });
      }
      if (owner.actionId !== info.originalActionId || owner.epoch !== sendEpochRef.current)
        return false;
      // 后继的全部内存副作用（面板锚、回执、写回）——只有持久槽原子提交成功后才执行。
      const applySuccessor = () => {
        if (info.send === null || (info.send.receipt === undefined && info.send.queued !== true)) {
          // already_resumed / 空 send：面板会把核对锚切到后继，owner 必须同步转移；
          // 保留原 epoch、配对代际、草稿版本与附件批次，后继 delivered 才可结算原 Unknown。
          codexRecoveryOwnerRef.current = { ...owner, actionId: info.successorActionId };
          // C07（复审 major）：后继仍是未决身份 → 写回会话工作区，重挂后仍只核对它。
          if (!workspaceSendBinding)
            onPendingSendChange?.({
              actionId: info.successorActionId,
              pairingEpoch: owner.pairingEpoch,
              payload: info.text,
              draftVersion: owner.draftVersion,
              attachmentIds: owner.attachmentIds,
              createdAt: Date.now(),
            });
        }
        codexActionIdRef.current = null;
        codexActionPayloadRef.current = null;
        if (r && (r.delivery === "not_sent" || r.delivery === "rejected")) {
          // 后继明确未送达（如 pending 门拒绝）→ 标准 NotSent 五分类：理由文案 +
          // 重试沿**后继 ID** + 报告；父子关联 = retriedFrom 展示原动作短 ID
          retriedFromRef.current = info.originalActionId;
          setReceipt({ kind: "codex", receipt: r, retriedFrom: info.originalActionId });
          // 明确未送达 = 原未决身份终局，普通重试由用户显式发起新动作。
          if (!workspaceSendBinding) onPendingSendChange?.(null);
        } else if (info.send?.queued === true) {
          // 后继忙态留队 → 标准「已排队」五分类：位次 chip，队列对账沿后继 actionId。
          // F04 修复轮 1：正文清稿走**共享版本门**（等待期只增附件时正文仍按提交版本
          // 条件清空）；附件继续走**本地**规则——本地草稿版本变化（含只增附件）不代清。
          codexReceiptSetAtRef.current = Date.now();
          if (!workspaceSendBinding && !attachmentsReadOnly) {
            clearSubmittedDraftText(owner.draftVersion);
            clearSubmittedAttachments(owner.attachmentIds);
            onPendingSendChange?.(null);
          }
          setReceipt({
            kind: "codexQueued",
            position: info.send.position ?? 0,
            actionId: info.successorActionId,
            resumedFrom: info.originalActionId,
          });
          onQueueChanged?.();
        } else if (r && r.delivery === "accepted") {
          // F04 修复轮 1：人工继续 accepted = 后继已受理（明确成功面）——旧稿不应
          // 继续留在输入框。用**原提交版本**走共享条件清稿：版本相等清空、版本
          // 变化（等待期/重挂后新输入）保留。面板「已重新发送」呈现不变（本回调
          // 不碰回执槽）；附件同样只清原动作批次。
          if (!workspaceSendBinding && !attachmentsReadOnly) {
            clearSubmittedDraftText(owner.draftVersion);
            clearSubmittedAttachments(owner.attachmentIds);
            onPendingSendChange?.(null);
          } else {
            setReceipt({
              kind: "codex",
              receipt: r,
              retriedFrom: info.originalActionId,
              resumed: true,
            });
          }
        } else if (r && r.delivery === "unknown_delivery") {
          // 后继结果未知 → 面板按**后继 ID** 重挂（F7 隔离）：核对沿后继、只核对
          // 不自动重发；父子关联行 + 理由码随后继回执
          setReceipt({
            kind: "codexUnknown",
            actionId: info.successorActionId,
            text: info.text,
            reasonCode: r.reasonCode,
            deadline: false,
            resumedFrom: info.originalActionId,
          });
          // Q2：恢复现场随面板切到后继——归属快照同刻重登记（该后继自己的人工
          // 继续/迟到响应此后沿新快照核对归属）。Q2（复审 round 7）：后继**继承
          // 原提交版本**而不是重读当前草稿版本——后继重发的就是原消息
          //（ManualResumeBody.text 契约），其提交版本即原动作提交时点冻结的
          // owner.draftVersion；重读当前值会把等待期编辑出的新稿版本记到后继
          // 头上，多层 Unknown 时版本门同样误清新稿。
          codexRecoveryOwnerRef.current = {
            actionId: info.successorActionId,
            epoch: sendEpochRef.current,
            pairingEpoch: owner.pairingEpoch,
            draftVersion: owner.draftVersion,
            localDraftVersion: owner.localDraftVersion,
            attachmentIds: owner.attachmentIds,
          };
          // C07（复审 major）：后继未知身份写回会话工作区（跨重挂只核对后继 ID）。
          if (!workspaceSendBinding)
            onPendingSendChange?.({
              actionId: info.successorActionId,
              pairingEpoch: owner.pairingEpoch,
              payload: info.text,
              draftVersion: owner.draftVersion,
              attachmentIds: owner.attachmentIds,
              createdAt: Date.now(),
            });
        }
      };
      if (!workspaceSendBinding) {
        applySuccessor();
        return true;
      }
      const successorBinding = workspaceSendBinding;
      // **T05 / Blocker 6**：比较原 ID 并把完整后继核对身份原子写进槽；失败保留
      // 原身份与锁（不切内存、不释放锚），由用户重新核对原动作。
      const successorHostId = expectedHostId ?? currentConfirmedHostId();
      const successor: PersistentSuccessorIdentity = {
        actionId: info.successorActionId,
        target: {
          hostId: successorHostId === "" ? null : successorHostId,
          sessionId: session.id,
          generation: null,
        },
        verify: null,
      };
      // **T05 / Major 5**：等槽事务提交、内存转移成功后再让面板切锚；失败返回
      // false，面板保留原动作的核对入口。无绑定路径保持同步返回（独立渲染）。
      return (async () => {
        const replaced = await successorBinding.replacePersistentAction(
          owner.pairingEpoch,
          owner.actionId,
          successor
        );
        if (replaced !== "replaced") return false;
        const settled = successorBinding.transfer(owner.pairingEpoch, owner.actionId, {
          actionId: info.successorActionId,
          pairingEpoch: owner.pairingEpoch,
          phase: "unknown",
          resumedFrom: info.originalActionId,
          payload: info.text,
          draftVersion: owner.draftVersion,
          attachmentIds: owner.attachmentIds,
          createdAt: Date.now(),
        });
        if (!settled) return false;
        applySuccessor();
        return true;
      })();
      // accepted：面板保留「已重新发送」；send 无 receipt 且未排队：面板呈现
      // 「此前已创建后继…待查」——两种都不在此换回执
    },
    [
      onQueueChanged,
      session.id,
      expectedHostId,
      attachmentsReadOnly,
      clearSubmittedDraftText,
      clearSubmittedAttachments,
      onPendingSendChange,
      workspaceSendBinding,
    ]
  );

  // S5/F6：卸载清理当前发送的 30 秒计时器（挂起 promise 的迟到回调经代际/闭包
  // 作废；这里只兜底清掉真实挂在事件循环上的那一个）。**布局阶段清理**：真实
  // 卸载时同步推进代际，Promise 微任务最早也要等提交结束才可能落回，旧闭包
  // 不会再写状态或调用父级草稿 setter。
  useLayoutEffect(
    () => () => {
      targetGenerationRef.current += 1;
      dshSendingRef.current = false;
      if (workspaceSendBinding) return;
      if (deadlineTimerRef.current !== null) {
        clearTimeout(deadlineTimerRef.current.timer);
        deadlineTimerRef.current = null;
      }
    },
    [workspaceSendBinding]
  );

  // P2-7 失败对账（插队/撤回/修改共用）：失败后复核 /session-queue——
  // - 条目仍在 pending → 恢复排队视图（刷新队位，行同步更新，「立即发送/修改/撤回」
  //   按钮保留可重试）；
  // - 确认不在队（已被消费 / 他端撤回）→ onGone 终态（jump/retract 均为中性 gone
  //   收敛文案，评审裁决：不落 failed「可重试」，防重复注入）+ 行移除（确认不在队
  //   的行继续挂着按钮会指向必 404 的幽灵条目）；
  // - 复核自身网络失败 → 保守恢复排队视图（队位沿用旧值，3s 轮询随后自愈）——
  //   拿不到「真不在队」的证据就不落终态；行缺失时补回（含他从桌面排、本端无
  //   回执的条目），避免按钮丢失后排队条目在 UI 上失控
  const reconcileQueued = useCallback(
    async (
      itemId: number,
      prevPosition: number,
      prevContent: string,
      onGone: () => void,
      options?: { reinsertOnError?: boolean; epoch?: number; hostId?: string }
    ) => {
      const epoch = options?.epoch ?? currentPairingEpoch();
      const hostId = options?.hostId ?? expectedHostId ?? currentConfirmedHostId();
      const generation = targetGenerationRef.current;
      const stale = () =>
        generation !== targetGenerationRef.current ||
        !isPairingEpochCurrent(epoch) ||
        (expectedHostId !== undefined && hostId !== expectedHostId) ||
        (hostId !== "" && currentConfirmedHostId() !== "" && currentConfirmedHostId() !== hostId);
      if (stale()) return;
      try {
        const snapshot = await fetchQueue(
          session.id,
          hostId && session.agentType
            ? { expectedHostId: hostId, agentType: session.agentType }
            : undefined
        );
        if (stale()) return;
        const items = mergeQueueSnapshot(snapshot);
        setQueueItems(items);
        const mine = items.find((i) => i.id === itemId);
        if (mine) {
          if (mine.deliveryState === "unknown" || unknownQueueRef.current.has(itemId)) {
            markQueueItemUnknown(mine);
            return;
          }
          // 复核快照是点击时刻之后的服务端视图，比此前在途的 tick 更具新：落地即
          // 前移认知时刻，作废可能显示「不在队」的旧 tick（防假 gone）
          queueMutatedAtRef.current = Date.now();
          setReceipt({
            kind: "queued",
            itemId,
            position: mine.position,
            content: mine.content ?? prevContent,
          });
          setQueueItems((prev) =>
            upsertQueueItem(prev, {
              id: itemId,
              content: mine.content,
              enqueuedAt: mine.enqueuedAt,
              position: mine.position,
              state: mine.state ?? "pending",
              reason: mine.reason ?? null,
              deliveryState: mine.deliveryState,
            })
          );
        } else {
          // 确认不在队同理前移：此后到货的旧 tick 快照仍显示在队 → 不得复活幽灵行
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          onGone();
        }
      } catch (e) {
        if (stale() || (e instanceof ApiError && e.status === 409)) return;
        if (options?.reinsertOnError === false) {
          // 只读核对失败不合成任何行，尤其不把已消失的保护态行伪造成 pending。
          return;
        }
        // 保守恢复也是一次本地认知落地（「该条仍在队」）：同样作废此前在途旧快照
        queueMutatedAtRef.current = Date.now();
        if (unknownQueueRef.current.has(itemId)) {
          const known = unknownQueueRef.current.get(itemId) as QueueItemView;
          setQueueItems((prev) => upsertQueueItem(prev, known));
          setReceipt(null);
          return;
        }
        setReceipt({ kind: "queued", itemId, position: prevPosition, content: prevContent });
        setQueueItems((prev) =>
          prev.some((i) => i.id === itemId)
            ? prev
            : upsertQueueItem(prev, {
                id: itemId,
                content: prevContent,
                enqueuedAt: 0,
                position: prevPosition,
                state: "pending",
                reason: null,
              })
        );
      }
    },
    [session.id, session.agentType, expectedHostId, markQueueItemUnknown, mergeQueueSnapshot]
  );

  /** 只读核对：不发 stop/send/retract；reserved/unknown 未澄清前不提供普通重投。 */
  const handleRecheck = useCallback(
    async (item: QueueItemView) => {
      if (busy) return;
      setBusy(true);
      try {
        await reconcileQueued(
          item.id,
          item.position,
          item.content,
          () => setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE }),
          { reinsertOnError: false }
        );
      } finally {
        setBusy(false);
      }
    },
    [busy, reconcileQueued]
  );

  // D8 参数化（按条操作，不再读 receipt.itemId——桌面端/他端排的队同样可插队）。
  // busy 加闸单点保留：同一时刻至多一个排队操作在途
  const handleJump = useCallback(
    async (item: QueueItemView, interruptConfirmed = false) => {
      if (queueItemNeedsReview(item)) {
        setJumpConfirmItem(null);
        return;
      }
      if (busy || attachmentsReadOnly) return;
      const { id: itemId, position, content } = item;
      // C04 / R05：插队目标主机在点击时冻结。
      const frozenHostId = expectedHostId ?? currentConfirmedHostId();
      const epoch = currentPairingEpoch();
      const generation = targetGenerationRef.current;
      const stale = () =>
        generation !== targetGenerationRef.current ||
        !isPairingEpochCurrent(epoch) ||
        (frozenHostId !== "" &&
          currentConfirmedHostId() !== "" &&
          currentConfirmedHostId() !== frozenHostId);
      if (stale()) return;
      setBusy(true);
      try {
        // F03 repair③：只有用户在打断确认框点确认后 interruptConfirmed 才为 true；
        // 非运行路径传 false（后端只在 is_running 时要求 true）
        const j = await queueJump(
          session.id,
          itemId,
          interruptConfirmed,
          frozenHostId,
          session.agentType
        );
        if (stale()) return;
        if (j.status === "delivered") {
          // 本地认知翻转：该条已出队（时序防御见 queueMutatedAtRef 声明处）
          queueMutatedAtRef.current = Date.now();
          setReceipt({ kind: "delivered", releaseWarning: j.releaseWarning });
          // 立即发送成功 = 条目已出队：行即时移除（3s 轮询权威列表随后兜底）
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
        } else if (j.status === "submitted") {
          // E1 裁16 排队回执（kimi）：消息已进 TUI 内部队列（busy 直接投递=排队制，
          // 回合结束自动开新回合）——已离开 兔维斯 队列 → 行移除 + 中性 submitted 回执
          //（不谎报 delivered，也不落 failed；对账收敛会把它误报成 gone）
          queueMutatedAtRef.current = Date.now();
          setReceipt({ kind: "submitted", releaseWarning: j.releaseWarning });
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
        } else if (j.status === "unknown") {
          markQueueItemUnknown(item);
        } else if (j.status === "unavailable") {
          // F03 repair⑤ + R01 修复轮 1（Important 3）：`unavailable` 不是单一状态，
          // 按后端稳定原因码映射——一律写 held 会让 reserved/unknown 行在本地显示成
          // 「可显式重试」，与后端语义不符（reserved = 正在派发，unknown = 可能已发送）。
          //
          // **不删行、不落 failed、不自动重试、也不走 reconcileQueued 复核**；
          // 未识别的原因码保守落 held（那是最保守的「未发送、等人工处置」形态）。
          queueMutatedAtRef.current = Date.now();
          const localState = localStateForUnavailable(j.reason);
          setQueueItems((prev) =>
            prev.map((i) =>
              i.id === itemId
                ? {
                    ...i,
                    position: j.position >= 1 ? j.position : i.position,
                    state: localState,
                    reason: j.reason,
                  }
                : i
            )
          );
          // jump 路径此刻已把该行标成本地状态（上面 setQueueItems），故它已在本地
          // 列表中 → `seen: true` 起（后续消失即他端处置）。仍交给同一 reducers 对账。
          setReceipt({ kind: "unavailable", itemId, reason: j.reason, seen: true });
        } else if (j.status === "failed" && j.writtenStage) {
          // 第十轮复审 Important 3：插队失败带结构化阶段时，**先展示已写事实**
          // （草稿/已入队/最终键）与独立复位警告，再做队列对账——阶段不得被
          // 本地化后的错误文案压平。
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          setReceipt({
            kind: "failed",
            error: formatInvokeError(j.error, i18n.t),
            writtenStage: j.writtenStage,
            releaseWarning: j.releaseWarning,
          });
        } else {
          // 非 delivered 回执先复核再定终态。queued（F1 后新语义：jump 守卫忙/
          // 条目已被消费 → 回 queued{itemId,position}，前端 reconcileQueued 对账
          // 兼容——条目仍在队恢复排队视图、确认不在队走中性 gone 收敛）与 failed
          // （注入失败，行已退出 pending）同走复核——不得落 failed「可重试」诱发
          // 重复注入（评审裁决）
          await reconcileQueued(
            itemId,
            position,
            content,
            () => setReceipt({ kind: "gone", message: GONE_JUMP_MESSAGE }),
            { epoch, hostId: frozenHostId }
          );
        }
      } catch (e) {
        if (stale() || (e instanceof ApiError && e.status === 409)) return;
        await reconcileQueued(
          itemId,
          position,
          content,
          () => setReceipt({ kind: "gone", message: GONE_JUMP_MESSAGE }),
          { epoch, hostId: frozenHostId }
        );
      } finally {
        if (!stale()) setBusy(false);
      }
    },
    [
      busy,
      session.id,
      session.agentType,
      expectedHostId,
      reconcileQueued,
      attachmentsReadOnly,
      markQueueItemUnknown,
    ]
  );

  /** 撤回/修改共用的出队执行器（评审必须1 的复核收敛逻辑单点保留，两钮不复制）：
   *  调 queueRetract——{ok:true} = 服务端确认已撤（免复核直接收敛，撤回目的已达成）；
   *  忙时 failed / 404 / 网络错 → 复核对账（条目仍在队恢复排队视图可重试、确认不在队
   *  走中性 gone）。onConfirmed 仅在「确认出队」后被调：撤回用它清回执，
   *  修改用它把正文放回输入框 */
  const retractWithOutcome = useCallback(
    async (itemId: number, position: number, content: string, onConfirmed: () => void) => {
      if (
        attachmentsReadOnly ||
        !isPositiveQueueItemId(itemId) ||
        unknownQueueRef.current.has(itemId)
      )
        return;
      // C04 / R05：撤回目标主机在动作建立时冻结。
      const frozenHostId = expectedHostId ?? currentConfirmedHostId();
      const epoch = currentPairingEpoch();
      const generation = targetGenerationRef.current;
      const stale = () =>
        generation !== targetGenerationRef.current ||
        !isPairingEpochCurrent(epoch) ||
        (frozenHostId !== "" &&
          currentConfirmedHostId() !== "" &&
          currentConfirmedHostId() !== frozenHostId);
      if (stale()) return;
      setBusy(true);
      try {
        const r = await queueRetract(session.id, itemId, frozenHostId, session.agentType);
        if (stale()) return;
        if (unknownQueueRef.current.has(itemId)) return;
        if ("ok" in r) {
          /* 服务端确认已撤（{ok:true}）：免复核，直接收敛（评审必须1——撤回目的已达成）；
             行同步移除（快路径不拉队列，列表即权威呈现）。本地认知翻转前移，作废
             可能仍显示在队的在途旧快照（M1：防幽灵行复活） */
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          onConfirmed();
        } else {
          /* 忙时 200 {status:"failed"}：条目未被撤、仍在队 → 复核对账。不得丢弃联合
             返回值直接复核——否则「忙时 + 复核也失败」双失败时条目实际在队、UI 却
             永久失控（评审必须1核心场景；reconcileQueued 复核失败保守恢复兜底） */
          await reconcileQueued(
            itemId,
            position,
            content,
            () => setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE }),
            { epoch, hostId: frozenHostId }
          );
        }
      } catch (e) {
        if (
          stale() ||
          unknownQueueRef.current.has(itemId) ||
          (e instanceof ApiError && e.status === 409)
        )
          return;
        if (e instanceof ApiError && e.status === 404) {
          /* 404 not_found（已送达 / 他端撤回）：条目已不在队 → 中性收敛（不作失败
             提示），行同步移除；本地认知翻转前移（同 M1 防幽灵行） */
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE });
        } else {
          // 网络错：同款复核——条目仍在队 → 恢复排队视图可重试；确认不在队 → 中性收敛
          await reconcileQueued(
            itemId,
            position,
            content,
            () => setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE }),
            { epoch, hostId: frozenHostId }
          );
        }
      } finally {
        if (!stale()) setBusy(false);
      }
    },
    [session.id, session.agentType, expectedHostId, reconcileQueued, attachmentsReadOnly]
  );

  /** 撤回（W4）：完全取消——确认出队后清回执 + 行移除，正文不保留（2026-09-20
   *  裁决：撤回=完全取消；拉回编辑走「修改」钮）。D8：按条操作，不限本端发送的
   *  条目 */
  const handleRetract = useCallback(
    async (item: QueueItemView) => {
      if (queueItemNeedsReview(item)) return;
      if (busy) return;
      await retractWithOutcome(item.id, item.position, item.content, () => setReceipt(null));
    },
    [busy, retractWithOutcome]
  );

  /** 修改（2026-09-20 裁决）：确认出队后把正文放回输入框继续编辑——与撤回共用
   *  同一后端出队动作，差别仅在是否恢复文本。D8：按条取行 content——放回前剥离
   *  [mobile …] **尾**签名（丁T3 裁2 签名后置；行 content 是服务端 compose 后的最终
   *  注入文本，不剥则重发二次叠加签名）；附件标记行保留（重发仍引用同一落盘文件）。截断到
   *  MAX_SEND_CHARS 与输入框 maxLength 对齐；恢复后聚焦输入框（移动端直接可改）。
   *  D6：确认出队后置 queueOnlyNext——修改后的重发一律入队（防「文件说闲、
   *  TUI 实忙」窗口变相插队）；忙时失败/复核失败条目仍在队（onConfirmed 不触发）
   *  则不置标志，取消「修改」意图后的排队视图照旧 */
  const retractForEdit = useCallback(
    async (item: QueueItemView, options?: { confirmedReplace?: boolean }) => {
      if (queueItemNeedsReview(item)) {
        setRecallConfirmItem(null);
        return;
      }
      if (busy) return;
      const capturedSid = session.id;
      const capturedDraftVersion = draftVersionRef.current;
      await retractWithOutcome(item.id, item.position, item.content, () => {
        const restoredText = stripMobileSignature(item.content).slice(0, MAX_SEND_CHARS);
        if (
          (!options?.confirmedReplace && textRef.current.length > 0) ||
          draftVersionRef.current !== capturedDraftVersion
        ) {
          setPendingEdits((current) => [
            ...current,
            {
              sessionId: capturedSid,
              actionId: `legacy-queue-${item.id}`,
              text: restoredText,
              sourceDraftRevision: capturedDraftVersion,
              queueOnly: true,
            },
          ]);
          return;
        }
        // Q2：「修改」回填 = 草稿被整体替换（版本前移）
        draftVersionRef.current += 1;
        restoredEditRef.current = { itemId: item.id, text: restoredText };
        setText(restoredText);
        // 用户确认替换整个草稿后，旧附件才随草稿一起替换；队列正文中的
        // 附件标记仍指向原落盘文件。与发送成功的批次清理不是同一语义。
        // C07：被替换批次里仍在途的上传只撤销**这些条目自己**的 XHR——迟到的
        // 旧回执由此落到已取消分支，不会写回新草稿，也不会继续白传。
        uploadOwnerRef.current += 1;
        for (const controller of uploadCtrlsRef.current.values()) controller.abort();
        uploadCtrlsRef.current.clear();
        setAttachments([]);
        setQueueOnlyNext(true);
        setReceipt(null);
        inputRef.current?.focus();
      });
    },
    [
      busy,
      retractWithOutcome,
      setText,
      setAttachments,
      setQueueOnlyNext,
      setPendingEdits,
      session.id,
    ]
  );

  const handleEdit = useCallback(
    (item: QueueItemView) => {
      if (queueItemNeedsReview(item)) return;
      if (busy || attachmentsReadOnly) return;
      if (text.trim() !== "" || attachments.length > 0) {
        // 先保护现场：用户确认替换之前，撤回请求与本地改写都为零。
        setRecallConfirmItem(item);
        return;
      }
      void retractForEdit(item);
    },
    [busy, text, attachments.length, retractForEdit, attachmentsReadOnly]
  );

  // 附件上传（2026-09-20）：逐个上传 → chips 状态机（uploading → ready/failed）。
  // 404 no_cwd 一次即置 noCwd（会话无项目目录，+ 钮禁用——与 R5 禁用口径同源）；
  // 403 设备失效抛 ApiError(403, "设备已失效…") → failed chip（Board 侧另有 403
  // 全局判废通道，此处不重复处理）
  const nqLocalPathAttachments =
    isNativeQueueRoute(sendInfo) &&
    sendInfo?.textOnly === false &&
    sendInfo?.attachmentReferenceMode === "local_path";
  const attachmentUnavailable =
    !nqLocalPathAttachments &&
    (sendInfo?.attachmentUnavailableReasonCode === "DSH_ATTACHMENT_MACOS_UNSAFE" ||
      sendInfo?.textOnly === true ||
      isNativeQueueRoute(sendInfo));
  const attachmentUnavailableCopy = (() => {
    if (!attachmentUnavailable) return null;
    if (sendInfo?.textOnly === true || isNativeQueueRoute(sendInfo)) {
      return i18n.t("mobile.uiaTextOnly");
    }
    return i18n.t("errors.dshAttachmentMacosUnsafe");
  })();
  const uploadOnly = sendInfo?.attachmentUploadOnly === true;
  const canLocalPathPreUpload =
    sendInfo?.codexWindowsText?.environment === "ordinary_native" &&
    sendInfo?.attachmentReferenceMode === "local_path" &&
    sendInfo?.reasonCode !== "nq_device_not_approved";
  const canUpload =
    (injectable || uploadOnly || canLocalPathPreUpload) && !noCwd && !attachmentUnavailable;
  const addFiles = useCallback(
    async (files: File[]) => {
      if (busy || attachmentsReadOnly) return;
      // C11：浏览器附件偏好关闭 = 任何入口（+ / 粘贴 / 文件选择）都不新增附件。
      // 已有批次与在途上传不动（关闭开关不清理历史）。
      if (!attachmentsEnabled || !canUpload) return;
      // F05 修复轮 2：整批上传冻结配对代际；换主机后不再上传后续附件、不写回执
      const pairingEpochAtStart = currentPairingEpoch();
      const uploadOwner = uploadOwnerRef.current;
      const targetGeneration = targetGenerationRef.current;
      const uploadIsCurrent = () =>
        targetGenerationRef.current === targetGeneration &&
        uploadOwnerRef.current === uploadOwner &&
        isPairingEpochCurrent(pairingEpochAtStart);
      const batchUploadOnly = uploadOnly;
      for (const f of files) {
        if (!uploadIsCurrent()) return;

        const id = newAttachmentId();
        const isImage = isImageFile(f);
        setAttachments((prev) => [
          ...prev,
          {
            id,
            name: f.name || (isImage ? i18n.t("mobile.composer.pastedImageName") : "file"),
            mime: attachmentMime(f),
            isImage,
            status: "uploading",
            uploadOnly: batchUploadOnly,
          },
        ]);
        // AbortController：上传中可取消（× 移除 = 中断上传 + 移除 chip）——
        // 大文件（视频）上传耗时长，不可取消会被迫干等（2026-09-20 用户实测）
        const ctrl = new AbortController();
        uploadCtrlsRef.current.set(id, ctrl);
        try {
          // §C5 上行进度：onProgress 是 uploadAttachment 的**第 4 参**（第 3 参是
          // 既有 signal）。进度落 chip：已传字节 + 百分比（有 total 才有）+ 预估剩余
          // **C04 / C-1**：附件落盘目标 =（冻结主机, 工具, 会话）。gated 端点在
          // 任何落盘之前核对这三项；缺身份时本地就拒绝（HostNotConfirmedError），
          // 绝不发只有 session_id 的写请求。身份取本组件已持有的冻结值——不在回执
          // 时重读可变缓存（那会在换主机后落到另一台主机）。
          const frozenUploadTarget = expectedHostId
            ? resolveSessionTargetIdentity(
                { expectedHostId, agentType: session.agentType ?? "" },
                session.id
              )
            : resolveSessionTargetIdentity(undefined, session.id, {
                fixedAgentType: session.agentType,
              });
          const res = await uploadAttachment(session.id, f, {
            signal: ctrl.signal,
            context: batchUploadOnly
              ? { route: "codex_desktop_staging" }
              : session.dshInstanceId
                ? { instanceId: session.dshInstanceId }
                : undefined,
            onProgress: (loaded, total) => {
              if (!uploadIsCurrent()) return;
              const atMs = Date.now();
              const first = uploadFirstSampleRef.current.get(id) ?? { loaded, atMs };
              uploadFirstSampleRef.current.set(id, first);
              setAttachments((prev) =>
                prev.map((a) =>
                  a.id === id
                    ? {
                        ...a,
                        loaded,
                        total: total > 0 ? total : null, // 事件报 0 = 未知，不编百分比
                        rateBps: transferRateBps(first, { loaded, atMs }),
                      }
                    : a
                )
              );
            },
            identity: frozenUploadTarget,
          });
          uploadFirstSampleRef.current.delete(id);
          // 换主机后：本次上传已是旧配对残影，不写 chip、不再进入下一轮
          if (!uploadIsCurrent()) return;
          if (res === null) throw new ApiError(403, i18n.t("mobile.composer.deviceInvalid"));
          setAttachments((prev) =>
            prev.map((a) =>
              a.id === id
                ? {
                    ...a,
                    status: "ready",
                    path: res.path,
                    attachmentId: res.attachmentId,
                    excludeWarning: res.excludeWarning,
                  }
                : a
            )
          );
        } catch (e) {
          uploadFirstSampleRef.current.delete(id);
          if (!uploadIsCurrent()) return;
          if (ctrl.signal.aborted) {
            // 用户取消或目标切换中断：chip 已随 removeAttachment/目标复位移除，
            // 静默收尾；旧目标不得再写新目标附件区。
            setAttachments((prev) => prev.filter((a) => a.id !== id));
            continue;
          }

          const isNoCwd = e instanceof ApiError && e.status === 404 && e.message === "no_cwd";
          if (isNoCwd) setNoCwd(true);
          const reason =
            e instanceof ApiError && isNoCwd
              ? i18n.t("mobile.composer.noCwdShort")
              : formatInvokeError(e instanceof ApiError ? e.message : String(e), i18n.t);
          setAttachments((prev) =>
            prev.map((a) => (a.id === id ? { ...a, status: "failed", error: reason } : a))
          );
        } finally {
          uploadCtrlsRef.current.delete(id);
        }
      }
    },
    [
      session.id,
      session.dshInstanceId,
      session.agentType,
      expectedHostId,
      busy,
      attachmentsEnabled,
      attachmentsReadOnly,
      attachmentUnavailable,
      canUpload,
      uploadOnly,
      setAttachments,
    ]
  );

  const removeAttachment = useCallback(
    (id: string) => {
      if (busy || attachmentsReadOnly) return;

      // 上传中移除 = 取消：中断在途传输（XHR abort），防止白传到底（2026-09-20 用户反馈）
      uploadCtrlsRef.current.get(id)?.abort();
      uploadCtrlsRef.current.delete(id);
      uploadFirstSampleRef.current.delete(id);
      setAttachments((prev) => prev.filter((a) => a.id !== id));
    },
    [busy, attachmentsReadOnly, setAttachments]
  );

  /** 粘贴图片（2026-09-20）：clipboard 里的图片文件走同上传链路（桌面浏览器粘贴
   *  最顺；移动端以 + 钮文件选择为主）。非图片粘贴放行默认文本行为 */
  const handlePaste = useCallback(
    (e: ReactClipboardEvent<HTMLTextAreaElement>) => {
      const images = Array.from(e.clipboardData?.files ?? []).filter((f) =>
        f.type.startsWith("image/")
      );
      if (images.length === 0) return;
      e.preventDefault();
      void addFiles(images);
    },
    [addFiles]
  );

  // OpenCode 默认保留原生连接与错误入口；旧流程仍等待 send-info。

  // 任务 9：原生路由 → 输入区整体换成原生交互区（旧终端写链在这条路由上已不可用：
  // 服务端对 send/approve/question-answer/mode-switch 一律 409）。原生面板自己负责
  // 上传、草稿、恢复锚与只读核对；本组件不再渲染任何旧发送/队列控件。
  /** 本渲染所属的目标代际：原生面板的回调可能在目标切换的过渡帧里迟到触发；
   *  调用时以权威 ref 比对，旧面板事件不得改写新目标的退回事实/路由信号/快照。 */
  const hasDraft = text.trim().length > 0 || attachments.length > 0;
  const claudeTerminal = session.agentType === "claude" && session.form !== "app";
  const claudeTerminalRunning = claudeTerminal && sessionRunning;
  const claudeStop = useClaudeStop(
    session.id,
    expectedHostId,
    claudeTerminalRunning &&
      session.form === "cli" &&
      !turnControl &&
      infoReady &&
      sendInfo &&
      !nativeRoute
      ? session.pid
      : undefined,
    !hasDraft
  );
  const renderTargetGeneration = targetGenerationRef.current;
  if (nativeRoute) {
    return (
      <OpenCodeNativePanel
        // 完整目标身份参与 key：同 SID 换工具/实例/窗口 = 不同目标，原生面板的
        // 在途 view/清单/候选/预览 token 与回调一律随旧实例卸载作废，不得跨目标沿用。
        key={`opencode-native-${targetIdentity}`}
        sessionId={session.id}
        expectedHostId={expectedHostId}
        windowIdentity={session.windowIdentity}
        initialReadActionList={
          sendInfoScope === currentSendInfoScope
            ? sendInfo?.readCapabilities?.readActionList
            : undefined
        }
        initialReselect={
          sendInfoScope === currentSendInfoScope ? sendInfo?.readCapabilities?.reselect : undefined
        }
        initialConfirmUnknown={
          sendInfoScope === currentSendInfoScope
            ? sendInfo?.readCapabilities?.confirmUnknown
            : undefined
        }
        initialBindingToken={
          reentryBinding?.targetIdentity === targetIdentity ? reentryBinding.token : null
        }
        initialRouteVersion={
          reentryBinding?.targetIdentity === targetIdentity
            ? reentryBinding.routeVersion
            : undefined
        }
        conversationTarget={conversationTarget}
        onSnapshot={(view) => {
          if (targetGenerationRef.current !== renderTargetGeneration) return;
          onNativeSnapshot?.(view);
        }}
        showConversation={showConversation}
        processFold={nativeProcessFold}
        attachmentsEnabled={attachmentsEnabled}
        // 候选形态没有「已归原生」的说明句（后端只在已归时才给）
        allowLegacy={!nativeOnly && !windowsReadOnly}
        routeReason={nativeCandidate ? null : (sendInfo?.interactionRouteReason ?? null)}
        onRouteChanged={({ abandoned, bindingToken, routeVersion }) => {
          if (targetGenerationRef.current !== renderTargetGeneration) return;
          setReentryBinding({ targetIdentity, token: bindingToken, routeVersion });
          setRouteFallback({
            sessionId: session.id,
            kind: "returned",
            code: null,
            reason: null,
            abandoned,
          });
          setRouteReloadTick((t) => t + 1);
        }}
        onDeclined={(info: NativeDeclineInfo) => {
          if (targetGenerationRef.current !== renderTargetGeneration) return;
          if (nativeOnly || windowsReadOnly) return;
          // 认领被拒 / 不可恢复错误：**立刻**退回旧输入区（路由从未被认领，
          // 旧写入口本来就不会 409，所以旧发送立刻可用）
          setRouteFallback({
            sessionId: session.id,
            kind: "declined",
            code: info.code,
            reason: info.reason,
            abandoned: 0,
          });
          // 评审 R-2：如果是「已被显式交回」被拒（多设备场景），必须重拉 send-info，
          // 让 routeState 变成 draining —— 否则本端不知道这是退回态，也就没有重入口。
          if (info.code === "returned_to_legacy") {
            setRouteReloadTick((t) => t + 1);
          }
        }}
      />
    );
  }

  const dshReceiptCards = dshReceipts.actions
    .filter((item) => !item.awaitingPost && !item.hidden)
    .map((item) => (
      <DshSendReceipt
        key={`${dshReceipts.key}:${item.receipt.actionId}`}
        item={item}
        sessionId={session.id}
        instanceId={session.dshInstanceId}
        update={dshReceipts.update}
      />
    ));
  // 发送能力不可用时仍展示本配对已确认的工作区终态。
  if (!infoReady || sendInfo === null) {
    if (dshRunning)
      return (
        <>
          {dshReceiptCards}
          <ComposerPrimaryAction
            action={{ kind: "stop", enabled: dshTurnControl.ready }}
            onSend={() => {}}
            onStop={() => void dshTurnControl.stop()}
            testId="dsh-composer-stop"
            stopBusy={dshTurnControl.phase === "stopping"}
            stopLabel={i18n.t("mobile.dshQuestions.stopTurn")}
          />
        </>
      );
    if (
      (!allowLocalDraft && session.agentType !== "codex") ||
      sendInfoInvalidEpoch === currentPairingEpoch() ||
      Boolean(sendOutcome?.terminal)
    ) {
      if (!sendOutcome?.terminal || !isPairingEpochCurrent(sendOutcome.pairingEpoch))
        return dshReceiptCards.length ? dshReceiptCards : null;
      return (
        <span
          data-testid={
            sendOutcome.terminal === "accepted"
              ? "send-receipt-codex-accepted"
              : sendOutcome.terminal === "rejected"
                ? "send-receipt-codex-failed"
                : "send-receipt-codex-cancelled"
          }
        >
          {i18n.t(
            sendOutcome.terminal === "accepted"
              ? "mobile.codex.composer.codexQueueAccepted"
              : sendOutcome.terminal === "rejected"
                ? "mobile.codex.composer.codexQueueRejected"
                : "mobile.codex.composer.codexQueueCancelled"
          )}
        </span>
      );
    }
  }

  /** B2.4 Important 4：同一草稿的 submitted 待核对期间禁用发送（防隐式重发）；
   *  用户编辑后版本前移（旧横幅已消退）→ 自动放行。 */
  const submittedSameDraft = pendingSubmissions.some(
    (pending) =>
      (draftVersion ?? renderDraftVersion) === pending.draftVersion &&
      pending.fingerprint === draftFingerprint
  );
  const canSend =
    injectable &&
    !untrackedSend &&
    !sending &&
    !busy &&
    !submittedSameDraft &&
    !unknownSameDraft &&
    !attachmentsReadOnly &&
    // UI-3：问答待答时普通 composer 不是作答入口——禁用发送，零问答/正文 POST。
    cardPresence !== "questionFreeText" &&
    text.trim().length > 0 &&
    !attachments.some((a) => !a.uploadOnly && a.status === "uploading");

  // ===== T05/T11：composer 主按钮按状态切换（spec §5 状态表 / §8.2 D24）=====
  // - 「模型回合运行中」（控制器的新鲜投影事实）与「HTTP 投递中」（sending）是
  //   **两个状态**：主位的可用性只看回合运行态 + canStop + 既有发送闸，**绝不看
  //   sending/busy 决定 kind**（sending/busy 已包含在 canSend 内，只影响发送位）；
  // - 运行中 + 无文字且无附件 + 有可确认停止目标 → 主位 = 终止（`composer-stop`）；
  // - 运行中 + 有文字或附件 → 主位 = 发送（沿用既有提交规则）；**附件也算草稿**，
  //   有附件时绝不因文字为空回落到终止；已有草稿时另在紧凑入口
  //   （`composer-stop-compact`）保留停止；
  // - 空闲/无内容 → 既有发送主位及其禁用规则不变；
  // - 断链/目标不明/能力不足（turnRunning 但 canStop=false）→ 本来源（通用终端）
  //   的终止能力尚未按 D24 逐来源核验（T13-T 负责取证），故保留旧降级：主位回落
  //   禁用的发送，并在就近短状态（`composer-stop-unavailable`）说明原因。T13-T
  //   核验通过后应移除该降级，直接使用共享真值表的「禁用的终止主位」。
  // Claude CLI 空稿时仅凭当前进程的有效预检令牌启用停止。
  const turnRunning = turnControl?.turnRunning === true;
  const stopReady = turnControl?.canStop === true && turnRunning;
  // 运行中只允许复核空闲后投递的通道，不向用户承诺可以打断。
  const recheckOnly =
    sessionRunning &&
    session.form === "cli" &&
    !turnControl &&
    (session.agentType === "kimi" ||
      session.agentType === "codex" ||
      (claudeTerminal && currentHostPlatform(expectedHostId) === "macos"));
  const derivedPrimary = derivePrimaryAction({
    running: turnRunning || claudeTerminalRunning,
    hasDraft,
    canSend,
    // stopping 期间主位仍是终止语义，但按钮禁用（禁止双发破坏性指令）
    canStop: (stopReady && turnControl?.stopping !== true) || claudeStop.phase === "ready",
  });
  const primaryAction: PrimaryActionResult =
    turnRunning && !stopReady && !hasDraft
      ? { kind: "send", enabled: false, reason: "stop_unavailable" }
      : derivedPrimary;

  /** 停止（用户点击才发起；控制器内部冻结点击时刻目标 + 多入口互斥）。
   *  普通函数而非 useCallback：组件在 send-info 就绪前有提前返回，此处理必须在
   *  返回之后（hook 数量恒定纪律）；它只读 prop，无需引用稳定。 */
  const scheduleTransitionRefresh = () => {
    if (transitionRefreshTimerRef.current !== null) {
      clearTimeout(transitionRefreshTimerRef.current);
    }
    transitionRefreshTimerRef.current = setTimeout(() => {
      transitionRefreshTimerRef.current = null;
      onQueueChanged?.();
      setLocalSendInfoTick((t) => t + 1);
    }, 800);
  };
  const handleStopTurn = () => {
    if (turnControl?.openStopConfirmation) {
      turnControl.openStopConfirmation();
      return;
    }
    if (turnControl) {
      void turnControl.stop().then(() => {
        onQueueChanged?.();
        setLocalSendInfoTick((t) => t + 1);
        scheduleTransitionRefresh();
      });
    } else {
      void claudeStop.stop();
    }
  };
  const handleContinueTurn = () => {
    if (!turnControl) return;
    void turnControl.continueTurn().then(() => {
      onQueueChanged?.();
      setLocalSendInfoTick((t) => t + 1);
      scheduleTransitionRefresh();
    });
  };
  const fallbackNoticeText = fallenBack ? fallbackNotice(routeFallback) : null;

  /** 评审 R-2：显式重新进入原生。成功 → 清掉本页的退回事实并重拉 send-info；
   *  失败 → 只改本地提示（服务端零变更，旧路径照常可用）。 */
  const checkReentry = async (epoch: number): Promise<void> => {
    const request = reentryRequestRef.current;
    if (!request) return;
    const receipt = await readOpenCodeReselectReceipt(
      session.id,
      request.requestId,
      request.windowIdentity
    ).catch(() => null);
    if (reentryEpochRef.current !== epoch || reentryRequestRef.current !== request) return;
    if (receipt?.state === "not_applied" || (receipt?.state === "committed" && !receipt.current)) {
      reentryRequestRef.current = null;
      setReentry("failed");
      return;
    }
    if (receipt?.state !== "committed" || receipt.bindingToken !== request.bindingToken) {
      setReentry("unconfirmed");
      return;
    }
    setReentryBinding({
      targetIdentity,
      token: receipt.bindingToken,
      routeVersion: receipt.routeVersion,
    });
    reentryRequestRef.current = null;
    setRouteFallback(null);
    setReentry("idle");
    setRouteReloadTick((tick) => tick + 1);
  };

  const reenterNative = async (): Promise<void> => {
    if (reentryBusyRef.current) return;
    reentryBusyRef.current = true;
    const epoch = reentryEpochRef.current;
    let remembered = reentryBinding?.targetIdentity === targetIdentity ? reentryBinding : null;
    setReentry("pending");
    try {
      if (reentryRequestRef.current) {
        await checkReentry(epoch);
        return;
      }
      if (!remembered) {
        // 刷新/他端交回后本地没有旧绑定与版本：先只读恢复 draining 路由行状态。
        // 已显式退回的会话不会被 view 重新认领（评审 R-2），返回的绑定/版本即路由行现状。
        const view = await fetchOpenCodeView(
          session.id,
          undefined,
          undefined,
          session.windowIdentity
        );
        if (reentryEpochRef.current !== epoch) return;
        if (
          view.routeReasonCode === "returned_to_legacy" &&
          typeof view.bindingToken === "string" &&
          view.bindingToken &&
          typeof view.routeVersion === "number" &&
          Number.isSafeInteger(view.routeVersion) &&
          view.routeVersion >= 1
        ) {
          remembered = {
            targetIdentity,
            token: view.bindingToken,
            routeVersion: view.routeVersion,
          };
        }
      }
      // 先预览固定候选（只读、零副作用），用户确认的就是这个 previewToken；
      // 服务端在提交点复核候选未变（B→C 拒绝零变更）。
      const preview = await previewOpenCodeCandidate(session.id, undefined, session.windowIdentity);
      if (reentryEpochRef.current !== epoch) return;
      if (
        !window.confirm(
          i18n.t("mobile.openCodeNative.route.reenterConfirmTarget", {
            directory: preview.candidate.directory,
            service: preview.candidate.serviceId,
            pid: preview.candidate.pid,
          })
        )
      ) {
        setReentry("idle");
        return;
      }
      if (reentryEpochRef.current !== epoch) return;
      const requestId = newOpenCodeCreateRequestId();
      reentryRequestRef.current = {
        requestId,
        bindingToken: preview.candidate.bindingToken,
        windowIdentity: session.windowIdentity,
      };
      await enterOpenCodeNative(
        session.id,
        preview.previousRoute === undefined
          ? (remembered?.token ?? null)
          : (preview.previousRoute?.bindingToken ?? null),
        preview.previousRoute === undefined
          ? (remembered?.routeVersion ?? null)
          : (preview.previousRoute?.routeVersion ?? null),
        preview.previewToken,
        undefined,
        OPENCODE_RESELECT_POST_TIMEOUT_MS,
        requestId,
        reentryRequestRef.current.windowIdentity
      );
      if (reentryEpochRef.current === epoch) await checkReentry(epoch);
    } catch (e) {
      if (reentryEpochRef.current !== epoch) return;
      if (
        reentryRequestRef.current &&
        (!(e instanceof ApiError) ||
          e.status === null ||
          e.status >= 500 ||
          [OC_RESPONSE_INVALID_MARKER, "OC_STORE_FAILED"].includes(String(e.data?.reasonCode)))
      ) {
        setReentry("unconfirmed");
        await checkReentry(epoch);
      } else {
        reentryRequestRef.current = null;
        setReentry("failed");
      }
    } finally {
      if (reentryEpochRef.current === epoch) reentryBusyRef.current = false;
    }
  };

  /** 单回执槽（T4 复评 M3 语义对齐）——作为共享输入状态区的一个条目呈现。 */
  const deliveryReceipt =
    receipt !== null && receipt.kind !== "queued" && receipt.kind !== "codexUnknown" ? (
      <div className="mb-2 flex flex-wrap items-center gap-2">
        {receipt.kind === "unknown" && (
          <span data-testid="send-receipt-unknown" className="text-xs text-[var(--status-warn)]">
            {i18n.t(receipt.message)}
          </span>
        )}
        {receipt.kind === "desktopAx" && (
          <span
            data-testid="send-receipt-desktop-ax"
            data-variant={receipt.variant}
            data-reason={receipt.reasonCode ?? ""}
            className={
              receipt.variant === "delivered"
                ? "rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
                : receipt.variant === "touchedNotSubmitted" || receipt.variant === "maybeSubmitted"
                  ? "rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
                  : "rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
            }
          >
            {desktopAxCopy(receipt.variant, receipt.reasonCode)}
            {receipt.variant !== "delivered" && receipt.desktopViewMayHaveChanged
              ? ` ${i18n.t("mobile.codex.adapt.desktopViewMayHaveChanged")}`
              : null}
          </span>
        )}
        {receipt.kind === "delivered" && (
          <span
            data-testid="send-receipt-delivered"
            className="rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
          >
            {i18n.t("mobile.composer.delivered")}
          </span>
        )}
        {receipt.kind === "delivered" && receipt.releaseWarning && (
          // 独立警告：**已送达**，只是终端控制台复位失败。不得出现「可重试」。
          <span
            data-testid="send-receipt-release-warning"
            className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
          >
            {i18n.t("mobile.composer.releaseWarning")}
          </span>
        )}
        {receipt.kind === "submitted" && receipt.releaseWarning && (
          // 未确认态用**另一套**文案：明确「尚未确认送达」，同样提示勿重复发送。
          <span
            data-testid="send-receipt-release-warning-unconfirmed"
            className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
          >
            {i18n.t("mobile.composer.releaseWarningUnconfirmed")}
          </span>
        )}
        {receipt.kind === "submitted" && (
          // D7/T3 中性回执（非确认成功亦非失败）：**已尝试投递、尚未确认送达**
          // （修复轮 2 Minor：不承诺 agent 空闲后处理——macOS 无屏读 / 基线
          // 不可用时同样落此态）。配色与 gone 同族（中性 slate）。
          <span
            data-testid="send-receipt-submitted"
            data-pending-count={pendingSubmissions.length}
            className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
          >
            {i18n.t("mobile.composer.submitted")}
            {receipt.note === "ambiguous" && (
              <span data-testid="send-receipt-ambiguous" className="ml-1">
                {i18n.t("mobile.composer.submittedAmbiguous")}
              </span>
            )}
          </span>
        )}
        {receipt.kind === "desktopNativeQueue" && (
          <>
            <span
              role="status"
              data-testid="send-receipt-desktop-native-queue"
              data-variant={receipt.variant}
              data-reason={receipt.reasonCode ?? ""}
              className={
                receipt.variant === "replied"
                  ? "rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
                  : receipt.variant === "unknown"
                    ? "rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
                    : receipt.variant === "not_sent"
                      ? "rounded-full bg-rose-500/10 px-2 py-0.5 text-xs text-rose-700 dark:bg-rose-400/10 dark:text-rose-400"
                      : "rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
              }
            >
              {i18n.t(`mobile.codex.composer.desktopNativeQueue_${receipt.variant}`)}
              {nativeQueueReasonCopy(receipt.reasonCode)
                ? ` ${nativeQueueReasonCopy(receipt.reasonCode)}`
                : null}
            </span>
            {(receipt.variant === "pending" ||
              receipt.variant === "queued" ||
              receipt.variant === "observed") && (
              <button
                type="button"
                data-testid="send-receipt-desktop-native-queue-check"
                onClick={checkNativeQueueOnce}
                disabled={sending || busy || nqChecking}
                aria-busy={nqChecking}
                className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)] disabled:opacity-40"
              >
                {i18n.t("mobile.codex.composer.desktopNativeQueue_check")}
              </button>
            )}
            {receipt.variant === "unknown" && (
              <button
                type="button"
                data-testid="send-receipt-desktop-native-queue-check"
                onClick={checkNativeQueueOnce}
                disabled={sending || busy || nqChecking}
                aria-busy={nqChecking}
                className="rounded-full bg-amber-500/15 px-2 py-0.5 text-xs text-amber-800 disabled:opacity-40 dark:bg-amber-400/15 dark:text-amber-300"
              >
                {i18n.t("mobile.codex.composer.desktopNativeQueue_checkReadOnly")}
              </button>
            )}
          </>
        )}
        {receipt.kind === "failed" && (
          <span
            data-testid="send-receipt-failed"
            className="rounded-full bg-rose-500/10 px-2 py-0.5 text-xs text-rose-700 dark:bg-rose-400/10 dark:text-rose-400"
          >
            {receipt.writtenStage
              ? `${i18n.t(`mobile.composer.writtenStage.${receipt.writtenStage}`)}；${receipt.error}`
              : i18n.t("mobile.composer.sendFailedRetry", { error: receipt.error })}
          </span>
        )}
        {receipt.kind === "failed" && receipt.releaseWarning && (
          <span
            data-testid="send-receipt-release-warning-failed"
            className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
          >
            {i18n.t("mobile.composer.releaseWarningUnconfirmed")}
          </span>
        )}
        {receipt.kind === "gone" && (
          // 中性收敛（评审裁决）：条目经复核确认已离开队列——大概率已送达，
          // 不标失败红色、不带「（可重试）」，防重复注入。
          // message 存 i18n 键（M5），渲染期现取——语言切换后旧回执也跟随
          <span
            data-testid="send-receipt-gone"
            className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
          >
            {i18n.t(receipt.message)}
          </span>
        )}
        {receipt.kind === "blocked" && (
          // 丁T3 接入②：分流拦截（非失败——无注入尝试、无「可重试」语义）。
          // 配色同 gone（中性 slate）：红 chip 会暗示「操作出错」，而这是**安全
          // 侧的正确行为**（终端在等对话框，此刻直发会误触选项）。
          // message 存 i18n 键（M5），渲染期现取
          <span
            data-testid="send-receipt-blocked"
            className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
          >
            {i18n.t(receipt.message)}
          </span>
        )}
        {receipt.kind === "unavailable" && (
          // F03：插队未执行（未证实原回合已停/目标变化）——中性 amber，不是
          // failed（无「可重试」失败语义），也不是 delivered/submitted（绝不能
          // 显示「已发送」）。原因码渲染期映 i18n；队列行保留在下方列表。
          <span
            data-testid="send-receipt-unavailable"
            data-reason={receipt.reason}
            className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-800 dark:bg-amber-400/10 dark:text-amber-300"
          >
            {jumpUnavailableCopy(receipt.reason)}
          </span>
        )}
        {receipt.kind === "codex" && receipt.receipt.delivery === "accepted" && (
          // 已受理 ≠ Turn 完成（终态以投影为准）——措辞只说「正在执行」，
          // 绝不写「已完成/已送达」（设计 §11.1）
          <span
            data-testid="send-receipt-codex-accepted"
            className="rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
          >
            {receipt.resumed
              ? i18n.t("mobile.codex.composer.recoveryResumed", {
                  short: receipt.receipt.actionId.slice(0, 8),
                })
              : i18n.t("mobile.codex.composer.codexAccepted")}
          </span>
        )}
        {receipt.kind === "codex" && receipt.retriedFrom && (
          // S5：重试关联——新动作由「明确未送达后的重试」创建（安全引用，前 8 位）
          <span data-testid="codex-retried-from" className="w-full text-[10px] text-[var(--mut)]">
            {i18n.t("mobile.codex.composer.retriedFrom", {
              short: receipt.retriedFrom.slice(0, 8),
            })}
          </span>
        )}
        {receipt.kind === "codex" &&
          (receipt.receipt.delivery === "not_sent" || receipt.receipt.delivery === "rejected") && (
            <>
              <span
                data-testid="send-receipt-codex-failed"
                className="rounded-full bg-rose-500/10 px-2 py-0.5 text-xs text-rose-700 dark:bg-rose-400/10 dark:text-rose-400"
              >
                {/* S2 理由码专属文案（词表内）优先；词表外回落 {{reason}} 模板 */}
                {notSentReasonCopy(receipt.receipt.reasonCode) ??
                  i18n.t("mobile.codex.composer.codexNotDelivered", {
                    reason: receipt.receipt.reasonCode ?? receipt.receipt.delivery,
                  })}
              </span>
              {/* 明确未送达（§5.2）：保留草稿（在输入框），重试 = 新动作 + 关联展示；
                报告问题 = 统一安全引用入口。queue_paused 的重试预期再得同一拒绝
                ——先在上方二选一条处理队列选择。 */}
              <button
                type="button"
                data-testid="codex-retry-notsent"
                disabled={sending || busy}
                onClick={() => retryNotSent(receipt.receipt.actionId)}
                className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-xs text-emerald-800 disabled:opacity-40 dark:bg-emerald-400/15 dark:text-emerald-300"
              >
                {i18n.t("mobile.codex.composer.codexRetry")}
              </button>
              <button
                type="button"
                data-testid="codex-report-notsent"
                onClick={() =>
                  handleReportIssue(receipt.receipt.reasonCode, receipt.receipt.actionId)
                }
                className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)]"
              >
                {i18n.t("reportIssue.button")}
              </button>
            </>
          )}
        {receipt.kind === "codexUntracked" && (
          <span
            data-testid="send-receipt-codex-untracked"
            className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
          >
            {i18n.t("mobile.codex.composer.codexUntracked")}
          </span>
        )}
        {receipt.kind === "codexQueueTerminal" && (
          <span
            data-testid={
              receipt.terminal === "accepted"
                ? "send-receipt-codex-accepted"
                : receipt.terminal === "rejected"
                  ? "send-receipt-codex-failed"
                  : "send-receipt-codex-cancelled"
            }
            className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
          >
            {i18n.t(
              receipt.terminal === "accepted"
                ? "mobile.codex.composer.codexQueueAccepted"
                : receipt.terminal === "rejected"
                  ? "mobile.codex.composer.codexQueueRejected"
                  : "mobile.codex.composer.codexQueueCancelled"
            )}
          </span>
        )}
        {receipt.kind === "codexQueued" && (
          // 忙 Thread 留队——中性 chip（队列查看/撤回在 CodexQueuePanel）
          <>
            <span
              data-testid="send-receipt-codex-queued"
              className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
            >
              {receipt.position === null
                ? i18n.t("mobile.codex.composer.codexQueuePositionUnknown")
                : i18n.t("mobile.codex.composer.codexQueued", { position: receipt.position })}
            </span>
            {receipt.resumedFrom && (
              // W2：人工继续后继的父子关联（安全引用，前 8 位）
              <span
                data-testid="codex-queued-resumed-from"
                className="w-full text-[10px] text-[var(--mut)]"
              >
                {i18n.t("mobile.codex.composer.retriedFrom", {
                  short: receipt.resumedFrom.slice(0, 8),
                })}
              </span>
            )}
          </>
        )}
        {receipt.kind === "headless" && (
          <span
            data-testid="send-receipt-headless"
            data-status={receipt.status}
            className={
              receipt.status === "failed" || receipt.status === "cancelled"
                ? "rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
                : "rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
            }
          >
            {i18n.t(`mobile.codex.composer.headless_${receipt.status}`, {
              reason: receipt.reason ?? "",
            })}
          </span>
        )}
      </div>
    ) : null;

  /**
   * UI-3：共享输入状态区条目。未知/阻断优先（由组件统一排序），同内容跨来源
   * 只呈现一次；可能已写的未知回执放在最前，诊断类按需展开。
   */
  const statusEntries: (InputStatusEntry | null)[] = [
    sendSlotNotice !== null
      ? {
          dedupeKey: `send-slot:${sendSlotNotice}`,
          tone: "blocked" as const,
          content: (
            <p
              role="alert"
              data-testid="composer-send-slot-error"
              data-slot-error={sendSlotNotice}
              className="text-xs text-rose-600 dark:text-rose-400"
            >
              {i18n.t(
                sendSlotNotice === "storage_unavailable"
                  ? "mobile.zcodeControl.sendSlotStorageUnavailable"
                  : sendSlotNotice === "storage_quota"
                    ? "mobile.zcodeControl.sendSlotStorageQuota"
                    : sendSlotNotice === "storage_failed"
                      ? "mobile.zcodeControl.sendSlotStorageFailed"
                      : "mobile.zcodeControl.sendSlotBusy"
              )}
            </p>
          ),
        }
      : null,
    !injectable && sendInfo !== null && !(nqRoute && sendInfo.injectable)
      ? {
          dedupeKey: `send-disabled:${sendInfo.reasonCode ?? ""}:${sendInfo.reason ?? ""}`,
          tone: "blocked" as const,
          content: (
            <p
              data-testid="send-disabled-reason"
              data-reason-code={sendInfo.reasonCode ?? undefined}
              className="text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.composer.sendDisabledPrefix")}
              {sendDisabledCopy(sendInfo)}
            </p>
          ),
          // UI-3：原始 reason code 只进按需诊断，不再拼进面向用户的首行文案。
          detail: sendInfo.reasonCode
            ? i18n.t("mobile.composer.sendDisabledCode", { code: sendInfo.reasonCode })
            : undefined,
        }
      : null,
    injectable && cardPresence === "approve"
      ? {
          dedupeKey: "card-presence:approve",
          tone: "blocked" as const,
          content: (
            <p
              data-testid="composer-card-presence"
              data-presence={cardPresence}
              className="text-xs text-amber-700 dark:text-amber-400"
            >
              {i18n.t("mobile.composer.presenceApprove")}
            </p>
          ),
        }
      : null,
    injectable && cardPresence === "questionFreeText"
      ? {
          dedupeKey: "card-presence:questionFreeText",
          tone: "blocked" as const,
          content: (
            <p
              data-testid="composer-card-presence"
              data-presence={cardPresence}
              className="text-xs text-amber-700 dark:text-amber-400"
            >
              {i18n.t(QUESTION_REDIRECT_RECEIPT)}
            </p>
          ),
        }
      : null,
    sending
      ? {
          dedupeKey: "sending",
          tone: "info" as const,
          content: (
            <span
              data-testid="send-receipt-delivering"
              className="inline-flex flex-wrap items-center rounded-full bg-[var(--btnp)]/10 px-2 py-0.5 text-xs text-[var(--tx)]"
            >
              <span className="mr-1 inline-block h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--btnp)] align-middle" />
              {i18n.t("mobile.composer.delivering")}
              <span className="ml-1 text-[var(--mut)]">
                {i18n.t("mobile.composer.deliveringHint")}
              </span>
            </span>
          ),
        }
      : null,
    deliveryReceipt !== null
      ? {
          dedupeKey: `receipt:${receipt?.kind ?? ""}:${receipt?.kind === "codex" ? receipt.receipt.actionId : ""}`,
          tone:
            receipt !== null &&
            (receipt.kind === "failed" ||
              receipt.kind === "blocked" ||
              receipt.kind === "unavailable" ||
              receipt.kind === "codexUntracked" ||
              (receipt.kind === "codex" &&
                (receipt.receipt.delivery === "not_sent" ||
                  receipt.receipt.delivery === "rejected")))
              ? ("blocked" as const)
              : ("receipt" as const),
          content: deliveryReceipt,
        }
      : null,
    reportUnavailable
      ? {
          dedupeKey: "report-unavailable",
          tone: "diagnostic" as const,
          content: (
            <div data-testid="codex-report-unavailable" className="text-xs text-[var(--mut)]">
              <p>{i18n.t("reportIssue.unavailable")}</p>
            </div>
          ),
          detail: (
            <>
              <p>{i18n.t("reportIssue.unavailableHint")}</p>
              <button
                type="button"
                data-testid="codex-report-copy"
                onClick={() => {
                  void copyReportSummary();
                }}
                className="mt-1.5 rounded-full bg-[var(--cb)] px-2 py-0.5"
              >
                {i18n.t("reportIssue.copySummary")}
              </button>
            </>
          ),
        }
      : null,
    (turnControl?.turnRunning && !turnControl.canStop && !turnControl.openStopConfirmation) ||
    (claudeTerminalRunning &&
      !hasDraft &&
      (claudeStop.phase === "checking" || claudeStop.phase === "unavailable"))
      ? {
          dedupeKey: "stop-unavailable",
          tone: "blocked" as const,
          content: (
            <p data-testid="composer-stop-unavailable" className="text-[11px] text-[var(--mut)]">
              {claudeStop.hasTarget &&
              (claudeStop.phase === "checking" || claudeStop.phase === "unavailable")
                ? i18n.t(`mobile.composer.claudeStop.${claudeStop.phase}`)
                : i18n.t("mobile.composer.stopUnavailable")}
            </p>
          ),
        }
      : null,
    claudeStop.phase === "failed" ||
    claudeStop.phase === "unconfirmed" ||
    claudeStop.phase === "stopped"
      ? {
          dedupeKey: "claude-stop-result",
          tone: claudeStop.phase === "stopped" ? ("info" as const) : ("unknown" as const),
          content: <p role="status">{i18n.t(`mobile.composer.claudeStop.${claudeStop.phase}`)}</p>,
        }
      : null,
    turnControl?.result?.kind === "uncertain"
      ? {
          dedupeKey: "stop-uncertain",
          tone: "unknown" as const,
          content: (
            <p
              data-testid="composer-stop-uncertain"
              className="text-[11px] text-amber-700 dark:text-amber-400"
            >
              {i18n.t("mobile.codex.queue.interruptUncertain")}
            </p>
          ),
        }
      : null,
    turnControl?.result?.kind === "no_active_turn"
      ? {
          dedupeKey: "stop-no-turn",
          tone: "info" as const,
          content: (
            <p data-testid="composer-stop-no-turn" className="text-[11px] text-[var(--mut)]">
              {i18n.t("mobile.codex.queue.interruptNoTurn")}
            </p>
          ),
        }
      : null,
    turnControl?.result?.kind === "failed"
      ? {
          dedupeKey: "stop-failed",
          tone: "blocked" as const,
          content: (
            <p
              data-testid="composer-stop-failed"
              className="text-[11px] text-rose-700 dark:text-rose-400"
            >
              {i18n.t("mobile.codex.queue.interruptFailed", {
                message: turnControl.result.message,
              })}
            </p>
          ),
        }
      : null,
  ];

  return (
    <div
      data-testid="message-composer"
      className="shrink-0 border-t border-[var(--cb)] px-3 py-2"
      onDragOver={
        uploadOnly
          ? (e) => {
              if (Array.from(e.dataTransfer.types).includes("Files")) e.preventDefault();
            }
          : undefined
      }
      onDrop={
        uploadOnly
          ? (e) => {
              const files = Array.from(e.dataTransfer.files);
              if (files.length === 0) return;
              e.preventDefault();
              if (attachmentsEnabled && !attachmentsReadOnly && canUpload) void addFiles(files);
            }
          : undefined
      }
    >
      {/* 不可注入：同一处原因呈现（send-info 的 reason/reasonCode）。
          ZCode 会话不挂本组件（SessionDetail 路由到 ZcodeControlPanel），其只读原因
          面（配置/连接/离线）由面板就地申报。 */}
      {pendingEdit?.sessionId === session.id && (
        <div
          data-testid="composer-edit-choice"
          className="mb-2 flex flex-wrap items-center gap-2 text-xs"
        >
          <span>{i18n.t("mobile.codex.queue.editDraftConflict")}</span>
          <span
            data-testid="composer-edit-preview"
            className="max-w-full truncate text-[var(--tx)]"
          >
            {pendingEdit.text}
          </span>
          <button
            type="button"
            onClick={() => {
              draftVersionRef.current += 1;

              consumedActionIdsRef.current.add(pendingEdit.actionId);
              setText(pendingEdit.text);
              if (pendingEdit.queueOnly) setQueueOnlyNext(true);
              if (onEditDraftConsumed) onEditDraftConsumed(pendingEdit.actionId);
              else setPendingEdits((current) => current.filter((draft) => draft !== pendingEdit));
              inputRef.current?.focus();
            }}
          >
            {i18n.t("mobile.codex.queue.editDraftReplace")}
          </button>
          <button
            type="button"
            onClick={() => {
              draftVersionRef.current += 1;

              consumedActionIdsRef.current.add(pendingEdit.actionId);
              setText((current) =>
                current ? `${current}\n\n${pendingEdit.text}` : pendingEdit.text
              );
              if (pendingEdit.queueOnly) setQueueOnlyNext(true);
              if (onEditDraftConsumed) onEditDraftConsumed(pendingEdit.actionId);
              else setPendingEdits((current) => current.filter((draft) => draft !== pendingEdit));
              inputRef.current?.focus();
            }}
          >
            {i18n.t("mobile.codex.queue.editDraftAppend")}
          </button>
        </div>
      )}
      <InputStatusArea entries={statusEntries} testId="composer-status" />
      {!injectable && allowLocalDraft && (
        <p data-testid="composer-local-draft-note" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.composer.localDraftNote")}
        </p>
      )}
      {dshReceiptCards}
      {fallbackNoticeText !== null && (
        <p
          data-testid="native-route-fallback"
          className="mb-2 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300"
        >
          {fallbackNoticeText}
        </p>
      )}
      {/* 评审 R-2：该会话已被显式交回旧路径——重新进入必须由用户再点一次，
          绝不由刷新/换端自动撤销（旧输入区此时照常可用）。 */}
      {routeReturned && (
        <div
          data-testid="native-route-reenter"
          className="mb-2 flex flex-wrap items-center gap-2 rounded-lg bg-[var(--cb)]/40 px-3 py-2 text-xs text-[var(--mut)]"
        >
          <span>{i18n.t("mobile.openCodeNative.route.returnedHint")}</span>
          <button
            type="button"
            data-testid="native-route-reenter-button"
            disabled={reentry === "pending"}
            onClick={() => void reenterNative()}
            className="rounded-md border border-[var(--cb)] px-2 py-1 text-xs font-medium text-[var(--tx)] disabled:opacity-50"
          >
            {reentry === "pending"
              ? i18n.t("mobile.openCodeNative.route.reentering")
              : reentry === "unconfirmed"
                ? i18n.t("mobile.openCodeNative.reselectCheckRequest")
                : i18n.t("mobile.openCodeNative.route.reenter")}
          </button>
          {reentry === "failed" && (
            <span
              data-testid="native-route-reenter-failed"
              className="text-amber-700 dark:text-amber-300"
            >
              {i18n.t("mobile.openCodeNative.route.reenterFailed")}
            </span>
          )}
          {reentry === "unconfirmed" && (
            <span
              data-testid="native-route-reenter-unconfirmed"
              className="text-amber-700 dark:text-amber-300"
            >
              {i18n.t("mobile.openCodeNative.route.reenterUnconfirmed")}
            </span>
          )}
        </div>
      )}
      {dshTurnControl?.phase === "unknown" && (
        <p role="status" className="text-xs text-[var(--mut)]">
          {i18n.t("mobile.codex.queue.interruptUncertain")}
        </p>
      )}
      {dshTurnControl?.phase === "failed" && (
        <p role="status" className="text-xs text-[var(--mut)]">
          {claudeStop.hasTarget &&
          (claudeStop.phase === "checking" || claudeStop.phase === "unavailable")
            ? i18n.t(`mobile.composer.claudeStop.${claudeStop.phase}`)
            : i18n.t("mobile.composer.stopUnavailable")}
        </p>
      )}
      {attachmentUnavailableCopy && (
        <p id="composer-attachment-unavailable" className="text-xs text-[var(--mut)]">
          {attachmentUnavailableCopy}
        </p>
      )}
      {turnControl?.canContinue === true ? (
        <p
          data-testid="composer-paused-continue-note"
          role="status"
          className="text-xs text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.codex.composer.pausedContinueNote")}
        </p>
      ) : (
        (sendInfo?.codexWindowsText?.presentation === "native_queue_busy_local" ||
          sendInfo?.queueLocalOnly === true) && (
          <p
            data-testid="composer-nq-busy-local-note"
            role="status"
            className="text-xs text-[var(--mut)]"
          >
            {i18n.t("mobile.codex.composer.busyLocalQueueNote")}
          </p>
        )
      )}
      {/* C04（队列展示收纳）：codex 队列暂停的解释与恢复入口**只在队列区**
          （CodexQueuePanel）——composer 不再常驻暂停说明/恢复/「本条先发送」；
          发送后只保留简短入队回执。C05：暂停期发送**入队但不派发**（服务端回
          codex_queued），用户在队列区对它「先处理这条」/撤回，或恢复整队。 */}
      {/* 投递中 / 单回执 / 诊断 / 停止结果都由共享状态区统一呈现（上方）。 */}
      {/* 单回执槽（T4 复评 M3 语义对齐）：保留**最近一次队列操作**的终态——本端
          发送，或对任意行（含他端排队条目）的立即发送/修改/撤回：
          delivered/submitted/failed/gone。queued 态不再渲染 chip（由下方多列队
          列表取代），回执状态本身保留——乐观行即时反馈、失败对账与 3s 轮询仍以
          其驱动。codexUnknown 由待确认面板接管（下方独立块），不进状态区 */}
      {/* S5：发送结果待确认（第五分类）——面板接管（结束转圈后保留消息与原动作；
          检查是否送达 / 报告问题 / 人工继续三件风险；绝不普通重试） */}
      {activeTargetIdentity === targetIdentity &&
        receipt !== null &&
        receipt.kind === "codexUnknown" && (
          <div className="mb-2">
            {/* F7：按 actionId 键控重挂——新动作不继承旧动作的核对结论 / 确认臂 /
              busy 态；旧面板实例卸载后其核对 promise 的迟到 setState 一并作废 */}
            <CodexSendRecoveryPanel
              key={JSON.stringify([session.id, receipt.actionId])}
              sessionId={session.id}
              actionId={receipt.actionId}
              text={receipt.text}
              deadlineExceeded={receipt.deadline === true}
              initialReasonCode={receipt.reasonCode}
              resumedFrom={receipt.resumedFrom}
              disconnected={!m2WindowsTextQualified(sendInfo) && codexDisconnected}
              onRetryNewAction={retryNotSent}
              writeBlocked={attachmentsReadOnly}
              onReportIssue={(code) => handleReportIssue(code, receipt.actionId)}
              onSuccessorResolved={handleSuccessorResolved}
              onDeliveryConfirmed={handleDeliveryConfirmed}
            />
          </div>
        )}
      {/* S5：诊断服务未部署的如实出口由共享状态区按需展开（上方 diagnostic）。 */}
      {/* D8 多列队列表（验收问题 #6）：完整 /session-queue 渲染——逐条预览 + 位次 +
          立即发送/修改/撤回三钮（按条 id，不限本端发送的条目）；「排队中 第 N 位」
          chip 已由本列表取代。位次沿用 position=0 容忍口径（并发消费窗口值 →
          「排队中」不带数字）。
          D24（T13-T）：逐项状态只呈现**待发送**（/session-queue 只返回 pending 行；
          sent/failed/unknown 不在该接口契约内，如实收窄不伪造）。本列表没有任何
          定时器驱动的派发动作——3s 轮询只读 /session-queue；派发权只在服务端
          逐回合闸门（inject::queue::flush_one_auto），浏览器不擅自派发下一条。 */}
      {queueItems.length > 0 && (
        <div className="mb-2" data-testid="queue-list">
          <ul className="space-y-1">
            {queueItems.map((item) => {
              // R01 四态（后端口径）：pending 可自动派发；held 硬门保留；reserved
              // 派发占位中；unknown 可能已发送待人工核对。后两态都**不是**「待发送」，
              // 渲染时必须如实区分（否则用户会以为还能自动发）。
              const state =
                item.deliveryState === "unknown" ? "unknown" : (item.state ?? "pending");
              const terminal = state === "held" || state === "unknown";
              const reserved = state === "reserved";
              // F03 repair round 4 + R01：正文可能已发送但落账失败——禁止普通重试，
              // 只保留编辑/撤回（人工核对后新建）。sent_persist_failed 兼容历史
              // held_reason 落库形态；unknown 态一律禁普通 jump（结果未知更不该重发）。
              const sentPersistFailed =
                item.reason === "sent_persist_failed" || state === "unknown";
              // reserved：另一次派发在进行（或上次崩溃遗留）——后端会拒绝，前端
              // 先禁用按钮避免无意义往返。
              // reserved / unknown / sent_persist_failed：是否写出或 owner 未澄清，
              // 普通 jump/edit/retract 全部关闭，只允许只读核对。
              const reviewRequired = queueItemNeedsReview(item);
              const jumpDisabled = busy || sending || reviewRequired;
              return (
                <li
                  key={item.id}
                  data-testid={`queue-row-${item.id}`}
                  data-state={state}
                  className={`composer-queue-row flex flex-wrap items-center gap-1.5 rounded-lg px-2 py-1 ${
                    terminal
                      ? "bg-rose-500/10 ring-1 ring-rose-500/30 dark:bg-rose-400/10"
                      : reserved
                        ? "bg-sky-500/10 ring-1 ring-sky-500/30 dark:bg-sky-400/10"
                        : "bg-amber-500/10 dark:bg-amber-400/10"
                  }`}
                >
                  <span
                    data-testid={`queue-position-${item.id}`}
                    className="shrink-0 text-xs text-amber-700 dark:text-amber-300"
                  >
                    {item.deliveryState === "unknown"
                      ? i18n.t("mobile.composer.queueUnknownPending")
                      : item.position >= 1
                        ? i18n.t("mobile.codex.queue.position", { n: item.position })
                        : i18n.t("mobile.composer.queuedNoPosition")}
                  </span>
                  {/* 逐项状态（F03 repair⑤ + R01）：pending = 可自动派发；held =
                      硬门保留；reserved = 派发占位中；unknown = 结果未知待核对。
                      后两态不自动派发，等人工处置。未迁移到共享 QueuedMessageActions
                      的原因见文件头 D24 段「迁移缺口登记」。 */}
                  <span
                    data-testid={`queue-state-${item.id}`}
                    data-state={state}
                    className={
                      terminal
                        ? "shrink-0 text-[10px] text-rose-700 dark:text-rose-300"
                        : reserved
                          ? "shrink-0 text-[10px] text-sky-700 dark:text-sky-300"
                          : "shrink-0 text-[10px] text-amber-700/80 dark:text-amber-300/80"
                    }
                  >
                    {state === "held"
                      ? i18n.t("mobile.composer.queue.stateHeld")
                      : state === "unknown"
                        ? i18n.t("mobile.composer.queue.stateUnknown")
                        : reserved
                          ? i18n.t("mobile.composer.queue.stateReserved")
                          : i18n.t("mobile.composer.queue.statePending")}
                  </span>
                  <span
                    className="min-w-0 flex-1 truncate text-xs text-[var(--tx)]"
                    title={item.content}
                  >
                    {queueItemPreview(item.content)}
                  </span>
                  {state !== "pending" && item.reason && (
                    // F03 repair⑤ + R01：非 pending 行的原因必须可见（中英 i18n）：
                    // held / reserved / unknown 都要让用户知道「为什么没发」。
                    <span
                      data-testid={`queue-held-reason-${item.id}`}
                      data-reason={item.reason}
                      className={`w-full text-[10px] leading-4 ${
                        terminal
                          ? "text-rose-700 dark:text-rose-300"
                          : "text-sky-700 dark:text-sky-300"
                      }`}
                    >
                      {jumpUnavailableCopy(item.reason)}
                    </span>
                  )}
                  {reviewRequired && item.deliveryState !== "unknown" && (
                    <button
                      type="button"
                      data-testid={`queue-recheck-${item.id}`}
                      disabled={busy || sending}
                      onClick={() => void handleRecheck(item)}
                      className="rounded-full border border-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)] disabled:opacity-40"
                    >
                      {i18n.t(
                        busy ? "mobile.composer.queue.rechecking" : "mobile.composer.queue.recheck"
                      )}
                    </button>
                  )}
                  {session.agentType !== "opencode" && (
                    <button
                      type="button"
                      data-testid="queue-jump"
                      title={recheckOnly ? i18n.t("mobile.composer.sendIfIdle") : undefined}
                      data-sent-persist-failed={sentPersistFailed ? "true" : undefined}
                      data-reserved={reserved ? "true" : undefined}
                      disabled={jumpDisabled}
                      onClick={() => {
                        if (jumpDisabled) return;
                        // F03：运行中插队会打断当前回合——先确认（取消 = 零请求）；
                        // 非运行态无回合可打断，保持既有直达路径
                        if (sessionRunning && !recheckOnly) {
                          jumpConfirmEpochRef.current = currentPairingEpoch();
                          setJumpConfirmItem(item);
                        } else void handleJump(item);
                      }}
                      className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-700 disabled:opacity-40 dark:bg-amber-400/20 dark:text-amber-300"
                    >
                      {i18n.t("mobile.composer.jumpNow")}
                    </button>
                  )}
                  <button
                    type="button"
                    data-testid="queue-edit"
                    disabled={busy || sending || reviewRequired}
                    onClick={() => {
                      void handleEdit(item);
                    }}
                    className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-700 disabled:opacity-40 dark:bg-amber-400/20 dark:text-amber-300"
                  >
                    {i18n.t("mobile.composer.editAction")}
                  </button>
                  <button
                    type="button"
                    data-testid="queue-retract"
                    disabled={busy || sending || reviewRequired}
                    onClick={() => {
                      void handleRetract(item);
                    }}
                    className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)] disabled:opacity-40"
                  >
                    {i18n.t("mobile.codex.queue.retract")}
                  </button>
                </li>
              );
            })}
          </ul>
          {queueItems.some((item) => item.deliveryState !== "unknown") && (
            <p data-testid="queue-hint" className="mt-1 text-[11px] text-[var(--mut)]">
              {i18n.t("mobile.composer.queueHint")}
            </p>
          )}
          {queueItems.some((item) => item.deliveryState === "unknown") && (
            <p data-testid="queue-unknown-hint" className="mt-1 text-[11px] text-[var(--mut)]">
              {i18n.t("mobile.composer.queueUnknownHint")}
            </p>
          )}
        </div>
      )}
      {recallConfirmItem !== null && (
        <div
          role="alertdialog"
          aria-label={i18n.t("mobile.composer.queue.confirmAria")}
          data-testid="queue-recall-confirm"
          className="mb-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-300"
        >
          <p>{i18n.t("mobile.composer.queue.editConfirmText")}</p>
          <div className="mt-1.5 flex items-center gap-2">
            <button
              type="button"
              data-testid="queue-recall-confirm-yes"
              disabled={busy || sending}
              onClick={() => {
                const item = recallConfirmItem;
                setRecallConfirmItem(null);
                void retractForEdit(item, { confirmedReplace: true });
              }}
              className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-800 disabled:opacity-40 dark:text-amber-200"
            >
              {i18n.t("mobile.composer.queue.editConfirmAction")}
            </button>
            <button
              type="button"
              data-testid="queue-recall-confirm-cancel"
              disabled={busy || sending}
              onClick={() => setRecallConfirmItem(null)}
              className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)] disabled:opacity-40"
            >
              {i18n.t("mobile.composer.queue.cancel")}
            </button>
          </div>
        </div>
      )}
      {/* F03：运行中「立即发送」的打断确认（Inline 对话框，非模态——移动端输入区
          空间有限，与 QueuedMessageActions 的 queue-confirm 同形）。取消 = 零请求；
          确认才调用 queueJump，且服务端仍会做「证实原回合已停」硬门。 */}
      {jumpConfirmItem !== null && (
        <div
          role="alertdialog"
          aria-label={i18n.t("mobile.composer.jumpInterruptConfirm")}
          data-testid="queue-jump-confirm"
          className="mb-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-300"
        >
          <p>{i18n.t("mobile.composer.jumpInterruptConfirm")}</p>
          <div className="mt-1.5 flex items-center gap-2">
            <button
              type="button"
              data-testid="queue-jump-confirm-yes"
              disabled={busy || sending}
              onClick={() => {
                const item = jumpConfirmItem;
                setJumpConfirmItem(null);
                if (
                  jumpConfirmEpochRef.current === null ||
                  !isPairingEpochCurrent(jumpConfirmEpochRef.current)
                )
                  return;
                // 用户在打断确认框点确认：显式把 interruptConfirmed=true 交给后端
                // （后端 running 时要求它，否则零按键 Held）
                void handleJump(item, true);
              }}
              className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-800 disabled:opacity-40 dark:bg-amber-400/20 dark:text-amber-200"
            >
              {i18n.t("mobile.composer.queue.steerConfirmAction")}
            </button>
            <button
              type="button"
              data-testid="queue-jump-confirm-cancel"
              disabled={busy || sending}
              onClick={() => setJumpConfirmItem(null)}
              className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)] disabled:opacity-40"
            >
              {i18n.t("mobile.composer.queue.cancel")}
            </button>
          </div>
        </div>
      )}
      {/* 待发附件 chips（2026-09-20）：上传中/就绪/失败三态，可单个移除。
          上行进度（Task 10 §C5；复评 I-2 按线稿补齐进度条 + 口径说明行）：
          线稿 .upl 画块三件套 = upl-head（文字进度）+ .pbar（进度条）+ .upl-meta
          （口径说明），缺一即与线稿不一致（2026-10-07 用户裁决：以线稿为准）。
          - 文字进度：收到过进度事件才追加——已传字节 + 百分比（有 total 才显示）
            + 预估剩余（速率可估才显示）；
          - 进度条：与百分比同条件（total 已知），类串照抄下行 FilePreview 的
            .pbar 等价写法；**total 未知绝不渲染**（§C5 硬要求：不显示假百分比）；
          - 口径行：只要还有附件在传就显示（线稿逐字），放在 chips 容器下方——
            chip 是 rounded-full 胶囊，条与说明挤进去都看不清；
          「上传中：{name}」保持独立文本节点（既有测试精确匹配 + 结构稳定），
          进度细节在子 span；进度条是 chip 的兄弟节点（同在一个逐条包裹里） */}
      {attachments.length > 0 && (
        <div className="mb-1">
          <div className="flex flex-wrap items-center gap-1.5" data-testid="attachment-chips">
            {attachments.map((a) => {
              const uploading = a.status === "uploading";
              const eta = uploading
                ? etaRemainingText(a.loaded ?? 0, a.total ?? null, a.rateBps ?? null)
                : null;
              // 百分比与进度条同条件：total 已知（== null = 隧道不透传 content-length
              // 或事件报 0）→ 只显示已传字节，不编假百分比也不画条
              const pct =
                uploading && a.loaded !== undefined && a.total != null
                  ? Math.min(100, Math.floor((a.loaded / a.total) * 100))
                  : null;
              const excludeWarning = a.status === "ready" ? a.excludeWarning : undefined;
              return (
                // 包裹层用 div（块级 flex 项）：chip 是 span、进度条是 div，
                // 包在 span 里属非法嵌套（span 只能含短语内容）——换 div 即合法
                <div key={a.id} className="flex flex-col gap-1">
                  <span
                    data-testid={`attach-chip-${a.id}`}
                    className={`flex items-center gap-1 rounded-full px-2 py-0.5 text-xs ${
                      a.status === "failed"
                        ? "bg-rose-500/10 text-rose-700 dark:bg-rose-400/10 dark:text-rose-400"
                        : "bg-[var(--cb)] text-[var(--mut)]"
                    }`}
                  >
                    {uploading ? (
                      a.total && a.loaded === a.total ? (
                        i18n.t("mobile.composer.uploadAwaitingReceipt", { name: a.name })
                      ) : (
                        i18n.t("mobile.composer.uploadUploading", { name: a.name })
                      )
                    ) : a.status === "failed" ? (
                      i18n.t("mobile.composer.uploadFailed", {
                        name: a.name,
                        error: a.error ?? "",
                      })
                    ) : a.uploadOnly && (a.attachmentId || a.path) && onPreviewAttachment ? (
                      <button
                        type="button"
                        className="underline"
                        onClick={() =>
                          a.attachmentId
                            ? onPreviewAttachment(a.name, a.attachmentId)
                            : onPreviewAttachment(a.path!)
                        }
                      >
                        {a.name}
                      </button>
                    ) : (
                      a.name
                    )}
                    {a.uploadOnly && a.status === "ready" && (
                      <span>{i18n.t("mobile.composer.uploadedNotSent")}</span>
                    )}
                    {excludeWarning && (
                      <span
                        data-testid="attach-exclude-warning"
                        className="text-amber-700 dark:text-amber-300"
                      >
                        {i18n.t("mobile.openCodeNative.composer.excludeWarning")}
                      </span>
                    )}
                    {uploading && a.loaded !== undefined && (
                      <span
                        data-testid={`attach-progress-${a.id}`}
                        className="text-[var(--mut)] tabular-nums"
                      >
                        {i18n.t("mobile.composer.uploadedBytes", {
                          bytes: formatBytes(a.loaded),
                        })}
                        {a.total != null && pct !== null && ` / ${formatBytes(a.total)} · ${pct}%`}
                        {eta && ` · ${eta}`}
                      </span>
                    )}
                    <button
                      type="button"
                      data-testid={`attach-remove-${a.id}`}
                      disabled={busy || attachmentsReadOnly || attachmentUnavailable}
                      aria-label={i18n.t("mobile.composer.removeAttachmentAria", { name: a.name })}
                      onClick={() => removeAttachment(a.id)}
                      className="text-[var(--mut)] hover:text-[var(--mut)]"
                    >
                      ×
                    </button>
                  </span>
                  {pct !== null && (
                    <div className="h-1.5 overflow-hidden rounded-full bg-[var(--cb)]">
                      <div
                        data-testid={`attach-progress-bar-${a.id}`}
                        className="h-full rounded-full bg-[var(--btnp)]"
                        style={{ width: `${pct}%` }}
                      />
                    </div>
                  )}
                </div>
              );
            })}
          </div>
          {/* 口径说明（线稿 :364 .upl-meta 逐字）：有附件在传 = 「上传中」态的呈现
              之一；上传结束/失败即收起，不常驻 */}
          {attachments.some((a) => a.status === "uploading") && (
            <p
              data-testid="attach-upl-meta"
              className="mt-1 text-[11px] leading-4 text-[var(--mut)]"
            >
              {i18n.t("mobile.composer.uplMeta")}
            </p>
          )}
          {/* 带宽横幅（§C5 / 复评 I-2 后半）：设计说明书原文是「在**文件面板与附件区**
              显示提示」——只在 FilePanel 出横幅，会让只上传、不浏览文件的用户永远
              看不到「这是通道限制，不是故障」。判据与文案复用 FilePanel 导出的
              ChannelBwNote（同一份判据 + 同一份文案，不新造口径），est 有限正数守卫
              也在组件内统一。落点：附件区（chips 容器之下）——用户进入附件流程即
              就地出现；纯问答/看板会话不常驻噪音（与 attach-hint「不平铺常驻」同
              取向）。横幅不占通道卡片位（§C4 仍 4 卡） */}
          <ChannelBwNote channel={channel} testId="composer-bw-note" className="mt-1" />
        </div>
      )}
      <textarea
        ref={inputRef}
        data-testid="composer-input"
        aria-label={i18n.t("mobile.composer.inputAria")}
        value={text}
        maxLength={MAX_SEND_CHARS}
        onChange={(e) => {
          // Q2：用户编辑即前移草稿版本（在途人工继续的迟到入队不得代清新草稿）
          draftVersionRef.current += 1;
          if (sendInfo?.channels?.includes("dsh_desktop")) releaseSettledDsh();
          restoredEditRef.current = null;
          setText(e.target.value.slice(0, MAX_SEND_CHARS));
        }}
        onPaste={handlePaste}
        onDragOver={(e) => {
          if (!Array.from(e.dataTransfer.types).includes("Files")) return;
          e.preventDefault();
          e.dataTransfer.dropEffect = attachmentsEnabled && canUpload ? "copy" : "none";
        }}
        onDrop={(e) => {
          const files = Array.from(e.dataTransfer.files);
          if (files.length === 0) return;
          e.preventDefault();
          if (attachmentsEnabled && !attachmentsReadOnly && canUpload) void addFiles(files);
        }}
        rows={2}
        disabled={(!injectable && !allowLocalDraft) || busy}
        placeholder={
          !injectable
            ? allowLocalDraft
              ? i18n.t("mobile.composer.localDraftPlaceholder")
              : i18n.t("mobile.composer.sendDisabledFallback")
            : cardPresence === "questionFreeText"
              ? i18n.t(QUESTION_FREETEXT_PLACEHOLDER)
              : cardPresence === "questionBlocked"
                ? i18n.t("mobile.composer.placeholderBlocked")
                : cardPresence === "approve"
                  ? i18n.t(APPROVE_PRESENT_RECEIPT)
                  : i18n.t("mobile.composer.placeholder")
        }
        className="composer-text min-h-0 w-full resize-none rounded-lg border border-[var(--cb)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)] focus:ring-2 focus:ring-[var(--btnp)] focus:outline-none disabled:opacity-50"
      />
      <div
        data-testid="composer-toolbar"
        className="composer-toolbar composer-toolrow mt-1 flex items-center gap-2"
      >
        {/* 附件入口（C11）：开关默认开启；关闭或当前会话不支持（不可注入 / 无项目
            目录）时不渲染 +。原「?」知情披露已移到首页齿轮的远程设置常显。 */}
        {attachmentsEnabled && (injectable || uploadOnly || canLocalPathPreUpload) && !noCwd && (
          <span className="flex shrink-0 items-center">
            <input
              ref={fileInputRef}
              type="file"
              multiple
              className="hidden"
              data-testid="attach-file-input"
              disabled={busy || attachmentsReadOnly || attachmentUnavailable}
              onChange={(e) => {
                const fs = Array.from(e.target.files ?? []);
                e.target.value = "";
                if (fs.length > 0) void addFiles(fs);
              }}
            />
            <button
              type="button"
              data-testid="attach-add"
              aria-label={i18n.t("mobile.composer.attachAddAria")}
              title={
                attachmentsReadOnly
                  ? i18n.t("mobile.composer.attachReadOnlyTitle")
                  : i18n.t("mobile.composer.attachAddTitle")
              }
              disabled={busy || attachmentsReadOnly || attachmentUnavailable}
              onClick={() => fileInputRef.current?.click()}
              className="ui-button composer-attachment-button"
            >
              <Plus size={20} />
            </button>
          </span>
        )}
        {sessionOptionsSlot ??
          (showSessionOptions && (
            <TerminalSessionOptions
              session={session}
              disabled={disableTerminalProbes}
              onAvailabilityChange={onSessionOptionsAvailabilityChange}
              onNoticeChange={onSessionOptionsNoticeChange}
              refreshSignal={sessionOptionsSyncSignal}
            />
          ))}
        <span className="ml-auto flex shrink-0 items-center gap-2">
          {/* 统一极窄 Continue：暂停态存在唯一 Continue（▶）按钮时露出恢复入口（与停止共用互斥锁）。 */}
          {!turnRunning && turnControl?.canContinue === true && hasDraft && (
            <button
              type="button"
              data-testid="composer-continue-compact"
              disabled={turnControl.continuing || turnControl.stopping}
              onClick={handleContinueTurn}
              className="ui-button rounded-full border border-[var(--bd)] px-2.5 py-1 text-xs"
            >
              {turnControl.continuing
                ? i18n.t("mobile.codex.composer.continuing")
                : i18n.t("mobile.codex.composer.continue")}
            </button>
          )}
          {/* T11：唯一主位（发送／终止／继续共用）——图标、标签、可访问名称与回调由
              ComposerPrimaryAction 按 kind 同步；保留既有 testid 供既有自动化/
              回归用例定位。运行中且有稿时主位=发送（入队），不再另挂常驻停止钮
              （C11：不得另加常驻停止或插队按钮）。 */}
          {!turnRunning && turnControl?.canContinue === true && !hasDraft ? (
            <button
              type="button"
              data-testid="composer-continue"
              disabled={turnControl.continuing || turnControl.stopping}
              onClick={handleContinueTurn}
              className="ui-button rounded-full bg-[var(--ink)] px-3 py-1.5 text-xs font-medium text-[var(--bg)] disabled:opacity-50"
            >
              {turnControl.continuing
                ? i18n.t("mobile.codex.composer.continuing")
                : i18n.t("mobile.codex.composer.continue")}
            </button>
          ) : (
            <ComposerPrimaryAction
              action={dshRunning ? { kind: "stop", enabled: dshTurnControl.ready } : primaryAction}
              onSend={() => void handleSend()}
              onStop={dshRunning ? () => void dshTurnControl.stop() : handleStopTurn}
              sendBusy={sending}
              stopBusy={
                dshRunning
                  ? dshTurnControl.phase === "stopping"
                  : turnControl?.stopping === true || claudeStop.phase === "stopping"
              }
              testId={
                dshRunning
                  ? "dsh-composer-stop"
                  : primaryAction.kind === "stop"
                    ? "composer-stop"
                    : "composer-send"
              }
              sendLabel={
                sendInfo?.codexWindowsText?.presentation === "native_queue_busy_local" ||
                sendInfo?.queueLocalOnly === true
                  ? i18n.t("mobile.codex.composer.enqueueLocalQueue")
                  : i18n.t("mobile.composer.send")
              }
              sendingLabel={i18n.t("mobile.composer.sending")}
              stopLabel={i18n.t(
                dshRunning ? "mobile.dshQuestions.stopTurn" : "mobile.composer.stop"
              )}
              stoppingLabel={i18n.t("mobile.composer.stopStopping")}
            />
          )}
        </span>
      </div>
      {/* 停止相关的就近短状态（不可停止/不确定/无回合/失败）由上方共享状态区统一
          呈现，避免同一事实在输入框上下各说一次。 */}
      {/* 附件知情披露已由 C11 移到首页齿轮 → 远程设置「上传附件」常显（原问号移除）。 */}
    </div>
  );
}
