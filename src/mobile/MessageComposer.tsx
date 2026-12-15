// 移动端会话输入区（M7 Task 7，W4）：挂在 SessionDetail 对话区之下（非预览分支）。
// - 可用性：挂载拉取一次 /session-send-info；不可注入 → 输入区禁用 + reason 展示；
//   拉取失败（网络异常等）静默不渲染——详情页正文照常（与 fetchSessionFiles
//   静默降级同一惯例），403 设备失效同语境（上层会回配对页）；
// - 发送：POST /session-send 回执 chip——delivered 绿「已送达终端」/ submitted 灰
//   「已投递至终端输入，agent 空闲后处理（未确认落盘）」（D7/T3 中性回执，验收
//   问题 #5：注入 Ok + 戳未中 + 屏读无滞留草稿 = 已被 TUI 收进内部队列，非失败
//   **不提供重试**，重试 = 双发且 TUI 那份无法撤回）/ queued 黄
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
//     placeholder 承诺**真发送**语义；发送**转向**卡内同一条 freeText 出口
//     （`sessionQuestionAnswer(action="freeText")`，端点自 T5 起存在）——不再是
//     拦截（§2.4 裁3「三个入口，同一个作答序列出口」；丁T3 原实现因序列未定案而
//     拦截，T5 定案后由本批合并前复评收口）。成功后与 delivered 同口径清空输入框；
//   - **`questionBlocked`（未验工具 / 多题 / 多选）** → 拦截（不假装能发：
//     未验不出键；多题只读卡 §2.3；多选屏自由作答行判据不匹配，后端恒 409）；
//   - **审批卡 / 计划待确认在场（`approve`）** → 拦截 + 「终端等待审批，请用卡片按钮」；
//   - **`none`** → 原 `sessionSend` 路径不变。
//   **转向路径不带附件标记行**（自由作答是「回答」不是「消息」，走字符通道、无
//   `[mobile]` 签名）；带附件时**拦截**而不是静默丢（静默丢用户内容是坏体验）。
//   **发送时刻再探一次**（快照可能陈旧：挂载后对话框才出现）——探针本身是前端
//   尽力而为的第二道闸，**权威守卫**在后端注入时刻的屏读（接入①覆盖控制类；
//   普通消息的屏读守卫不在本任务范围，见未覆盖面申报）。
//   探针失败（网络异常）→ 按「不在场」放行（能力缺失不阻断，与后端
//   `blocks_control_injection` 同裁决）；代价是弱网下退化为无分流，如实申报。
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { formatInvokeError } from "@/lib/invokeError";
import {
  windowsCodexTextPresentationCopy,
  windowsCodexTextReasonCopy,
} from "@/lib/codex-windows-text-status";
import i18n from "@/i18n";
import type { ClipboardEvent as ReactClipboardEvent } from "react";
import { ArrowUp, CircleHelp, Plus, Square } from "lucide-react";
import { hash } from "fast-sha256";
import { DshSendReceipt, useDshSendReceipts } from "./DshSendReceipt";
import {
  ApiError,
  dshReasonCopy,
  fetchApproveOptions,
  fetchChannel,
  fetchQueue,
  fetchSendInfo,
  fetchSessionQuestion,
  queueJump,
  queueRetract,
  questionAnswerErrorCopy,
  sessionQuestionAnswer,
  sessionSend,
  uploadAttachment,
  w4SessionPurpose,
  type ChannelInfo,
  type QueueItemView,
  type SendInfo,
  type SendResult,
  type W4PurposeMeta,
} from "./api";
import { ChannelBwNote } from "./FilePanel";
import {
  attachmentMarkup,
  isImageFile,
  newAttachmentId,
  type PendingAttachment,
} from "./attachments";
import { etaRemainingText, formatBytes, transferRateBps, type TransferSample } from "./board-logic";
// Codex APP 原生发送（Desktop IPC）：actionId 生成与回执 DTO
import {
  fetchCodexQueue,
  newActionId,
  reconcileCodexQueuedReceipt,
  type ActionReceipt,
  type CodexSuccessorSend,
  fetchCodexAction,
  type CodexActionView,
} from "./codexIpcApi";
// S5：发送结果待确认面板（30 秒截止后的接管呈现；核对/人工继续出口）
import CodexSendRecoveryPanel from "./CodexSendRecovery";
// T05：页面共享停止控制器的契约（实例由 SessionDetail 持有传入；本组件不自行创建）
import type { CodexTurnControl } from "./useCodexTurnControl";
// P4：正文预览共享词法（剥尾签名 + 附件占位）单源模块（队列面板行预览共用）
import { previewBody, stripMobileSignature } from "./messagePreview";
// S5：统一报告入口（R5 前身）——payload 只含安全引用
import { reportIssue, reportIssueSummary, type ReportIssueRef } from "@/lib/reportIssue";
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
  sessionKey?: string;
  ownerDraftKey?: string;
  sourceDraftRevision?: number;
  queueOnly?: boolean;
}

export type ComposerAttachment = PendingAttachment & { uploadOnly?: boolean };

import type { DshTurnControl } from "./useDshTurnControl";

interface MessageComposerProps {
  editDraft?: ComposerDraftRequest | null;
  editDraftKey?: string;
  onEditDraftConsumed?: (actionId: string) => void;
  onEnqueueEditDraft?: (draft: ComposerDraftRequest) => void;
  isEditDraftConsumed?: (actionId: string) => boolean;
  /** Task3：只入队约束的父层权威值（与草稿同标签页范围）；缺省用组件本地态。 */
  queueOnlyBySession?: boolean;
  onQueueOnlyChange?: (value: boolean) => void;
  attachments?: ComposerAttachment[];
  onAttachmentsChange?: import("react").Dispatch<
    import("react").SetStateAction<ComposerAttachment[]>
  >;
  draftText?: string;
  /** 受控正文的版本跨 Composer 重挂，由草稿持有方原子比较并清理。 */
  draftTextRevision?: number;
  freezeDraftForSend?: (text: string) => number;
  /** 草稿宿主代际（App 每次挂载生成；刷新即不同）。UIA 锚的同代清稿必须
   *  同时比对「宿主代际 + revision」，只比数字会误清刷新后的新草稿。 */
  draftHostEpoch?: string;
  onDraftTextChange?: (
    value: import("react").SetStateAction<string>,
    expectedRevision?: number
  ) => void;
  conversationTarget?: HTMLElement | null;
  onNativeSnapshot?: (view: PublicNativeView) => void;
  showConversation?: boolean;
  nativeProcessFold?: NativeProcessFold;
  /** 发送回执触发的队列刷新信号（2026-10-20 复审 P2）：本地队列可见性不依赖
   *  Desktop 必须产生新帧——queued / desktop_ipc 回执都会让队列视图变化。 */
  onQueueChanged?: () => void;
  onUiaDelivered?: (scopeKey: string, actionId: string, textDigest?: string) => void;
  draftUiaScopeKey?: string | null;
  /** Windows 原生队列：观察到用户消息 / 读到对应回复时，通知父层立即刷新原卡
   *  正式历史（`fetchSessionMessages`）。缺省 = 独立挂载（测试/嵌入）无刷新面。 */
  onSendHistoryRefresh?: () => void;
  /** S5：发送静态门结论上报（send-info 是 send_gate_static 的展示面单点）——
   *  SessionDetail 据此驱动能力横幅（可尝试时不再宣称「暂不能远程发送」）。
   *  判据：injectable=true，或 reasonCode 非两能力码（native_pending 等非能力
   *  拒绝不算「不能发送」的能力结论）。拉取失败不回调（横幅维持原状，不猜）。 */
  onSendGate?: (attemptable: boolean) => void;
  onSendInfo?: (info: SendInfo | null) => void;
  /** F8：send-info 外部刷新信号（单调递增 tick；0 = 尚无信号不拉）。触发源 =
   *  同页打断受理/恢复队列（队列暂停态可能翻转）与投影能力档位翻转（设置页
   *  关闭/重开自动适配）——事件驱动重拉，不做时刻轮询、不引 Tauri channel。 */
  refreshSendInfoSignal?: number;
  /** 会话（本组件只消费 id；`agentType`/`form` 绑定请求与资格身份）。 */
  session: { id: string; agentType?: string; dshInstanceId?: string; form?: string };
  /** H12：Desktop(App) 形态禁用终端审批/问答探针（App 发送期间零 TUI 请求）。 */
  disableTerminalProbes?: boolean;
  /** P1-LOCAL-DRAFT：即使不可注入、不可上传或断联，仍保留 Tuvis 本地草稿编辑。 */
  allowLocalDraft?: boolean;
  /** Task2：Codex Desktop 断联（stale / unavailable）时立即禁止所有派发与恢复续投，
   *  不被旧缓存 sendInfo.injectable 掩盖。 */
  codexDisconnected?: boolean;
  onPreviewAttachment?: (path: string, stagedAttachmentId?: string) => void;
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
  | { kind: "delivered" }
  | {
      /** D7/T3 中性回执（验收问题 #5）：已投递未确认——消息已被 TUI 收进内部
       *  队列，非失败、无重试入口（重试 = 双发且 TUI 那份无法撤回） */
      kind: "submitted";
    }
  | {
      kind: "queued";
      itemId: number;
      position: number;
      /** 排队正文（2026-09-20「修改」按钮）：发送时就在手上，随回执携带——
       *  「修改」确认出队后据此放回输入框，零额外请求。条目内容在队内不可变 */
      content: string;
    }
  | { kind: "failed"; error: string }
  | { kind: "gone"; message: string }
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
      /** Task2：产生该恢复面板时的完整目标形态身份；切出 App 形态后禁止重新开放恢复派发。 */
      originIdentity?: string;
    }
  | {
      /** **macOS AX 直写回执**（阶段一：目标已是当前会话才发送）。
       *
       *  五档互不替代，`variant` 决定文案与"能否重试"：
       *  - `delivered`：已确认送达（草稿可清）
       *  - `notTouched`：明确没碰输入框（草稿保留，可手动再发）
       *  - `touchedNotSubmitted`：桌面可能留有未发内容（草稿保留，**无重试**）
       *  - `maybeSubmitted`：已按下但未确认 / 重复风险（草稿保留，**无重试**，需 Mac 确认）
       *  - `unavailable`：通道不可用（草稿保留）
       */
      kind: "desktopAx";
      variant:
        "delivered" | "notTouched" | "touchedNotSubmitted" | "maybeSubmitted" | "unavailable";
      desktopViewMayHaveChanged?: boolean;
      actionId: string;
      /** 原文（供人工核对；不渲染全文） */
      text: string;
      reasonCode?: string;
    }
  | {
      /** **Windows UIA 直写回执**（默认关闭的开发候选）。
       *  与 `desktopAx` 的 `variant` 语义逐项对应，但**通道不同**：
       *  Windows 上没有侧栏选中态与线程 ID，身份由「内容区指纹 == rollout 尾部」
       *  证明（见 `ControlRoute::DesktopUia`）。分开是为了让 UI 与日志都不把
       *  两个平台的证据混为一谈。
       */
      kind: "desktopUia";
      scopeKey: string;
      variant:
        | "delivered"
        | "observed"
        | "inProgress"
        | "ticketRequired"
        | "notTouched"
        | "notTouchedForegrounded"
        | "touchedNotSubmitted"
        | "maybeSubmitted"
        | "candidateDisabled";
      desktopViewMayHaveChanged?: boolean;
      desktopMayHaveBeenForegrounded?: boolean;
      actionId: string;
      text: string;
      reasonCode?: string;
    }
  | {
      /** **Windows 官方 Codex App 原生队列回执**（独立 `desktop_native_queue`）。
       *
       *  六档与 §3.3 的 HTTP status/phase 对应：
       *  - `pending`：写前冻结已提交、CLI 尚在途（`about_to_spawn`）——
       *    **绝不显示「已入队」**，也还不是未知终态；后续只读核对可收敛；
       *  - `queued`：已入队等待（只证明 CLI 受理，绝不显示送达/回复/完成），保留草稿；
       *  - `observed`：原线程已观察到本条用户消息，等待回复；可按草稿版本门清稿；
       *  - `replied`：同回合正式回复与完成已证；按同一草稿版本门清稿；
       *  - `not_sent`：未触达队列，保留草稿，可刷新资格后手动再发；
       *  - `unknown`：结果未知，保留草稿，只允许 GET 只读核对。
       *  终态（`replied`/`not_sent`/服务端 `unknown`）一旦落地，迟到阶段一律丢弃；
       *  本地未确认 `unknown` 可由原票只读核对收敛。
       */
      kind: "desktopNativeQueue";
      /** 恢复分区（pairingScope + hostId + threadId）：
       *  换卡/重配后旧回执不得显示在新目标上。 */
      scopeKey: string;
      /** **发起时冻结的宿主代际摘要**（POST/GET 发起那一刻的实时值）：
       *  实时摘要与它都存在且不等 = 宿主已换代，本回执（含已结算档）属于旧宿主，
       *  不得展示；资格刷新撤掉实时摘要（缺失）不构成换代证据。 */
      hostGenerationDigest?: string;
      actionId: string;
      variant: "pending" | "queued" | "observed" | "replied" | "not_sent" | "unknown";
      reasonCode?: string;
      /** 原文（仅供人工核对；不渲染全文） */
      text: string;
    }
  | {
      /** **AX 未确认**（2026-11-30 C4）。
       *
       *  与 `codexUnknown` 的区别：后者会挂 IPC 专用的
       *  `CodexSendRecoveryPanel`（核对走 `/codex/action/verify`，人工继续走
       *  `/codex/action/manual-resume`）——那对 AX 动作是错的通道。
       *
       *  这里**保留 `actionId` 作为幂等锚**：用户可再次点发送，服务端会按同 ID
       *  只读核对而不是重发。绝不清空锚、绝不换 ID 重投。
       */
      kind: "desktopAxUnconfirmed";
      actionId: string;
      text: string;
      reasonCode?: string;
    }
  | {
      /** **兼容通道回执**（Codex APP 兼容发送）：后端 headless 封套原样透出。 */
      kind: "headless";
      status: "ok" | "queued" | "failed" | "cancelled";
      reason?: string;
    }
  | {
      /** **忙 Thread 留队**（宪法 R2.3）：中性回执带队位；队列查看/撤回由
       *  CodexQueuePanel 承担（本组件不重复渲染队列，也无插队入口）。
       *  actionId 是对账锚（2026-10-22 B1）：轮询对齐 codex 队列视图真值，
       *  动作离开队列（派发/撤回）→ chip 收敛清除，不再常驻误导。 */
      kind: "codexQueued";
      position: number;
      actionId: string;
      /** W2：本动作是原动作人工继续创建的后继时携带原动作 ID（父子关联展示） */
      resumedFrom?: string | null;
    }
  | null;

/** 排队列 3s 轮询间隔（毫秒）：有排队项时刷新队位（与看板轮询同量级） */
const QUEUE_POLL_MS = 3000;

/** S3 前台统一预算的前台面（30 秒）：前端本地单调计时——从点击发送起算，到期
 *  强制结束转圈（不依赖服务端时钟同步）；此后按服务端动作 stage/核对结果呈现
 *  五分类之一。只作用于 Codex APP 路径（Desktop IPC 的统一预算概念；终端注入
 *  路径的慢消费者可达分钟级，不受此约束）。 */
const FRONT_DEADLINE_MS = 30_000;

/** 正文长度上限：与后端 MAX_SEND_CHARS 对齐（服务端超限 400 拒收，前端
 *  maxLength 截断是第一道防线，onChange slice 为 jsdom/旧内核兜底的双保险） */
const MAX_SEND_CHARS = 10000;

/** gone 收敛文案定稿（评审裁决，中性、不带「可重试」）：jump 条目可能已送达
 *  （守卫方 flush 循环刚把队首投出）；retract 只需告知不在队。M5 起存 i18n 键，
 *  消费点经 i18n.t 现取（语言切换后新产生的回执跟随生效语言）。 */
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
 *    `question::free_text_shape_supported`）。composer 发送**转向**
 *    `sessionQuestionAnswer(action="freeText")`——与卡内输入框**同一条出口**。
 *  - `questionBlocked`：问答在场但**不能**走自由作答（工具未验 / 多题 / 多选）。
 *    **拦截**（不假装能发，引导去终端或卡片按钮）。
 *  - `none`：都不在场（或探针不可用）。原 `sessionSend` 路径。
 */
type TerminalCardPresence = "none" | "questionFreeText" | "questionBlocked" | "approve";

/** 分流文案（丁T3 §2.4 裁3；丁T6 复评按四态改写）：
 *  - 问答在场**可自由作答**：placeholder 承诺**真发送**（发送即调 freeText 端点）；
 *  - 问答在场但不可自由作答（未验工具 / 多题 / 多选）：不承诺——引导终端；
 *  - 审批在场：裁3 的安全面——此类对话框**没有自由作答语义**，放行=误触选项
 *    （kimi 误批准实锤），故拦截并指路卡片按钮。
 *
 *  **成功回执不另编文案**：转向 freeText 成功后复用本组件既有的 receipt 词汇
 *  （`delivered` / `submitted`），按端点自带的 `verified` 三态分派——语义见
 *  `SessionQuestionAnswerResult.verified`（true=屏读到终态锚 / false=读到屏但未见锚
 *  / null=读屏不可用；**后两者都不是失败，是「未确认」**）。 */
const QUESTION_FREETEXT_PLACEHOLDER = "mobile.composer.questionFreePlaceholder";
const QUESTION_BLOCKED_RECEIPT = "mobile.composer.questionBlockedReceipt";
const APPROVE_PRESENT_RECEIPT = "mobile.composer.approvePresent";

/** 附件与「作为回答发送」的冲突拦截（丁T6 复评的用户裁决：**拦截而不是静默丢**）。
 *  理由：自由作答是「回答」不是「消息」——后端 freeText 走**字符通道**（不带签名、
 *  也不带附件标记行），卡内输入框同样没有附件入口。若 composer 带着附件转向
 *  freeText，那些附件**必然被静默丢弃**（用户以为发出去了，agent 看不到路径）——
 *  静默丢用户内容是坏体验（本仓「回执如实」纪律的同一面）。故拦截并说清去处。 */
const FREETEXT_WITH_ATTACHMENT_RECEIPT = "mobile.composer.freetextWithAttachment";

/** 队列条目预览（D8）：剥尾部 [mobile …] 签名 → 附件标记替换 [附件] → 截前 12 字符
 *  （不足则全显）。仅用于展示；「修改」放回正文只剥签名、保留附件标记行。
 *  签名/附件正则与剥离占位逻辑单源于 ./messagePreview（P4 抽出，队列面板行预览
 *  共用同一份正则，两处口径不得漂移）。 */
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

/** T3：不可发送原因的可读文案——DSH 机器码走 `errors.*` 双语词表
 *  （dshReasonCopy，每码一句准确原因），其余回落服务端 reason / 通用文案。 */
/** AX 回执的文案：`reasonCode` 已知时给**具体**原因，不要一律说"桌面不在该会话"
 *  （复审 Minor-3：明明停在目标会话上却提示"不在该会话"，会把人带偏）。 */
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

/** UIA 回执的文案：与 AX 同一纪律——`reasonCode` 已知时给**具体**原因。
 *
 *  Windows 特有的两个拒绝面单列：
 *  - `uia_draft_present`：桌面输入框已有草稿（绝不覆盖）
 *  - `identity_unverified` / `rejected` 族：目标无法核实（Windows 不暴露线程 ID 与选中态，
 *    只能靠内容指纹对位；对不上就是"无法核实"，不是"版本不支持"）
 */
function apiReason(error: ApiError): string | undefined {
  const reason = error.data?.reasonCode ?? error.data?.error;
  return typeof reason === "string" ? reason : undefined;
}

function isUiaTicketRefusal(reason: string | undefined): boolean {
  return !!reason && (reason.startsWith("uia_action_ticket_") || reason.startsWith("uia_ticket_"));
}

function desktopUiaCopy(variant: string, reasonCode: string | undefined): string {
  // 结果未知档**永远**显示「可能已发送」：原因文案（如账本不可用）可能写成
  // “未发送”，绝不能覆盖未知语义——那会诱导用户当成没发过而重投。
  if (variant === "maybeSubmitted") {
    return i18n.t("mobile.codex.composer.desktopUia_maybeSubmitted");
  }
  if (variant === "ticketRequired") {
    return i18n.t("mobile.codex.composer.desktopUia_ticketRequired");
  }
  if (variant === "inProgress") {
    // 非终态：另一笔动作正占用宿主写锁。不能写成"可能已发送"，那会诱导用户
    // 走未知核对流程；也不能写成"未发送"，因为本请求确实还没结论。
    return i18n.t("mobile.codex.composer.desktopUia_inProgress");
  }
  const byReason: Record<string, string> = {
    uia_candidate_disabled: "mobile.codex.composer.desktopUia_candidateDisabled",
    uia_action_never_registered: "mobile.codex.composer.desktopUia_reason_neverRegistered",
    uia_action_unresolved: "mobile.codex.composer.desktopUia_reason_unresolved",
    uia_target_not_approved: "mobile.codex.composer.desktopUia_reason_targetNotApproved",
    uia_scope_invalid: "mobile.codex.composer.desktopUia_reason_scopeInvalid",
    uia_data_root_not_isolated: "mobile.codex.composer.desktopUia_reason_scopeInvalid",
    uia_target_unverifiable: "mobile.codex.composer.desktopUia_reason_identityUnverified",
    codex_send_route_changed: "mobile.codex.adapt.sendRouteChanged",
    uia_draft_present: "mobile.codex.composer.desktopUia_reason_draftPresent",
    uia_draft_unknown: "mobile.codex.composer.desktopUia_reason_draftUnknown",
    uia_attachment_present: "mobile.codex.composer.desktopUia_reason_attachment",
    uia_thread_busy: "mobile.codex.composer.desktopUia_reason_threadBusy",
    uia_pending_request: "mobile.codex.composer.desktopUia_reason_pendingRequest",
    uia_thread_state_unknown: "mobile.codex.composer.desktopUia_reason_threadStateUnknown",
    uia_target_incomplete: "mobile.codex.composer.desktopUia_reason_targetIncomplete",
    identity_unverified: "mobile.codex.composer.desktopUia_reason_identityUnverified",
    ambiguous_target: "mobile.codex.composer.desktopUia_reason_ambiguousTarget",
    history_incomplete: "mobile.codex.composer.desktopUia_reason_historyIncomplete",
    host_changed: "mobile.codex.composer.desktopUia_reason_hostChanged",
    uia_window_not_foreground: "mobile.codex.composer.desktopUia_reason_notForeground",
    uia_window_minimized: "mobile.codex.composer.desktopUia_reason_notForeground",
    uia_desktop_locked: "mobile.codex.composer.desktopUia_reason_notForeground",
    uia_foreground_not_established: "mobile.codex.composer.desktopUia_reason_foregroundFailed",
    uia_text_not_adopted: "mobile.codex.composer.desktopUia_reason_textNotAdopted",
    uia_send_unavailable: "mobile.codex.composer.desktopUia_reason_sendUnavailable",
    uia_target_changed: "mobile.codex.composer.desktopUia_reason_targetChanged",
    uia_delivery_unconfirmed: "mobile.codex.composer.desktopUia_reason_unconfirmed",
    uia_duplicate_action: "mobile.codex.composer.desktopUia_reason_duplicate",
    uia_ledger_unavailable: "mobile.codex.composer.desktopUia_reason_ledger",
  };
  if (reasonCode !== undefined && byReason[reasonCode] !== undefined) {
    return i18n.t(byReason[reasonCode]);
  }
  return i18n.t(`mobile.codex.composer.desktopUia_${variant}`);
}

export function desktopUiaStatusCopy(info: SendInfo): string {
  const label = i18n.t("mobile.codex.adapt.uiaEligibility");
  if (info.injectable && uiaSendTicket(info) && info.pairingScope && info.hostId) {
    return `${label} · ${i18n.t("mobile.codex.adapt.uiaCanAttempt")}`;
  }
  const reason = info.injectable
    ? i18n.t("mobile.codex.adapt.uiaTicketUnavailable")
    : info.reasonCode
      ? desktopUiaCopy("candidateDisabled", info.reasonCode)
      : i18n.t("mobile.codex.ops.blocked");
  return `${label} · ${reason}`;
}

interface UiaAnchor {
  actionId: string;
  actionTicket?: string;
  textDigest?: string;
  draftHostEpoch?: string;
  textVersion?: number;
  draftVersion?: number;
  composerMount?: string;
}

// 新键只信当前授权响应的分区。旧裸线程键既不读也不迁移：其归属不可证。
export function uiaRecoveryKey(
  session: MessageComposerProps["session"],
  info: SendInfo | null
): string | null {
  if (
    session.agentType !== "codex" ||
    session.form !== "app" ||
    !info?.pairingScope ||
    !info.hostId
  )
    return null;
  return `tuvis:uia:v2:${JSON.stringify([info.pairingScope, info.hostId, session.form, session.id])}`;
}

export function uiaScopeConflicts(previousKey: string | undefined, info: SendInfo | null): boolean {
  if (!previousKey || !info) return false;
  const [pair, host] = JSON.parse(previousKey.slice("tuvis:uia:v2:".length)) as [string, string];
  return (
    (info.pairingScope !== undefined && info.pairingScope !== pair) ||
    (info.hostId !== undefined && info.hostId !== host)
  );
}

function readUiaAnchor(key: string): UiaAnchor | null {
  try {
    const raw = localStorage.getItem(key);
    const entry = raw && (JSON.parse(raw) as Partial<UiaAnchor> | null);
    return entry && typeof entry.actionId === "string" && entry.actionId
      ? (entry as UiaAnchor)
      : null;
  } catch {
    return null;
  }
}

// 页面存活期间跨会话组件重挂保留放弃集合；不写入持久存储或发送到服务端。
const w4PageAbandoned = new Set<string>();
let w4PageMode = false;

function uiaSendTicket(info: SendInfo | null): { actionId: string; actionTicket: string } | null {
  if (!info?.actionId?.trim() || !info.actionTicket?.trim()) return null;
  return { actionId: info.actionId, actionTicket: info.actionTicket };
}

function isUiaRoute(info: SendInfo | null): boolean {
  return info?.route === "desktop_uia";
}

function isAxRoute(info: SendInfo | null): boolean {
  return info?.route === "desktop_ax";
}

/** **Windows 官方 Codex App 原生队列**（独立路由 `desktop_native_queue`）。
 *  与 IPC / UIA / AX **都不是同一条通道**：IPC 断链不影响本通道资格，手机端
 *  不得据此误禁，也不得伪报 `desktop_ipc=connected`。 */
function isNativeQueueRoute(info: SendInfo | null): boolean {
  return info?.route === "desktop_native_queue";
}

/**
 * M2 · Windows Codex App 文本路由：**服务端已判定本线程有资格**。
 *
 * 读的是服务端下发的 `codexWindowsText.presentation`（`native_ready` /
 * `ipc_compat`）——**不是**前端选路。前端只是不再用**另一条通道**的观察
 * （旧 Desktop IPC 灰灯：`codexState.stale` / `availability` 推出的
 * `codexDisconnected`）去覆盖服务端的资格结论。
 *
 * 红线（设计 §4「隔绝 IPC 灰灯」）：**未启用兼容时，旧 IPC 灰灯不能给原生卡
 * 加禁发或冒充原生理由**；反过来，本函数**只**放宽「旧 IPC 观察造成的误禁」，
 * **不**新增任何本地选路分支——真正发哪条路由仍由服务端 `route` + 票据决定。
 *
 * `presentation` 缺席（未查线程 / 旧后端 / 非 Windows）→ `false`（不误放宽）。
 */
function m2WindowsTextQualified(info: SendInfo | null): boolean {
  const presentation = info?.codexWindowsText?.presentation;
  return presentation === "native_ready" || presentation === "ipc_compat";
}

/* ===== P1-1（T6 准入修复）：W4 原动作恢复锚 =====
 *
 * 选定本轮 W4 动作时，**网络 bind 之前同步**落盘一条按「配对 / 宿主 / 线程 /
 * 草稿代际」分区的原动作恢复锚。它是跨路由重算、重挂、刷新、双标签的**唯一**
 * 原稿保护来源：
 * - 锚只含服务端签发的动作 ID/原票与草稿元数据，**不含正文**；
 * - `payloadDigest` 是实际 UTF-8 POST 正文的 SHA-256（不 hash trim 后文本）；
 * - 锚**不随 `send-info.route` 重算、不重写、不删除**：退出保护的唯一方式是
 *   用户明确丢弃该草稿（或另起独立草稿代际后由用户重新选定）。
 *
 * 普通（未选定 W4）UIA 发送仍沿用既有 `UiaAnchor` 体系，本锚不参与。 */
const W4_ANCHOR_PREFIX = "tuvis:w4-anchor:v1:";

/** 同一锚短窗内的重复只读核对合并为一次（防连点/双入口重复 GET）。
 *  只影响 GET 次数，不改变任何保护结论。 */
const W4_CHECK_REUSE_MS = 1500;

/** 发送处理器等待同次 bind 回执的上限（毫秒）。超时 = 回执缺失 → 只核对、
 *  零验拒、保稿保锚（不重发绑定）。 */
const W4_BIND_WAIT_MS = 5000;

/** 原动作仍「未决」= 存在可验的拒发；已终态只呈现事实，不再验拒。 */
function w4ActionViewUnresolved(view: CodexActionView): boolean {
  if (view.receipt?.delivery === "unknown_delivery") return true;
  if (view.status === "desktop_uia_maybe_submitted" || view.status === "desktop_uia_in_progress")
    return true;
  return view.state === "unknown" || view.state === "reserved" || view.state === "queued";
}

/** 原动作恢复锚（持久值形状；RED 契约按值形状扫描，不钉死键名拼法）。 */
export interface W4RecoveryAnchor {
  pairingScope: string;
  hostId: string;
  threadId: string;
  /** 手机生成的不透明草稿代际（每次「选定」新生成，不复用）。 */
  draftGeneration: string;
  /** 选定时刻的原动作与原票。 */
  actionId: string;
  actionTicket: string;
  /** 实际 UTF-8 POST 正文的 SHA-256（十六进制小写）。 */
  payloadDigest: string;
  /** 选定时刻的草稿修订（代内版本）。 */
  draftRevision: number;
  /** 原票截止（epoch ms）。 */
  expiresAt: number;
  /** 锚建立时刻（只用于同分区多锚时取最新，不参与鉴权）。 */
  createdAt: number;
}

/** 锚分区（不含草稿代际：代际是同一分区内的多锚区分维度）。 */
interface W4AnchorPartition {
  pairingScope: string;
  hostId: string;
  threadId: string;
}

/** 手机生成的不透明草稿代际（每次「选定」新生成；重挂/刷新不复用）。 */
function newW4DraftGeneration(): string {
  const cryptoApi = globalThis.crypto;
  if (cryptoApi && typeof cryptoApi.randomUUID === "function")
    return `w4g-${cryptoApi.randomUUID()}`;
  return `w4g-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

function w4AnchorStorageKey(partition: W4AnchorPartition, draftGeneration: string): string {
  return `${W4_ANCHOR_PREFIX}${JSON.stringify([
    partition.pairingScope,
    partition.hostId,
    partition.threadId,
    draftGeneration,
  ])}`;
}

function parseW4RecoveryAnchor(raw: string | null): W4RecoveryAnchor | null {
  try {
    const value = raw ? (JSON.parse(raw) as Partial<W4RecoveryAnchor> | null) : null;
    return value &&
      typeof value.pairingScope === "string" &&
      !!value.pairingScope &&
      typeof value.hostId === "string" &&
      !!value.hostId &&
      typeof value.threadId === "string" &&
      !!value.threadId &&
      typeof value.draftGeneration === "string" &&
      !!value.draftGeneration &&
      typeof value.actionId === "string" &&
      !!value.actionId &&
      typeof value.actionTicket === "string" &&
      typeof value.payloadDigest === "string" &&
      typeof value.draftRevision === "number" &&
      typeof value.expiresAt === "number"
      ? {
          pairingScope: value.pairingScope,
          hostId: value.hostId,
          threadId: value.threadId,
          draftGeneration: value.draftGeneration,
          actionId: value.actionId,
          actionTicket: value.actionTicket,
          payloadDigest: value.payloadDigest,
          draftRevision: value.draftRevision,
          expiresAt: value.expiresAt,
          createdAt: typeof value.createdAt === "number" ? value.createdAt : 0,
        }
      : null;
  } catch {
    return null;
  }
}

/** 写锚：**网络前同步**；返回是否成功（存储不可用 → 调用方不得 bind/发送）。 */
function writeW4RecoveryAnchor(anchor: W4RecoveryAnchor): boolean {
  try {
    localStorage.setItem(
      w4AnchorStorageKey(anchor, anchor.draftGeneration),
      JSON.stringify(anchor)
    );
    return true;
  } catch {
    return false;
  }
}

/** 按（动作, 草稿代际）精确删除锚：只删与本次按钮选定完全一致的那一条，
 *  旧代际/其它动作的锚不受影响（弃稿不得误删新保护）。 */
function discardW4AnchorGeneration(actionId: string, draftGeneration: string): void {
  try {
    for (let index = localStorage.length - 1; index >= 0; index -= 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(W4_ANCHOR_PREFIX)) continue;
      const anchor = parseW4RecoveryAnchor(localStorage.getItem(key));
      if (anchor && anchor.actionId === actionId && anchor.draftGeneration === draftGeneration)
        localStorage.removeItem(key);
    }
  } catch {
    /* 存储不可用：内存态仍清除。 */
  }
}

/** 锚分区的**已认证记忆**：最近一次带 `pairingScope + hostId` 的 send-info 视为
 *  已认证配对。冷挂载（send-info 未返回 / 切到不带分区字段的通道）据此恢复原稿
 *  保护，不依赖当前 `send-info.route`。按线程持久化，只含分区与时间，不含凭据。 */
const W4_PAIRING_PREFIX = "tuvis:w4-pairing:v1:";

interface W4ConfirmedPairing {
  pairingScope: string;
  hostId: string;
  at: number;
}

function w4PairingKey(threadId: string): string {
  return `${W4_PAIRING_PREFIX}${JSON.stringify([threadId])}`;
}

function persistW4ConfirmedPairing(threadId: string, pairingScope: string, hostId: string): void {
  try {
    localStorage.setItem(
      w4PairingKey(threadId),
      JSON.stringify({ pairingScope, hostId, at: Date.now() })
    );
  } catch {
    /* 存储不可用：当前挂载仍可凭 live send-info 判定；冷挂载按锚自证/不可确认处理。 */
  }
}

function readW4ConfirmedPairing(threadId: string): W4ConfirmedPairing | null {
  try {
    const raw = localStorage.getItem(w4PairingKey(threadId));
    const value = raw ? (JSON.parse(raw) as Partial<W4ConfirmedPairing> | null) : null;
    return value &&
      typeof value.pairingScope === "string" &&
      !!value.pairingScope &&
      typeof value.hostId === "string" &&
      !!value.hostId
      ? {
          pairingScope: value.pairingScope,
          hostId: value.hostId,
          at: typeof value.at === "number" ? value.at : 0,
        }
      : null;
  } catch {
    return null;
  }
}

/** 锚库读取结果：**区分「确实没有锚」与「不可确认」**。
 *  - `ok:false` = 存储不可读，或前缀内出现无法解析的值（可能是被写坏的原稿保护）
 *    —— 调用方必须禁止普通发送，不能当「无锚」放行。 */
type W4AnchorStoreRead =
  | { ok: true; anchors: W4RecoveryAnchor[] }
  | { ok: false; reason: "storage_unavailable" | "corrupt_anchor" };

function readW4AnchorStore(): W4AnchorStoreRead {
  const anchors: W4RecoveryAnchor[] = [];
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(W4_ANCHOR_PREFIX)) continue;
      const raw = localStorage.getItem(key);
      const anchor = parseW4RecoveryAnchor(raw);
      if (!anchor) {
        // 前缀内**任何**键的存在都说明本机曾建立过原稿保护：坏 JSON、空白值、
        // 缺字段都不得当成"没有锚"（否则一条被写坏的保护会放行普通发送）。
        return { ok: false, reason: "corrupt_anchor" };
      }
      anchors.push(anchor);
    }
  } catch {
    return { ok: false, reason: "storage_unavailable" };
  }
  return { ok: true, anchors };
}

/** 锚查询结果（保护判据的唯一来源，独立于 `send-info.route`）。
 *
 *  - `none`：确认本线程无锚 → 普通发送可继续；
 *  - `unknown`：不可确认（存储不可读 / 坏值 / 多配对无法消歧）→ 禁止普通发送；
 *  - `anchor`：原稿受保护。`pairingConfirmed` 表示锚的配对范围与当前已认证
 *    配对一致；`hostMatchesCurrent` 表示宿主未换代（换代仍保护，但禁止 verify）。 */
type W4AnchorLookup =
  | { kind: "none" }
  | { kind: "unknown"; reason: "storage_unavailable" | "corrupt_anchor" | "ambiguous_pairing" }
  | {
      kind: "anchor";
      anchor: W4RecoveryAnchor;
      pairingConfirmed: boolean;
      hostMatchesCurrent: boolean;
    };

function lookupW4Anchor(input: {
  agentType: string | undefined;
  form: string | undefined;
  threadId: string;
  pairingScope?: string;
  hostId?: string;
  fallbackPairingScope?: string | null;
  fallbackHostId?: string | null;
  confirmedPairing: W4ConfirmedPairing | null;
}): W4AnchorLookup {
  if (input.agentType !== "codex" || input.form !== "app") return { kind: "none" };
  const store = readW4AnchorStore();
  if (!store.ok) return { kind: "unknown", reason: store.reason };
  const threadAnchors = store.anchors.filter((anchor) => anchor.threadId === input.threadId);
  if (threadAnchors.length === 0) return { kind: "none" };
  const liveScope = (input.pairingScope ?? input.fallbackPairingScope ?? "").trim() || null;
  const remembered = input.confirmedPairing;
  const scopes = Array.from(new Set(threadAnchors.map((anchor) => anchor.pairingScope)));
  let scope: string;
  let pairingConfirmed: boolean;
  if (liveScope && scopes.includes(liveScope)) {
    scope = liveScope;
    pairingConfirmed = true;
  } else if (liveScope) {
    // 当前已认证配对没有任何锚 = 重新配对：旧配对的锚不属于本代，普通发送可继续
    // （旧锚保留，回到原配对后仍可核对）。
    return { kind: "none" };
  } else if (remembered && scopes.includes(remembered.pairingScope)) {
    scope = remembered.pairingScope;
    pairingConfirmed = true;
  } else if (scopes.length === 1) {
    // 冷挂载、尚未拿到任何已认证配对：唯一配对范围的锚仍占用保护（锚自证），
    // 但 verify 资格不在（没有原挂载/资格）。
    scope = scopes[0];
    pairingConfirmed = false;
  } else {
    // 多个配对范围都有锚且当前无已认证配对：无法消歧，保守按不可确认处理。
    return { kind: "unknown", reason: "ambiguous_pairing" };
  }
  const candidates = threadAnchors.filter((anchor) => anchor.pairingScope === scope);
  candidates.sort((left, right) =>
    right.createdAt === left.createdAt
      ? left.actionId.localeCompare(right.actionId)
      : right.createdAt - left.createdAt
  );
  const anchor = candidates[0];
  const currentHost =
    (input.hostId ?? input.fallbackHostId ?? remembered?.hostId ?? "").trim() || null;
  return {
    kind: "anchor",
    anchor,
    pairingConfirmed,
    hostMatchesCurrent: currentHost !== null && anchor.hostId === currentHost,
  };
}

/** 实际 POST 正文（附件标记行与发送路径同一口径）——摘要必须 hash 这份字节。 */
function w4PostPayload(text: string, attachments: ComposerAttachment[]): string {
  const ready = attachments.filter((a) => !a.uploadOnly && a.status === "ready" && a.path);
  const markup = attachmentMarkup(ready);
  return markup ? `${text}\n${markup}` : text;
}

/** 原生队列阶段（手机侧展示档；与服务端 `phase` 的映射见 `nativeQueueVariant`）。
 *  `pending` = `about_to_spawn`（写前冻结事务已提交、CLI 尚在途）：既不是「已入队」，
 *  也不是未知终态——只表示「已提交、等待确认」。 */
type NativeQueueVariant = "pending" | "queued" | "observed" | "replied" | "not_sent" | "unknown";

/** 非终态阶段的单调序：`pending` < `queued` < `observed`。
 *  `replied` / `not_sent` 是**终态**（结算即写入已结算集合，晚到的任何阶段都丢弃）；
 *  `unknown` 分两种：服务端终态（不可推翻）与本地未确认（`provisional`，可由原票
 *  只读核对的 `replied`/`not_sent` 收敛）。终态不参与此序比较。 */
const NATIVE_QUEUE_RANK: Record<NativeQueueVariant, number> = {
  pending: 0,
  queued: 1,
  observed: 2,
  replied: 3,
  not_sent: 3,
  unknown: 4,
};

/** 终态判定：`unknown` 只有服务端结论才是终态；本地未确认 unknown 可收敛。 */
function isNativeQueueTerminalVariant(variant: NativeQueueVariant, provisional = false): boolean {
  return variant === "replied" || variant === "not_sent" || (variant === "unknown" && !provisional);
}

/** 有界只读轮询：步长 2s、上限 180s（§6.2）。 */
const NATIVE_QUEUE_POLL_MS = 2000;
const NATIVE_QUEUE_POLL_MAX_MS = 180_000;
/** 手动只读核对的单次时限（独立于 180s 自动轮询预算）。 */
const NATIVE_QUEUE_MANUAL_TIMEOUT_MS = 10_000;

/** 本地恢复锚（§6.3）：点击发送**前**持久化，按
 *  `(pairingScope, hostId, threadId)` 定位（真实未决 `send-info` 可能不带
 *  `hostGenerationDigest`，不能因此丢掉恢复/只读核对入口）。
 *  宿主代际摘要随锚记录，仅在两侧都拿到摘要时做换代判定。
 *  只含服务端签发的动作 ID/票据与草稿版本，不含正文。
 *
 *  `ownerToken` 是**不可复用的草稿所有者代际**（每次组件挂载新生成）：跨重挂后
 *  即使草稿版本号碰撞（新挂载从 0 起、恰与提交时版本相同），旧动作的
 *  observed/replied 也不能清掉新所有者刚编辑的新稿。
 *
 *  `deadlineAt` 是**首次发送时**建立的 180 秒硬截止：重挂/刷新沿用，不重新计时。 */
interface NativeQueueAnchor {
  actionId: string;
  actionTicket: string;
  threadId: string;
  scopeKey: string;
  draftVersion: number;
  textVersion: number;
  textDigest?: string;
  /** 宿主代际摘要（可选：未决 send-info 可能不申报）。 */
  hostGenerationDigest?: string;
  /** 草稿所有者代际（每次挂载新生成，不复用）。 */
  ownerToken: string;
  /** 锚建立时刻（旧锚缺 `deadlineAt` 时用于补算 180s 截止）。 */
  createdAt?: number;
  /** 首次发送建立的 180s 硬截止（epoch ms）。 */
  deadlineAt?: number;
  /** **入队/观察证据**（按动作持久化）：`queued`/`observed` 一旦取得，`not_sent`
   *  就是非法倒退——重挂/刷新后仍须拒绝迟到拒绝结论（不得解锚/领新票）。 */
  admission?: "queued" | "observed";
}

/** 作用域锚（兼容旧读取方的共享槽）。 */
const NQ_SCOPE_ANCHOR_PREFIX = "tuvis:nq:v2:";
/** 按动作持久化的恢复锚（双标签页/双挂载互不覆盖/删除）。
 *  前缀与作用域锚（`tuvis:nq:v2:`）**故意不同**：旧读取方只认作用域锚。 */
const NQ_ACTION_ANCHOR_PREFIX = "tuvis:nq-anchor:v1:";
/** 已消费（replied/not_sent）票据账本：**按 `(scopeKey, actionId)` 独立键**持久化，
 *  旧 actionId/ticket 不可复活；共享作用域槽只作为历史读取（非权威索引）。 */
const NQ_SETTLED_PREFIX = "tuvis:nq-settled:v1:";

function nativeQueueActionAnchorKey(scopeKey: string, actionId: string): string {
  return `${NQ_ACTION_ANCHOR_PREFIX}${JSON.stringify([scopeKey, actionId])}`;
}

function nativeQueueSettledKey(scopeKey: string, actionId: string): string {
  return `${NQ_SETTLED_PREFIX}${JSON.stringify([scopeKey, actionId])}`;
}

/** 解出作用域键的三元组 `[pairingScope, hostId, threadId]`；损坏/旧格式 → null。 */
function nativeQueueScopeParts(scopeKey: string | null): [string, string, string] | null {
  if (!scopeKey || !scopeKey.startsWith(NQ_SCOPE_ANCHOR_PREFIX)) return null;
  try {
    const parts = JSON.parse(scopeKey.slice(NQ_SCOPE_ANCHOR_PREFIX.length)) as unknown;
    if (!Array.isArray(parts) || parts.length < 3) return null;
    const [pairingScope, hostId, threadId] = parts;
    return typeof pairingScope === "string" &&
      typeof hostId === "string" &&
      typeof threadId === "string"
      ? [pairingScope, hostId, threadId]
      : null;
  } catch {
    return null;
  }
}

interface NativeQueueSettledTicket {
  actionId: string;
  actionTicket: string;
}

/** 解析一张已结算票据记录（按动作键存单对象；旧共享槽存数组，两者都认）。 */
function parseNativeQueueSettledEntry(raw: string | null): NativeQueueSettledTicket[] {
  try {
    const parsed = raw ? (JSON.parse(raw) as unknown) : null;
    if (Array.isArray(parsed)) {
      return parsed.filter(
        (entry): entry is NativeQueueSettledTicket =>
          !!entry &&
          typeof entry === "object" &&
          typeof (entry as { actionId?: unknown }).actionId === "string" &&
          typeof (entry as { actionTicket?: unknown }).actionTicket === "string"
      );
    }
    return parsed &&
      typeof parsed === "object" &&
      typeof (parsed as { actionId?: unknown }).actionId === "string" &&
      typeof (parsed as { actionTicket?: unknown }).actionTicket === "string"
      ? [parsed as NativeQueueSettledTicket]
      : [];
  } catch {
    return [];
  }
}

/** 读取本作用域的全部已消费票据：**按 `(scopeKey, actionId)` 独立键为权威**；
 *  旧共享槽（`tuvis:nq-settled:v1:<scopeKey>`）只作向后兼容的只读来源。 */
function readNativeQueueSettledTickets(scopeKey: string | null): NativeQueueSettledTicket[] {
  if (!scopeKey) return [];
  const tickets: NativeQueueSettledTicket[] = [];
  const seen = new Set<string>();
  const push = (entries: NativeQueueSettledTicket[]) => {
    for (const entry of entries) {
      const id = JSON.stringify([entry.actionId, entry.actionTicket]);
      if (seen.has(id)) continue;
      seen.add(id);
      tickets.push(entry);
    }
  };
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_SETTLED_PREFIX)) continue;
      const raw = localStorage.getItem(key);
      if (key === `${NQ_SETTLED_PREFIX}${scopeKey}`) {
        // 旧共享槽：只读兼容（本实现不再写入）。
        push(parseNativeQueueSettledEntry(raw));
        continue;
      }
      try {
        const parts = JSON.parse(key.slice(NQ_SETTLED_PREFIX.length)) as unknown;
        if (!Array.isArray(parts) || parts[0] !== scopeKey) continue;
      } catch {
        continue;
      }
      push(parseNativeQueueSettledEntry(raw));
    }
  } catch {
    return tickets;
  }
  return tickets;
}

/** 记录一张**已消费**票据（replied/not_sent）。
 *  **按 `(scopeKey, actionId)` 独立键持久化**：双标签页/双挂载各自结算不同票时
 *  互不覆盖、不丢票（不再对共享槽做读-改-写）。
 *  返回是否已持久化成功（含「本来就有」）：失败时调用方必须**保留恢复锚**，
 *  待下次挂载/核对重试，绝不能先删锚留下无法复现的已结算事实。 */
function persistNativeQueueSettledTicket(
  scopeKey: string,
  actionId: string,
  actionTicket: string
): boolean {
  try {
    const entries = readNativeQueueSettledTickets(scopeKey);
    if (
      entries.some(
        (entry) =>
          entry.actionId === actionId ||
          // 空票只按动作去重：无票结算（发现建立的临时锚）也应记录动作已消费，
          // 不能让「已有一张无票记录」吞掉另一动作的结算写入。
          (actionTicket !== "" && entry.actionTicket === actionTicket)
      )
    )
      return true;
    localStorage.setItem(
      nativeQueueSettledKey(scopeKey, actionId),
      JSON.stringify({ actionId, actionTicket })
    );
  } catch {
    return false;
  }
  // 有界修剪（尽力而为）：只删本作用域最老的按动作键，不影响其它作用域/动作。
  try {
    const keys: string[] = [];
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_SETTLED_PREFIX)) continue;
      try {
        const parts = JSON.parse(key.slice(NQ_SETTLED_PREFIX.length)) as unknown;
        if (Array.isArray(parts) && parts[0] === scopeKey) keys.push(key);
      } catch {
        /* 旧共享槽/损坏键：不修剪。 */
      }
    }
    if (keys.length > 200) {
      for (const key of keys.slice(0, keys.length - 200)) localStorage.removeItem(key);
    }
  } catch {
    /* 修剪失败不影响已落盘事实。 */
  }
  return true;
}

/** 该票是否已在本作用域消费（actionId 或 ticket 任一命中即拒绝发送）。 */
function nativeQueueTicketSettled(
  scopeKey: string | null,
  ticket: { actionId: string; actionTicket: string }
): boolean {
  return readNativeQueueSettledTickets(scopeKey).some(
    (entry) =>
      entry.actionId === ticket.actionId ||
      // 空票不参与票据比对（无票结算记录只按 actionId 禁旧票）。
      (!!ticket.actionTicket && entry.actionTicket === ticket.actionTicket)
  );
}

/** 原生队列恢复键（§6.3）：配对外分区 + 宿主 + 线程 ID。宿主代际摘要不再作为
 *  键控条件（真实未决 `send-info` 可能缺它）；换代判定移到锚内摘要的显式比较。 */
export function nativeQueueRecoveryKey(
  session: MessageComposerProps["session"],
  info: SendInfo | null
): string | null {
  if (session.agentType !== "codex" || session.form !== "app") return null;
  if (!info?.pairingScope || !info.hostId) return null;
  return `${NQ_SCOPE_ANCHOR_PREFIX}${JSON.stringify([info.pairingScope, info.hostId, session.id])}`;
}

/** 草稿所有者代际序列（模块级单调，避免重挂后复用同一 token）。 */
let nativeQueueOwnerSequence = 0;
function newNativeQueueOwnerToken(): string {
  nativeQueueOwnerSequence += 1;
  return `nqo-${Date.now().toString(36)}-${nativeQueueOwnerSequence}-${Math.random()
    .toString(36)
    .slice(2, 10)}`;
}

function parseNativeQueueAnchor(raw: string | null | undefined): NativeQueueAnchor | null {
  try {
    const entry = raw && (JSON.parse(raw) as Partial<NativeQueueAnchor> | null);
    return entry &&
      typeof entry.actionId === "string" &&
      entry.actionId &&
      typeof entry.actionTicket === "string" &&
      entry.actionTicket &&
      typeof entry.threadId === "string" &&
      typeof entry.draftVersion === "number" &&
      typeof entry.textVersion === "number" &&
      typeof entry.scopeKey === "string"
      ? ({
          ...entry,
          ownerToken: typeof entry.ownerToken === "string" ? entry.ownerToken : "",
          admission:
            entry.admission === "observed"
              ? "observed"
              : entry.admission === "queued"
                ? "queued"
                : undefined,
        } as NativeQueueAnchor)
      : null;
  } catch {
    return null;
  }
}

function readNativeQueueAnchor(key: string): NativeQueueAnchor | null {
  try {
    return parseNativeQueueAnchor(localStorage.getItem(key));
  } catch {
    return null;
  }
}

/** 读取某动作的持久锚（提交点重读：另一标签/旧挂载留下的同动作未决锚）。 */
function readNativeQueueAnchorByAction(
  scopeKey: string,
  actionId: string
): NativeQueueAnchor | null {
  try {
    return parseNativeQueueAnchor(
      localStorage.getItem(nativeQueueActionAnchorKey(scopeKey, actionId))
    );
  } catch {
    return null;
  }
}

/** 枚举本作用域的全部持久锚（作用域锚 + 按动作锚，按 actionId 去重）。
 *  双标签页/双挂载各自按动作写入，不互相覆盖；恢复时取仍未结算的最新一张。 */
function readNativeQueueScopeAnchors(scopeKey: string): NativeQueueAnchor[] {
  const seen = new Set<string>();
  const anchors: NativeQueueAnchor[] = [];
  const push = (anchor: NativeQueueAnchor | null) => {
    if (!anchor || seen.has(anchor.actionId)) return;
    seen.add(anchor.actionId);
    anchors.push(anchor);
  };
  push(readNativeQueueAnchor(scopeKey));
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_ACTION_ANCHOR_PREFIX)) continue;
      const entry = parseNativeQueueAnchor(localStorage.getItem(key));
      if (entry?.scopeKey === scopeKey) push(entry);
    }
  } catch {
    /* 存储不可用：至少返回作用域锚。 */
  }
  return anchors;
}

/** 移除某动作的持久锚：只删该动作自己的按动作键；作用域锚仅当仍指向它时移除。 */
function removeNativeQueueAnchor(scopeKey: string, actionId: string): void {
  try {
    if (readNativeQueueAnchor(scopeKey)?.actionId === actionId) localStorage.removeItem(scopeKey);
  } catch {
    /* 存储不可用：内存锚仍会清除。 */
  }
  try {
    localStorage.removeItem(nativeQueueActionAnchorKey(scopeKey, actionId));
  } catch {
    /* 同上。 */
  }
}

function nativeQueueAnchorRecency(anchor: NativeQueueAnchor): number {
  if (anchor.deadlineAt !== undefined) return anchor.deadlineAt;
  if (anchor.createdAt !== undefined) return anchor.createdAt;
  return 0;
}

/** 按「当前已确认的配对分区 + 宿主 + 线程」枚举本机持久锚的作用域键（取仍未结算的
 *  最新一张）。**跨配对隔离**：只按 threadId 从全 origin 取锚，会把旧配对（重配/
 *  换设备）留下的票当成当前分区的未决事实；冷挂载没有当前分区时更不得复用旧票。
 *  真实 `desktop_ipc` send-info 不带 `pairingScope/hostId`，此时由调用方提供**最近一次
 *  已确认**的分区（本挂载内），而不是退化成「任意线程锚」。 */
function findNativeQueueThreadScopeKey(
  threadId: string,
  pairing: { pairingScope: string; hostId: string }
): string | null {
  let chosen: NativeQueueAnchor | null = null;
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key) continue;
      if (!key.startsWith(NQ_ACTION_ANCHOR_PREFIX) && !key.startsWith(NQ_SCOPE_ANCHOR_PREFIX))
        continue;
      const anchor = parseNativeQueueAnchor(localStorage.getItem(key));
      if (!anchor || anchor.threadId !== threadId) continue;
      const parts = nativeQueueScopeParts(anchor.scopeKey);
      if (
        !parts ||
        parts[0] !== pairing.pairingScope ||
        parts[1] !== pairing.hostId ||
        parts[2] !== threadId
      )
        continue;
      if (chosen === null || nativeQueueAnchorRecency(anchor) > nativeQueueAnchorRecency(chosen))
        chosen = anchor;
    }
  } catch {
    /* 存储读异常：用已枚举到的部分。 */
  }
  return chosen === null ? null : chosen.scopeKey;
}

/** **入队/观察证据**写入（按动作持久化）：取得 `queued`/`observed` 后，重挂/刷新
 *  也必须拒绝迟到的 `not_sent`（不得倒退/解锚/领新票）。
 *  只更新本动作自己的锚（作用域锚仅在仍指向它时更新），临时只读锚（无原票）不落盘。 */
function recordNativeQueueAdmission(
  scopeKey: string,
  actionId: string,
  admission: "queued" | "observed"
): void {
  try {
    for (const key of [scopeKey, nativeQueueActionAnchorKey(scopeKey, actionId)]) {
      const anchor = readNativeQueueAnchor(key);
      if (!anchor || anchor.actionId !== actionId || anchor.scopeKey !== scopeKey) continue;
      // 临时只读锚（无服务端原票）不属于本端提交点，不写持久证据。
      if (!anchor.actionTicket) continue;
      if (anchor.admission === "observed") continue;
      if (anchor.admission === "queued" && admission === "queued") continue;
      localStorage.setItem(key, JSON.stringify({ ...anchor, admission }));
    }
  } catch {
    /* 证据写入失败：本页仍按内存阶段判定，重挂后由服务端核对兜底。 */
  }
}

/** 服务端 `status` / `phase` → 手机侧展示档。读不出（旧后端/未知码）→ null，
 *  调用方按「无结论」保守处理，绝不猜。 */
function nativeQueueVariant(view: { status?: string; phase?: string }): NativeQueueVariant | null {
  // **phase 优先于 status**：`about_to_spawn` 的 status 与 queued 同形，但写前冻结
  //  只证明「可能已提交」，绝不显示「已入队」。
  if (view.phase === "about_to_spawn") return "pending";
  switch (view.status) {
    case "desktop_native_queue_queued":
      return "queued";
    case "desktop_native_queue_observed":
      return "observed";
    case "desktop_native_queue_replied":
      return "replied";
    case "desktop_native_queue_not_sent":
      return "not_sent";
    case "desktop_native_queue_unknown":
      return "unknown";
  }
  switch (view.phase) {
    case "queued_waiting":
      return "queued";
    case "observed_in_thread":
      return "observed";
    case "replied_completed":
      return "replied";
    case "not_sent":
      return "not_sent";
    case "unknown":
      return "unknown";
    default:
      return null;
  }
}

/** 原生队列拒绝/未知理由码的可读文案（词表内给具体原因，词表外返回 null——
 *  不把机器码当文案，也不猜）。 */
function nativeQueueReasonCopy(reasonCode: string | null | undefined): string | null {
  switch (reasonCode) {
    case "nq_cli_timeout":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliTimeout");
    case "nq_cli_exit_nonzero":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliExit");
    case "nq_cli_no_queue_id":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_noQueueId");
    case "nq_ledger_commit_failed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ledger");
    case "nq_interrupted_in_flight":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_interrupted");
    case "nq_ticket_expired":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ticketExpired");
    case "nq_ambiguous_user_messages":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ambiguousUser");
    case "nq_turn_relation_unclear":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_turnRelation");
    case "nq_rollout_generation_changed":
    case "nq_host_generation_changed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_generationChanged");
    case "nq_rollout_malformed":
    case "nq_rollout_prefix_mismatch":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_historyUnreadable");
    case "nq_cli_object_changed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliObjectChanged");
    case "nq_freeze_task_failed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_freezeTaskFailed");
    case "nq_action_unresolved":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_actionUnresolved");
    default:
      return null;
  }
}

function sendDisabledCopy(info: SendInfo): string {
  // M2（Windows Codex App 文本路由）：**服务端投影优先**。
  //
  // 红线（设计 §4「隔绝 IPC 灰灯」）：有 M2 投影时，当前资格与原因一律以
  // 服务端下发的 `codexWindowsText` 为准——**旧 IPC 灰灯（`codexState.stale` /
  // `availability` / `codexAdapt` 观察）不得覆盖 `injectable` 或 `reasonCode`**，
  // 也不得在兼容显式开启时影响当前原生动作。
  //
  // 这里**不新增任何本地选路分支**：只是把服务端已经算好的 `presentation` /
  // `reasonCode` 翻译成文案（映射表在 `src/lib/codex-windows-text-status.ts`）。
  const m2 = info.codexWindowsText;
  if (m2) {
    const presentation = windowsCodexTextPresentationCopy(m2);
    const reason = windowsCodexTextReasonCopy(m2.reasonCode ?? info.reasonCode);
    if (presentation) {
      // 精确原因码存在时给「资格句 + 原因句」；否则只给资格句。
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

export function digestUiaText(value: string): string {
  return digestDshSend(value);
}

function digestDshSend(value: string): string {
  return Array.from(hash(new TextEncoder().encode(value)), (byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
}

export default function MessageComposer({
  session,
  onQueueChanged,
  onUiaDelivered,
  onSendHistoryRefresh,
  conversationTarget,
  onNativeSnapshot,
  showConversation,
  nativeProcessFold,
  onSendGate,
  onSendInfo,
  onInteractionRoute,
  refreshSendInfoSignal = 0,
  disableTerminalProbes = false,
  allowLocalDraft = false,
  codexDisconnected = false,
  onPreviewAttachment,
  turnControl,
  dshTurnControl,
  editDraft,
  editDraftKey,
  onEditDraftConsumed,
  onEnqueueEditDraft,
  isEditDraftConsumed,
  queueOnlyBySession,
  onQueueOnlyChange,
  attachments: attachmentsProp,
  onAttachmentsChange,
  draftText,
  draftTextRevision,
  freezeDraftForSend,
  draftHostEpoch,
  draftUiaScopeKey,
  onDraftTextChange,
}: MessageComposerProps) {
  // OpenCode 策略未知时保留原生入口，旧工具等待 send-info。
  const currentTargetIdentity = JSON.stringify([
    session.agentType ?? null,
    session.dshInstanceId ?? null,
    session.id,
    session.form ?? null,
  ]);
  const currentTargetIdentityRef = useRef(currentTargetIdentity);
  /* eslint-disable react-hooks/refs -- 以下 3 处必须在**本次渲染内**对在飞回调可见：
     身份 / sendInfo / 可发送性任一变化若延到 useEffect，会留下"旧值仍有效"的一帧窗口，
     过期回调据此继续发送 = 双投风险。这是刻意保留的 render 期 ref 写入。 */
  currentTargetIdentityRef.current = currentTargetIdentity;
  const [sendInfoState, setSendInfoState] = useState<{
    identity: string;
    info: SendInfo;
  } | null>(null);
  const sendInfo = sendInfoState?.identity === currentTargetIdentity ? sendInfoState.info : null;
  const [uiaScopes, setUiaScopes] = useState<ReadonlyMap<string, string>>(() => new Map());
  const currentUiaScope = uiaRecoveryKey(session, sendInfo);
  const incompleteUiaScope =
    !!sendInfo &&
    (sendInfo.pairingScope !== undefined || sendInfo.hostId !== undefined) &&
    (!sendInfo.pairingScope || !sendInfo.hostId);
  const currentDraftScope = uiaRecoveryKey({ ...session, form: "app" }, sendInfo);
  // 资格、路由和票据刷新都不是配对失效。只在服务端明确给出新范围时切分。
  const previousUiaScope = uiaScopes.get(currentTargetIdentity);
  const uiaKey =
    currentUiaScope ??
    (uiaScopeConflicts(previousUiaScope, sendInfo) ? null : (previousUiaScope ?? null));
  const draftScopeReady =
    !incompleteUiaScope &&
    (draftUiaScopeKey === undefined ||
      (session.form === "app"
        ? draftUiaScopeKey === uiaKey
        : !currentDraftScope || draftUiaScopeKey === currentDraftScope));
  const sendingTargetIdentity = JSON.stringify([
    currentTargetIdentity,
    uiaKey,
    currentDraftScope ?? draftUiaScopeKey,
  ]);
  const sendInfoRef = useRef<SendInfo | null>(sendInfo);
  sendInfoRef.current = sendInfo;
  /** Task2：**单调目标代际**——形态/目标/资格/连接任一变化即 +1。身份字符串
   *  回到原值（CLI→App→同 ID CLI）时代际仍然前进，旧 await 回包因此不可复活。 */
  const targetGenerationRef = useRef(0);
  const targetGenerationSeenRef = useRef(currentTargetIdentity);
  /* 代际必须与"身份变化"同一次渲染内递增（抗竞态核心）。 */
  if (targetGenerationSeenRef.current !== currentTargetIdentity) {
    targetGenerationSeenRef.current = currentTargetIdentity;
    targetGenerationRef.current += 1;
  }
  const codexDisconnectedRef = useRef(codexDisconnected);
  if (codexDisconnectedRef.current !== codexDisconnected) {
    codexDisconnectedRef.current = codexDisconnected;
    // **AX 路由下不推进目标代际**（复审 Important-4）。
    //
    // `codexDisconnected` 是 Desktop IPC 的连接状态；IPC 抖动与 AX 目标无关。
    // 若这里无条件 +1，一次在途 AX 发送会在 `probeCardPresence` 等待期被
    // `staleTarget()` 误判失效（静默丢弃回执）。
    //
    // 判据：本条会话由 AX 通道服务时，连接抖动不构成"目标变了"。
    // 判据：本条会话由 AX/UIA 直写或原生队列服务时，连接抖动不构成"目标变了"。
    // M2 同理：服务端已判定本线程有资格（`native_ready` / `ipc_compat`）时，旧 IPC
    // 断链观察不推进代际——否则一次在途发送会被 `staleTarget()` 误判失效。
    const m2QualifiedNow = m2WindowsTextQualified(sendInfoRef.current);
    if (
      !isAxRoute(sendInfoRef.current) &&
      !isUiaRoute(sendInfoRef.current) &&
      !isNativeQueueRoute(sendInfoRef.current) &&
      !m2QualifiedNow
    ) {
      targetGenerationRef.current += 1;
    }
  }
  /* eslint-enable react-hooks/refs */
  const injectableNowRef = useRef(false);
  const unmountedRef = useRef(false);
  const [infoReady, setInfoReady] = useState(false);
  const [localSendInfoTick, setLocalSendInfoTick] = useState(0);
  const sendInfoRequestRef = useRef(0);
  const w4TicketDeadlineRef = useRef<{ id: string; wall: number; mono: number } | null>(null);
  const seenSendInfoSignalsRef = useRef({
    external: refreshSendInfoSignal,
    local: 0,
    route: 0,
    sessionId: session.id,
    instanceId: session.dshInstanceId,
    form: session.form,
  });
  const [localText, setLocalText] = useState("");
  const text = draftText ?? localText;
  const setText = onDraftTextChange ?? setLocalText;
  /** 仅未退役且明确授权的 Windows 保留旧链；缺字段不能作为授权。 */
  const routing = sendInfo?.openCodeRouting;
  const nativeOnly =
    session.agentType === "opencode" &&
    !(routing?.platform === "windows" && routing.policy === "legacy_compatible");

  /** 原生面板「交回旧路径」成功后的 send-info 重拉信号（路由以服务端为准） */
  const [routeReloadTick, setRouteReloadTick] = useState(0);
  /** 原生面板「退回旧输入区」的事实（每个会话只记一次）：
   *  - `declined`：候选被拒（旧队列未清等）或不可恢复错误 → 立刻恢复旧输入区 + 原因；
   *  - `returned`：用户显式交回成功（`abandoned` = 本次作废条数，0 = 普通交回）。 */
  const [routeFallback, setRouteFallback] = useState<RouteFallback | null>(null);
  /** 「重新进入原生交互」的在途/失败态（成功则重拉 send-info，路由以服务端为准） */
  const [reentry, setReentry] = useState<"idle" | "pending" | "failed" | "unconfirmed">("idle");
  const [reentryBinding, setReentryBinding] = useState<{
    sessionId: string;
    token: string;
    routeVersion: number;
  } | null>(null);
  const reentryRequestRef = useRef<{ requestId: string; bindingToken: string } | null>(null);
  const reentryBusyRef = useRef(false);
  const reentryEpochRef = useRef(0);
  useEffect(() => {
    reentryEpochRef.current += 1;
    reentryBusyRef.current = false;
    reentryRequestRef.current = null;
    // 会话切换：旧会话在途重入的迟到回执已被 epoch 隔离；展示态也必须复位，
    // 否则新会话的重入按钮被上一会话的 pending 卡死、失败/未确认提示跨会话遗留。
    setReentry("idle");
    return () => {
      reentryEpochRef.current += 1;
    };
  }, [session.id]);
  const fallenBack = routeFallback !== null && routeFallback.sessionId === session.id;
  const useLegacyRoute =
    !nativeOnly &&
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
      setSendInfoState(null);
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
  /** 隐式文件选择器 ref：「+」钮 click 转发 */
  const fileInputRef = useRef<HTMLInputElement>(null);
  /** 待发附件（2026-09-20）：uploading → ready（含落盘绝对路径）/ failed；
   *  发送时仅 ready 的拼内联标记行，failed 不上送（用户裁决：不做通用美化，
   *  附件路径是给 agent 读的） */
  const [localAttachments, setLocalAttachments] = useState<ComposerAttachment[]>([]);
  const attachments = attachmentsProp ?? localAttachments;
  const setAttachments = onAttachmentsChange ?? setLocalAttachments;
  const uploadEpochRef = useRef(0);
  /** 附件「?」说明展开态（2026-09-20 知情披露）：点开才显示，不平铺常驻 */
  const [attachHintOpen, setAttachHintOpen] = useState(false);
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
  const [sendingIdentity, setSendingIdentity] = useState<string | null>(null);
  const sending = sendingIdentity === sendingTargetIdentity;
  const setSending = useCallback(
    (value: boolean) => {
      setSendingIdentity((previous) =>
        value ? sendingTargetIdentity : previous === sendingTargetIdentity ? null : previous
      );
    },
    [sendingTargetIdentity, setSendingIdentity]
  );
  // 插队/撤回进行中（与发送互斥，防连点）
  const [busy, setBusy] = useState(false);
  const [storedReceipt, setReceipt] = useState<Receipt>(null);
  const mergeUiaReceipt = useCallback(
    (next: Extract<Receipt, { kind: "desktopUia" }>) => {
      setReceipt((previous) => {
        if (
          previous?.kind !== "desktopUia" ||
          previous.scopeKey !== next.scopeKey ||
          previous.actionId !== next.actionId
        )
          return next;
        const downgrade =
          previous.variant === "maybeSubmitted" &&
          (next.variant === "inProgress" || next.variant === "ticketRequired");
        const chosen = downgrade ? previous : next;
        return {
          ...chosen,
          text: chosen.text || previous.text || next.text,
          reasonCode: chosen.reasonCode ?? previous.reasonCode,
          desktopViewMayHaveChanged:
            previous.desktopViewMayHaveChanged || next.desktopViewMayHaveChanged,
          desktopMayHaveBeenForegrounded:
            previous.desktopMayHaveBeenForegrounded || next.desktopMayHaveBeenForegrounded,
        };
      });
    },
    [setReceipt]
  );
  const [composerMount] = useState(newActionId);
  const uiDraftHost = draftHostEpoch ?? composerMount;
  /** 路由键：只有当前 `send-info` 明确是原生队列且带配对外分区时才成立。 */
  const nqRouteKey = nativeQueueRecoveryKey(session, sendInfo);
  /** **当前已确认的配对外分区**：只由带 `pairingScope + hostId` 的实时 send-info 推进。
   *  orphan 恢复只允许落在这一分区——重配后旧配对锚不得再占用未决/禁发门；冷挂载
   *  从未确认过分区时，任何历史锚都不得被当成本分区的未决事实（不复用旧票/旧
   *  unknown）。用 state 而非 ref：它参与渲染期 orphan 判定，必须随渲染更新。 */
  const [confirmedNqPairing, setConfirmedNqPairing] = useState<{
    pairingScope: string;
    hostId: string;
  } | null>(
    sendInfo?.pairingScope && sendInfo?.hostId
      ? { pairingScope: sendInfo.pairingScope, hostId: sendInfo.hostId }
      : null
  );
  useEffect(() => {
    if (!sendInfo?.pairingScope || !sendInfo?.hostId) return;
    const next = { pairingScope: sendInfo.pairingScope, hostId: sendInfo.hostId };
    setConfirmedNqPairing((previous) =>
      previous && previous.pairingScope === next.pairingScope && previous.hostId === next.hostId
        ? previous
        : next
    );
  }, [sendInfo?.pairingScope, sendInfo?.hostId]);
  /** **切路分区权威源 = 本地持久锚**（P1）：真实 `desktop_ipc` send-info 不带
   *  `pairingScope/hostId`，此时若把恢复键判成 null，就会清掉内存锚、隐藏回执并
   *  解除发送门。分区只按「本线程在当前已确认配对分区内是否仍有未决锚（其次：已
   *  结算终态回执）」取，不依赖当前路由；切回原生队列后键值不变，原锚照常恢复。 */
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
  /** Windows 原生队列恢复键（须先于回执分区判定）。 */
  const nqKey = nqRouteKey ?? nqOrphanScopeKey;
  /** 当前资格是否仍由原生队列通道服务（发现只在这条通道上进行）。 */
  const nqRouteActive = isNativeQueueRoute(sendInfo);
  /** 原生队列回执的实时宿主代际：**两侧都有摘要且不等** = 回执属于旧宿主。 */
  const liveNqDigest = sendInfo?.hostGenerationDigest;
  const receipt =
    storedReceipt?.kind === "desktopUia" && storedReceipt.scopeKey !== uiaKey
      ? null
      : storedReceipt?.kind === "desktopNativeQueue" &&
          (storedReceipt.scopeKey !== nqKey ||
            // 已结算回执同样属于发起时的宿主：换代后不得跨代展示（内部状态另由
            // effect 清除；这里在渲染阶段就先隐藏，避免与批次提交顺序赛跑）。
            (!!storedReceipt.hostGenerationDigest &&
              !!liveNqDigest &&
              storedReceipt.hostGenerationDigest !== liveNqDigest))
        ? null
        : storedReceipt;
  /** 当前原生队列回执（已过分区门）。 */
  const nqReceipt = receipt?.kind === "desktopNativeQueue" ? receipt : null;
  const nqReceiptRef = useRef<Extract<Receipt, { kind: "desktopNativeQueue" }> | null>(nqReceipt);
  // eslint-disable-next-line react-hooks/refs -- 迟到核对须与本次渲染的回执比对，不能等待 effect。
  nqReceiptRef.current = nqReceipt;
  const uiaOwnerKey = uiaKey ? `${uiaKey}:owner:${uiDraftHost}` : null;
  const restoredUia = useMemo(
    () => (uiaKey && uiaOwnerKey ? (readUiaAnchor(uiaOwnerKey) ?? readUiaAnchor(uiaKey)) : null),
    [uiaKey, uiaOwnerKey]
  );
  const [uiaAnchors, setUiaAnchors] = useState<ReadonlyMap<string, UiaAnchor | null>>(
    () => new Map()
  );
  /** 已结算的 `[scopeKey, actionId]`（页面级事实）：结算后的共享槽空值、旧 restoredUia
   *  都只代表「这里曾经有过动作」，不能再占用发送入口，也不能挡住后来动作的发现。 */
  const uiaSettledRef = useRef(new Set<string>());
  /* eslint-disable react-hooks/refs -- 结算集合必须当帧参与判断：已结案的槽值等同于空槽，
     否则结案后跨标签写入的新锚永远填不进来，服务端发现也会被跳过。 */
  const activeUiaAnchor = (slotUia: UiaAnchor | null | undefined): UiaAnchor | null =>
    slotUia && !uiaSettledRef.current.has(JSON.stringify([uiaKey, slotUia.actionId]))
      ? slotUia
      : null;
  // 「槽内显式 null」是页面级空槽事实：不再回退到可能已被结算的 restoredUia。
  const uiaAnchor = uiaKey
    ? uiaAnchors.has(uiaKey)
      ? activeUiaAnchor(uiaAnchors.get(uiaKey))
      : activeUiaAnchor(restoredUia)
    : null;
  /* eslint-enable react-hooks/refs */
  const uiaUnresolved = uiaAnchor?.actionId;
  const uiaContext = useMemo(
    () => ({ key: uiaKey, identity: currentTargetIdentity }),
    [uiaKey, currentTargetIdentity]
  );
  const draftScopeView = {
    id: session.id,
    agentType: session.agentType,
    form: session.form,
    scopeKey: draftUiaScopeKey,
    incomplete: incompleteUiaScope,
    conflict: uiaScopeConflicts(draftUiaScopeKey ?? undefined, sendInfo),
  };
  const draftScopeViewRef = useRef(draftScopeView);
  // eslint-disable-next-line react-hooks/refs -- 迟回执须比对本次渲染的宿主，不能等待 effect。
  draftScopeViewRef.current = draftScopeView;
  const uiaContextRef = useRef(uiaContext);
  /* eslint-disable-next-line react-hooks/refs -- 同一渲染隔离原动作回包，不受选路或资格抖动影响。 */
  uiaContextRef.current = uiaContext;
  /** 发前同步复读原稿保护时读取的分区键（与渲染同帧）。 */
  const uiaKeyRef = useRef<string | null>(uiaKey);
  // eslint-disable-next-line react-hooks/refs -- 发前复读须与本次渲染的恢复键同一帧。
  uiaKeyRef.current = uiaKey;
  const uiaVisibleAnchorRef = useRef(uiaUnresolved);
  // eslint-disable-next-line react-hooks/refs -- 与作用域代际同一渲染更新，拒绝旧锚回包。
  uiaVisibleAnchorRef.current = uiaUnresolved;
  /* ===== Windows 原生队列（`desktop_native_queue`）本地恢复锚 =====
   * 与 UIA 锚**分开持有**：键控分区含 hostGenerationDigest（宿主换代即换键），
   * 且只在 `codex` + `form=app` 的获准卡上生效。 */
  const nqKeyRef = useRef(nqKey);
  // eslint-disable-next-line react-hooks/refs -- 迟到回包须比对本次渲染的分区，不能等待 effect。
  nqKeyRef.current = nqKey;
  /** 本次挂载的草稿所有者代际（不可复用）：旧挂载动作的 observed/replied
   *  即使草稿版本号碰撞，也不能清掉本挂载新编辑的草稿。 */
  const [nqOwnerToken] = useState(newNativeQueueOwnerToken);
  const [nqAnchor, setNqAnchor] = useState<NativeQueueAnchor | null>(null);
  const nqAnchorRef = useRef<NativeQueueAnchor | null>(nqAnchor);
  // eslint-disable-next-line react-hooks/refs -- 发送/回包同一帧读取当前锚，延一帧会串动作。
  nqAnchorRef.current = nqAnchor;
  /** 本页已结算（`replied`/`not_sent`）的动作键 `JSON.stringify([scopeKey, actionId])`：
   *  结算后的旧锚不得再占用发送入口；持久化账本在 `persistNativeQueueSettledTicket`。 */
  const nqSettledRef = useRef(new Set<string>());
  /** 动作**终态事实**（含服务端 `unknown`；本地未确认 `provisional` unknown 不入内）。
   *  终态一经落地，该动作晚到的任何阶段（含 unknown/observed/queued）一律丢弃。 */
  const nqTerminalRef = useRef(new Set<string>());
  /** **同步阶段事实**（§6.3-4 原子单调）：手动 GET 与自动 GET 可能同批落地，
   *  渲染快照（state/ref）尚未刷新；每次接纳阶段必须**同步**写这里，单调门只看它。
   *  `provisional` 标记本地未确认 unknown——它可被原票只读核对收敛，不构成终态。 */
  const nqStageRef = useRef<{
    actionId: string;
    scopeKey: string;
    variant: NativeQueueVariant;
    provisional: boolean;
  } | null>(null);
  /** actionId → 原票（GET 恢复/结算时用于记录已消费票据；锚结算后仍可查）。 */
  const nqTicketByActionRef = useRef(new Map<string, string>());
  /** 发送处理器同步在途门（防旧票与在途发送竞态；state 的 `sending` 有渲染延迟）。
   *  30 秒前台超时即释放（POST 可能永不落地，后续只走手动只读核对）。
   *  同时记录发起时的分区与宿主代际摘要：宿主换代/重配后旧 POST 的锁**不得**
   *  阻断新代只读发现（旧回包另有 epoch 门作废），否则新代「本线程是否仍有
   *  未决动作」永远没有结论，发送门只能等 30s 超时兜底。 */
  const nqSendInFlightRef = useRef<{
    epoch: number;
    scopeKey: string | null;
    digest?: string;
  } | null>(null);
  /** 在途 POST 收尾信号：同步锁释放后让线程发现 effect 重跑一次——同代 POST
   *  在途时发现被挡（结论由该 POST 单点给出）；旧代/旧分区 POST 收尾或超时后
   *  必须按**当前分区/代际**补发（或沿用仍在途的）发现，不能让发送门在「本代
   *  是否仍有未决动作」无结论时静默放开。 */
  const [nqSendInFlightTick, setNqSendInFlightTick] = useState(0);
  const releaseNqSendInFlight = useCallback((epoch?: number) => {
    const current = nqSendInFlightRef.current;
    if (current === null) return;
    if (epoch !== undefined && current.epoch !== epoch) return;
    nqSendInFlightRef.current = null;
    if (!unmountedRef.current) setNqSendInFlightTick((tick) => tick + 1);
  }, []);
  /** 180s 硬截止（§6.2/§P1-5）：手动与自动只读 GET 共用同一动作的截止时间；
   *  截止随锚持久化，重挂沿用首次发送的计时。 */
  const nqDeadlineRef = useRef<{ actionId: string; scopeKey: string; deadline: number } | null>(
    null
  );
  const nqDeadlineTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** 候选作用域代际：每个只读 GET 在**发起时**冻结代际，换代后迟到结果一律丢弃。 */
  const nqEpochRef = useRef(0);
  /** 手动核对单次在途门：同一动作同时只允许一次手动只读 GET。 */
  const nqManualCheckRef = useRef<{ actionId: string; controller: AbortController } | null>(null);
  const [nqChecking, setNqChecking] = useState(false);
  /** 线程发现 GET 在途：未收尾前禁止发送（发现可能揭示本线程仍存在的未决动作，
   *  先发新 POST 会在结论未知时再投一条）。 */
  const [nqDiscoveryPending, setNqDiscoveryPending] = useState(false);
  /** 在途原生队列 GET 的中止器（到 180s 硬截止/终态结算/换代/卸载时统一 abort）。 */
  const nqGetsRef = useRef(new Set<AbortController>());
  /** 最近一次恢复作用域：换卡/重配（键变化）立即作废旧作用域的全部在途 GET。 */
  const nqScopeKeyRef = useRef(nqKey);
  /** 最近一次**实时**宿主代际摘要（只在实时摘要存在时更新）：两侧都有摘要且
   *  不等 = 宿主换代。换代即冻结代际并隐藏旧代际回执——已结算的 `replied` /
   *  `not_sent` 也属于旧宿主，不得跨代展示；`undefined`（资格刷新撤掉摘要）
   *  不构成换代证据，不做任何清稿/隐藏。 */
  const nqGenerationRef = useRef<string | undefined>(undefined);
  /** **当前分区最后一次确认的宿主代际**（只在实时摘要存在时推进，缺摘要不抹除）：
   *  发现归属与旧 POST 锁判定都回退到它——资格刷新短暂撤掉摘要不是换代证据，
   *  也不能把已确认的旧代 POST 误认成同代。换分区后由新分区摘要重新确认。 */
  const nqConfirmedGenerationRef = useRef<{ scopeKey: string; digest: string } | null>(null);
  /** 宿主换代后**清除**旧代际原生队列回执的内部状态（渲染门已先隐藏展示；
   *  这里补一步，避免实时摘要之后回到旧值让旧回执复活）。 */
  useEffect(() => {
    if (storedReceipt?.kind !== "desktopNativeQueue") return;
    if (!storedReceipt.hostGenerationDigest || !liveNqDigest) return;
    if (storedReceipt.hostGenerationDigest === liveNqDigest) return;
    nqStageRef.current = null;
    setReceipt(null);
  }, [storedReceipt, liveNqDigest]);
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
    draftVersion: number;
    textVersion: number;
  } | null>(null);
  /** Q2：草稿版本号——用户编辑正文/附件即前移。后继实际提交的是原动作的原文，
   *  只有「发起人工继续后未再编辑」的草稿（= 仍是实际提交的那份）才允许被
   *  成功/入队清理；在途编辑出的新草稿绝不代清。 */
  const draftVersionRef = useRef(0);
  // 成功回执独立核对正文版本，附件改动不会影响已发送正文的清理。
  const textVersionRef = useRef(0);
  /** 页面级 W4 模式仅用于「本页曾进入过 W4 流程」的初始提示态；发送/选定判定
   *  一律由 `w4Selection` 与持久锚决定（弃稿后必须能回到普通发送）。 */
  const [, setW4Mode] = useState(() => w4PageMode);
  /** P1-1 显式状态机：`selected`（含 bind 未确认）→ `bound` → `checkOnly`；
   *  `discarded` 只由明确弃稿入口进入（结束原草稿代际并清稿）。
   *  `bindState` 与 `selection` 同刻写入；只有 `bound` 且回执匹配同次 bind 才
   *  允许 `verify_refusal`。 */
  const [w4Selection, setW4Selection] = useState<{
    identity: string;
    scope: string | null;
    actionId: string;
    actionTicket: string;
    text: string;
    revision: number;
    localVersion: number;
    wall: number;
    mono: number;
    /** P1-1：本次选定的草稿代际与摘要（与原动作恢复锚同刻冻结）。 */
    draftGeneration: string;
    payloadDigest: string;
    /** 原挂载身份（决定 verify_refusal 是否仍属「原挂载」）。 */
    mount: string;
    hostEpoch: string;
    /** 状态机相位：`binding` = 选定后 bind 尚未收到匹配回执；`bound` = 已选定
     *  （可一次验拒）；`checkOnly` = 验拒已发出/已终结，此后仅核对。 */
    bindState: "binding" | "bound" | "checkOnly";
    /** 与本次 bind 请求一一对应的随机标识（回执必须原样匹配）。 */
    bindRequestId: string;
  } | null>(null);
  /** 明确弃稿后的展示事实（原代际已结束；不自动复制旧正文）。 */
  const [w4DiscardedNotice, setW4DiscardedNotice] = useState(false);
  const w4Abandoned = useRef(w4PageAbandoned);
  const [w4AbandonedNotice, setW4AbandonedNotice] = useState(() => w4PageMode);
  /** P1-1：锚查询结果（`none` / `unknown` / `anchor`）——渲染期展示与发送前同步
   *  复读共用同一判定；`unknown` 与 `anchor` 都禁止普通发送。 */
  const [w4StoredAnchor, setW4StoredAnchor] = useState<W4AnchorLookup>({ kind: "none" });
  /** 选定票据是否已过期（渲染期镜像；真值在 effect 里按真实时钟重算，渲染不读时钟）。 */
  const [w4TicketExpired, setW4TicketExpired] = useState(false);
  /** 本页已发送过 `verify_refusal` 的动作（**最多一次**；不持久化）。 */
  const w4VerifyAttemptedRef = useRef(new Set<string>());
  /** 「真实按钮可触发一次验拒」的渲染期镜像：由 effect 用**完整资格**重算
   *  （effect 内可合法读取 ref/时钟）；渲染期只读 state，点击时另有同步资格复核。 */
  const [w4VerifyReady, setW4VerifyReady] = useState(false);
  /** 选定票据到期的渲染期镜像：定时器在 effect 内按真实时钟重算（渲染不读时钟）。 */
  useEffect(() => {
    const check = () => {
      setW4TicketExpired(
        !!w4Selection && (Date.now() >= w4Selection.wall || performance.now() >= w4Selection.mono)
      );
    };
    check();
    const timer = setInterval(check, 1000);
    return () => clearInterval(timer);
  }, [w4Selection]);
  /** bind 回执等待器（按 bindRequestId）：只有收到**同次请求**的回执才放行
   *  verify_refusal；回执缺失/失败/超时一律只核对、零验拒。 */
  const w4BindWaitersRef = useRef(
    new Map<
      string,
      { promise: Promise<"bound" | "failed">; settle: (v: "bound" | "failed") => void }
    >()
  );
  /** 已收到**匹配 bind 回执**的代际键（`actionId|draftGeneration`，**同步**写入）：
   *  await 回执后同一拍即可用于验拒资格判断，不必等 React 重渲染。 */
  const w4BoundReceiptsRef = useRef(new Set<string>());
  /** bind 已**不可逆失败/超时/失配**的请求标识：迟到成功回包不得再登记 bound。 */
  const w4BindFailedRef = useRef(new Set<string>());
  /* 渲染期只读的**状态镜像**（refs 供同步判定，state 供 UI）。
     React 规则禁止渲染期读 ref，故把「已验拒」「bind 已失败」各镜像一份。 */
  /** 仅供 effect 内判定使用的最小镜像（验证：状态标签渲染需要）。 */
  const [w4VerifyAttemptedIds, setW4VerifyAttemptedIds] = useState<string[]>([]);
  const [w4BindFailedIds, setW4BindFailedIds] = useState<string[]>([]);
  const markW4VerifyAttempted = useCallback((actionId: string) => {
    w4VerifyAttemptedRef.current.add(actionId);
    setW4VerifyAttemptedIds((previous) =>
      previous.includes(actionId) ? previous : [...previous, actionId]
    );
  }, []);
  const markW4BindFailed = useCallback((requestId: string) => {
    w4BindFailedRef.current.add(requestId);
    setW4BindFailedIds((previous) =>
      previous.includes(requestId) ? previous : [...previous, requestId]
    );
  }, []);
  // eslint-disable-next-line react-hooks/refs -- 同一渲染帧冻结本地草稿版本。
  const revision = draftTextRevision ?? draftVersionRef.current;
  const w4CurrentRef = useRef({
    identity: currentTargetIdentity,
    scope: uiaKey,
    text,
    revision,
    selection: w4Selection,
  });
  // 在途发送在实际 POST 前读取最新草稿，而不是点击时的闭包。
  // eslint-disable-next-line react-hooks/refs
  w4CurrentRef.current = {
    identity: currentTargetIdentity,
    scope: uiaKey,
    text,
    revision,
    selection: w4Selection,
  };
  /** 当前附件集合（verify 的摘要按**实际 POST 正文**现算，不在每次渲染 hash）。 */
  const w4AttachmentsRef = useRef(attachments);
  // eslint-disable-next-line react-hooks/refs -- 发前复读须与本次渲染的附件同一帧。
  w4AttachmentsRef.current = attachments;
  /** 已认证配对记忆：只由带 `pairingScope + hostId` 的实时 send-info 推进，按线程
   *  持久化——冷挂载/切 IPC/路由消失时原稿保护不丢。 */
  const [w4ConfirmedPairing, setW4ConfirmedPairing] = useState<W4ConfirmedPairing | null>(() =>
    session.agentType === "codex" && session.form === "app"
      ? readW4ConfirmedPairing(session.id)
      : null
  );
  /** 原动作恢复锚查询：分区与 `send-info.route` 无关（live 分区 > 已认证记忆 >
   *  锚自证）；存储不可读/坏值 → `unknown`（禁止普通发送）。 */
  const w4AnchorLookup = useMemo(
    () =>
      lookupW4Anchor({
        agentType: session.agentType,
        form: session.form,
        threadId: session.id,
        pairingScope: sendInfo?.pairingScope,
        hostId: sendInfo?.hostId,
        fallbackPairingScope: uiaKey?.startsWith("tuvis:uia:v2:")
          ? (JSON.parse(uiaKey.slice("tuvis:uia:v2:".length)) as [string, string])[0]
          : null,
        fallbackHostId: uiaKey?.startsWith("tuvis:uia:v2:")
          ? (JSON.parse(uiaKey.slice("tuvis:uia:v2:".length)) as [string, string])[1]
          : null,
        confirmedPairing: w4ConfirmedPairing,
      }),
    [
      session.agentType,
      session.form,
      session.id,
      sendInfo?.pairingScope,
      sendInfo?.hostId,
      uiaKey,
      w4ConfirmedPairing,
    ]
  );
  /** 实时 send-info 带完整分区 = 已认证配对：写入持久记忆（跨冷挂载恢复保护）。 */
  useEffect(() => {
    if (session.agentType !== "codex" || session.form !== "app") return;
    const pairingScope = sendInfo?.pairingScope;
    const hostId = sendInfo?.hostId;
    if (!pairingScope || !hostId) return;
    persistW4ConfirmedPairing(session.id, pairingScope, hostId);
    setW4ConfirmedPairing((previous) =>
      previous?.pairingScope === pairingScope && previous?.hostId === hostId
        ? previous
        : { pairingScope, hostId, at: Date.now() }
    );
  }, [session.agentType, session.form, session.id, sendInfo?.pairingScope, sendInfo?.hostId]);
  // 另一标签写入/丢弃锚时同步本页判定（不重算路由、不改当前已认证配对）。
  const [w4AnchorStoreTick, setW4AnchorStoreTick] = useState(0);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (!event.key) return;
      if (event.key.startsWith(W4_ANCHOR_PREFIX) || event.key.startsWith(W4_PAIRING_PREFIX))
        setW4AnchorStoreTick((tick) => tick + 1);
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);
  // 锚库/配对记忆变化或切线程时重算展示态（判定函数本身已按线程过滤）。
  useEffect(() => {
    setW4StoredAnchor(w4AnchorLookup);
  }, [w4AnchorLookup, w4AnchorStoreTick]);
  const w4Valid =
    !!w4Selection &&
    w4Selection.identity === currentTargetIdentity &&
    w4Selection.scope === uiaKey &&
    (!sendInfo || isUiaRoute(sendInfo)) &&
    w4Selection.text === text &&
    w4Selection.revision === revision;
  useEffect(() => {
    if (!w4Selection) return;
    const abandon = () => {
      w4Abandoned.current.add(w4Selection.actionId);
      setW4Selection(null);
      setW4AbandonedNotice(true);
    };
    if (!w4Valid) {
      abandon();
      return;
    }
    const timer = setTimeout(
      abandon,
      Math.max(0, Math.min(w4Selection.wall - Date.now(), w4Selection.mono - performance.now()))
    );
    return () => {
      clearTimeout(timer);
      w4PageAbandoned.add(w4Selection.actionId);
    };
  }, [w4Selection, w4Valid]);
  const clearTextAtVersion = useCallback(
    (version: number) => {
      if (draftTextRevision !== undefined && onDraftTextChange) {
        onDraftTextChange("", version);
      } else if (textVersionRef.current === version) {
        setText("");
      }
    },
    [draftTextRevision, onDraftTextChange, setText]
  );
  const composerSessionKey = JSON.stringify([session.agentType, session.dshInstanceId, session.id]);
  const settleUia = useCallback(
    (
      key: string,
      anchor: UiaAnchor,
      result: Omit<Extract<Receipt, { kind: "desktopUia" }>, "kind" | "scopeKey" | "actionId">,
      present = true
    ) => {
      const id = anchor.actionId;
      const settledId = JSON.stringify([key, id]);
      if (uiaSettledRef.current.has(settledId)) return;
      uiaSettledRef.current.add(settledId);
      const accepted = result.variant === "observed" || result.variant === "delivered";
      try {
        if (readUiaAnchor(key)?.actionId === id) localStorage.removeItem(key);
        // 另一标签可以解共享锚，但不能删掉原页仍持有的草稿结算线索。
        if (uiaOwnerKey && readUiaAnchor(uiaOwnerKey)?.actionId === id)
          localStorage.removeItem(uiaOwnerKey);
      } catch {
        // 终态仍然有效。存储失败不改变送达事实。
      }
      const sharedAnchor = readUiaAnchor(key);
      setUiaAnchors((previous) => {
        const current = previous.get(key);
        if (current && current.actionId !== id) return previous;
        return new Map(previous).set(key, sharedAnchor?.actionId === id ? null : sharedAnchor);
      });
      if (
        accepted &&
        anchor.textVersion !== undefined &&
        anchor.draftHostEpoch === uiDraftHost &&
        (onDraftTextChange !== undefined ||
          anchor.composerMount !== composerMount ||
          anchor.draftVersion === draftVersionRef.current)
      ) {
        clearTextAtVersion(anchor.textVersion);
      }
      if (present) {
        setSending(false);
        mergeUiaReceipt({ kind: "desktopUia", scopeKey: key, actionId: id, ...result });
        setLocalSendInfoTick((tick) => tick + 1);
      }
      if (accepted) onUiaDelivered?.(key, id, anchor.textDigest);
    },
    [
      clearTextAtVersion,
      composerMount,
      uiDraftHost,
      uiaOwnerKey,
      onUiaDelivered,
      onDraftTextChange,
      setSending,
      mergeUiaReceipt,
    ]
  );

  const readSharedUiaAnchor = useCallback(() => {
    if (!uiaKey) return false;
    // 本页恢复的锚和已取得的本地锚都是页面级事实。共享槽只填补真正空槽：
    // 「键存在但值为 null」= 本页已结案（或明确腾空），必须允许后来动作填入；
    // 只有仍持有未结案动作时才短路，另一标签后来的 Y 不得遮盖本页的 X。
    const localSlot = uiaAnchors.has(uiaKey) ? uiaAnchors.get(uiaKey) : undefined;
    const localActive =
      (!!localSlot && !uiaSettledRef.current.has(JSON.stringify([uiaKey, localSlot.actionId]))) ||
      (!uiaAnchors.has(uiaKey) &&
        !!restoredUia &&
        !uiaSettledRef.current.has(JSON.stringify([uiaKey, restoredUia.actionId])));
    if (localActive) return false;
    const anchor = readUiaAnchor(uiaKey);
    if (!anchor || uiaSettledRef.current.has(JSON.stringify([uiaKey, anchor.actionId])))
      return false;
    setUiaAnchors((previous) => {
      const current = previous.has(uiaKey) ? previous.get(uiaKey) : null;
      const currentActive =
        !!current && !uiaSettledRef.current.has(JSON.stringify([uiaKey, current.actionId]));
      if (currentActive) return previous;
      return new Map(previous).set(uiaKey, anchor);
    });
    return true;
  }, [uiaKey, restoredUia, uiaAnchors, setUiaAnchors]);
  useEffect(() => {
    if (!uiaKey) return;
    const onStorage = (event: StorageEvent) => {
      if (event.key === uiaKey) readSharedUiaAnchor();
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, [uiaKey, readSharedUiaAnchor]);
  const uiaServerUnresolved = sendInfo?.reasonCode === "uia_action_unresolved";
  /** 原生队列通道下不做 UIA 线程发现：两者是独立写通道（同一 `pairingScope`
   *  不等于同一条通道），NQ 卡不得夹带跨通道的只读控制面读。 */
  const uiaDiscoveryBlocked = isNativeQueueRoute(sendInfo);
  // 没有本地锚时也可发现当前配对的占障动作。发现不代表草稿属于该动作。
  useEffect(() => {
    if (uiaDiscoveryBlocked || !uiaKey || uiaAnchor || readSharedUiaAnchor()) return;
    let alive = true;
    const controller = new AbortController();
    void fetchCodexAction(undefined, controller.signal, session.id)
      .then((view) => {
        if (!alive || !view.uiaDiscovered || !view.actionId || readSharedUiaAnchor()) return;
        const anchor = { actionId: view.actionId };
        setUiaAnchors((previous) => {
          const current = previous.has(uiaKey) ? previous.get(uiaKey) : null;
          if (
            (current && !uiaSettledRef.current.has(JSON.stringify([uiaKey, current.actionId]))) ||
            uiaSettledRef.current.has(JSON.stringify([uiaKey, view.actionId]))
          )
            return previous;
          return new Map(previous).set(uiaKey, anchor);
        });
      })
      .catch(() => {
        // 没有可发现动作或暂时读不到。都不构成原动作未投递的结论。
      });
    return () => {
      alive = false;
      controller.abort();
    };
  }, [
    session.id,
    uiaAnchor,
    uiaKey,
    uiaDiscoveryBlocked,
    uiaServerUnresolved,
    readSharedUiaAnchor,
  ]);

  const verifyUia = async () => {
    if (!uiaKey || !uiaAnchor) return;

    try {
      const { actionId, actionTicket } = uiaAnchor;
      const view = await fetchCodexAction(actionId, undefined, session.id, actionTicket);
      if (
        unmountedRef.current ||
        uiaContextRef.current !== uiaContext ||
        uiaVisibleAnchorRef.current !== actionId ||
        uiaSettledRef.current.has(JSON.stringify([uiaKey, actionId])) ||
        (view.route !== undefined && view.route !== "desktop_uia") ||
        view.actionId !== actionId ||
        (view.receipt &&
          (view.receipt.route !== "desktop_uia" || view.receipt.actionId !== actionId))
      )
        return;
      const reason = view.reasonCode ?? view.receipt?.reasonCode ?? undefined;
      const delivery = view.receipt?.delivery;
      // 新版显式 status 优先。旧版仅在没有 status 时读取兼容 receipt。
      const status =
        view.status ??
        (delivery === "accepted"
          ? reason === "desktop_uia_observed"
            ? "desktop_uia_observed"
            : "desktop_uia_delivered"
          : delivery === "not_sent"
            ? view.uiaEditorMayHoldDraft === false ||
              reason === "uia_restart_not_touched" ||
              reason === "uia_restart_navigation_only"
              ? "desktop_uia_not_touched"
              : "desktop_uia_touched_not_submitted"
            : null);
      const observed = status === "desktop_uia_observed";
      const accepted = observed || status === "desktop_uia_delivered";
      const notTouched = status === "desktop_uia_not_touched";
      if (!accepted && !notTouched && status !== "desktop_uia_touched_not_submitted") {
        if (
          status === "desktop_uia_maybe_submitted" ||
          delivery === "unknown_delivery" ||
          status === "desktop_uia_in_progress"
        ) {
          mergeUiaReceipt({
            kind: "desktopUia",
            scopeKey: uiaKey,
            actionId,
            variant:
              status === "desktop_uia_in_progress" && delivery !== "unknown_delivery"
                ? "inProgress"
                : "maybeSubmitted",
            text: "",
            reasonCode: reason,
            desktopViewMayHaveChanged: view.uiaNavigationMayHaveOccurred,
            desktopMayHaveBeenForegrounded: view.uiaForegroundMayHaveOccurred,
          });
        }
        return;
      }
      settleUia(uiaKey, uiaAnchor, {
        variant: observed
          ? "observed"
          : accepted
            ? "delivered"
            : notTouched
              ? view.uiaForegroundMayHaveOccurred
                ? "notTouchedForegrounded"
                : "notTouched"
              : "touchedNotSubmitted",
        desktopViewMayHaveChanged: view.uiaNavigationMayHaveOccurred,
        desktopMayHaveBeenForegrounded: view.uiaForegroundMayHaveOccurred,
        reasonCode: reason,
        text: "",
      });
    } catch {
      // 未证无登记的 404、断网等均保持未知，不解锚也不重投。
    }
  };

  /* ===== Windows 原生队列：阶段收敛、草稿版本门与有界只读轮询 ===== */

  /** 180s 硬截止判定：到点后不再排新**自动**请求；迟到回包由采纳门丢弃。
   *  **手动核对**在截止后仍可单次发起（§P1），但不会重新开启自动轮询。 */
  const nativeQueueDeadlineExpired = useCallback((actionId: string) => {
    const entry = nqDeadlineRef.current;
    return entry !== null && entry.actionId === actionId && Date.now() >= entry.deadline;
  }, []);

  /** 武装 180s 硬截止（同一动作只建一条计时链；重挂沿用锚内 `deadlineAt`）。
   *  到点 abort 该动作在途 GET 并停止自动轮询（手动核对仍可单次进行）。 */
  const armNativeQueueDeadline = useCallback(
    (actionId: string, scopeKey: string, storedDeadlineAt?: number) => {
      const current = nqDeadlineRef.current;
      if (current !== null && current.actionId === actionId) {
        // 同一动作重复武装：锚内首次发送的截止更早时收窄（绝不重新计时）。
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

  /** 作废该动作的全部在途只读 GET（终态结算 / 换代 / 截止共用）。 */
  const abortNativeQueueGets = useCallback(() => {
    for (const controller of nqGetsRef.current) controller.abort();
    nqGetsRef.current.clear();
  }, []);

  /** 结算本地锚（`replied`/`not_sent` 终态）。`unknown` 保留锚供只读核对。
   *  - 已消费票据**按动作独立持久化**（所有条目累积，不再单槽覆盖；双标签页/
   *    双挂载并发结算不同票互不覆盖）；
   *  - **持久化成功后才删锚**：写失败（存储不可用/配额满）时保留恢复锚，
   *    本页仍以终态门阻止迟到阶段覆盖，但绝不先删锚丢失可重试的结算证据；
   *  - 只移除本动作自己的锚（双标签页/双挂载互不覆盖/删除）；
   *  - 结算即取消该动作其余在途 GET。 */
  const settleNativeQueueAnchor = useCallback(
    (scopeKey: string, actionId: string, actionTicket?: string) => {
      const key = JSON.stringify([scopeKey, actionId]);
      const ticket =
        (actionTicket || undefined) ??
        nqTicketByActionRef.current.get(actionId) ??
        (readNativeQueueAnchorByAction(scopeKey, actionId)?.actionTicket || undefined) ??
        "";
      // **无票临时锚也必须结算释放**（发现建立的只读锚不代表没有终态）：按
      // `(scopeKey, actionId)` 写入已消费账本（空票按动作匹配），旧票若之后又从
      // send-info 出现同样不可重投。持久化失败时才保留锚作重试证据。
      const persisted = persistNativeQueueSettledTicket(scopeKey, actionId, ticket);
      // 终态事实与持久化成败无关：迟到阶段一律不得覆盖。
      nqTerminalRef.current.add(key);
      if (!persisted) return false;
      nqSettledRef.current.add(key);
      removeNativeQueueAnchor(scopeKey, actionId);
      // 同步清锚：发送门/在途核对当帧即看到「已收敛」（state 更新有一帧延迟）。
      if (nqAnchorRef.current?.actionId === actionId) nqAnchorRef.current = null;
      setNqAnchor((previous) => (previous?.actionId === actionId ? null : previous));
      abortNativeQueueGets();
      releaseNativeQueueDeadline();
      return true;
    },
    [abortNativeQueueGets, releaseNativeQueueDeadline, setNqAnchor]
  );

  /** **已结算票**检查（发送门）：按作用域持久化的**全部**已消费 actionId/ticket，
   *  命中任一即拒绝——连续两次结算后旧票仍不可复活，重挂后仍拒绝。 */
  const nativeQueueTicketRetired = useCallback(
    (ticket: { actionId: string; actionTicket: string }) => {
      const key = nqKeyRef.current;
      if (!key) return false;
      if (nativeQueueTicketSettled(key, ticket)) return true;
      // 持久账本读失败/未落盘时，仍以本页「已持久结算」/「服务端已给终态」的
      // 内存事实兜底；结算写入本身失败的动作不在此列——它保留未决锚，由锚门禁发。
      return (
        nqSettledRef.current.has(JSON.stringify([key, ticket.actionId])) ||
        nqTerminalRef.current.has(JSON.stringify([key, ticket.actionId]))
      );
    },
    []
  );

  /** 本帧 send-info 签发的原生队列票（发送门/作废判定用）。 */
  const nqCurrentTicket = isNativeQueueRoute(sendInfo) ? uiaSendTicket(sendInfo) : null;
  /* eslint-disable react-hooks/refs -- 作废/未决事实必须在渲染内当帧生效，决定发送门。 */
  const nqTicketRetiredNow = nqCurrentTicket !== null && nativeQueueTicketRetired(nqCurrentTicket);
  /** 未决锚未收敛（含恢复失败/只读道路）：禁止发送入口，防止新票覆盖原锚。 */
  const nqAnchorUnresolved =
    !!nqAnchor &&
    !!nqKey &&
    nqAnchor.scopeKey === nqKey &&
    !nqSettledRef.current.has(JSON.stringify([nqKey, nqAnchor.actionId]));
  /* eslint-enable react-hooks/refs */

  /** 单调推进阶段并执行其唯一副作用（§6.2/§6.3）：
   *  - **终态集合**（按作用域+动作）：`replied`/`not_sent`/服务端 `unknown` 一旦落地，
   *    该动作晚到的任何阶段一律丢弃（`replied` 后迟到 unknown/observed/queued、
   *    `not_sent` 后迟到 queued/observed 都不覆盖）；
   *  - **本地未确认 unknown**（`provisional`）不是终态：原票手动 GET 的
   *    `replied`/`not_sent`（及 queued/observed）可以收敛它；
   *  - 非终态按 `pending < queued < observed` 原子单调；
   *  - 只有 `observed`/`replied` 触发正式历史刷新与草稿版本门；
   *  - `replied`/`not_sent` 结算锚、持久化已消费票据并重拉 send-info。 */
  const applyNativeQueueVariant = useCallback(
    (
      variant: NativeQueueVariant,
      facts: {
        actionId: string;
        scopeKey: string;
        reasonCode?: string | null;
        text?: string;
        /** 本地未确认（POST 超时/断流/无有效回包）：可被权威只读核对收敛。 */
        provisional?: boolean;
        /** 发起时冻结的候选作用域代际；换代后的迟到结果一律丢弃。 */
        epoch?: number;
        /** 发起时冻结的宿主代际摘要（随回执展示门判定换代）。 */
        hostGenerationDigest?: string;
        /** 服务端结算事实：仅 `false` 且版本门全过时才允许清已提交原稿。 */
        draftMayBeKept?: boolean;
      }
    ) => {
      // 换卡/重配后旧回包不得写进新目标，也不得清新稿。
      if (nqKeyRef.current !== facts.scopeKey) return;
      if (facts.epoch !== undefined && facts.epoch !== nqEpochRef.current) return;
      const actionKey = JSON.stringify([facts.scopeKey, facts.actionId]);
      // 已结算 / 已终态：任何迟到阶段都不得覆盖。
      if (nqSettledRef.current.has(actionKey) || nqTerminalRef.current.has(actionKey)) return;
      // 同一恢复锚只接受本动作结论：旧动作的迟到响应不得覆盖新动作回执。
      const currentAnchor = nqAnchorRef.current;
      if (currentAnchor !== null && currentAnchor.actionId !== facts.actionId) return;
      const stage = nqStageRef.current;
      const sameStage =
        stage !== null && stage.actionId === facts.actionId && stage.scopeKey === facts.scopeKey;
      const previous = nqReceiptRef.current;
      /** **入队证据**：`queued`/`observed` 一旦取得（服务端受理或原线程观察到），
       *  `not_sent` 就是**非法转移**——迟到的拒绝结论只描述某次请求，不能推翻
       *  已发生的受理事实，更不得据此解锚领新票。仅 `pending`（about_to_spawn）
       *  或尚未取得入队证据的本地 `unknown` 才允许收敛为 `not_sent`。
       *
       *  **跨重挂**：入队/观察证据按动作持久化在恢复锚内（`admission`）——重挂后
       *  渲染态/阶段缓存都已清空，仍须拒绝迟到的 `not_sent` 倒退。 */
      const persistedAdmission =
        (currentAnchor?.actionId === facts.actionId &&
          currentAnchor.scopeKey === facts.scopeKey &&
          currentAnchor.admission) ||
        readNativeQueueAnchorByAction(facts.scopeKey, facts.actionId)?.admission;
      const admissionEvidence =
        persistedAdmission === "queued" ||
        persistedAdmission === "observed" ||
        (sameStage && (stage.variant === "queued" || stage.variant === "observed")) ||
        (previous !== null &&
          previous.actionId === facts.actionId &&
          previous.scopeKey === facts.scopeKey &&
          (previous.variant === "queued" || previous.variant === "observed"));
      if (variant === "not_sent" && admissionEvidence) {
        // 已取得入队/观察证据：迟到的拒绝结论非法——不倒退、不解锚、不领新票。
        // 重挂后渲染态为空时，按持久证据恢复等待态回执（手动只读核对入口仍在）。
        if (
          previous === null ||
          previous.actionId !== facts.actionId ||
          previous.scopeKey !== facts.scopeKey
        ) {
          const evidenceVariant: NativeQueueVariant =
            persistedAdmission === "observed" || (sameStage && stage.variant === "observed")
              ? "observed"
              : "queued";
          nqStageRef.current = {
            actionId: facts.actionId,
            scopeKey: facts.scopeKey,
            variant: evidenceVariant,
            provisional: false,
          };
          setReceipt({
            kind: "desktopNativeQueue",
            scopeKey: facts.scopeKey,
            hostGenerationDigest: facts.hostGenerationDigest ?? previous?.hostGenerationDigest,
            actionId: facts.actionId,
            variant: evidenceVariant,
            text: previous?.text ?? "",
          });
        }
        return;
      }
      const provisional = facts.provisional === true;
      const incomingTerminal = isNativeQueueTerminalVariant(variant, provisional);
      if (sameStage) {
        if (isNativeQueueTerminalVariant(stage.variant, stage.provisional)) return;
        // 本地未确认 unknown 不挡权威结论；其余档按非终态单调序。
        if (!(stage.variant === "unknown" && stage.provisional) && !incomingTerminal) {
          if (NATIVE_QUEUE_RANK[variant] <= NATIVE_QUEUE_RANK[stage.variant]) return;
        }
        // 本地未确认 unknown 的重复回包不产生新结论。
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
        // 入队/观察证据按动作持久化（临时只读锚不落盘）：重挂后 not_sent 不得倒退。
        const anchorNow = nqAnchorRef.current;
        if (
          anchorNow &&
          anchorNow.actionId === facts.actionId &&
          anchorNow.scopeKey === facts.scopeKey
        )
          recordNativeQueueAdmission(facts.scopeKey, facts.actionId, variant);
      }
      if (incomingTerminal) {
        // 终态落地：取消该动作其余在途 GET（迟到回包另有终态集合门）并停止自动轮询。
        nqTerminalRef.current.add(actionKey);
        abortNativeQueueGets();
        releaseNativeQueueDeadline();
      }
      if (variant === "observed" || variant === "replied") {
        // 正式用户消息/回复的唯一正文来源 = 原线程正式历史（不造本地气泡）。
        onSendHistoryRefresh?.();
      }
      if (variant === "replied" && facts.draftMayBeKept === false) {
        const anchor = nqAnchorRef.current;
        const liveDigest = sendInfoRef.current?.hostGenerationDigest;
        const frozenDigest = facts.hostGenerationDigest;
        if (
          anchor &&
          anchor.actionId === facts.actionId &&
          anchor.scopeKey === facts.scopeKey &&
          anchor.ownerToken === nqOwnerToken &&
          draftVersionRef.current === anchor.draftVersion &&
          !!frozenDigest &&
          !!anchor.hostGenerationDigest &&
          !!liveDigest &&
          frozenDigest === anchor.hostGenerationDigest &&
          frozenDigest === liveDigest
        ) {
          clearTextAtVersion(anchor.textVersion);
        }
      }
      if (variant === "replied" || variant === "not_sent") {
        // 空原票（发现建立的临时只读锚）不得冒充票据：改用按动作登记的服务端原票。
        const anchorTicket =
          currentAnchor?.actionId === facts.actionId && currentAnchor.actionTicket
            ? currentAnchor.actionTicket
            : undefined;
        const ticket =
          anchorTicket ??
          nqTicketByActionRef.current.get(facts.actionId) ??
          readNativeQueueAnchorByAction(facts.scopeKey, facts.actionId)?.actionTicket;
        // 结算即持久化已消费票据并作废发送门（旧 actionId/ticket 再点击零 POST）。
        settleNativeQueueAnchor(facts.scopeKey, facts.actionId, ticket);
        // 原票已消费：重拉 send-info，下一条（用户点击后）领新票再发。
        setLocalSendInfoTick((tick) => tick + 1);
      }
    },
    [
      abortNativeQueueGets,
      clearTextAtVersion,
      nqOwnerToken,
      setText,
      onSendHistoryRefresh,
      releaseNativeQueueDeadline,
      setLocalSendInfoTick,
      setReceipt,
      settleNativeQueueAnchor,
    ]
  );

  /** 只读核对回包 → 阶段（同一动作才采纳；route 不符/ID 不符 = 不归因）。
   *  **发起时冻结**分区（anchor.scopeKey）、epoch 与宿主代际摘要；回包在产生
   *  结算/历史刷新/删锚等副作用前先与**当帧实时目标**核对：
   *  - epoch 已前进（换卡/重配/换代/新发送）→ 丢弃；
   *  - 冻结摘要与当帧实时摘要都存在且不等 → 旧代际，丢弃；
   *  - 临时缺摘要（任一侧缺失）**不**当换代，也不清稿。
   *  自动 GET 在 180s 截止后的迟到回包一律丢弃；**手动单次核对**（`afterDeadline`）
   *  在截止后仍可采纳权威结论。 */
  const applyNativeQueueView = useCallback(
    (
      view: CodexActionView,
      anchor: NativeQueueAnchor,
      options?: { epoch?: number; afterDeadline?: boolean; hostGenerationDigest?: string }
    ) => {
      if (options?.epoch !== undefined && options.epoch !== nqEpochRef.current) return;
      if (!options?.afterDeadline && nativeQueueDeadlineExpired(anchor.actionId)) return;
      // 分区核对：回包所属作用域必须仍是本帧的有效分区（本地持久锚兜底）。
      if (anchor.scopeKey !== nqKeyRef.current) return;
      const frozenDigest = options?.hostGenerationDigest;
      const liveDigest = sendInfoRef.current?.hostGenerationDigest;
      if (frozenDigest && liveDigest && frozenDigest !== liveDigest) return;
      if (view.route !== undefined && view.route !== "desktop_native_queue") return;
      if (view.actionId !== anchor.actionId) return;
      const variant = nativeQueueVariant(view);
      if (variant === null) return;
      applyNativeQueueVariant(variant, {
        actionId: anchor.actionId,
        scopeKey: anchor.scopeKey,
        reasonCode: view.reasonCode ?? view.receipt?.reasonCode ?? null,
        epoch: options?.epoch,
        provisional: false,
        // 只读核对回执记录**发起时**冻结的宿主代际（缺失保持缺失，不拿迟到摘要冒充）。
        hostGenerationDigest: frozenDigest,
        draftMayBeKept: view.draftMayBeKept,
      });
    },
    [applyNativeQueueVariant, nativeQueueDeadlineExpired]
  );
  const applyNativeQueueViewRef = useRef(applyNativeQueueView);
  // eslint-disable-next-line react-hooks/refs -- 轮询/核对闭包按最新收敛器落地，计数计时器不受编辑器重渲染影响。
  applyNativeQueueViewRef.current = applyNativeQueueView;

  /** 手动只读核对（零 POST）：queued/observed 的「刷新状态」、unknown 的
   *  「只读核对状态」与 pending 的等待刷新共用入口。
   *  - 同一动作同时只允许一次（单次在途门），每次有独立单次超时；
   *  - 截止后仍可单次发起（权威结论可收敛本地 unknown），但绝不重新开启自动轮询。 */
  const checkNativeQueueOnce = useCallback(() => {
    const anchor = nqAnchorRef.current;
    if (!anchor || !nqKeyRef.current || anchor.scopeKey !== nqKeyRef.current) return;
    if (nqManualCheckRef.current?.actionId === anchor.actionId) return;
    const afterDeadline = nativeQueueDeadlineExpired(anchor.actionId);
    const epoch = nqEpochRef.current;
    // 发起时冻结宿主代际摘要：回包在副作用前与当帧实时摘要核对（旧代际丢弃）。
    const frozenDigest = sendInfoRef.current?.hostGenerationDigest;
    const controller = new AbortController();
    nqManualCheckRef.current = { actionId: anchor.actionId, controller };
    setNqChecking(true);
    const release = trackNativeQueueGet(controller);
    const timeout = setTimeout(() => controller.abort(), NATIVE_QUEUE_MANUAL_TIMEOUT_MS);
    void fetchCodexAction(
      anchor.actionId,
      controller.signal,
      undefined,
      undefined,
      anchor.threadId,
      // **省略空票据**：临时只读锚（发现建立、无原票）核对时不得带 `action_ticket=`。
      anchor.actionTicket || undefined
    )
      .then((view) => {
        if (controller.signal.aborted || unmountedRef.current) return;
        applyNativeQueueViewRef.current(view, anchor, {
          epoch,
          afterDeadline,
          hostGenerationDigest: frozenDigest,
        });
      })
      .catch(() => {
        // 只读核对失败：保持现状，不重发、不猜。
      })
      .finally(() => {
        clearTimeout(timeout);
        release();
        if (nqManualCheckRef.current?.controller === controller) {
          nqManualCheckRef.current = null;
          setNqChecking(false);
        }
      });
  }, [nativeQueueDeadlineExpired, trackNativeQueueGet]);

  /** 卸载/换卡：冻结作用域代际、清截止计时器并 abort 全部在途只读 GET。 */
  useEffect(
    () => () => {
      nqEpochRef.current += 1;
      nqManualCheckRef.current = null;
      releaseNativeQueueDeadline();
      abortNativeQueueGets();
    },
    [abortNativeQueueGets, releaseNativeQueueDeadline]
  );

  /** 刷新重挂恢复（§6.3）：按 `pairingScope + hostId + threadId` 定位持久锚，
   *  用原 `actionId/actionTicket` + `nq_thread_id` 只读 GET，绝不自动 POST。
   *  **缺宿主代际摘要也照常恢复**（真实未决 send-info 可能不带它）；
   *  **宿主换代**（两侧都有摘要且不等）→ 旧锚/旧回执/计时器/在途 GET 全部作废。 */
  useEffect(() => {
    const scopeKey = nqKey;
    // 换卡/重配：作用域键变化即冻结代际并 abort 旧作用域在途 GET（零串卡）。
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
    // **本分区最后一次确认的宿主代际**：实时摘要存在才推进；资格刷新短暂缺摘要
    // 时保留旧值（不推进、不抹除），供发现归属与旧 POST 锁判定回退。
    if (liveDigest) nqConfirmedGenerationRef.current = { scopeKey, digest: liveDigest };
    // **宿主换代（代际冻结）**：只在「上一次实时摘要」与「本次实时摘要」都存在且
    // 不等时成立——资格刷新临时撤掉摘要（本次缺失）不是换代证据。
    const previousLiveDigest = nqGenerationRef.current;
    const hostGenerationChanged =
      !!liveDigest && !!previousLiveDigest && liveDigest !== previousLiveDigest;
    if (liveDigest) nqGenerationRef.current = liveDigest;
    if (hostGenerationChanged) {
      // 旧代际的 GET / POST 回包（含超时、失败）在换代后一律作废；已结算回执
      // 也随旧宿主隐藏（结算账本仍在，旧票不可复活）。
      nqEpochRef.current += 1;
      nqStageRef.current = null;
      abortNativeQueueGets();
      releaseNativeQueueDeadline();
      if (nqReceiptRef.current !== null && nqReceiptRef.current.scopeKey === scopeKey) {
        nqReceiptRef.current = null;
        setReceipt(null);
      }
      // 旧代际的无票临时锚（发现建立、不落盘）同样不得跨代继续占用发送门/核对
      // 入口；换代后的发现会按新代际重新建立。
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
      // 已消费（replied/not_sent）动作的残留锚不得再恢复/占用发送入口。
      if (nativeQueueTicketSettled(scopeKey, anchor)) {
        removeNativeQueueAnchor(scopeKey, anchor.actionId);
        continue;
      }
      // 宿主换代：旧代际锚不得跨代恢复（缺摘要时不判定，允许恢复/展示但不清稿）。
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
      // **无票临时锚生命周期**（发现建立的只读锚，不落盘）：本 effect 因资格抖动 /
      // 撤摘要重跑时不得清掉它——否则「刷新状态/只读核对」入口消失，未决动作失去
      // 唯一出口。只在「同分区 + 同线程 + 同代际（换代已在上方清理）」时保留，
      // 并沿用该动作原有的 180s 截止（同分区同代际不重新计时）。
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
    // 180 秒硬截止随锚持久化并在重挂后沿用；旧锚缺字段时按创建时刻补算。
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
        /* 内存锚仍有效。 */
      }
    }
    nqTicketByActionRef.current.set(anchor.actionId, anchor.actionTicket);
    nqAnchorRef.current = anchor;
    setNqAnchor(anchor);
    armNativeQueueDeadline(anchor.actionId, scopeKey, anchor.deadlineAt);
    // POST 仍在途（本次挂载点击后未收尾）：结论由该请求的回执/30s 超时单点给出；
    // 恢复 GET 不得抢先写入旧阶段（否则超时无法把「发送中」收敛为本地未知）。
    if (nqSendInFlightRef.current !== null) return;
    const current = nqReceiptRef.current;
    if (current && current.scopeKey === scopeKey && current.actionId === anchor.actionId) return;
    if (nativeQueueDeadlineExpired(anchor.actionId)) {
      // 已过 180 秒：不再自动 GET；保留锚并按本地未知呈现，手动核对可单次进行。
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
      return;
    }
    const epoch = nqEpochRef.current;
    // 发起时冻结宿主代际摘要：恢复回包在副作用前与当帧实时摘要核对。
    const frozenDigest = liveDigest;
    const controller = new AbortController();
    const release = trackNativeQueueGet(controller);
    let alive = true;
    void fetchCodexAction(
      anchor.actionId,
      controller.signal,
      undefined,
      undefined,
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
        // 恢复失败：**保留锚**（不把读不到当成从未发送），并给出只读核对入口。
        // 仅作展示兜底（本地未确认，可被后续核对收敛），不推进服务端阶段。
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
    setNqAnchor,
    trackNativeQueueGet,
  ]);

  /** **无锚/锚损坏时的线程级只读发现**（§P1）：本地没有任何可用恢复锚（首次
   *  挂载、另一标签页已结算、锚 JSON 损坏）时，按「当前配对 + 线程」调用**一次**
   *  有界 `GET /codex/action?nq_thread_id=A`，只读发现该线程仍存在的未决动作：
   *  - 不发 POST、不清稿；
   *  - 有结果 → 以发现到的动作展示恢复回执（临时只读锚，**不持久化**、不冒充
   *    原票，ownerToken 永不等同本次挂载 → 绝不清草稿）；
   *  - 无结果/失败 → 保守留空，零结论、零发送。
   */
  /** 一次性发现的**尝试归属** = `JSON.stringify([分区键, 本分区已确认代际])`：
   *  同一分区同一代的资格刷新（含短暂缺摘要）不得重发；只有确认换代/换分区
   *  才允许按新代发起，旧代结果由序列门拒绝。 */
  const nqDiscoveryAttemptRef = useRef<string | null>(null);
  /** 发现在途控制器（单飞）：新一代请求发起时中止上一代残留请求，避免两发并发。 */
  const nqDiscoveryControllerRef = useRef<AbortController | null>(null);
  /** 发现 gate 的**请求归属序列**：`nqDiscoveryPending` 只由置起它的那次请求关闭——
   *  旧请求的 finally/清理不得解开换代后新请求的 gate（否则发送门提前放行）。 */
  const nqDiscoverySeqRef = useRef(0);
  const nqDiscoveryPendingRef = useRef(false);
  /** 发现回调只经 ref 取最新实现：父层内联回调导致 `applyNativeQueueVariant`
   *  身份漂移时，依赖数组不应中止/重发这次「一次性」只读发现。 */
  const nqDiscoveryHooksRef = useRef({
    apply: applyNativeQueueVariant,
    arm: armNativeQueueDeadline,
    track: trackNativeQueueGet,
  });
  // eslint-disable-next-line react-hooks/refs -- 同上：只保存最新实现，不在渲染期调用。
  nqDiscoveryHooksRef.current = {
    apply: applyNativeQueueVariant,
    arm: armNativeQueueDeadline,
    track: trackNativeQueueGet,
  };
  useEffect(() => {
    const scopeKey = nqKey;
    if (!nqRouteActive) {
      // 离开原生队列通道：复位一次性发现标记，**切回时重新发现**（P1）；
      // 残留的发现请求同步中止（其 gate 按序列归属释放）。
      nqDiscoveryAttemptRef.current = null;
      nqDiscoveryControllerRef.current?.abort();
      nqDiscoveryControllerRef.current = null;
      // 已离开原生队列通道：残留的发现 gate 不再有意义；显式解除（旧请求的
      // finally 由序列门拒绝，不会误释放切回后的新 gate）。
      nqDiscoveryPendingRef.current = false;
      if (!unmountedRef.current) setNqDiscoveryPending(false);
      return;
    }
    if (!scopeKey || !infoReady) return;
    if (!isNativeQueueRoute(sendInfoRef.current)) return;
    /** 本分区**已确认**的宿主代际：实时摘要优先，短暂缺摘要回退到本分区最后
     *  一次确认值（缺摘要不构成新一代，也不得让旧代 POST 冒充同代）。 */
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
      // **旧代/旧分区 POST 在途不阻断本代只读发现**：换代或重配后旧 POST 的
      // 回包已被 epoch/摘要门作废，旧锁若继续挡住发现，本代「本线程是否仍有
      // 未决动作」永远无结论，发送门只能靠 30s 超时兜底（存在提前放行风险）。
      // 同代同分区的在途 POST 仍挡住发现（结论由该 POST 回执/超时单点给出）。
      // 归属判定用**本分区已确认代际**：资格刷新暂缺摘要时仍认得出旧代 POST。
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
    // 发起时冻结宿主代际摘要：发现回包在副作用前与当帧「本分区已确认代际」核对。
    const frozenDigest = effectiveDigest();
    const controller = new AbortController();
    // 单飞：确认换代/换分区后，上一代残留请求不得与本代并发（其结果另有序列门）。
    nqDiscoveryControllerRef.current?.abort();
    nqDiscoveryControllerRef.current = controller;
    const release = hooks.track(controller);
    const timeout = setTimeout(() => controller.abort(), NATIVE_QUEUE_MANUAL_TIMEOUT_MS);
    const releaseOwnGate = () => {
      if (nqDiscoverySeqRef.current !== requestSeq) return;
      nqDiscoveryPendingRef.current = false;
      if (!unmountedRef.current) setNqDiscoveryPending(false);
    };
    // 同步 gate：发送处理器入口当帧即可拒绝（按钮禁用不是唯一防线）。
    // 资格刷新撤掉摘要时**不清 gate**：本次发现未收尾前发送保持关闭。
    nqDiscoveryPendingRef.current = true;
    setNqDiscoveryPending(true);
    void fetchCodexAction(undefined, controller.signal, undefined, undefined, session.id)
      .then((view) => {
        if (controller.signal.aborted || unmountedRef.current) return;
        // 只有仍持有 gate 的那次发现可以落地：被换代重发的旧请求即使未被 abort，
        // 也不得在新请求之后写回任何结论。
        if (nqDiscoverySeqRef.current !== requestSeq) return;
        if (nqEpochRef.current !== epoch) return;
        // 分区/代际核对：冻结摘要与当帧「实时摘要 >> 本分区已确认代际」都存在
        // 且不等 = 旧代际发现，丢弃；缺摘要时按已确认代际判定（不猜）。
        const authoritativeDigest = sendInfoRef.current?.hostGenerationDigest ?? confirmedDigest();
        if (frozenDigest && authoritativeDigest && frozenDigest !== authoritativeDigest) return;
        if (view.route !== undefined && view.route !== "desktop_native_queue") return;
        if (typeof view.actionId !== "string" || !view.actionId) return;
        const variant = nativeQueueVariant(view);
        if (variant === null) return;
        // 已消费票据不得被服务端残留投影复活。
        if (nativeQueueTicketSettled(scopeKey, { actionId: view.actionId, actionTicket: "" }))
          return;
        // 当前资格票若恰是发现到的动作：登记原票（发现本身不带票，但本帧 send-info
        // 可能正持有同一动作的票）。终态结算据此写入已消费账本，禁止旧票重投。
        const liveTicket = uiaSendTicket(sendInfoRef.current);
        if (liveTicket && liveTicket.actionId === view.actionId) {
          nqTicketByActionRef.current.set(view.actionId, liveTicket.actionTicket);
        }
        // 临时只读锚：无原票（actionTicket 为空）、不持久化、ownerToken 置空，
        // 仅用于承载「仅 GET 核对」与禁发门；重挂后由服务端发现再次建立。
        // **终态发现（含服务端 unknown）同样建立**：未知终态仍须给出手动只读核对
        // 入口；replied/not_sent 的临时锚由结算路径随即释放。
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
        // **服务端 `unknown` 是保守终态**（§2.3）：不得标 provisional，迟到 replied
        // 不得推翻；unknown 的临时锚保留（只读核对入口），replied/not_sent 由结算释放。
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
          // 终态但无原票可记（结算未落盘）：临时锚不跨挂载，释放内存占用；
          // 服务端发现会在下次挂载重新给出同一结论。unknown 保留临时锚
          // （只读核对入口需要它，且临时锚本就不持久化）。
          nqAnchorRef.current = null;
          setNqAnchor(null);
        }
      })
      .catch(() => {
        // 无结果（404/网络失败）= 无结论：不发送、不清稿、不造回执。
      })
      .finally(() => {
        clearTimeout(timeout);
        release();
        releaseOwnGate();
        if (nqDiscoveryControllerRef.current === controller)
          nqDiscoveryControllerRef.current = null;
      });
    return () => {
      // **同代发现不得被资格刷新中止**：只有卸载、换分区/离开通道、或本分区
      // 已确认代际明确前进才中止。实时摘要暂缺（资格刷新撤掉摘要）不是换代
      // 证据——保留在途请求、尝试标记与 gate，发送门继续关闭到本次发现收尾。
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
      // 只清理**本次请求自己**的尝试标记：新一代请求已写入时不得抹掉。
      if (nqDiscoveryAttemptRef.current === attemptKey) nqDiscoveryAttemptRef.current = null;
    };
  }, [
    nqKey,
    nqRouteActive,
    infoReady,
    session.id,
    // 宿主换代（实时摘要变化）需按新代重新发现；停用/缺摘要的过渡帧由 cleanup
    // 按「本分区已确认代际」判定——同代保留请求，不中止、不清尝试标记。
    sendInfo?.hostGenerationDigest,
    // 在途 POST 收尾/超时后重跑：同代收尾由回执/锚单点给结论；旧代收尾后按
    // 当前分区/已确认代际补发（或沿用仍在途的）发现，不让发送门无结论放开。
    nqSendInFlightTick,
    setNqAnchor,
  ]);

  /** 有界只读轮询（2s 步长，180s 上限）：pending/queued/observed 持续；终态即停。
   *  同一 actionId 的计时链只建一次——阶段推进不重置 180s 总预算；到点不再排
   *  新请求（发起前判截止），迟到回包由采纳门丢弃。 */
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
    // 180s 截止后不再自动轮询（手动核对可单次进行）。
    if (nativeQueueDeadlineExpired(anchor.actionId)) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let controller: AbortController | null = null;
    const tick = () => {
      if (!alive) return;
      // 硬截止：到点后不得再排新请求（不能等请求结束才检查）。
      if (nativeQueueDeadlineExpired(anchor.actionId)) {
        alive = false;
        return;
      }
      const myController = new AbortController();
      controller = myController;
      const release = trackNativeQueueGet(myController);
      // 每轮发起时冻结 epoch 与宿主代际摘要：回包按当帧实时目标核对后才落地。
      const tickEpoch = nqEpochRef.current;
      const tickDigest = sendInfoRef.current?.hostGenerationDigest;
      void fetchCodexAction(
        anchor.actionId,
        myController.signal,
        undefined,
        undefined,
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
          // 单次失败等下一轮；每轮结论仍须经单调门。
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

  const matchesEditDraftSession = useCallback(
    (draft: ComposerDraftRequest | null | undefined) =>
      !!draft &&
      draft.sessionId === session.id &&
      (draft.sessionKey === undefined || draft.sessionKey === composerSessionKey) &&
      (draft.ownerDraftKey === undefined || draft.ownerDraftKey === editDraftKey),
    [session.id, composerSessionKey, editDraftKey]
  );
  const [pendingEdits, setPendingEdits] = useState<ComposerDraftRequest[]>([]);
  const currentDraftRevision = draftTextRevision ?? draftVersionRef.current;
  const editHasConflict = useCallback(
    (draft: ComposerDraftRequest) =>
      text.length > 0 ||
      (draft.sourceDraftRevision !== undefined &&
        draft.sourceDraftRevision !== currentDraftRevision),
    [text, currentDraftRevision]
  );
  /* eslint-disable react-hooks/refs -- 纯函数判断（无 ref 读取）；规则对三元+非空断言的误报。 */
  const pendingEdit = onEditDraftConsumed
    ? matchesEditDraftSession(editDraft) && editHasConflict(editDraft!)
      ? editDraft!
      : undefined
    : pendingEdits.find(matchesEditDraftSession);
  /* eslint-enable react-hooks/refs */
  const consumedEditRef = useRef<ComposerDraftRequest | null>(null);
  /* eslint-disable-next-line react-hooks/refs -- 仅在事件处理器内读写，render 期不取值。 */
  const consumedActionIdsRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    consumedActionIdsRef.current.clear();
    consumedEditRef.current = null;
  }, [composerSessionKey, editDraftKey]);
  useEffect(() => {
    if (
      !editDraft ||
      !matchesEditDraftSession(editDraft) ||
      consumedEditRef.current === editDraft ||
      consumedActionIdsRef.current.has(editDraft.actionId) ||
      isEditDraftConsumed?.(editDraft.actionId)
    )
      return;
    if (editHasConflict(editDraft) || pendingEdits.some(matchesEditDraftSession)) {
      if (!onEditDraftConsumed) {
        consumedEditRef.current = editDraft;
        consumedActionIdsRef.current.add(editDraft.actionId);
        setPendingEdits((current) => [...current, editDraft]);
      }
    } else {
      consumedEditRef.current = editDraft;
      consumedActionIdsRef.current.add(editDraft.actionId);
      draftVersionRef.current += 1;
      textVersionRef.current += 1;
      setText(editDraft.text);
      if (editDraft.queueOnly) setQueueOnlyNext(true);
      onEditDraftConsumed?.(editDraft.actionId);
      inputRef.current?.focus();
    }
  }, [
    editDraft,
    matchesEditDraftSession,
    editHasConflict,
    pendingEdits,
    onEditDraftConsumed,
    isEditDraftConsumed,
    setText,
  ]);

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
  /** Task3：采用「修改」候选后，只入队约束需与该会话草稿一起跨布局重挂保留；
   *  父层提供受控值时以父层为权威（同标签页范围，不做跨刷新持久化）。 */
  const queueOnlyNext = queueOnlyBySession ?? localQueueOnlyNext;
  const setQueueOnlyNext = onQueueOnlyChange ?? setLocalQueueOnlyNext;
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
  const probeCardPresence = useCallback(async (): Promise<TerminalCardPresence> => {
    // H12：App 形态 = 投影/原生端点唯一来源，**零终端探针**（含发送前复探）。
    if (disableTerminalProbes) return "none";
    const [approve, question] = await Promise.all([
      fetchApproveOptions(session.id).catch(() => null),
      fetchSessionQuestion(session.id).catch(() => null),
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
  }, [session.id, disableTerminalProbes]);

  const acceptSendInfo = useCallback(
    (identity: string, info: SendInfo | null) => {
      const key = uiaRecoveryKey(
        { id: session.id, agentType: session.agentType, form: session.form },
        info
      );
      if (key || !info || info.pairingScope !== undefined || info.hostId !== undefined) {
        setUiaScopes((previous) => {
          if (key)
            return previous.get(identity) === key ? previous : new Map(previous).set(identity, key);
          if (!previous.has(identity) || (info && !uiaScopeConflicts(previous.get(identity), info)))
            return previous;
          const next = new Map(previous);
          next.delete(identity);
          return next;
        });
      }
      w4TicketDeadlineRef.current =
        info?.actionId && typeof info.ticketExpiresInMs === "number"
          ? {
              id: info.actionId,
              wall: Date.now() + info.ticketExpiresInMs,
              mono: performance.now() + info.ticketExpiresInMs,
            }
          : null;
      setSendInfoState(info ? { identity, info } : null);
      setInfoReady(info !== null);
    },
    [session.id, session.agentType, session.form, setUiaScopes, setSendInfoState, setInfoReady]
  );

  // 挂载拉取一次输入区可用性；任何失败静默保持隐藏
  useEffect(() => {
    let alive = true;
    setInfoReady(false);
    setSendingIdentity(null);
    // 换会话即弃修改重发标志（D6）：queueOnlyNext 是上一个会话「修改」的遗愿，
    // 不得泄漏到新会话的首发（保守方向虽无害，语义上仍属错位）。
    // 父层受控时由父层按会话键持有同一语义（不在此清父层权威值）。
    if (onQueueOnlyChange === undefined) setQueueOnlyNext(false);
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
    // **App/CLI/目标切换 = 取消 30s 前台预算**：同一帧必须同步释放在途锁
    // （`nqSendInFlightRef`），否则挂起 POST 的回执/超时永远不再落地，恢复 GET
    // 也被在途门挡住（切回 App 后只能干等）。旧 POST 的迟到回包仍由目标代际/
    // 发送代际作废，不会写回新目标；锁释放同时重跑发现 effect（切回原生队列
    // 后按当前分区/代际补发或沿用发现）。
    releaseNqSendInFlight();
    const generation = routingGeneration.current;
    const request = ++sendInfoRequestRef.current;
    const requestIdentity = currentTargetIdentity;
    fetchSendInfo(session.id, session.dshInstanceId)
      .then((info) => {
        if (
          !alive ||
          request !== sendInfoRequestRef.current ||
          generation !== routingGeneration.current ||
          currentTargetIdentityRef.current !== requestIdentity
        )
          return;
        acceptSendInfo(requestIdentity, info);
        // S5：静态门结论上报（能力横幅的「可尝试」唯一来源）
        if (info !== null) {
          onSendGate?.(sendGateAttemptable(info));
        }
      })
      .catch(() => {
        if (
          !alive ||
          generation !== routingGeneration.current ||
          request !== sendInfoRequestRef.current ||
          currentTargetIdentityRef.current !== requestIdentity
        )
          return;
        setInfoReady(false);
        // 原生策略未知时保持禁旧；这里只决定入口，不宣称原生已经认领。
        setSendInfoState(null);
      });
    return () => {
      alive = false;
    };
  }, [
    session.id,
    session.dshInstanceId,
    session.agentType,
    session.form,
    currentTargetIdentity,
    acceptSendInfo,
    onSendGate,
    onInteractionRoute,
    releaseNqSendInFlight,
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
      previous.form !== session.form;
    seenSendInfoSignalsRef.current = {
      external: refreshSendInfoSignal,
      local: localSendInfoTick,
      route: routeReloadTick,
      sessionId: session.id,
      instanceId: session.dshInstanceId,
      form: session.form,
    };
    if (
      targetChanged ||
      (previous.external === refreshSendInfoSignal &&
        previous.local === localSendInfoTick &&
        previous.route === routeReloadTick)
    )
      return;
    let alive = true;
    const generation = routingGeneration.current;
    const request = ++sendInfoRequestRef.current;
    const requestIdentity = currentTargetIdentity;
    fetchSendInfo(session.id, session.dshInstanceId)
      .then((info) => {
        if (
          !alive ||
          request !== sendInfoRequestRef.current ||
          generation !== routingGeneration.current ||
          currentTargetIdentityRef.current !== requestIdentity
        )
          return;
        acceptSendInfo(requestIdentity, info);
        if (info) onSendGate?.(sendGateAttemptable(info));
      })
      .catch(() => {
        /* 单次刷新失败静默 */
      });
    return () => {
      alive = false;
    };
  }, [
    refreshSendInfoSignal,
    routeReloadTick,
    localSendInfoTick,
    session.dshInstanceId,
    session.id,
    session.agentType,
    session.form,
    currentTargetIdentity,
    acceptSendInfo,
    onSendGate,
    onInteractionRoute,
  ]);

  // D8：挂载/换会话拉一次完整队列——进入会话即见既有队列（桌面端/他端排的队也要
  // 能看到）；换会话先清列表防串台。拉取失败静默（列表留空），排队回执在场的 3s
  // 轮询通道随后自愈
  useEffect(() => {
    // 任务 9（F6）：可能走原生的会话在路由**未判定**或已归原生时不读旧本机队列——
    // 「未知路由就先打一发旧请求」会在原生会话上留下无意义的旧链路流量。
    if (nativeRoute || waitForRoute) return;
    let alive = true;
    setQueueItems([]);
    fetchQueue(session.id, session.agentType)
      .then((items) => {
        if (alive) setQueueItems(items);
      })
      .catch(() => {
        /* 挂载拉取失败静默：留空待轮询/复核自愈 */
      });
    return () => {
      alive = false;
    };
  }, [session.id, nativeRoute, waitForRoute]);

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
    setCardPresence("none");
    void probeCardPresence().then((p) => {
      if (alive) setCardPresence(p);
    });
    return () => {
      alive = false;
    };
  }, [probeCardPresence, nativeRoute, waitForRoute]);

  // D8 排队列 3s 轮询（复用既有 3s 通道，不另起轮询）：有排队回执 **或** 列表非空
  // 即持续；列表变空（且无排队回执）→ 停轮询。依赖是布尔量而非列表本体——位次
  // 变化/整表覆盖不重建定时器。setReceipt 用函数式更新且未变时返回原引用
  const queueTracked = receipt?.kind === "queued" || queueItems.length > 0;
  useEffect(() => {
    if (!queueTracked) return;
    if (nativeRoute) return; // 任务 9：原生路由不轮询旧本机队列
    // I2：换会话/停轮询触发 effect 重建时置 false——此前会话的在途 tick 响应
    // 一律作废（旧会话的行不得经无条件 setQueueItems 落入新会话，与挂载 effect
    // 的 alive 守卫同款）
    let alive = true;
    const iv = setInterval(() => {
      // I1：先记快照发起时刻，再发 GET——响应到货时与本地认知翻转时刻比对
      const issuedAt = Date.now();
      void fetchQueue(session.id)
        .then((items) => {
          if (!alive) return; // I2：换会话/停轮询后的在途响应作废
          if (issuedAt <= queueMutatedAtRef.current) return; // I1/M1：早于本地认知翻转的旧快照整份作废（防御见 ref 声明处）
          setQueueItems(items);
          setReceipt((prev) => {
            if (prev?.kind !== "queued") return prev;
            const mine = items.find((i) => i.id === prev.itemId);
            if (!mine) {
              // 已被 flush 送达 / 他端插队 / 他端撤回 → 回执收敛（2026-09-20 前
              // 是静默 return null，用户实测困惑；队列会话级共享、无归属标记，
              // 移动端分不清谁触发，故落中性提示留痕）；行随权威列表一并移除
              return { kind: "gone", message: GONE_POLL_CONSUMED_MESSAGE };
            }
            return mine.position === prev.position
              ? prev
              : {
                  ...prev,
                  position: mine.position,
                };
          });
        })
        .catch(() => {
          /* 单次轮询失败忽略，下轮再试 */
        });
    }, QUEUE_POLL_MS);
    return () => {
      alive = false;
      clearInterval(iv);
    };
  }, [queueTracked, session.id, nativeRoute]);

  // codexQueued 回执收敛（2026-10-22 B1）：通用 session-queue 不含 codex 动作，
  // 该 chip 的权威真值在 /codex/queue——单独按 actionId 对齐该视图。动作离开
  // 队列（派发/撤回）→ chip 清除（派发结果经会话轮询自然呈现，不再常驻误导）；
  // 位次变化 → 跟随。依赖布尔量而非回执本体，位次更新不重建定时器。
  const codexQueuedTracked = receipt?.kind === "codexQueued";
  useEffect(() => {
    if (!codexQueuedTracked) return;
    let alive = true;
    const iv = setInterval(() => {
      // I1（复审 Important-1，与通用队列 queueMutatedAtRef 同款）：先记快照发起
      // 时刻——响应到货时若发起早于回执设置/更换时刻，说明它不含新锚，作废
      const issuedAt = Date.now();
      void fetchCodexQueue(session.id)
        .then((view) => {
          if (!alive) return;
          if (issuedAt <= codexReceiptSetAtRef.current) return;
          // 403（设备失效）→ null：无法对账，保持现状（下轮再试）
          if (view === null) return;
          setReceipt((prev) => {
            if (prev?.kind !== "codexQueued") return prev;
            return reconcileCodexQueuedReceipt(prev, view);
          });
        })
        .catch(() => {
          /* 单次轮询失败忽略，下轮再试 */
        });
    }, QUEUE_POLL_MS);
    return () => {
      alive = false;
      clearInterval(iv);
    };
  }, [codexQueuedTracked, session.id]);

  // A5：ZCode 会话的只读控制面已迁移到 ZcodeControlPanel（SessionDetail 的 ZCode
  // 挂载点不再走本组件）——本组件保留的是非 ZCode 会话的既有终端注入路径。
  // **AX 直写通道下忽略 `codexDisconnected`**（2026-11-28）。
  //
  // `codexDisconnected` 是 Desktop IPC 投影的状态（父组件按 `codexState.stale` /
  // `availability` 算出来）。IPC 断链**不**代表 AX 通道不可用——两者是独立通道。
  // 实测：手机端因 IPC 投影 stale 而在本地禁用输入框，AX 发送根本走不到。
  //
  // 判据：`sendInfo.route === "desktop_ax"` 时，以 send-info 的 `injectable` 为准。
  const axRoute = isAxRoute(sendInfo);
  const nqRoute = nqRouteActive;
  useLayoutEffect(() => {
    onSendInfo?.(sendInfo);
  }, [onSendInfo, sendInfo]);
  // M2（Windows Codex App 文本路由）：**服务端投影优先于旧 IPC 灰灯**。
  //
  // 红线（设计 §4「隔绝 IPC 灰灯」）：有 M2 投影且服务端判定当前线程
  // `presentation=native_ready`（或路由已是原生队列）时，**旧 IPC 观察**
  // （`codexState.stale` / `availability` 推出的 `codexDisconnected`）**不得**
  // 给原生卡加禁发。
  //
  // 这**不是本地选路**：`presentation` 与 `route` 都是服务端下发的既有结论，
  // 前端只是不再用另一条通道的观察去覆盖它（两处都禁发 = 误禁）。
  const m2NativeReady = m2WindowsTextQualified(sendInfo);
  const injectable =
    (axRoute || isUiaRoute(sendInfo) || nqRoute || m2NativeReady || !codexDisconnected) &&
    sendInfo !== null &&
    sendInfo.injectable;
  /* eslint-disable react-hooks/refs -- 可发送性翻转必须当帧生效（见上方块级说明）。 */
  if (injectableNowRef.current !== injectable) {
    injectableNowRef.current = injectable;
    targetGenerationRef.current += 1;
  }
  /* eslint-enable react-hooks/refs */

  /** S5：发送静态门的「可尝试」判据（send-info 展示面单点的消费；不复刻能力策略
   *  ——只区分「两能力码拒绝」与「其余一切」）。native_pending / queue_paused 等
   *  拒绝是**操作层**的（处理卡片/排队即可），不是「不能远程发送」的能力结论。 */
  function sendGateAttemptable(info: SendInfo): boolean {
    if (isUiaRoute(info))
      return info.injectable && !!uiaSendTicket(info) && !!uiaRecoveryKey(session, info);
    if (isNativeQueueRoute(info))
      return info.injectable && !!uiaSendTicket(info) && !!nativeQueueRecoveryKey(session, info);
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

  /* ===== P1-1：W4 原稿保护（按钮 / 快捷键 / 发送处理器共用同一复读面） =====
   *
   * 保护判据只认**持久锚**（本分区最新一条），与当前 `send-info.route` 无关：
   * 换 IPC/NQ/路由消失/重挂/刷新/双标签/宿主换代都不能把原选定稿交给别的通道。
   * 保护期内：
   * - 任何普通 POST/入队一律拒绝（含直接调用发送处理器绕过按钮 disabled）；
   * - 只允许用**原票**走既有动作 GET 核对（`checkW4Original`）；
   * - 仅原挂载/原代际/原修订/原摘要/原票 + 有效 W4 资格全匹配时，允许**一次**
   *   `verify_refusal`（`sendW4VerifyRefusal`）；随后不重复。 */
  /** 最近一次原票 GET 核对（同锚短窗去重；只读，不改保护结论）。 */
  const w4CheckCacheRef = useRef<{
    actionId: string;
    draftGeneration: string;
    at: number;
  } | null>(null);
  /** 发前**同步**复读（按钮 / 快捷键 / handleSend / 所有实际 POST/入队前共用）：
   *  直接读存储与当前资格，不信任渲染快照——另一标签可在探测等待中落锚。 */
  const reReadW4Anchor = useCallback((): W4AnchorLookup => {
    const key: string | null = uiaKeyRef.current;
    let fallbackPairingScope: string | null = null;
    let fallbackHostId: string | null = null;
    if (key && key.startsWith("tuvis:uia:v2:")) {
      try {
        const parts = JSON.parse(key.slice("tuvis:uia:v2:".length)) as unknown;
        if (Array.isArray(parts) && parts.length >= 2) {
          if (typeof parts[0] === "string") fallbackPairingScope = parts[0];
          if (typeof parts[1] === "string") fallbackHostId = parts[1];
        }
      } catch {
        /* 坏恢复键：分区只由 live send-info / 记忆 / 锚自证决定。 */
      }
    }
    const info = sendInfoRef.current;
    return lookupW4Anchor({
      agentType: session.agentType,
      form: session.form,
      threadId: session.id,
      pairingScope: info?.pairingScope,
      hostId: info?.hostId,
      fallbackPairingScope,
      fallbackHostId,
      confirmedPairing: readW4ConfirmedPairing(session.id),
    });
  }, [session.agentType, session.form, session.id]);
  /** 新建一次 bind 等待器（选定动作时调用；同 requestId 只有一发）。 */
  const armW4BindWaiter = useCallback((requestId: string) => {
    let settle!: (v: "bound" | "failed") => void;
    const promise = new Promise<"bound" | "failed">((resolve) => {
      settle = resolve;
    });
    w4BindWaitersRef.current.set(requestId, { promise, settle });
  }, []);
  const settleW4BindWaiter = useCallback((requestId: string, outcome: "bound" | "failed") => {
    const waiter = w4BindWaitersRef.current.get(requestId);
    if (!waiter) return;
    w4BindWaitersRef.current.delete(requestId);
    waiter.settle(outcome);
  }, []);
  /** 等到同次 bind 的回执（有界）。超时/失败即**不可逆终结**：把该请求记入
   *  `w4BindFailedRef` 并移除等待器——此后任何迟到回包都不得恢复验拒资格。 */
  const awaitW4BindOutcome = useCallback(async (requestId: string): Promise<"bound" | "failed"> => {
    const waiter = w4BindWaitersRef.current.get(requestId);
    if (!waiter) return "failed";
    let timer: ReturnType<typeof setTimeout> | null = null;
    const timeout = new Promise<"failed">((resolve) => {
      timer = setTimeout(() => {
        w4BindFailedRef.current.add(requestId);
        w4BindWaitersRef.current.delete(requestId);
        resolve("failed");
      }, W4_BIND_WAIT_MS);
    });
    try {
      return await Promise.race([waiter.promise, timeout]);
    } finally {
      if (timer !== null) clearTimeout(timer);
    }
  }, []);
  /** 完整匹配（含原挂载身份 + **匹配的 bind 回执**）：缺一项都不允许 verify_refusal。 */
  const w4VerifyEligible = useCallback(
    (live: W4RecoveryAnchor, lookup?: Extract<W4AnchorLookup, { kind: "anchor" }>): boolean => {
      const current = w4CurrentRef.current;
      const selection = current.selection;
      if (!selection) return false;
      // 只有**收到并匹配同次 bind 回执**才允许验拒；"选定但 bind 未确认"一律只
      // 核对原动作。判据优先读同步回执集合（await 刚落地、渲染尚未跟进）。
      const boundKey = `${selection.actionId}|${selection.draftGeneration}`;
      // 超时/失配/缺回显 = 不可逆「仅核对」：即使 state 曾被推进，也不得验拒。
      if (w4BindFailedRef.current.has(selection.bindRequestId)) return false;
      if (selection.bindState !== "bound" && !w4BoundReceiptsRef.current.has(boundKey))
        return false;
      const info = sendInfoRef.current;
      if (!info || !isUiaRoute(info) || info.injectable !== true) return false;
      // 锚的配对必须与当前已认证配对一致（重新配对后旧锚只核对、不验拒）。
      if (lookup && !lookup.pairingConfirmed) return false;
      // 宿主换代：锚仍保护原稿，但验拒资格不在（新宿主没有原挂载证据）。
      if (lookup && !lookup.hostMatchesCurrent) return false;
      if (current.identity !== selection.identity || current.scope !== selection.scope)
        return false;
      if (selection.actionId !== live.actionId || selection.actionTicket !== live.actionTicket)
        return false;
      if (selection.draftGeneration !== live.draftGeneration) return false;
      if (selection.payloadDigest !== live.payloadDigest) return false;
      // 原挂载：选定时的挂载身份/宿主代际必须仍是当前值（重挂后 selection 已丢，
      // 这里再挡一层同挂载内的宿主换代）。
      if (selection.mount !== composerMount || selection.hostEpoch !== uiDraftHost) return false;
      if (selection.text !== current.text || selection.revision !== current.revision) return false;
      if (current.revision !== live.draftRevision) return false;
      // 摘要按**实际会 POST 的正文**现算（附件标记行同发送口径）。
      if (
        digestUiaText(w4PostPayload(current.text, w4AttachmentsRef.current)) !== live.payloadDigest
      )
        return false;
      if (selection.localVersion !== draftVersionRef.current) return false;
      if (Date.now() >= live.expiresAt) return false;
      // 有效 W4 资格：当前签发的一对原动作/原票必须就是锚上这一对（新票 = 换动作，
      // 不得把原选定稿交给它）。
      const ticket = uiaSendTicket(info);
      if (!ticket || ticket.actionId !== live.actionId || ticket.actionTicket !== live.actionTicket)
        return false;
      const deadline = w4TicketDeadlineRef.current;
      if (!deadline || deadline.id !== live.actionId) return false;
      if (Date.now() >= deadline.wall || performance.now() >= deadline.mono) return false;
      return !w4VerifyAttemptedRef.current.has(live.actionId);
    },
    [composerMount, uiDraftHost]
  );
  /** 真实按钮可用性的渲染镜像（effect 内可合法读 ref/时钟）：与 `w4VerifyEligible`
   *  同一判据 + 绑定态 + 未验过，确保「渲染为可点」与「执行期放行」一致。 */
  useEffect(() => {
    const lookup = reReadW4Anchor();
    const live = lookup.kind === "anchor" ? lookup.anchor : null;
    const selection = w4CurrentRef.current.selection;
    setW4VerifyReady(
      !w4TicketExpired &&
        !w4VerifyAttemptedIds.includes(live?.actionId ?? "") &&
        !(selection && w4BindFailedIds.includes(selection.bindRequestId)) &&
        !!live &&
        !!selection &&
        selection.mount === composerMount &&
        selection.hostEpoch === uiDraftHost &&
        lookup.kind === "anchor" &&
        w4VerifyEligible(live, lookup)
    );
  }, [
    reReadW4Anchor,
    w4TicketExpired,
    w4VerifyAttemptedIds,
    w4BindFailedIds,
    composerMount,
    uiDraftHost,
    w4VerifyEligible,
    w4Selection,
    w4StoredAnchor,
    sendInfo,
    text,
    revision,
    uiaKey,
  ]);
  /** 单次验拒（不含明文正文；回执只呈现事实，绝不清稿/删锚/换票）。 */
  const sendW4VerifyRefusal = useCallback(
    async (live: W4RecoveryAnchor, lookup: Extract<W4AnchorLookup, { kind: "anchor" }>) => {
      if (!w4VerifyEligible(live, lookup)) return;
      // 先记账再发：并发/连点最多一次。
      markW4VerifyAttempted(live.actionId);
      const purpose: W4PurposeMeta = {
        op: "verify_refusal",
        hostId: live.hostId,
        threadId: live.threadId,
        draftGeneration: live.draftGeneration,
        draftRevision: live.draftRevision,
        payloadDigest: live.payloadDigest,
      };
      try {
        const res = await w4SessionPurpose(session.id, live.actionId, live.actionTicket, purpose);
        if (unmountedRef.current) return;
        const scopeKey = w4CurrentRef.current.scope;
        if (!scopeKey) return;
        const status = typeof res.status === "string" ? res.status : "";
        if (!status) return;
        const reasonCode = typeof res.reasonCode === "string" ? res.reasonCode : undefined;
        const variant =
          status === "desktop_uia_observed"
            ? "observed"
            : status === "desktop_uia_delivered"
              ? "delivered"
              : status === "desktop_uia_touched_not_submitted"
                ? "touchedNotSubmitted"
                : status === "desktop_uia_in_progress"
                  ? "inProgress"
                  : status === "desktop_uia_not_touched"
                    ? res.uiaForegroundMayHaveOccurred === true
                      ? "notTouchedForegrounded"
                      : "notTouched"
                    : "maybeSubmitted";
        mergeUiaReceipt({
          kind: "desktopUia",
          scopeKey,
          actionId: live.actionId,
          variant,
          text: "",
          reasonCode,
          desktopViewMayHaveChanged: res.uiaNavigationMayHaveOccurred === true,
          desktopMayHaveBeenForegrounded: res.uiaForegroundMayHaveOccurred === true,
        });
        // 验拒已发出且已回执：状态机收敛到「仅核对」（不再重复验拒）。
        setW4Selection((current) =>
          current?.draftGeneration === live.draftGeneration
            ? { ...current, bindState: "checkOnly" }
            : current
        );
      } catch {
        // 结果未知/拒绝：保稿、保锚、不重复验拒（原票 GET 仍是唯一核对出口）。
        setW4Selection((current) =>
          current?.draftGeneration === live.draftGeneration
            ? { ...current, bindState: "checkOnly" }
            : current
        );
      }
    },
    [mergeUiaReceipt, session.id, w4VerifyEligible]
  );
  /** 原票 GET 的只读结果呈现（不 settle、不清稿、不解锚）。 */
  const presentW4ActionView = useCallback(
    (live: W4RecoveryAnchor, view: CodexActionView) => {
      const scopeKey = w4CurrentRef.current.scope;
      if (!scopeKey) return;
      if (view.actionId !== live.actionId) return;
      if (view.route !== undefined && view.route !== "desktop_uia") return;
      if (
        view.receipt &&
        (view.receipt.route !== "desktop_uia" || view.receipt.actionId !== live.actionId)
      )
        return;
      const reasonCode =
        (typeof view.reasonCode === "string" ? view.reasonCode : undefined) ??
        view.receipt?.reasonCode ??
        undefined;
      const status =
        typeof view.status === "string"
          ? view.status
          : view.receipt?.delivery === "accepted"
            ? "desktop_uia_delivered"
            : view.receipt?.delivery === "not_sent"
              ? "desktop_uia_not_touched"
              : "desktop_uia_maybe_submitted";
      const variant =
        status === "desktop_uia_observed"
          ? "observed"
          : status === "desktop_uia_delivered"
            ? "delivered"
            : status === "desktop_uia_touched_not_submitted"
              ? "touchedNotSubmitted"
              : status === "desktop_uia_in_progress"
                ? "inProgress"
                : status === "desktop_uia_not_touched"
                  ? view.uiaForegroundMayHaveOccurred === true
                    ? "notTouchedForegrounded"
                    : "notTouched"
                  : "maybeSubmitted";
      mergeUiaReceipt({
        kind: "desktopUia",
        scopeKey,
        actionId: live.actionId,
        variant,
        text: "",
        reasonCode,
        desktopViewMayHaveChanged: view.uiaNavigationMayHaveOccurred === true,
        desktopMayHaveBeenForegrounded: view.uiaForegroundMayHaveOccurred === true,
      });
    },
    [mergeUiaReceipt]
  );
  /** 保护期内点击发送处理器：先按**原票**做一次只读 GET；仅当原动作仍未决、
   *  bind 已确认且完整资格匹配时，才允许**一次**显式验拒（`verify_refusal`）。
   *  404 no_action / 已终态 / 读不到一律零 POST——不解锁、不清稿、不领替代票。 */
  const preflightW4ThenVerify = useCallback(
    async (lookup: Extract<W4AnchorLookup, { kind: "anchor" }>) => {
      const live = lookup.anchor;
      // 选定但 bind 尚未确认：只等一下同次回执（有界），不回执就只核对、零 POST。
      const selection = w4CurrentRef.current.selection;
      if (selection?.bindState === "binding") {
        const outcome = await awaitW4BindOutcome(selection.bindRequestId);
        if (unmountedRef.current || outcome !== "bound") return;
      }
      // 不完整匹配（换路由/换票/改稿/过期/重挂/未确认 bind/已验过）：零 GET、零 POST。
      if (!w4VerifyEligible(live, lookup)) return;
      // 同一锚刚刚做过只读 GET（如本次点击前的发送处理器已核对过一次）：短窗内
      // 直接复用结论——不重复 GET，也**不**凭旧结论验拒（宁少一次，不乱一次）。
      const cachedRead = w4CheckCacheRef.current;
      if (
        cachedRead &&
        cachedRead.actionId === live.actionId &&
        cachedRead.draftGeneration === live.draftGeneration &&
        Date.now() - cachedRead.at < W4_CHECK_REUSE_MS
      )
        return;
      const checkedAt = Date.now();
      let view: CodexActionView;
      try {
        view = await fetchCodexAction(live.actionId, undefined, session.id, live.actionTicket);
      } catch {
        // 404 no_action / 断网：不解锁、不验拒、不领替代票。
        w4CheckCacheRef.current = {
          actionId: live.actionId,
          draftGeneration: live.draftGeneration,
          at: checkedAt,
        };
        return;
      }
      w4CheckCacheRef.current = {
        actionId: live.actionId,
        draftGeneration: live.draftGeneration,
        at: checkedAt,
      };
      if (unmountedRef.current) return;
      presentW4ActionView(live, view);
      // 仅「仍未决」的原动作存在可验的拒发；已终态只呈现事实。
      if (!w4ActionViewUnresolved(view)) return;
      // GET 期间可能改稿/换票/换代/另一标签落锚：发前**同步**再复读一次。
      const again = reReadW4Anchor();
      if (again.kind !== "anchor") return;
      if (
        again.anchor.actionId !== live.actionId ||
        again.anchor.draftGeneration !== live.draftGeneration ||
        !w4VerifyEligible(again.anchor, again)
      )
        return;
      await sendW4VerifyRefusal(again.anchor, again);
    },
    [
      awaitW4BindOutcome,
      presentW4ActionView,
      reReadW4Anchor,
      sendW4VerifyRefusal,
      session.id,
      w4VerifyEligible,
    ]
  );
  /** 原票只读核对（保护期唯一合法出口）：原 id + 原票，零 POST、不清稿、不解锚。 */
  const checkW4Original = useCallback(async () => {
    const lookup = reReadW4Anchor();
    if (lookup.kind !== "anchor") return;
    const live = lookup.anchor;
    // 同一锚短窗内的重复核对合并（发送处理器刚做过的 GET 不再重复打）。
    const cached = w4CheckCacheRef.current;
    if (
      cached &&
      cached.actionId === live.actionId &&
      cached.draftGeneration === live.draftGeneration &&
      Date.now() - cached.at < W4_CHECK_REUSE_MS
    )
      return;
    w4CheckCacheRef.current = {
      actionId: live.actionId,
      draftGeneration: live.draftGeneration,
      at: Date.now(),
    };
    try {
      const view = await fetchCodexAction(live.actionId, undefined, session.id, live.actionTicket);
      if (unmountedRef.current) return;
      presentW4ActionView(live, view);
    } catch {
      // 404 no_action / 断网 / 暂时无读权限：一律不解锁、不清稿、不领替代票。
    }
  }, [presentW4ActionView, reReadW4Anchor, session.id]);

  /** 发前同步保护闸（按钮 disabled / 发送处理器 / 队列操作共用）：
   *  返回 true = 必须拒绝本次普通发送。`unknown`（存储不可读/坏值/无法消歧）
   *  与 `anchor` 同样拒绝——只有明确 `none` 才放行。 */
  const w4ProtectionBlocksPlainSend = useCallback(
    (): boolean => reReadW4Anchor().kind !== "none",
    [reReadW4Anchor]
  );
  /** 本次渲染的按钮**意图**：true = 主发送按钮当前呈现为「发送即验拒」。
   *  点击时若该意图成立，而同步复读发现锚已消失/不可确认（另一标签删除/覆盖），
   *  本动作必须**零写 fail-closed**——绝不能因为读到 `none` 就落普通发送。 */
  const w4VerifyIntentRef = useRef(false);

  const handleSend = useCallback(async () => {
    // **AX 路由下 `codexDisconnected` 不参与拦截**（2026-11-30 R1）。
    //
    // 它是 Desktop IPC 投影的状态；IPC 断线不代表 AX 通道不可用。旧实现在这里
    // 第一行就 return，导致按钮虽可用（`injectable` 已按 route 修正）却点了没反应。
    // 两条直写通道（macOS AX / Windows UIA）与 Windows 原生队列都**不参与**
    // IPC 断线拦截：它们各自独立于 Desktop IPC 的投影状态；已获准的队列资格
    // 不得因 `codexDisconnected` 被本地误禁（§6.3-1）。
    const directWriteRoute =
      isAxRoute(sendInfo) || isUiaRoute(sendInfo) || isNativeQueueRoute(sendInfo);
    // M2：服务端已判定当前线程有资格（`native_ready` / `ipc_compat`）时，旧 IPC
    // 断链观察**不得**在发送入口再拦一次（与上处 `injectable` 同口径：两处都拦
    // = 误禁）。`presentation` 是服务端结论，前端不据此选路。
    const m2Qualified = m2WindowsTextQualified(sendInfo);
    if (
      !infoReady ||
      !draftScopeReady ||
      (!directWriteRoute && !m2Qualified && codexDisconnected) ||
      dshRunning
    )
      return;
    // **跨通道未决保护**（所有路由共用）：本卡同一恢复分区仍有未收敛的原生队列
    // 锚时，任何新 POST——IPC、AX、UIA 或 NQ——一律拒绝。send-info 切到
    // `desktop_ipc` 只是「当前资格视图换了通道」，不证明原动作已收敛；此时放开
    // 新 POST 就是在未决原动作之外再投一条（跨通道重复）。切回 NQ 后原锚仍可恢复。
    const pendingNqAnchor = nqAnchorRef.current;
    if (
      pendingNqAnchor &&
      nqKey &&
      pendingNqAnchor.scopeKey === nqKey &&
      !nqSettledRef.current.has(JSON.stringify([nqKey, pendingNqAnchor.actionId]))
    )
      return;
    // ===== P1-1：W4 原稿保护（所有通道共用）=====
    // **冻结本次按钮意图**：按钮渲染为「发送即验拒」时，即便此刻锚已被另一标签
    // 删除/覆盖，本动作也只允许零写 fail-closed——绝不 fallback 成普通 POST。
    const verifyIntent = w4VerifyIntentRef.current;
    // **发前同步复读**（不信任渲染快照：异步卡片探测等待期间另一标签可能落锚）：
    // `anchor` 与 `unknown` 都拒绝任何普通 POST/入队；只有确认 `none` 才继续。
    // 唯一例外是完整匹配时的单次 verify_refusal；其余只保留原票 GET 核对出口。
    const liveW4 = reReadW4Anchor();
    if (liveW4.kind === "anchor") {
      await preflightW4ThenVerify(liveW4);
      return;
    }
    // 验拒意图下的锚消失/不可确认：零写、保稿，只提示不可确认（不清稿不解锚）。
    if (verifyIntent) {
      setReceipt({ kind: "blocked", message: "mobile.codex.composer.w4AnchorUnknown" });
      return;
    }
    if (liveW4.kind === "unknown") return;
    // 普通 UIA 未决锚（非 W4 选定）仍按既有规则禁止任何新发送。
    if (uiaUnresolved) return;
    const uiaRoute = isUiaRoute(sendInfo);
    const nativeQueueRoute = isNativeQueueRoute(sendInfo);
    const nqTicket = nativeQueueRoute ? uiaSendTicket(sendInfo) : null;
    // M2 兼容路由原票（D24 正向未装配豁免）：服务端在 send-info 里签发的
    // `actionId` + `actionTicket`。两者齐全才算「已签票」；缺一即 null，
    // 前端不会本地造票，也不会用别的通道的票顶替。
    const m2CompatTicket =
      sendInfo?.codexWindowsText?.presentation === "ipc_compat" ? uiaSendTicket(sendInfo) : null;
    if (nativeQueueRoute) {
      // **发现 GET 在途 = 本线程未决结论未知**：直接调用发送处理器（绕过按钮
      // disabled）同样必须零 POST——先发新动作会在未决原动作之外再投一条。
      if (nqDiscoveryPendingRef.current) return;
      // 未决锚未收敛（含恢复失败/只读核对道路）：发送门必须关闭，防止新票覆盖
      // 原锚；结算后的旧票（replied/not_sent）同样零 POST。
      const unresolved = nqAnchorRef.current;
      const blockedByAnchor =
        !!unresolved &&
        !!nqKey &&
        unresolved.scopeKey === nqKey &&
        !nqSettledRef.current.has(JSON.stringify([nqKey, unresolved.actionId]));
      // **提交点重读同作用域同动作的持久锚**：另一标签/旧挂载留下的同动作未决锚
      // 同样禁发（不同动作的锚各自独立，互不覆盖/删除）。
      const storedSameAction =
        nqTicket && nqKey ? readNativeQueueAnchorByAction(nqKey, nqTicket.actionId) : null;
      const blockedByStoredAction =
        !!storedSameAction &&
        !!nqKey &&
        !nqSettledRef.current.has(JSON.stringify([nqKey, storedSameAction.actionId]));
      if (
        !nqTicket ||
        !nqKey ||
        attachments.length > 0 ||
        nqSendInFlightRef.current !== null ||
        nativeQueueTicketRetired(nqTicket) ||
        blockedByAnchor ||
        blockedByStoredAction ||
        // 兜底：从写前冻结到终态之间的回执同样禁发（锚丢失时也不得重发）。
        (nqReceiptRef.current !== null &&
          nqReceiptRef.current.scopeKey === nqKey &&
          (nqReceiptRef.current.variant === "pending" ||
            nqReceiptRef.current.variant === "queued" ||
            nqReceiptRef.current.variant === "observed" ||
            nqReceiptRef.current.variant === "unknown"))
      )
        return;
    }
    if (
      uiaRoute &&
      w4Selection &&
      (!w4Valid || Date.now() >= w4Selection.wall || performance.now() >= w4Selection.mono)
    )
      return;
    const uiaTicket = uiaRoute
      ? w4Selection
        ? { actionId: w4Selection.actionId, actionTicket: w4Selection.actionTicket }
        : uiaSendTicket(sendInfo)
      : null;
    if (
      uiaRoute &&
      (!currentUiaScope ||
        !uiaKey ||
        !uiaOwnerKey ||
        !uiaTicket ||
        attachments.length > 0 ||
        uiaSettledRef.current.has(JSON.stringify([uiaKey, uiaTicket.actionId])))
    )
      return;
    const body = text.trim();
    if (!body || sending || busy || sendInfo === null || !sendInfo.injectable) return;
    if (attachments.some((a) => !a.uploadOnly && a.status === "uploading")) return; // 上传中禁发（防消息先于落盘）
    const dshChannel = sendInfo.channels?.includes("dsh_desktop") ?? false;
    if (dshChannel && dshSendingRef.current) return;
    setSending(true);
    // S5：本次发送的代际（迟到响应作废判据；见 sendEpochRef 声明处）
    const myEpoch = ++sendEpochRef.current;
    // 原生队列同步在途门：同一帧连点/旧票与在途发送竞态一律挡住（state 的
    // `sending` 有一帧延迟，不足以防双 POST）。finally 按本发送代际释放。
    // 随锁冻结发起时的分区与宿主代际摘要：仅用于判定「旧代 POST 是否仍应
    // 阻断本代只读发现」，不参与发送资格。
    if (nativeQueueRoute)
      nqSendInFlightRef.current = {
        epoch: myEpoch,
        scopeKey: nqKey,
        digest: sendInfo.hostGenerationDigest,
      };
    // **本次原生队列发送冻结的候选作用域代际**（写前锚创建时再 +1 隔离旧 GET）：
    // POST 成功/失败/超时的回执全部携带本值，宿主换代后迟到回执一律不写回。
    let myNqEpoch = nqEpochRef.current;
    const myTargetIdentity = currentTargetIdentityRef.current;
    const myTargetGeneration = targetGenerationRef.current;
    const staleEpoch = () => sendEpochRef.current !== myEpoch;
    // Task2：目标代际前进（形态/目标/资格/连接变化）即视同本发失效——即使身份
    // 字符串回到原值（CLI→App→同 ID CLI）也不复活。
    // 直写通道（AX / UIA）下 `codexDisconnectedRef` 不参与失效判定：IPC 断线
    // 不该让一次正在进行的直写发送被判失效（否则回执永远落不了地）。
    // M2 同理：服务端已判定本线程有资格（`native_ready` / `ipc_compat`）时，旧
    // IPC 断链观察不得把这次发送判失效（与上处 `injectable` / 入口门同口径）。
    const staleTarget = () =>
      unmountedRef.current ||
      targetGenerationRef.current !== myTargetGeneration ||
      (!directWriteRoute && !m2Qualified && codexDisconnectedRef.current);
    // ===== F6：点击即建立 30 秒前台总预算（S3 前台统一预算的前台面）=====
    // 预算覆盖**整次编排**：前置卡片探测 + session-send 消费同一窗——此前计时器
    // 在探测之后才武装，探测挂起即可无限转圈。计时器/到期标记/回执写入全部按
    // **本次发送闭包**归属：旧发送的迟到收尾（成功/失败/finally）碰不到新动作的
    // 计时器、转圈与回执槽（finally 一并承担所有出口的计时器清理）。
    // 附件标记行与 actionId 在点击时一次算定（handleSend 闭包已把 text/attachments
    // 定格在点击帧——与探测后计算逐字等价）。
    const submittedAttachments = attachments.filter(
      (a) => !a.uploadOnly && a.status === "ready" && a.path
    );
    const markup = attachmentMarkup(submittedAttachments);
    const submittedTextVersion =
      freezeDraftForSend?.(text) ?? draftTextRevision ?? textVersionRef.current;
    const fullText = markup ? `${text}\n${markup}` : text;
    // Q2（复审 round 7）：草稿版本在**提交时点**冻结（与 fullText 同刻定格）——
    // textarea 在发送等待期间仍可编辑，回执/计时器落地时再采样 draftVersionRef
    // 会把等待期编辑出的新稿版本记到本次动作头上，后继人工继续的版本门随之
    // 误判「草稿未变」清掉未提交的新稿。handleSend 自身不动版本号（bump 全在
    // onChange/addFiles/removeAttachment/handleEdit），此刻读到的就是提交内容
    // 对应的版本；四个 Unknown 登记点一律携带本值。
    const submittedDraftVersion = draftVersionRef.current;
    // DSH Desktop（T10）同样要求 actionId（账本幂等键：同 ID 同载荷 = 运输重试，
    // 换载荷 = 新逻辑发送）；send-info 的 channels 携 "dsh_desktop"。
    // AX / headless 自建动作 ID。UIA 只能原样使用服务端签发的一对 ID 与票据。
    const needsActionId =
      sendInfo.channels?.some((c) => c.startsWith("headless_codex_")) ||
      sendInfo.channels?.includes("desktop_ax") === true ||
      sendInfo.route === "desktop_ax";
    const dshIdentity = dshChannel
      ? {
          payload: digestDshSend(JSON.stringify({ text: fullText, queueOnly: queueOnlyNext })),
          // 分屏重挂后附件与一次性选项可能未恢复，同正文不能因此变成新动作。
          draft: markup || queueOnlyNext ? digestDshSend(text) : undefined,
        }
      : undefined;
    // F6：actionId 按逻辑发送的载荷键控（见 codexActionPayloadRef 声明处）——
    // 上一动作结果未知（核对锚在 ref）时：同载荷重按 = 运输重试（同 ID）；换正文
    // = 新逻辑发送（新 ID——否则撞 action_conflict 且旧锚死锁）。
    let actionId: string | undefined;
    if (nqTicket) {
      // 原生队列只能原样使用服务端签发的一对 ID 与票据（本地不另生成）。
      actionId = nqTicket.actionId;
    } else if (uiaTicket) {
      actionId = uiaTicket.actionId;
    } else if (
      // M2 兼容路由（D24 正向未装配豁免的唯一出口）：服务端在 send-info 里
      // 已签发 actionId/actionTicket，前端**只原样透传**，绝不本地另生成 ID。
      // 缺任一字段时按「未签票」处理——宁可让发送被服务端拒绝，也不伪造。
      m2CompatTicket !== null
    ) {
      actionId = m2CompatTicket.actionId;
    } else if (dshIdentity !== undefined) {
      const retry = findDshRetry(
        dshIdentity.payload,
        markup || queueOnlyNext ? undefined : digestDshSend(text),
        sendInfo.dshRetryScope
      );
      if (retry === null) {
        setReceipt({ kind: "blocked", message: i18n.t("mobile.composer.dshVerifyPending") });
        setSending(false);
        return;
      }
      actionId = retry ?? newActionId();
      dshSendingRef.current = true;
    } else if (needsActionId) {
      const prevId = codexActionIdRef.current;
      if (prevId !== null && codexActionPayloadRef.current === fullText) {
        actionId = prevId;
      } else {
        actionId = newActionId();
        codexActionIdRef.current = actionId;
        codexActionPayloadRef.current = fullText;
      }
    }
    // S5：Codex 路径武装标记（catch 臂可见；null = 本次发送非 Codex 路径/未武装）
    const armedCodexActionId: string | null = actionId ?? null;
    let armedUia: UiaAnchor | null = null;
    let armedNq: NativeQueueAnchor | null = null;
    const isOriginalUiaPending = () =>
      !!uiaKey &&
      !!armedUia &&
      !unmountedRef.current &&
      !uiaSettledRef.current.has(JSON.stringify([uiaKey, armedUia.actionId]));
    const canUseUiaReply = () =>
      isOriginalUiaPending() &&
      uiaContextRef.current.key === uiaKey &&
      uiaContextRef.current.identity === myTargetIdentity &&
      uiaVisibleAnchorRef.current === armedUia?.actionId;
    const showUiaPending = (
      variant: "maybeSubmitted" | "inProgress" | "ticketRequired",
      reasonCode?: string,
      facts?: { desktopViewMayHaveChanged?: boolean; desktopMayHaveBeenForegrounded?: boolean }
    ) => {
      if (!canUseUiaReply() || !uiaKey || !armedUia) return;
      mergeUiaReceipt({
        kind: "desktopUia",
        scopeKey: uiaKey,
        variant,
        actionId: armedUia.actionId,
        text: fullText,
        reasonCode,
        desktopViewMayHaveChanged: facts?.desktopViewMayHaveChanged,
        desktopMayHaveBeenForegrounded: facts?.desktopMayHaveBeenForegrounded,
      });
    };
    const handleUiaReply = (response: unknown): boolean => {
      if (
        !uiaKey ||
        !armedUia ||
        unmountedRef.current ||
        uiaSettledRef.current.has(JSON.stringify([uiaKey, armedUia.actionId]))
      )
        return false;
      const present = canUseUiaReply();
      const current = draftScopeViewRef.current;
      const sameThreadOtherForm =
        current.agentType === "codex" &&
        current.form !== "app" &&
        current.id === session.id &&
        current.scopeKey === uiaKey &&
        !current.incomplete &&
        !current.conflict;
      const ownsOriginalAnchor =
        uiaOwnerKey !== null && readUiaAnchor(uiaOwnerKey)?.actionId === armedUia.actionId;
      if (!present && !(sameThreadOtherForm && ownsOriginalAnchor)) return false;
      const result = response as Partial<Extract<SendResult, { route: "desktop_uia" }>> | null;
      if (result?.route !== "desktop_uia" || result.actionId !== armedUia.actionId) return false;
      const { status, reasonCode } = result;
      if (status === "desktop_uia_maybe_submitted") {
        showUiaPending("maybeSubmitted", reasonCode, result);
      } else if (isUiaTicketRefusal(reasonCode)) {
        showUiaPending("ticketRequired", reasonCode, result);
      } else if (status === "desktop_uia_in_progress" || reasonCode === "uia_session_busy") {
        showUiaPending("inProgress", reasonCode, result);
      } else if (
        status === "desktop_uia_observed" ||
        status === "desktop_uia_delivered" ||
        status === "desktop_uia_not_touched" ||
        status === "desktop_uia_touched_not_submitted"
      ) {
        settleUia(
          uiaKey,
          armedUia,
          {
            variant:
              status === "desktop_uia_observed"
                ? "observed"
                : status === "desktop_uia_delivered"
                  ? "delivered"
                  : status === "desktop_uia_touched_not_submitted"
                    ? "touchedNotSubmitted"
                    : result.desktopMayHaveBeenForegrounded
                      ? "notTouchedForegrounded"
                      : "notTouched",
            reasonCode,
            desktopViewMayHaveChanged: result.desktopViewMayHaveChanged,
            desktopMayHaveBeenForegrounded: result.desktopMayHaveBeenForegrounded,
            text: fullText,
          },
          present
        );
      } else {
        return false;
      }
      return true;
    };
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
    // M1（复审）：DSH 不进 Codex 的 30 秒预算/恢复面板——挂出 codexUnknown 后
    // 核对端点固定为 /codex/action/*，对 DSH 必 404，用户无出路。
    if (actionId !== undefined && !dshChannel && directWriteRoute) {
      // 直写路由（AX / UIA）：预算到期 → 只报"未确认"，**保留 actionId 锚**，
      // 不挂 IPC 恢复面板。
      myTimer = setTimeout(() => {
        myTimer = null;
        if (deadlineTimerRef.current?.epoch === myEpoch) deadlineTimerRef.current = null;
        if (uiaRoute) {
          if (canUseUiaReply()) {
            setSending(false);
            showUiaPending("maybeSubmitted");
          }
          return;
        }
        if (nativeQueueRoute && nqKey && actionId !== undefined) {
          // 原生队列 30 秒无回执：不宣称未发送，也不挂 IPC 恢复面板——按**本地
          // 未确认 unknown** 保守呈现（草稿保留、只读核对可收敛）；原锚仍在，
          // 零自动重发。POST 可能永不落地：本次在途锁同步释放。
          //
          // **无条件释放**：即使挂起期间 `injectable` / 目标代际翻转（资格刷新、
          // 卡面重渲染），也必须按**本次请求代际**释放 sending/在途锁并给出只读
          // 核对入口——不得卡在「发送中」。宿主换代另有 epoch 门：迟到超时不得
          // 写回旧代际回执（`myNqEpoch` 已随锚创建冻结）。
          if (staleEpoch()) return;
          myExpired = true;
          setSending(false);
          releaseNqSendInFlight(myEpoch);
          applyNativeQueueVariant("unknown", {
            actionId,
            scopeKey: nqKey,
            reasonCode: null,
            text: fullText,
            provisional: true,
            epoch: myNqEpoch,
            hostGenerationDigest: sendInfo.hostGenerationDigest,
          });
          return;
        }
        if (staleEpoch() || staleTarget()) return;
        myExpired = true;
        setSending(false);
        if (actionId !== undefined) {
          codexActionIdRef.current = actionId;
        }
        setReceipt({
          kind: "desktopAxUnconfirmed",
          actionId: actionId ?? "",
          text: fullText,
        });
      }, FRONT_DEADLINE_MS);
      deadlineTimerRef.current = { epoch: myEpoch, timer: myTimer };
    } else if (actionId !== undefined && !dshChannel) {
      myTimer = setTimeout(() => {
        myTimer = null;
        if (deadlineTimerRef.current?.epoch === myEpoch) deadlineTimerRef.current = null;
        // 代际已前进（用户已开新发送）→ 本计时器作废，不碰任何状态
        if (staleEpoch()) return;
        myExpired = true;
        setSending(false);
        setReceipt({
          kind: "codexUnknown",
          actionId,
          text: fullText,
          reasonCode: null,
          deadline: true,
          originIdentity: myTargetIdentity,
        });
        // Q2：待确认现场自此归属本动作（回调落地据此核对）
        codexRecoveryOwnerRef.current = {
          actionId,
          epoch: myEpoch,
          draftVersion: submittedDraftVersion,
          textVersion: submittedTextVersion,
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
      const presence = uiaRoute ? "none" : await probeCardPresence();
      if (
        staleTarget() ||
        staleEpoch() ||
        currentTargetIdentityRef.current !== myTargetIdentity ||
        !sendInfoRef.current?.injectable
      )
        return;
      setCardPresence(presence);
      // P1-1：探测是异步窗口——等待期间另一标签可能落锚/存储可能变成不可读。
      // 实际 POST 之前**同步**复读：anchor/unknown 一律零 POST（原稿受保护）。
      if (w4ProtectionBlocksPlainSend()) return;
      if (presence === "approve") {
        setReceipt({ kind: "blocked", message: APPROVE_PRESENT_RECEIPT });
        return;
      }
      if (presence === "questionBlocked") {
        setReceipt({ kind: "blocked", message: QUESTION_BLOCKED_RECEIPT });
        return;
      }
      if (presence === "questionFreeText") {
        // 附件不能随「回答」发送：freeText 走字符通道（不带附件标记行），卡内输入框
        // 也没有附件入口——带了附件转向 freeText 必然**静默丢弃**它们（用户以为发
        // 出去了）。故拦截而不是忽略（理由见常量注）。
        if (attachments.length > 0) {
          setReceipt({ kind: "blocked", message: FREETEXT_WITH_ATTACHMENT_RECEIPT });
          return;
        }
        // 转向自由作答：**不带附件标记行**（自由作答是「回答」不是「消息」——
        // 后端归一后走字符通道，不带 [mobile] 签名，见 api.ts 的
        // `sessionQuestionAnswer` 注释）。
        //
        // **非 2xx 分诊在本臂内单独处理**（不复用外层 catch）：问答端点的错误码在
        // `data.error`（`no_question`/`multi_questions`/`tool_readonly`/`bad_index`），
        // 而 `/session-send` 的失败细节在 `data.reason`——两个端点的载荷字段**不同**
        // （丁T6 复评核出：曾用同一段 `reason` 读取，问答 409 会显示成
        // 「session-question/answer 409」这种对用户无意义的串）。文案走
        // [`questionAnswerErrorCopy`]（与卡内**同一函数**，两入口不漂移）。
        let res: Awaited<ReturnType<typeof sessionQuestionAnswer>>;
        try {
          // Task2：真正发起提交前再核一次当前目标代际与资格（预检回包后仍可能变）
          if (staleTarget() || !sendInfoRef.current?.injectable) return;
          res = await sessionQuestionAnswer(session.id, "freeText", undefined, text);
        } catch (err) {
          setReceipt({
            kind: "failed",
            error: err instanceof ApiError ? questionAnswerErrorCopy(err) : String(err),
          });
          return;
        }
        // R7：应答返回同为异步边界——迟到结果先核归属（B 已开新发送时，A 的自由
        // 作答回执不得写入 B 的回执槽）；本发预算已到期移交呈现的同样不再写
        //（面板是唯一呈现，回执不得覆盖）
        if (staleEpoch() || myExpired) return;
        if (res.status === "key_sent") {
          // 回执与卡内路径**同口径**（不另编一套文案）：
          // - `verified === true`（屏读到终态锚 = 走完整条闭环）= delivered；
          // - `verified === false`（读到屏但未见终态锚）/ `null`|缺省（读屏不可用）
          //   → **中性** submitted（D7/T3 同一纪律：未确认 ≠ 失败，也**不得**冒充
          //   已完成——`false` 的语义逐字是「已按屏读完成提交，但未在屏上见到完成
          //   回执」，卡内也如实显示）。
          // 两种都算「已投递」→ 与 delivered 同口径清空输入框（留着会让用户以为
          // 没发出去）。**不提供重试语义**（TUI 那份无法撤回，重按 = 重发）。
          if (draftTextRevision === undefined) setText("");
          else clearTextAtVersion(submittedTextVersion);
          setReceipt(res.verified === true ? { kind: "delivered" } : { kind: "submitted" });
        } else {
          // failed：分诊与卡内同源——`aborted:true` 是阶段机中止（带段名，卡内
          // 渲染段名徽标；composer 无该视觉位，展示 `error` 整句原文即可，其中已
          // 含段名与原因），其余是投递失败（可重试）。**不另编文案**。
          setReceipt({ kind: "failed", error: formatInvokeError(res.error, i18n.t) });
        }
        return;
      }
      // D6：修改重发的下一次发送带 queueOnly=true 强制入队，消费即清——本次发送
      // 失败的话，用户重试走的是普通发送语义（后端失败行已退出 pending，可重发）
      const forceQueue = queueOnlyNext;
      const submitRevision = draftTextRevision ?? draftVersionRef.current;
      // Task2：实际发起提交前的最后一道核验（预检/应答回包后目标或资格可能已变）
      if (staleTarget() || currentTargetIdentityRef.current !== myTargetIdentity) return;
      // 只有**存在选定**时才要求它仍完整匹配；明确弃稿后 selection 为空，
      // 普通 UIA 发送必须恢复可达（否则弃稿等于永久禁发）。
      if (uiaRoute && w4CurrentRef.current.selection) {
        const current = w4CurrentRef.current;
        const selected = current.selection!;
        if (
          selected.actionId !== actionId ||
          selected.identity !== current.identity ||
          selected.scope !== current.scope ||
          selected.text !== current.text ||
          selected.revision !== current.revision ||
          selected.localVersion !== draftVersionRef.current ||
          Date.now() >= selected.wall ||
          performance.now() >= selected.mono
        )
          return;
      }
      // Task3：只在「仍提交同一份草稿」时消费只入队约束——预检期间新取回稿被采用
      //（版本已前移）时不得替它清标志。
      // 原生队列第一阶段**不支持** `queueOnly`：不消费该 D6 草稿标志（消费即清
      // 会让用户以为「修改重发」生效），也不把它带进 NQ POST（服务端 409）。
      if (!dshChannel && !nativeQueueRoute) {
        const nowRevision = draftTextRevision ?? draftVersionRef.current;
        if (nowRevision === submitRevision) setQueueOnlyNext(false);
      }
      // 多行原样上行（trim 只用于判空，不改写正文——归一在服务端）。
      // **actionId / fullText 已在点击时算定**（F6：预算与载荷键控见函数头）。
      // C04：「本条先发送」的越队授权已收敛到队列区（T06 按行两步确认）——composer
      // 发送不再携带 bypassPausedQueue。
      if (
        dshIdentity !== undefined &&
        actionId &&
        !armDshReceipt(actionId, dshIdentity.payload, dshIdentity.draft, sendInfo.dshRetryScope)
      ) {
        setReceipt({
          kind: "blocked",
          message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
        });
        return;
      }
      const dshController = dshChannel ? new AbortController() : undefined;
      if (uiaKey && uiaOwnerKey && uiaTicket) {
        const existing = readUiaAnchor(uiaKey);
        if (existing) {
          setUiaAnchors((previous) => new Map(previous).set(uiaKey, existing));
          return;
        }
        const anchor: UiaAnchor = {
          ...uiaTicket,
          textDigest: digestUiaText(fullText),
          draftHostEpoch: uiDraftHost,
          textVersion: submittedTextVersion,
          draftVersion: submittedDraftVersion,
          composerMount,
        };
        try {
          // 先持久保存原动作再提交。无法恢复时不发出候选写请求。
          const encoded = JSON.stringify(anchor);
          localStorage.setItem(uiaOwnerKey, encoded);
          localStorage.setItem(uiaKey, encoded);
        } catch {
          try {
            localStorage.removeItem(uiaOwnerKey);
          } catch {
            /* 存储不可用。 */
          }
          setReceipt({
            kind: "blocked",
            message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
          });
          return;
        }
        armedUia = anchor;
        setUiaAnchors((previous) => new Map(previous).set(uiaKey, anchor));
      }
      if (nativeQueueRoute) {
        // 点击前持久化本地恢复锚（同动作/同草稿版本）：刷新重挂或断流后只能
        // 按它只读 GET 恢复，绝不自动二次 POST。无法持久化则不发出写请求。
        if (!nqKey || !nqTicket || actionId === undefined) return;
        const createdAt = Date.now();
        const anchor: NativeQueueAnchor = {
          actionId,
          actionTicket: nqTicket.actionTicket,
          threadId: session.id,
          scopeKey: nqKey,
          draftVersion: submittedDraftVersion,
          textVersion: submittedTextVersion,
          textDigest: digestUiaText(fullText),
          hostGenerationDigest: sendInfo.hostGenerationDigest,
          // 本次挂载的草稿所有者代际（跨重挂碰撞防护）。
          ownerToken: nqOwnerToken,
          createdAt,
          // 首次发送建立 180s 硬截止：重挂/刷新沿用，不重新计时（§P1）。
          deadlineAt: createdAt + NATIVE_QUEUE_POLL_MAX_MS,
        };
        try {
          const encoded = JSON.stringify(anchor);
          // 作用域锚（最新一张，兼容旧读取方）+ 按动作锚（双挂载互不覆盖）。
          localStorage.setItem(nqKey, encoded);
          localStorage.setItem(nativeQueueActionAnchorKey(nqKey, actionId), encoded);
        } catch {
          // **不留幽灵锚**：第一次（作用域锚）写成功、第二次（按动作锚）写失败时，
          // 作用域锚已指向一个从未 POST 的动作；必须回滚它，否则刷新重挂会按
          // 「未决发送」恢复一个根本没发出去的动作（永久禁发 + 假回执）。
          try {
            if (readNativeQueueAnchor(nqKey)?.actionId === actionId) localStorage.removeItem(nqKey);
          } catch {
            /* 存储不可用：无锚可清。 */
          }
          try {
            localStorage.removeItem(nativeQueueActionAnchorKey(nqKey, actionId));
          } catch {
            /* 同上。 */
          }
          setReceipt({
            kind: "blocked",
            message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
          });
          return;
        }
        armedNq = anchor;
        nqAnchorRef.current = anchor;
        nqTicketByActionRef.current.set(actionId, nqTicket.actionTicket);
        // 新动作从干净阶段开始（旧回执的单调门按 actionId 隔离，不会串档）。
        nqStageRef.current = null;
        // 新发送冻结新一代只读 GET 代际：此前残留的核对回包不得归入本动作；
        // 本次 POST 的回执/超时携带这一代（宿主换代后 +1，迟到回执即被拒绝）。
        nqEpochRef.current += 1;
        myNqEpoch = nqEpochRef.current;
        armNativeQueueDeadline(actionId, nqKey, anchor.deadlineAt);
        setNqAnchor(anchor);
      }
      // P1-1：**最后一次**实际 POST 前的同步复读（UIA 锚写入/队列锚写入都发生
      // 在此行之前——若另一标签/另一入口在此期间落锚，这里仍必须零 POST）。
      if (w4ProtectionBlocksPlainSend()) return;
      const request = sessionSend(
        session.id,
        fullText,
        // 原生队列 POST 字段白名单：仅 sessionId/text/actionId/codexRoute/actionTicket
        // （不带 queueOnly/bypassPausedQueue/instanceId）。
        nativeQueueRoute ? undefined : forceQueue ? true : undefined,
        actionId,
        undefined,
        nativeQueueRoute ? undefined : session.dshInstanceId,
        dshController?.signal,
        sendInfo.dshRetryScope,
        sendInfo.route,
        uiaTicket?.actionTicket ?? nqTicket?.actionTicket ?? m2CompatTicket?.actionTicket
      );
      const res = dshController
        ? await Promise.race([
            request,
            new Promise<never>((_, reject) => {
              myTimer = setTimeout(() => {
                dshController.abort();
                reject(new ApiError(null, "DSH send receipt timeout"));
              }, FRONT_DEADLINE_MS);
            }),
          ])
        : await request;
      // S5：代际已前进（新发送已开）或本次预算已到期移交面板的，本响应一律
      // 作废不回写（计时器清理在 finally，按闭包归属——碰不到新动作的计时器）
      // UIA 只收原动作的回执，任何非 UIA 返回都不能进入 IPC 恢复面板。
      if (uiaRoute) {
        if (!handleUiaReply(res)) showUiaPending("maybeSubmitted");
        return;
      }
      if (nativeQueueRoute) {
        // 只采纳**本动作**的回执：route/actionId 任一不符 = 无结论（保守未知），
        // 绝不把别的动作结果记到这条头上，也不清稿/重发。
        if (staleEpoch() || myExpired || staleTarget()) return;
        if (!armedNq) return;
        const reply = res as Partial<Extract<SendResult, { route: "desktop_native_queue" }>> | null;
        const variant =
          reply && reply.route === "desktop_native_queue" && reply.actionId === armedNq.actionId
            ? nativeQueueVariant(reply)
            : null;
        applyNativeQueueVariant(variant ?? "unknown", {
          actionId: armedNq.actionId,
          scopeKey: armedNq.scopeKey,
          reasonCode: reply?.reasonCode ?? reply?.receipt?.reasonCode ?? null,
          text: fullText,
          // 无有效本动作回包 = 本地未确认（可由原票只读核对收敛）；服务端明确的
          // phase（含 about_to_spawn → pending / unknown 终态）按原结论采纳。
          provisional: variant === null,
          // 发起时冻结的代际与宿主摘要：宿主换代后迟到的 POST 回执不得写回。
          epoch: myNqEpoch,
          hostGenerationDigest: sendInfo.hostGenerationDigest,
          draftMayBeKept: reply?.draftMayBeKept,
        });
        return;
      }
      if (staleEpoch() || myExpired) return;
      const clearSubmittedDraft = () => {
        clearTextAtVersion(submittedTextVersion);
        if (submittedAttachments.length === 0) return;
        const submittedIds = new Set(submittedAttachments.map((attachment) => attachment.id));
        setAttachments((current) =>
          current.filter((attachment) => !submittedIds.has(attachment.id))
        );
      };

      if (dshChannel && actionId && res.status !== "dsh") discardDshArm(actionId);
      if (res.status === "delivered") {
        clearSubmittedDraft();
        setReceipt({ kind: "delivered" });
      } else if (res.status === "submitted") {
        // D7/T3 中性回执：注入 Ok + 戳未中 + 屏读无滞留草稿 = 已被 TUI 收进内部
        // 队列。消息已离开前端 → 输入框/附件清空对齐 delivered 口径；不提供重试
        // （TUI 那份无法撤回，重按发送 = 双发——可重试语义仅属于 failed 态）
        clearSubmittedDraft();
        setReceipt({ kind: "submitted" });
      } else if (res.status === "queued") {
        clearSubmittedDraft();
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
      } else if (res.status === "desktop_ipc") {
        // **Desktop IPC 原生回执**（S5 前台五分类）：
        // - accepted = 已受理（显示「已受理/正在执行」，不宣称本轮已完成）；
        // - unknown_delivery = 发送结果待确认 → 待确认面板接管（检查是否送达 /
        //   报告问题；绝不普通重试——结果未知重试 = 双投窗口）；
        // - not_sent/rejected = 明确未送达（保留草稿；重试 = 建新动作并展示关联）。
        if (res.receipt.delivery === "accepted") {
          clearSubmittedDraft();
        }
        // 2026-10-20 复审 P2：Unknown 的「待核对动作」与「下一条新草稿」生命周期
        // 分离——保留回执里的 actionId 供核对，但**新一次发送必须生成新 ID**，
        // 不得复用旧 ID 撞 action_conflict，也绝不自动重发。
        codexActionIdRef.current = null;
        codexActionPayloadRef.current = null;
        if (res.receipt.delivery === "unknown_delivery") {
          setReceipt({
            kind: "codexUnknown",
            actionId: res.receipt.actionId,
            text: fullText,
            reasonCode: res.receipt.reasonCode,
            deadline: false,
            originIdentity: myTargetIdentity,
          });
          // Q2：待确认现场自此归属本动作（回调落地据此核对）
          codexRecoveryOwnerRef.current = {
            actionId: res.receipt.actionId,
            epoch: myEpoch,
            draftVersion: submittedDraftVersion,
            textVersion: submittedTextVersion,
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
        clearSubmittedDraft();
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
          clearSubmittedDraft();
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
      } else if (res.status === "dsh") {
        // 回执和运输重试锚独立；只有未确认的动作继续占用原载荷身份。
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
          draftVersionRef.current === submittedDraftVersion &&
          res.receipt.reasonCode !== "identity_unverified" &&
          (res.receipt.state === "queued" ||
            res.receipt.state === "accepted" ||
            res.receipt.state === "running" ||
            res.receipt.state === "succeeded")
        ) {
          setText("");
          setAttachments([]);
        }
      } else if (
        res.status === "desktop_ax_delivered" ||
        res.status === "desktop_ax_not_touched" ||
        res.status === "desktop_ax_touched_not_submitted" ||
        res.status === "desktop_ax_maybe_submitted" ||
        res.status === "desktop_ax_unavailable"
      ) {
        // **macOS AX 直写回执**（阶段一）。四档互不替代，按 status 分流。
        //
        // 核心纪律：除 `delivered` 外**一律保留草稿**。AX 通道没有"已受理"概念，
        // 也没法撤销；手机端不能替用户判断桌面到底有没有留下内容。
        codexActionIdRef.current = null;
        codexActionPayloadRef.current = null;
        switch (res.status) {
          case "desktop_ax_delivered":
            // 原线程已确认收到（消息出现 + 编辑器被消费）。
            if (draftVersionRef.current === submittedDraftVersion) {
              setText("");
              setAttachments([]);
            }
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
            // 明确没碰过输入框：桌面没有残留，重试是安全的（由用户手动发起）。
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
            // 桌面**可能留有未发内容**。保留草稿，提示去 Mac 上处理。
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
            // 已按下但未确认，或出现重复风险。**绝不自动重发**；需人确认。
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
            // desktop_ax_unavailable：通道不可用（无权限 / 宿主身份取不到）。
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
      } else if (res.status === "failed") {
        setReceipt({ kind: "failed", error: formatInvokeError(res.error, i18n.t) });
      }
      // 其余 status（headless 等）由既有分支处理；到这里说明是无匹配形态，
      // 不静默当作失败——没有 receipt 就是没有对用户宣称任何结论。
    } catch (e) {
      // S5/F6：代际已前进（新发送已开）或本次预算已到期移交面板的迟到异常，
      // 一律作废不回写（计时器清理解释权在 finally，按闭包归属）
      if (staleEpoch()) return;
      if (uiaRoute) {
        if (e instanceof ApiError && handleUiaReply(e.data)) return;
        const reason = e instanceof ApiError ? apiReason(e) : undefined;
        if (isUiaTicketRefusal(reason)) showUiaPending("ticketRequired", reason);
        else if (reason === "uia_session_busy") showUiaPending("inProgress", reason);
        else showUiaPending("maybeSubmitted", reason);
        return;
      }
      if (nativeQueueRoute) {
        if (myExpired || staleTarget()) return;
        if (!armedNq) return;
        const reason = e instanceof ApiError ? apiReason(e) : undefined;
        // **POST 的普通 <500 非 408（404/409 等）不得判 not_sent**：状态码只描述
        // 本次请求，同一 actionId 可能已被先前/并发尝试受理（丢回执/重放）。
        // 网络断流/5xx/408 同样不证明未提交 → 一律本地未确认 unknown：保留锚与
        // 草稿，只读核对收敛，绝不自动重发。服务端明确的 not_sent 以 200 投影下发。
        applyNativeQueueVariant("unknown", {
          actionId: armedNq.actionId,
          scopeKey: armedNq.scopeKey,
          reasonCode: reason ?? null,
          text: fullText,
          provisional: true,
          epoch: myNqEpoch,
          hostGenerationDigest: sendInfo.hostGenerationDigest,
        });
        return;
      }
      if (myExpired || staleTarget()) return;
      if (e instanceof ApiError) {
        if (e.data?.reasonCode === "codex_send_route_changed") {
          // 路由变化只说明**当前请求**与账本路由不符，不证明同 ID 的先前/并发
          // 请求未登记：保留 UIA 未决锚与草稿，只刷新能力并提示。
          // 服务端对“无账本行”的零出线会返回原 ID 墓碑（not_touched），
          // 那是唯一可安全清锚的路径。
          setLocalSendInfoTick((tick) => tick + 1);
          setReceipt({ kind: "blocked", message: i18n.t("mobile.codex.adapt.sendRouteChanged") });
          return;
        }
        // S5 分诊：Codex 路径上**非确定性失败**（网络层/5xx/408——代理可能在服务端
        // 已处理后返回错误）= 提交结果未知 → 待确认面板（沿同 ID 只读核对，绝不
        // 换 ID 重投）；确定性拒绝（4xx 状态码在响应在手）才落 failed 可重试。
        const definiteRefusal = e.status !== null && e.status < 500 && e.status !== 408;
        if (dshChannel) {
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
        if (armedCodexActionId !== null && !definiteRefusal) {
          // 结果未知：核对锚保留（同载荷重按 = 运输重试，服务端账本去重防双投）
          setReceipt({
            kind: "codexUnknown",
            actionId: armedCodexActionId,
            text: fullText,
            reasonCode: null,
            deadline: false,
            originIdentity: myTargetIdentity,
          });
          // Q2：待确认现场自此归属本动作（回调落地据此核对）
          codexRecoveryOwnerRef.current = {
            actionId: armedCodexActionId,
            epoch: myEpoch,
            draftVersion: submittedDraftVersion,
            textVersion: submittedTextVersion,
          };
          return;
        }
        // F6：确定性拒绝 = 零投递终局——核对锚让位（含 action_conflict 同 ID 异
        // 载荷撞库的形态），下一次发送取新 ID，不遗留死锁锚。
        //
        // **不释放 UIA 的 localStorage 未决锚**：4xx 只证明「这次重试被拒绝」，
        // 不证明同一 ID 的先前尝试没被受理（例如设备在两次尝试之间被撤销）。
        // 原动作只能按持久 NotSent / 只读核对结论释放，绝不凭状态码猜。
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
      } else if (dshChannel && actionId) {
        setReceipt(null);
        recordDshReceipt({ actionId, state: "unknown_delivery", nativeId: null, reasonCode: null });
      } else if (armedCodexActionId !== null && !dshChannel) {
        // 非 ApiError 异常（网络层断开等）：Codex 路径提交结果未知 → 待确认面板
        //（核对锚保留：同载荷重按 = 运输重试，绝不换 ID 重投）
        if (directWriteRoute) {
          // 直写路由（AX / UIA）：保留锚，不挂 IPC 恢复面板。
          if (actionId !== undefined) codexActionIdRef.current = actionId;
          setReceipt({
            kind: "desktopAxUnconfirmed",
            actionId: armedCodexActionId,
            text: fullText,
          });
          return;
        }
        setReceipt({
          kind: "codexUnknown",
          actionId: armedCodexActionId,
          text: fullText,
          reasonCode: null,
          deadline: false,
          originIdentity: myTargetIdentity,
        });
        // Q2：待确认现场自此归属本动作（回调落地据此核对）
        codexRecoveryOwnerRef.current = {
          actionId: armedCodexActionId,
          epoch: myEpoch,
          draftVersion: submittedDraftVersion,
          textVersion: submittedTextVersion,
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
      // 原生队列同步在途门同样按发送代际释放（新发送必然在旧门释放后开始）；
      // 释放同时重跑发现 effect——旧代 POST 收尾后按当前分区/代际补发发现。
      releaseNqSendInFlight(myEpoch);
      if (!staleEpoch()) {
        if (dshChannel) dshSendingRef.current = false;
        setSending(false);
      }
    }
  }, [
    setText,
    text,
    draftTextRevision,
    freezeDraftForSend,
    clearTextAtVersion,
    attachments,
    sending,
    busy,
    sendInfo,
    infoReady,
    session.id,
    session.dshInstanceId,
    dshRunning,
    queueOnlyNext,
    probeCardPresence,
    onQueueChanged,
    armDshReceipt,
    discardDshArm,
    recordDshReceipt,
    findDshRetry,
    codexDisconnected,
    uiaUnresolved,
    uiaKey,
    uiaOwnerKey,
    currentUiaScope,
    draftScopeReady,
    setSending,
    uiDraftHost,
    composerMount,
    settleUia,
    mergeUiaReceipt,
    w4Valid,
    w4Selection,
    reReadW4Anchor,
    w4ProtectionBlocksPlainSend,
    preflightW4ThenVerify,
    nqKey,
    nqOwnerToken,
    applyNativeQueueVariant,
    armNativeQueueDeadline,
    nativeQueueTicketRetired,
    releaseNqSendInFlight,
  ]);

  // S5：明确未送达后的「重试」——创建**关联的新动作**（新 actionId），不永远重放
  // 原失败动作。原动作 ID 记入 retriedFromRef（安全引用，随新回执展示前 8 位）。
  // 草稿保留在输入框中（用户可在重试前修改——改后发送的是新动作新内容）。
  // 核对锚先行让位：明确零投递已终局，同 ID 重放只会再次回到账本同一终态
  // （「永远重放原失败」正是本按钮要消灭的形态）。
  const retryNotSent = useCallback(
    (predecessorActionId: string) => {
      // M2：服务端已判定本线程有资格时，旧 IPC 断链观察不得在重试入口再拦一次
      //（与 `injectable` / 发送入口 / 跳队入口同口径）。
      if ((!m2WindowsTextQualified(sendInfoRef.current) && codexDisconnected) || sending || busy)
        return;
      codexActionIdRef.current = null;
      codexActionPayloadRef.current = null;
      retriedFromRef.current = predecessorActionId;
      void handleSend();
    },
    [codexDisconnected, sending, busy, handleSend]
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
    }) => {
      // ===== Q2（复审 round 6）：归属守卫——全部副作用之前 =====
      // 本回调是父组件回调，不受面板按 actionId 重挂的局部状态保护：旧面板卸载
      // 后，在途的人工继续 promise 依然会调用它。落地第一件事核对「当前恢复动作
      // + 发送代际」仍归属发起时的原动作 A；不一致 = 响应迟到（用户已发送 B /
      // 恢复现场已切到别的动作）→ 一律作废：不释放锚、不覆盖回执、不清草稿。
      //（不只保护 setReceipt——Accepted/空 send 路径的锚释放同在守卫之后。）
      const owner = codexRecoveryOwnerRef.current;
      if (
        owner === null ||
        owner.actionId !== info.originalActionId ||
        owner.epoch !== sendEpochRef.current
      ) {
        return;
      }
      // Q2 草稿版本门：只有「发起人工继续后未再编辑」的草稿（= 仍是后继实际
      // 提交的那份原文）才允许被成功/入队清理；在途编辑出的新草稿绝不代清。
      const draftUnchanged = owner.draftVersion === draftVersionRef.current;
      codexActionIdRef.current = null;
      codexActionPayloadRef.current = null;
      const r = info.send?.receipt;
      if (r && (r.delivery === "not_sent" || r.delivery === "rejected")) {
        // 后继明确未送达（如 pending 门拒绝）→ 标准 NotSent 五分类：理由文案 +
        // 重试沿**后继 ID** + 报告；父子关联 = retriedFrom 展示原动作短 ID
        retriedFromRef.current = info.originalActionId;
        setReceipt({ kind: "codex", receipt: r, retriedFrom: info.originalActionId });
      } else if (info.send?.queued === true) {
        // 后继忙态留队 → 标准「已排队」五分类：位次 chip，队列对账沿后继 actionId。
        // Q2：清正文/附件只针对仍是实际提交草稿的现场（版本门）
        codexReceiptSetAtRef.current = Date.now();
        if (draftUnchanged) {
          clearTextAtVersion(owner.textVersion);
          setAttachments((prev) => prev.filter((a) => a.uploadOnly));
        }
        setReceipt({
          kind: "codexQueued",
          position: info.send.position ?? 0,
          actionId: info.successorActionId,
          resumedFrom: info.originalActionId,
        });
        onQueueChanged?.();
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
          originIdentity: currentTargetIdentityRef.current,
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
          draftVersion: owner.draftVersion,
          textVersion: owner.textVersion,
        };
      }
      // accepted：面板保留「已重新发送」；send 无 receipt 且未排队：面板呈现
      // 「此前已创建后继…待查」——两种都不在此换回执
    },
    [onQueueChanged, clearTextAtVersion]
  );

  // S5/F6：卸载清理当前发送的 30 秒计时器（挂起 promise 的迟到回调经代际/闭包
  // 作废；这里只兜底清掉真实挂在事件循环上的那一个）
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
      if (dshSendingRef.current) {
        // 父页草稿会跨分屏重挂保留，卸载的发送闭包不能再调用其清空回调。
        sendEpochRef.current += 1;
        dshSendingRef.current = false;
      }
      if (deadlineTimerRef.current !== null) {
        clearTimeout(deadlineTimerRef.current.timer);
        deadlineTimerRef.current = null;
      }
    };
  }, []);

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
    async (itemId: number, prevPosition: number, prevContent: string, onGone: () => void) => {
      try {
        const items = await fetchQueue(session.id);
        const mine = items.find((i) => i.id === itemId);
        if (mine) {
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
            })
          );
        } else {
          // 确认不在队同理前移：此后到货的旧 tick 快照仍显示在队 → 不得复活幽灵行
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          onGone();
        }
      } catch {
        // 保守恢复也是一次本地认知落地（「该条仍在队」）：同样作废此前在途旧快照
        queueMutatedAtRef.current = Date.now();
        setReceipt({ kind: "queued", itemId, position: prevPosition, content: prevContent });
        setQueueItems((prev) =>
          prev.some((i) => i.id === itemId)
            ? prev
            : upsertQueueItem(prev, {
                id: itemId,
                content: prevContent,
                enqueuedAt: 0,
                position: prevPosition,
              })
        );
      }
    },
    [session.id]
  );

  // D8 参数化（按条操作，不再读 receipt.itemId——桌面端/他端排的队同样可插队）。
  // busy 加闸单点保留：同一时刻至多一个排队操作在途
  const handleJump = useCallback(
    async (item: QueueItemView) => {
      if (busy) return;
      // Task2：旧队列「立即发送」与常规发送共用同一目标/资格；断联或不可注入
      // 时不得派发（只保留本地编辑与撤回）。
      // M2：服务端已判定本线程有资格（`native_ready` / `ipc_compat`）时，旧 IPC
      // 断链观察不得在跳队入口再拦一次（与 `injectable` / 发送入口同口径）。
      const m2JumpQualified = m2WindowsTextQualified(sendInfoRef.current);
      if (!injectableNowRef.current || (!m2JumpQualified && codexDisconnectedRef.current)) return;
      const { id: itemId, position, content } = item;
      const jumpGeneration = targetGenerationRef.current;
      // P1-1：队列「立即发送」也是实际派发边界——发前同步复读原稿保护（零 POST）。
      if (w4ProtectionBlocksPlainSend()) return;
      setBusy(true);
      try {
        const j = await queueJump(session.id, itemId);
        if (targetGenerationRef.current !== jumpGeneration) return;
        if (j.status === "delivered") {
          // 本地认知翻转：该条已出队（时序防御见 queueMutatedAtRef 声明处）
          queueMutatedAtRef.current = Date.now();
          setReceipt({ kind: "delivered" });
          // 立即发送成功 = 条目已出队：行即时移除（3s 轮询权威列表随后兜底）
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
        } else if (j.status === "submitted") {
          // E1 裁16 排队回执（kimi）：消息已进 TUI 内部队列（busy 直接投递=排队制，
          // 回合结束自动开新回合）——已离开 兔维斯 队列 → 行移除 + 中性 submitted 回执
          //（不谎报 delivered，也不落 failed；对账收敛会把它误报成 gone）
          queueMutatedAtRef.current = Date.now();
          setReceipt({ kind: "submitted" });
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
        } else {
          // 非 delivered 回执先复核再定终态。queued（F1 后新语义：jump 守卫忙/
          // 条目已被消费 → 回 queued{itemId,position}，前端 reconcileQueued 对账
          // 兼容——条目仍在队恢复排队视图、确认不在队走中性 gone 收敛）与 failed
          // （注入失败，行已退出 pending）同走复核——不得落 failed「可重试」诱发
          // 重复注入（评审裁决）
          await reconcileQueued(itemId, position, content, () =>
            setReceipt({ kind: "gone", message: GONE_JUMP_MESSAGE })
          );
        }
      } catch {
        // 网络层 / 非 2xx（404 条目已不在队等）：同样复核，在队即恢复、不在队中性收敛
        await reconcileQueued(itemId, position, content, () =>
          setReceipt({ kind: "gone", message: GONE_JUMP_MESSAGE })
        );
      } finally {
        setBusy(false);
      }
    },
    [busy, session.id, reconcileQueued, w4ProtectionBlocksPlainSend]
  );

  /** 撤回/修改共用的出队执行器（评审必须1 的复核收敛逻辑单点保留，两钮不复制）：
   *  调 queueRetract——{ok:true} = 服务端确认已撤（免复核直接收敛，撤回目的已达成）；
   *  忙时 failed / 404 / 网络错 → 复核对账（条目仍在队恢复排队视图可重试、确认不在队
   *  走中性 gone）。onConfirmed 仅在「确认出队」后被调：撤回用它清回执，
   *  修改用它把正文放回输入框 */
  const retractWithOutcome = useCallback(
    async (itemId: number, position: number, content: string, onConfirmed: () => void) => {
      setBusy(true);
      try {
        const r = await queueRetract(session.id, itemId, session.agentType);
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
          await reconcileQueued(itemId, position, content, () =>
            setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE })
          );
        }
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) {
          /* 404 not_found（已送达 / 他端撤回）：条目已不在队 → 中性收敛（不作失败
             提示），行同步移除；本地认知翻转前移（同 M1 防幽灵行） */
          queueMutatedAtRef.current = Date.now();
          setQueueItems((prev) => prev.filter((i) => i.id !== itemId));
          setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE });
        } else {
          // 网络错：同款复核——条目仍在队 → 恢复排队视图可重试；确认不在队 → 中性收敛
          await reconcileQueued(itemId, position, content, () =>
            setReceipt({ kind: "gone", message: GONE_RETRACT_MESSAGE })
          );
        }
      } finally {
        setBusy(false);
      }
    },
    [session.id, reconcileQueued]
  );

  /** 撤回（W4）：完全取消——确认出队后清回执 + 行移除，正文不保留（2026-09-20
   *  裁决：撤回=完全取消；拉回编辑走「修改」钮）。D8：按条操作，不限本端发送的
   *  条目 */
  const handleRetract = useCallback(
    async (item: QueueItemView) => {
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
  /* eslint-disable react-hooks/refs -- 这三个 ref 的读取点虽在事件/异步回调里，但
     "换会话"的那一次渲染必须立刻让新值可见：延到 useEffect 会让换会话瞬间到达的
     在途响应读到旧 sessionKey，把旧会话的行写进新会话（实测触发 6 条回归）。 */
  const composerSessionKeyRef = useRef(composerSessionKey);
  composerSessionKeyRef.current = composerSessionKey;
  const draftTextRevisionRef = useRef(draftTextRevision);
  draftTextRevisionRef.current = draftTextRevision;
  const textRef = useRef(text);
  textRef.current = text;
  /* eslint-enable react-hooks/refs */
  const handleEdit = useCallback(
    async (item: QueueItemView) => {
      if (busy) return;
      if (
        item.editable === false ||
        (item.agentType !== undefined &&
          session.agentType !== undefined &&
          item.agentType !== session.agentType)
      )
        return;
      const capturedKey = composerSessionKeyRef.current;
      const capturedSid = session.id;
      const capturedDraftRevision = draftTextRevisionRef.current ?? draftVersionRef.current;
      const actionId = `legacy-queue-${item.id}`;
      await retractWithOutcome(item.id, item.position, item.content, () => {
        const recovered = stripMobileSignature(item.content).slice(0, MAX_SEND_CHARS);
        const nowRev = draftTextRevisionRef.current ?? draftVersionRef.current;
        const stillSameSession = composerSessionKeyRef.current === capturedKey;
        if (onEnqueueEditDraft) {
          // Task3：只把内容与「只入队」约束一起交给父层候选；**不**在此处给
          // 用户当前正写的新稿设置 queueOnlyNext（未采用就不改发送语义）。
          // 例外：当前稿与取回稿逐字相同且版本未变——文本上已等价于采用，
          // 直接消费候选并置 queueOnly，避免「改了队列行却按普通发送发出去」。
          if (
            stillSameSession &&
            textRef.current === recovered &&
            nowRev === capturedDraftRevision &&
            !consumedActionIdsRef.current.has(actionId)
          ) {
            consumedActionIdsRef.current.add(actionId);
            onEditDraftConsumed?.(actionId);
            setQueueOnlyNext(true);
            setReceipt(null);
            inputRef.current?.focus();
            return;
          }
          onEnqueueEditDraft({
            sessionId: capturedSid,
            actionId,
            text: recovered,
            sessionKey: capturedKey,
            sourceDraftRevision: capturedDraftRevision,
            queueOnly: true,
          });
          return;
        }
        if (
          stillSameSession &&
          textRef.current.length === 0 &&
          nowRev === capturedDraftRevision &&
          !consumedActionIdsRef.current.has(actionId)
        ) {
          // 真正采用候选：正文、只入队约束与回执状态在同一处更新
          consumedActionIdsRef.current.add(actionId);
          draftVersionRef.current += 1;
          textVersionRef.current += 1;
          setText(recovered);
          setQueueOnlyNext(true);
          setReceipt(null);
          inputRef.current?.focus();
        } else if (stillSameSession && !consumedActionIdsRef.current.has(actionId)) {
          // 未采用：仅作为待确认候选保留（正文/发送方式/回执均不动）
          consumedActionIdsRef.current.add(actionId);
          setPendingEdits((current) =>
            current.some((d) => d.actionId === actionId)
              ? current
              : [
                  ...current,
                  {
                    sessionId: capturedSid,
                    actionId,
                    text: recovered,
                    sessionKey: capturedKey,
                    sourceDraftRevision: capturedDraftRevision,
                    queueOnly: true,
                  },
                ]
          );
        }
      });
    },
    [
      busy,
      session.id,
      session.agentType,
      retractWithOutcome,
      onEnqueueEditDraft,
      onEditDraftConsumed,
      setQueueOnlyNext,
      setText,
    ]
  );

  // 附件上传（2026-09-20）：逐个上传 → chips 状态机（uploading → ready/failed）。
  // 404 no_cwd 一次即置 noCwd（会话无项目目录，+ 钮禁用——与 R5 禁用口径同源）；
  // 403 设备失效抛 ApiError(403, "设备已失效…") → failed chip（Board 侧另有 403
  // 全局判废通道，此处不重复处理）
  const attachmentUnavailable =
    sendInfo?.attachmentUnavailableReasonCode === "DSH_ATTACHMENT_MACOS_UNSAFE" ||
    // Windows UIA 候选只发纯文本：选文件/粘贴图片一律零上传（架构裁决 C5）。
    // 这里必须让入口真的禁用，不能只在文案上说明。
    sendInfo?.attachmentUnavailableReasonCode === "uia_text_only" ||
    sendInfo?.textOnly === true ||
    isUiaRoute(sendInfo) ||
    // Windows 原生队列第一阶段同样只发纯文本：零 `/session-attachment`。
    isNativeQueueRoute(sendInfo);
  const attachmentUnavailableCopy =
    sendInfo?.attachmentUnavailableReasonCode === "uia_text_only" ||
    sendInfo?.textOnly === true ||
    isUiaRoute(sendInfo) ||
    isNativeQueueRoute(sendInfo)
      ? i18n.t("errors.uiaTextOnly")
      : attachmentUnavailable
        ? i18n.t("errors.dshAttachmentMacosUnsafe")
        : null;
  const uploadOnly = sendInfo?.attachmentUploadOnly === true;
  const canUpload = (injectable || uploadOnly) && !noCwd && !attachmentUnavailable;
  const canUploadRef = useRef(canUpload);
  /* eslint-disable-next-line react-hooks/refs -- 上传回调内读取；延一帧会误判可上传性。 */
  canUploadRef.current = canUpload;
  const cancelInflightUploads = useCallback(
    (keepChips = false) => {
      uploadEpochRef.current += 1;
      if (uploadCtrlsRef.current.size > 0) {
        uploadCtrlsRef.current.forEach((ctrl) => ctrl.abort());
        uploadCtrlsRef.current.clear();
        uploadFirstSampleRef.current.clear();
        setAttachments((prev) =>
          keepChips
            ? prev.map((a) =>
                a.status === "uploading"
                  ? { ...a, status: "failed", error: i18n.t("errors.uiaTextOnly") }
                  : a
              )
            : prev.filter((a) => a.status !== "uploading")
        );
      }
    },
    [setAttachments]
  );
  useEffect(() => {
    return () => {
      cancelInflightUploads();
    };
  }, [composerSessionKey, cancelInflightUploads]);
  useEffect(() => {
    if (!canUpload) cancelInflightUploads(isUiaRoute(sendInfo));
  }, [canUpload, cancelInflightUploads, sendInfo]);
  const addFiles = useCallback(
    async (files: File[]) => {
      if (!canUploadRef.current) return;
      const batchEpoch = uploadEpochRef.current;
      const batchKey = composerSessionKeyRef.current;
      const batchSid = session.id;
      const batchUploadOnly = uploadOnly;
      const batchInstanceId = session.dshInstanceId;
      for (const f of files) {
        if (
          uploadEpochRef.current !== batchEpoch ||
          composerSessionKeyRef.current !== batchKey ||
          !canUploadRef.current
        )
          break;
        // Q2：附件增补也是草稿变更（版本前移）
        draftVersionRef.current += 1;
        const id = newAttachmentId();
        const isImage = isImageFile(f);
        setAttachments((prev) => [
          ...prev,
          {
            id,
            name: f.name || (isImage ? i18n.t("mobile.composer.pastedImageName") : "file"),
            isImage,
            status: "uploading",
            uploadOnly: batchUploadOnly,
          },
        ]);
        const ctrl = new AbortController();
        uploadCtrlsRef.current.set(id, ctrl);
        try {
          const res = await uploadAttachment(
            batchSid,
            f,
            ctrl.signal,
            (loaded, total) => {
              if (
                uploadEpochRef.current !== batchEpoch ||
                composerSessionKeyRef.current !== batchKey
              )
                return;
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
            batchUploadOnly
              ? { route: "codex_desktop_staging" }
              : batchInstanceId
                ? { instanceId: batchInstanceId }
                : undefined
          );
          uploadFirstSampleRef.current.delete(id);
          if (uploadEpochRef.current !== batchEpoch || composerSessionKeyRef.current !== batchKey)
            return;
          if (res === null) {
            throw new ApiError(403, i18n.t("mobile.composer.deviceInvalid"));
          }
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
          if (uploadEpochRef.current !== batchEpoch || composerSessionKeyRef.current !== batchKey) {
            return;
          }
          if (ctrl.signal.aborted) {
            // 用户取消：chip 已随 removeAttachment 移除，静默收尾
            setAttachments((prev) => prev.filter((a) => a.id !== id));
            continue;
          }
          const isAuthFail = e instanceof ApiError && e.status === 403;
          const isNoCwd = e instanceof ApiError && e.status === 404 && e.message === "no_cwd";
          if (isNoCwd) setNoCwd(true);
          const reason =
            e instanceof ApiError && isNoCwd
              ? i18n.t("mobile.composer.noCwdShort")
              : formatInvokeError(e instanceof ApiError ? e.message : String(e), i18n.t);
          if (isAuthFail || isNoCwd) {
            uploadEpochRef.current += 1;
            uploadCtrlsRef.current.forEach((otherCtrl, otherId) => {
              if (otherId !== id) otherCtrl.abort();
            });
            uploadCtrlsRef.current.clear();
            uploadFirstSampleRef.current.clear();
            setAttachments((prev) =>
              prev
                .filter((a) => a.id === id || a.status !== "uploading")
                .map((a) => (a.id === id ? { ...a, status: "failed", error: reason } : a))
            );
          } else {
            setAttachments((prev) =>
              prev.map((a) => (a.id === id ? { ...a, status: "failed", error: reason } : a))
            );
          }
        } finally {
          uploadCtrlsRef.current.delete(id);
        }
      }
    },
    [uploadOnly, session.id, session.dshInstanceId, setAttachments]
  );

  const removeAttachment = useCallback((id: string) => {
    // Q2：附件移除也是草稿变更（版本前移）
    draftVersionRef.current += 1;
    // 上传中移除 = 取消：中断在途传输（XHR abort），防止白传到底（2026-09-20 用户反馈）
    uploadCtrlsRef.current.get(id)?.abort();
    uploadCtrlsRef.current.delete(id);
    uploadFirstSampleRef.current.delete(id);
    setAttachments((prev) => prev.filter((a) => a.id !== id));
  }, []);

  /** 粘贴图片（2026-09-20）：clipboard 里的图片文件走同上传链路（桌面浏览器粘贴
   *  最顺；移动端以 + 钮文件选择为主）。非图片粘贴放行默认文本行为 */
  const handlePaste = useCallback(
    (e: ReactClipboardEvent<HTMLElement>) => {
      const images = Array.from(e.clipboardData?.files ?? []).filter((f) =>
        f.type.startsWith("image/")
      );
      if (!canUpload || images.length === 0) return;
      e.preventDefault();
      void addFiles(images);
    },
    [addFiles, canUpload]
  );

  // OpenCode 默认保留原生连接与错误入口；旧流程仍等待 send-info。

  // 任务 9：原生路由 → 输入区整体换成原生交互区（旧终端写链在这条路由上已不可用：
  // 服务端对 send/approve/question-answer/mode-switch 一律 409）。原生面板自己负责
  // 上传、草稿、恢复锚与只读核对；本组件不再渲染任何旧发送/队列控件。
  if (nativeRoute) {
    return (
      <OpenCodeNativePanel
        key={`opencode-native-${session.id}`}
        sessionId={session.id}
        initialBindingToken={reentryBinding?.sessionId === session.id ? reentryBinding.token : null}
        initialRouteVersion={
          reentryBinding?.sessionId === session.id ? reentryBinding.routeVersion : undefined
        }
        conversationTarget={conversationTarget}
        onSnapshot={onNativeSnapshot}
        showConversation={showConversation}
        processFold={nativeProcessFold}
        // 候选形态没有「已归原生」的说明句（后端只在已归时才给）
        allowLegacy={!nativeOnly}
        routeReason={nativeCandidate ? null : (sendInfo?.interactionRouteReason ?? null)}
        onRouteChanged={({ abandoned, bindingToken, routeVersion }) => {
          setReentryBinding({ sessionId: session.id, token: bindingToken, routeVersion });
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
          if (nativeOnly) return;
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
  // 发送预检失败只隐藏输入；账本读与 P1-LOCAL-DRAFT 本地草稿不依赖当前写权限。
  if (
    (!infoReady || sendInfo === null) &&
    !dshRunning &&
    !allowLocalDraft &&
    session.agentType !== "codex"
  )
    return dshReceiptCards.length ? dshReceiptCards : null;

  const currentUiaTicket = w4Selection ?? uiaSendTicket(sendInfo);
  // eslint-disable-next-line react-hooks/refs -- 本次 GET 已结案的旧票不得在资格刷新前重发。
  const uiaTicketSettled = uiaSettledRef.current.has(
    JSON.stringify([uiaKey, currentUiaTicket?.actionId])
  );
  // 资格未返回（infoReady=false / sendInfo=null）时按钮必须保持禁用：Codex 输入框
  // 可以先于 send-info 渲染，未就绪点击不得提交、不得排入等待或靠 POST 超时兜底
  // ——handleSend 的同一道门保证零 POST。
  const canSend =
    infoReady &&
    draftScopeReady &&
    injectable &&
    !uiaUnresolved &&
    // P1-1：`anchor`/`unknown` 都禁普通发送；唯一例外是**完整匹配的验拒入口**
    // （`w4VerifyReady`）——它点击后只走原票 GET→一次 verify_refusal，不产生任何
    // 普通 POST（执行期由 handleSend 的 W4 分支与同步复读再次把关）。
    (w4StoredAnchor.kind === "none" || w4VerifyReady) &&
    // 原生队列：未决锚未收敛（含恢复失败/只读核对道路）或结算后的旧票一律禁发。
    !nqAnchorUnresolved &&
    !nqTicketRetiredNow &&
    // **发现 GET 在途时禁止发送**：发现可能揭示本线程仍存在的未决动作，先发新 POST
    // 会在结论未知时再投一条。
    !nqDiscoveryPending &&
    !(
      nqReceipt !== null &&
      nqReceipt.scopeKey === nqKey &&
      (nqReceipt.variant === "pending" ||
        nqReceipt.variant === "queued" ||
        nqReceipt.variant === "observed" ||
        nqReceipt.variant === "unknown")
    ) &&
    (!isUiaRoute(sendInfo) || !w4Selection || w4Valid) &&
    (!isUiaRoute(sendInfo) ||
      (attachments.length === 0 && !!currentUiaScope && !!currentUiaTicket && !uiaTicketSettled)) &&
    !sending &&
    !busy &&
    text.trim().length > 0 &&
    !attachments.some((a) => !a.uploadOnly && a.status === "uploading");
  // ===== T05：composer 主按钮按状态切换（spec §5 状态表）=====
  // - 「模型回合运行中」（控制器的新鲜投影事实）与「HTTP 投递中」（sending）是
  //   **两个状态**：停止按钮的可用性只看回合运行态 + canStop，**绝不看 sending/busy**；
  // - 运行中 + 无文字且无附件 + 有可确认停止目标 → 主按钮 = 停止（`composer-stop`）；
  // - 运行中 + 有文字或附件 → 主按钮 = 发送（沿用既有提交规则）；**附件也算草稿**，
  //   有附件时绝不因文字为空回落到停止（spec：有附件不能误触停止）；已有草稿时另在
  //   紧凑入口（`composer-stop-compact`）保留停止；
  // - 空闲/无内容 → 既有发送按钮及其禁用规则不变；断链/目标不明/能力不足 → 不提供
  //   可执行的停止，就近显示短状态（`composer-stop-unavailable`）。
  // - Enter 不映射停止：textarea 无 Enter 处理（多行原样上行），空 Enter 零动作。
  const stopReady = turnControl?.canStop === true && turnControl.turnRunning;
  const hasDraft = text.trim().length > 0 || attachments.length > 0;
  const stopAsPrimary = stopReady && !hasDraft;
  const stopCompact = stopReady && hasDraft;

  /** 停止（用户点击才发起；控制器内部冻结点击时刻目标 + 多入口互斥）。
   *  普通函数而非 useCallback：组件在 send-info 就绪前有提前返回，此处理必须在
   *  返回之后（hook 数量恒定纪律）；它只读 prop，无需引用稳定。 */
  const handleStopTurn = () => {
    if (!turnControl) return;
    void turnControl.stop();
  };
  const fallbackNoticeText = fallenBack ? fallbackNotice(routeFallback) : null;

  /** 评审 R-2：显式重新进入原生。成功 → 清掉本页的退回事实并重拉 send-info；
   *  失败 → 只改本地提示（服务端零变更，旧路径照常可用）。 */
  const checkReentry = async (epoch: number): Promise<void> => {
    const request = reentryRequestRef.current;
    if (!request) return;
    const receipt = await readOpenCodeReselectReceipt(session.id, request.requestId).catch(
      () => null
    );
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
      sessionId: session.id,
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
    let remembered = reentryBinding?.sessionId === session.id ? reentryBinding : null;
    setReentry("pending");
    try {
      if (reentryRequestRef.current) {
        await checkReentry(epoch);
        return;
      }
      if (!remembered) {
        // 刷新/他端交回后本地没有旧绑定与版本：先只读恢复 draining 路由行状态。
        // 已显式退回的会话不会被 view 重新认领（评审 R-2），返回的绑定/版本即路由行现状。
        const view = await fetchOpenCodeView(session.id);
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
            sessionId: session.id,
            token: view.bindingToken,
            routeVersion: view.routeVersion,
          };
        }
      }
      // 先预览固定候选（只读、零副作用），用户确认的就是这个 previewToken；
      // 服务端在提交点复核候选未变（B→C 拒绝零变更）。
      const preview = await previewOpenCodeCandidate(session.id);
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
      reentryRequestRef.current = { requestId, bindingToken: preview.candidate.bindingToken };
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
        requestId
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

  return (
    <div
      data-testid="message-composer"
      className="shrink-0 border-t border-[var(--cb)] px-3 py-2"
      onDragOver={
        uploadOnly
          ? (event) => {
              if (event.dataTransfer.types.includes("Files")) event.preventDefault();
            }
          : undefined
      }
      onDrop={
        uploadOnly
          ? (event) => {
              const files = Array.from(event.dataTransfer.files);
              if (!files.length) return;
              event.preventDefault();
              void addFiles(files);
            }
          : undefined
      }
      onPaste={uploadOnly ? handlePaste : undefined}
    >
      {/* 不可注入：同一处原因呈现（send-info 的 reason/reasonCode）。
          ZCode 会话不挂本组件（SessionDetail 路由到 ZcodeControlPanel），其只读原因
          面（配置/连接/离线）由面板就地申报。 */}
      {matchesEditDraftSession(pendingEdit) && pendingEdit && (
        <div
          data-testid="composer-edit-choice"
          className="mb-2 flex flex-wrap items-center gap-2 text-xs"
        >
          <span>{i18n.t("mobile.codex.queue.editDraftConflict")}</span>
          <span
            data-testid="composer-edit-preview"
            className="max-w-full truncate rounded bg-[var(--cb)] px-1.5 py-0.5 text-[var(--mut)]"
          >
            {pendingEdit.text}
          </span>
          <button
            type="button"
            onClick={() => {
              consumedActionIdsRef.current.add(pendingEdit.actionId);
              draftVersionRef.current += 1;
              textVersionRef.current += 1;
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
              consumedActionIdsRef.current.add(pendingEdit.actionId);
              draftVersionRef.current += 1;
              textVersionRef.current += 1;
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
      {/* 评审 Blocker 1/2：退回旧输入区的原因只展示一次（候选被拒 / 显式交回 /
          动作已作废 + 重复发送风险） */}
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
            className="rounded-md border border-[var(--cb)] px-2 py-1 text-xs font-medium text-[var(--fg)] disabled:opacity-50"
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
      {/* 不可注入：输入区整体禁用，仅留 reason 展示（输入行保留占位但不可用）。
          T3：DSH 机器码优先走 errors.* 词表（可操作文案），服务端 reason 次之，
          机器码原样保留在码位（诊断面）。 */}
      {!injectable && sendInfo && (
        <p data-testid="send-disabled-reason" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.composer.sendDisabledPrefix")}
          {sendDisabledCopy(sendInfo)}
          {sendInfo.reasonCode
            ? i18n.t("mobile.composer.sendDisabledCode", { code: sendInfo.reasonCode })
            : ""}
        </p>
      )}
      {!injectable && allowLocalDraft && (
        <p data-testid="composer-local-draft-note" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.composer.localDraftNote")}
        </p>
      )}
      {/* F0（Windows UIA）：发送可能在必要时把 Codex 窗口置前一次——必须在
          发送前明确提示，不能等失败后才解释。查看、切卡与编辑均不置前。 */}
      {isUiaRoute(sendInfo) && injectable && (
        <div className="mb-2 text-xs" data-testid="composer-w4-selection">
          {w4Selection ? (
            <div data-testid="composer-w4-bound-state" data-state={w4Selection.bindState}>
              <p>
                {i18n.t("mobile.codex.composer.w4Selected")} <code>{w4Selection.actionId}</code>
              </p>
              <p className="text-[var(--mut)]">
                {w4Selection.bindState === "bound"
                  ? i18n.t("mobile.codex.composer.w4Bound")
                  : w4Selection.bindState === "checkOnly"
                    ? i18n.t("mobile.codex.composer.w4CheckOnly")
                    : i18n.t("mobile.codex.composer.w4BindPending")}
              </p>
              {/* P1-1：**明确弃稿**是独立入口（结束原草稿代际并清稿），选定按钮
                  本身不再兼任弃稿。 */}
              <button
                type="button"
                data-testid="composer-w4-discard"
                onClick={() => {
                  // 弃稿按**当前按钮选定的动作 + 草稿代际**精确删除：旧代际的
                  // 弃稿不得删掉后来写入的新锚。
                  w4Abandoned.current.add(w4Selection.actionId);
                  discardW4AnchorGeneration(w4Selection.actionId, w4Selection.draftGeneration);
                  // 结束原草稿代际并清稿（不自动复制旧正文到任何新动作）。
                  if (draftTextRevision !== undefined && onDraftTextChange) {
                    // 受控草稿的 expectedRevision 必须等于**当前**修订（父层原子
                    // 比较后自行 +1）；多传一版会被版本门拒绝、清不掉原稿。
                    onDraftTextChange("", draftTextRevision);
                  } else {
                    textVersionRef.current += 1;
                    draftVersionRef.current += 1;
                    setText("");
                  }
                  setW4Selection(null);
                  setW4DiscardedNotice(true);
                  setW4AbandonedNotice(false);
                  // 同窗 localStorage 变更不触发 storage 事件：显式刷新展示判定。
                  setW4StoredAnchor(reReadW4Anchor());
                }}
              >
                {i18n.t("mobile.codex.composer.w4Discard")}
              </button>
            </div>
          ) : (
            <button
              type="button"
              disabled={!currentUiaTicket || !currentUiaScope || !text.trim()}
              onClick={() => {
                const ticket = uiaSendTicket(sendInfo);
                const deadline = w4TicketDeadlineRef.current;
                if (
                  !ticket ||
                  !deadline ||
                  deadline.id !== ticket.actionId ||
                  w4Abandoned.current.has(ticket.actionId) ||
                  Date.now() >= deadline.wall ||
                  performance.now() >= deadline.mono
                )
                  return;
                // P1-1：选定前**同步复读**既有锚（不信任渲染快照）。
                // - `unknown`（存储坏/不可读）：拒绝——有未确认保护时不得建立新代际；
                // - 已有锚：**绝不覆盖/删除**旧代际；本次选定按新草稿代际写入一条
                //   独立锚（"另起独立草稿代际"，旧代际仍可核对）。
                const preSelect = reReadW4Anchor();
                if (preSelect.kind === "unknown") {
                  setReceipt({
                    kind: "blocked",
                    message: "mobile.codex.composer.w4AnchorUnknown",
                  });
                  return;
                }
                const partition: {
                  pairingScope: string;
                  hostId: string;
                  threadId: string;
                } | null =
                  (sendInfo?.pairingScope && sendInfo.hostId
                    ? {
                        pairingScope: sendInfo.pairingScope,
                        hostId: sendInfo.hostId,
                        threadId: session.id,
                      }
                    : null) ??
                  (w4ConfirmedPairing ? { ...w4ConfirmedPairing, threadId: session.id } : null);
                if (!partition) return;
                const draftGeneration = newW4DraftGeneration();
                const draftRevision = freezeDraftForSend?.(text) ?? revision;
                const payloadDigest = digestUiaText(w4PostPayload(text, attachments));
                const anchor: W4RecoveryAnchor = {
                  pairingScope: partition.pairingScope,
                  hostId: partition.hostId,
                  threadId: partition.threadId,
                  draftGeneration,
                  actionId: ticket.actionId,
                  actionTicket: ticket.actionTicket,
                  payloadDigest,
                  draftRevision,
                  expiresAt: deadline.wall,
                  createdAt: Date.now(),
                };
                // **网络 bind 前同步写锚**：存储不可用则不登记用途、不发送。
                if (!writeW4RecoveryAnchor(anchor)) {
                  setReceipt({
                    kind: "blocked",
                    message: i18n.t("mobile.composer.dshRetryStorageUnavailable"),
                  });
                  return;
                }
                w4PageMode = true;
                setW4Mode(true);
                setW4AbandonedNotice(false);
                setW4DiscardedNotice(false);
                setW4StoredAnchor({
                  kind: "anchor",
                  anchor,
                  pairingConfirmed: true,
                  hostMatchesCurrent: true,
                });
                const bindRequestId = newW4DraftGeneration();
                armW4BindWaiter(bindRequestId);
                setW4Selection({
                  identity: currentTargetIdentity,
                  scope: uiaKey,
                  actionId: ticket.actionId,
                  actionTicket: ticket.actionTicket,
                  text,
                  revision: draftRevision,
                  localVersion: draftVersionRef.current,
                  wall: deadline.wall,
                  mono: deadline.mono,
                  draftGeneration,
                  payloadDigest,
                  mount: composerMount,
                  hostEpoch: uiDraftHost,
                  bindState: "binding",
                  bindRequestId,
                });
                // 选中即登记用途（只元数据，不带明文正文；不重试、不代手机补造）。
                // 只有**匹配同次请求**的 bind 回执才把状态机推进到 `bound`
                // （verify_refusal 的唯一放行条件）。同一动作已有锚（另一标签/恢复态
                // 已登记）时不再重复 bind：现状由原持有者负责，本端只做核对。
                if (preSelect.kind === "anchor" && preSelect.anchor.actionId === ticket.actionId) {
                  settleW4BindWaiter(bindRequestId, "failed");
                  return;
                }
                void w4SessionPurpose(session.id, ticket.actionId, ticket.actionTicket, {
                  op: "bind",
                  hostId: partition.hostId,
                  threadId: partition.threadId,
                  draftGeneration,
                  draftRevision,
                  payloadDigest,
                  expiresAt: deadline.wall,
                  bindRequestId,
                })
                  .then((res) => {
                    if (unmountedRef.current) return;
                    if (res.status !== "w4_purpose_bound") return;
                    if (typeof res.purposeRevision !== "number") return;
                    // 回执必须属于**同一次 bind 请求**：缺失/不等一律不接受，
                    // 并把该请求终结为不可逆「仅核对」（迟到成功回包也不得恢复）。
                    if (res.bindRequestId !== bindRequestId) {
                      markW4BindFailed(bindRequestId);
                      settleW4BindWaiter(bindRequestId, "failed");
                      return;
                    }
                    if (w4BindFailedRef.current.has(bindRequestId)) return;
                    if (!w4BindWaitersRef.current.has(bindRequestId)) return;
                    setW4Selection((current) =>
                      current &&
                      current.bindRequestId === bindRequestId &&
                      current.actionId === ticket.actionId &&
                      current.draftGeneration === draftGeneration
                        ? { ...current, bindState: "bound" }
                        : current
                    );
                    w4BoundReceiptsRef.current.add(`${ticket.actionId}|${draftGeneration}`);
                    settleW4BindWaiter(bindRequestId, "bound");
                  })
                  .catch(() => {
                    // 绑定未确认：锚已在盘，之后只核对原动作（不自动重发绑定）。
                    settleW4BindWaiter(bindRequestId, "failed");
                  });
              }}
            >
              {i18n.t("mobile.codex.composer.w4Select")}
            </button>
          )}
          {w4DiscardedNotice && (
            <p data-testid="composer-w4-discarded-notice">
              {i18n.t("mobile.codex.composer.w4Discarded")}
            </p>
          )}
          {w4StoredAnchor.kind === "anchor" && !w4Selection && (
            // 恢复态（重挂/刷新/双标签后只有持久锚、没有本地选定）：提供**明确
            // 结束该代际**入口——按恢复锚的动作+代际精确删除并清稿，随后普通发送
            // 才恢复可达。不做则原稿保护一直占位（保守方向，不自动解除）。
            <button
              type="button"
              data-testid="composer-w4-end-generation"
              onClick={() => {
                if (w4StoredAnchor.kind !== "anchor") return;
                const anchor = w4StoredAnchor.anchor;
                w4Abandoned.current.add(anchor.actionId);
                discardW4AnchorGeneration(anchor.actionId, anchor.draftGeneration);
                if (draftTextRevision !== undefined && onDraftTextChange) {
                  onDraftTextChange("", draftTextRevision);
                } else {
                  textVersionRef.current += 1;
                  draftVersionRef.current += 1;
                  setText("");
                }
                setW4Selection(null);
                setW4DiscardedNotice(true);
                setW4AbandonedNotice(false);
                setW4StoredAnchor(reReadW4Anchor());
              }}
            >
              {i18n.t("mobile.codex.composer.w4EndGeneration")}
            </button>
          )}
          {w4StoredAnchor.kind === "unknown" && (
            // 不可确认（存储不可读/坏锚值/多配对无法消歧）：普通发送一律关闭，
            // 不冒充「无锚」，也没有可用的原票核对按钮。
            <p data-testid="composer-w4-anchor-unknown">
              {i18n.t("mobile.codex.composer.w4AnchorUnknown")}
            </p>
          )}
          {w4AbandonedNotice && <p>{i18n.t("mobile.codex.composer.w4Abandoned")}</p>}
        </div>
      )}
      {isUiaRoute(sendInfo) && injectable && (
        <p data-testid="composer-uia-foreground-hint" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.codex.composer.desktopUia_foregroundHint")}
        </p>
      )}
      {/* 丁T3 接入② / 丁T6 复评：终端卡片在场提示条（**输入区仍可用**——不把输入框
          整个禁用是刻意的：用户可能正想把内容复制到卡片输入框；发送按钮仍可点，
          点了会按分流走。四态各一句话：可自由作答 → 承诺「作为回答发送」；
          不可作答/审批 → 指路卡片按钮或终端）。文案与回执同源常量，两处不会漂移。 */}
      {/* questionBlocked（待答问题不可在本框作答）不在此渲染——ModeBar 的
          「终端有待回答的问题」提示 + 输入框占位语已各说一次（2026-10-10 用户
          指令：同一条指引只显示一遍，三条同义提示堆叠是噪音） */}
      {injectable && cardPresence !== "none" && cardPresence !== "questionBlocked" && (
        <p
          data-testid="composer-card-presence"
          data-presence={cardPresence}
          className="mb-2 text-xs text-amber-700 dark:text-amber-400"
        >
          {cardPresence === "approve"
            ? i18n.t("mobile.composer.presenceApprove")
            : i18n.t("mobile.composer.presenceQuestion")}
        </p>
      )}
      {/* C04（队列展示收纳）：codex 队列暂停的解释与恢复入口**只在队列区**
          （CodexQueuePanel）——composer 不再常驻暂停说明/恢复/「本条先发送」；
          发送后只保留简短入队回执。C05：暂停期发送**入队但不派发**（服务端回
          codex_queued），用户在队列区对它「先处理这条」/撤回，或恢复整队。 */}
      {/* 投递中（灰3）：send await 全程在场——慢消费者长文投递可达分钟级，
          期间不空白；与既有回执并存（排队态的撤回/插队按钮不因发送而失联），
          完成后被结果 chip 覆盖（sending 翻转 false 即消失） */}
      {sending && (
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <span
            data-testid="send-receipt-delivering"
            className="rounded-full bg-[var(--btnp)]/10 px-2 py-0.5 text-xs text-[var(--tx)]"
          >
            <span className="mr-1 inline-block h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--btnp)] align-middle" />
            {i18n.t("mobile.composer.delivering")}
            <span className="ml-1 text-[var(--mut)]">
              {i18n.t("mobile.composer.deliveringHint")}
            </span>
          </span>
        </div>
      )}
      {/* 单回执槽（T4 复评 M3 语义对齐）：保留**最近一次队列操作**的终态——本端
          发送，或对任意行（含他端排队条目）的立即发送/修改/撤回：
          delivered/submitted/failed/gone。queued 态不再渲染 chip（由下方多列队
          列表取代），回执状态本身保留——乐观行即时反馈、失败对账与 3s 轮询仍以
          其驱动。codexUnknown 由待确认面板接管（下方独立块），不进 chip 容器 */}
      {dshReceiptCards}
      {receipt !== null && receipt.kind !== "queued" && receipt.kind !== "codexUnknown" && (
        <div className="mb-2 flex flex-wrap items-center gap-2">
          {receipt.kind === "delivered" && (
            <span
              data-testid="send-receipt-delivered"
              className="rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
            >
              {i18n.t("mobile.composer.delivered")}
            </span>
          )}
          {receipt.kind === "submitted" && (
            // D7/T3 中性回执（非确认成功亦非失败）：已投递未确认——agent 空闲后
            // 处理 TUI 内部队列里的消息；配色与 gone 同族（中性 slate），不带
            // 「（可重试）」——该语义仅属于 failed 态，出现在此会诱导双发
            <span
              data-testid="send-receipt-submitted"
              className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.composer.submitted")}
            </span>
          )}
          {receipt.kind === "failed" && (
            <span
              data-testid="send-receipt-failed"
              className="rounded-full bg-rose-500/10 px-2 py-0.5 text-xs text-rose-700 dark:bg-rose-400/10 dark:text-rose-400"
            >
              {i18n.t("mobile.composer.sendFailedRetry", { error: receipt.error })}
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
          {receipt.kind === "codex" && receipt.receipt.delivery === "accepted" && (
            // 已受理 ≠ Turn 完成（终态以投影为准）——措辞只说「正在执行」，
            // 绝不写「已完成/已送达」（设计 §11.1）
            <span
              data-testid="send-receipt-codex-accepted"
              className="rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
            >
              {i18n.t("mobile.codex.composer.codexAccepted")}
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
            (receipt.receipt.delivery === "not_sent" ||
              receipt.receipt.delivery === "rejected") && (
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
          {receipt.kind === "codexQueued" && (
            // 忙 Thread 留队——中性 chip（队列查看/撤回在 CodexQueuePanel）
            <>
              <span
                data-testid="send-receipt-codex-queued"
                className="rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
              >
                {i18n.t("mobile.codex.composer.codexQueued", { position: receipt.position })}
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
          {receipt.kind === "desktopAx" && (
            // **macOS AX 直写回执**。五档互不替代：
            //  delivered  → 绿色，可视为已送达
            //  notTouched → 中性，明确没碰输入框（草稿在）
            //  touchedNotSubmitted / maybeSubmitted → 琥珀，需人到 Mac 处理，**无重试**
            //  unavailable → 中性，环境问题
            <span
              data-testid="send-receipt-desktop-ax"
              data-variant={receipt.variant}
              data-reason={receipt.reasonCode ?? ""}
              className={
                receipt.variant === "delivered"
                  ? "rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
                  : receipt.variant === "touchedNotSubmitted" ||
                      receipt.variant === "maybeSubmitted"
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
          {receipt.kind === "desktopUia" && (
            // **Windows UIA 直写回执**。五档互不替代（与 AX 同一纪律）：
            //  delivered → 绿色；notTouched → 中性；touchedNotSubmitted/maybeSubmitted
            //  → 琥珀，需人到电脑处理，**无重试**；candidateDisabled → 中性（候选未开）。
            <span
              data-testid="send-receipt-desktop-uia"
              data-variant={receipt.variant}
              data-reason={receipt.reasonCode ?? ""}
              className={
                receipt.variant === "delivered" || receipt.variant === "observed"
                  ? "rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs text-emerald-700 dark:bg-emerald-400/10 dark:text-emerald-400"
                  : receipt.variant === "touchedNotSubmitted" ||
                      receipt.variant === "maybeSubmitted"
                    ? "rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
                    : "rounded-full bg-[var(--cb)]/70 px-2 py-0.5 text-xs text-[var(--mut)]"
              }
            >
              {desktopUiaCopy(
                receipt.variant === "notTouchedForegrounded" ? "notTouched" : receipt.variant,
                receipt.reasonCode
              )}
              {receipt.desktopMayHaveBeenForegrounded
                ? ` ${i18n.t("mobile.codex.composer.desktopUia_foregroundAttempted")}`
                : null}
              {receipt.variant !== "delivered" &&
              receipt.variant !== "observed" &&
              receipt.desktopViewMayHaveChanged
                ? ` ${i18n.t("mobile.codex.adapt.desktopViewMayHaveChanged")}`
                : null}
            </span>
          )}
          {receipt.kind === "desktopNativeQueue" && (
            // **Windows 官方 Codex App 原生队列回执**。六档互不替代：
            //  pending  → 中性「已提交，等待确认」（about_to_spawn，绝不写已入队）；
            //  queued   → 中性「已入队等待」，绝不写送达/回复/完成；
            //  observed → 中性「原线程已观察到消息」，仍不宣称回复；
            //  replied  → 绿色「已读到对应正式回复，回合完成」（唯一完成档）；
            //  not_sent → 红色「未发送（未触达队列）」，草稿保留；
            //  unknown  → 琥珀「结果未知，请桌面核对」，只读核对，无重发。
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
                // 手动刷新状态：仅 GET，零 POST；单次在途期间显示等待反馈。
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
                // 未知恢复态唯一出口：只读核对原动作（不提供普通重发）。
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
          {receipt.kind === "desktopAxUnconfirmed" && (
            // AX 未确认：**琥珀**，说明可能已发送；保留 actionId 锚，
            // 用户再点发送会按同 ID 只读核对（服务端不重发）。
            <span
              data-testid="send-receipt-desktop-ax-unconfirmed"
              data-action-id={receipt.actionId}
              className="rounded-full bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:bg-amber-400/10 dark:text-amber-400"
            >
              {i18n.t("mobile.codex.composer.desktopAx_unconfirmed")}
            </span>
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
      )}
      {/* S5：发送结果待确认（第五分类）——面板接管（结束转圈后保留消息与原动作；
          检查是否送达 / 报告问题 / 人工继续三件风险；绝不普通重试） */}
      {/* P1-1：W4 原稿保护期内的唯一核对出口——只按**原 id + 原票**做既有动作
          GET；不清稿、不解锚、不领替代票。无 W4 锚时才回落到既有 UIA 未决核对。 */}
      {(uiaUnresolved || w4StoredAnchor.kind === "anchor") && (
        <button
          type="button"
          data-testid="composer-uia-check"
          onClick={() => {
            // 保护态只允许**原票**路径；完整资格匹配时走 GET→一次验拒（与主发送
            // 按钮同一入口），否则只做 GET 核对。`unknown`（存储不可读/坏值）
            // 没有可用的原票——不渲染假按钮。
            if (w4StoredAnchor.kind === "anchor") {
              if (w4VerifyReady) void preflightW4ThenVerify(w4StoredAnchor);
              else void checkW4Original();
            } else void verifyUia();
          }}
        >
          {i18n.t("mobile.codex.composer.desktopUia_check")}
        </button>
      )}

      {receipt !== null && receipt.kind === "codexUnknown" && (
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
            disconnected={
              (!m2WindowsTextQualified(sendInfo) && codexDisconnected) ||
              (receipt.originIdentity !== undefined &&
                receipt.originIdentity !== currentTargetIdentity)
            }
            onRetryNewAction={retryNotSent}
            onReportIssue={(code) => handleReportIssue(code, receipt.actionId)}
            onSuccessorResolved={handleSuccessorResolved}
          />
        </div>
      )}
      {/* S5：诊断服务未部署的如实出口（不伪造上传成功）：明确「未开启」+ 复制摘要 */}
      {reportUnavailable && (
        <div
          data-testid="codex-report-unavailable"
          className="mb-2 rounded-lg bg-[var(--cb)]/70 px-3 py-2 text-xs text-[var(--mut)]"
        >
          <p>{i18n.t("reportIssue.unavailable")}</p>
          <p className="mt-0.5">{i18n.t("reportIssue.unavailableHint")}</p>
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
        </div>
      )}
      {/* D8 多列队列表（验收问题 #6）：完整 /session-queue 渲染——逐条预览 + 位次 +
          立即发送/修改/撤回三钮（按条 id，不限本端发送的条目）；「排队中 第 N 位」
          chip 已由本列表取代。位次沿用 position=0 容忍口径（并发消费窗口值 →
          「排队中」不带数字） */}
      {queueItems.length > 0 && (
        <div className="mb-2" data-testid="queue-list">
          <ul className="space-y-1">
            {queueItems.map((item) => (
              <li
                key={item.id}
                data-testid={`queue-row-${item.id}`}
                className="flex flex-wrap items-center gap-1.5 rounded-lg bg-amber-500/10 px-2 py-1 dark:bg-amber-400/10"
              >
                <span
                  data-testid={`queue-position-${item.id}`}
                  className="shrink-0 text-xs text-amber-700 dark:text-amber-300"
                >
                  {item.position >= 1
                    ? i18n.t("mobile.codex.queue.position", { n: item.position })
                    : i18n.t("mobile.composer.queuedNoPosition")}
                </span>
                <span
                  className="min-w-0 flex-1 truncate text-xs text-[var(--tx)]"
                  title={item.content}
                >
                  {queueItemPreview(item.content)}
                </span>
                <button
                  type="button"
                  data-testid="queue-jump"
                  disabled={busy || sending}
                  onClick={() => {
                    void handleJump(item);
                  }}
                  className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-700 disabled:opacity-40 dark:bg-amber-400/20 dark:text-amber-300"
                >
                  {i18n.t("mobile.composer.jumpNow")}
                </button>
                {item.editable !== false &&
                  (item.agentType === undefined ||
                    session.agentType === undefined ||
                    item.agentType === session.agentType) && (
                    <button
                      type="button"
                      data-testid="queue-edit"
                      disabled={busy || sending}
                      onClick={() => {
                        void handleEdit(item);
                      }}
                      className="rounded-full bg-amber-500/20 px-2 py-0.5 text-xs text-amber-700 disabled:opacity-40 dark:bg-amber-400/20 dark:text-amber-300"
                    >
                      {i18n.t("mobile.composer.editAction")}
                    </button>
                  )}
                <button
                  type="button"
                  data-testid="queue-retract"
                  disabled={busy || sending}
                  onClick={() => {
                    void handleRetract(item);
                  }}
                  className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)] disabled:opacity-40"
                >
                  {i18n.t("mobile.codex.queue.retract")}
                </button>
              </li>
            ))}
          </ul>
          <p data-testid="queue-hint" className="mt-1 text-[11px] text-[var(--mut)]">
            {i18n.t("mobile.composer.queueHint")}
          </p>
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
                      i18n.t("mobile.composer.uploadUploading", { name: a.name })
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
      {attachmentUnavailableCopy && (
        <p id="composer-attachment-unavailable" className="text-xs text-[var(--mut)]">
          {attachmentUnavailableCopy}
        </p>
      )}
      <div className="flex items-end gap-2">
        {/* 附件入口（2026-09-20）：+ 选择文件；「?」知情披露（存储到用户项目目录）。
            2026-10-04 用户裁决：两钮横排占横向空间 → 改上下竖排（+ 大在上、? 小在下） */}
        <span className="flex shrink-0 flex-col items-center gap-0.5">
          <input
            ref={fileInputRef}
            type="file"
            multiple
            className="hidden"
            data-testid="attach-file-input"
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
            aria-expanded={attachHintOpen}
            disabled={!canUpload}
            aria-describedby={attachmentUnavailable ? "composer-attachment-unavailable" : undefined}
            title={
              attachmentUnavailableCopy ??
              (noCwd
                ? i18n.t("mobile.composer.attachAddTitleNoCwd")
                : i18n.t("mobile.composer.attachAddTitle"))
            }
            onClick={() => fileInputRef.current?.click()}
            className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] disabled:opacity-40 dark:hover:bg-[var(--btnp)]"
          >
            <Plus size={20} />
          </button>
          <button
            type="button"
            data-testid="attach-help"
            aria-label={i18n.t("mobile.composer.attachHelpAria")}
            aria-expanded={attachHintOpen}
            onClick={() => setAttachHintOpen((v) => !v)}
            className="shrink-0 rounded-full p-0.5 text-[10px] leading-none text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
          >
            <CircleHelp size={10} />
          </button>
        </span>
        <textarea
          ref={inputRef}
          data-testid="composer-input"
          aria-label={i18n.t("mobile.composer.inputAria")}
          maxLength={MAX_SEND_CHARS}
          value={text}
          onChange={(e) => {
            // Q2：用户编辑即前移草稿版本（在途人工继续的迟到入队不得代清新草稿）
            draftVersionRef.current += 1;
            textVersionRef.current += 1;
            if (sendInfo?.channels?.includes("dsh_desktop")) releaseSettledDsh();
            setText(e.target.value.slice(0, MAX_SEND_CHARS));
          }}
          onPaste={uploadOnly ? undefined : handlePaste}
          rows={2}
          disabled={!injectable && !uploadOnly && !allowLocalDraft}
          readOnly={!injectable && !allowLocalDraft}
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
          className="min-h-0 flex-1 resize-none rounded-lg border border-[var(--cb)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)] focus:ring-2 focus:ring-[var(--btnp)] focus:outline-none disabled:opacity-50"
        />
        {dshTurnControl ? (
          <button
            type="button"
            data-testid={dshRunning ? "dsh-composer-stop" : "composer-send"}
            aria-label={i18n.t(
              dshRunning
                ? dshTurnControl.phase === "stopping"
                  ? "mobile.composer.stopStopping"
                  : "mobile.dshQuestions.stopTurn"
                : sending
                  ? "mobile.composer.sending"
                  : "mobile.composer.send"
            )}
            disabled={dshRunning ? !dshTurnControl.ready : !canSend}
            onClick={dshRunning ? () => void dshTurnControl.stop() : handleSend}
            className="inline-flex size-[30px] shrink-0 items-center justify-center rounded-full bg-[#4175ef] text-white transition-colors hover:bg-[#3266dc] focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 focus-visible:outline-none disabled:opacity-40"
          >
            {dshRunning ? (
              <Square size={14} fill="currentColor" aria-hidden="true" />
            ) : (
              <ArrowUp size={16} strokeWidth={2.5} aria-hidden="true" />
            )}
          </button>
        ) : stopAsPrimary ? (
          // T05：运行中 + 空稿 + 有可确认停止目标 → 主按钮 = 停止（点击才调既有
          // 定向打断；stopping 期间禁用——30 秒预算内不重按，双击 = 双发破坏性指令）
          <button
            type="button"
            data-testid="composer-stop"
            disabled={turnControl?.stopping === true}
            onClick={handleStopTurn}
            className="shrink-0 rounded-full bg-red-500/15 px-4 py-2 text-sm text-red-700 disabled:opacity-40 dark:text-red-300"
          >
            {i18n.t(
              turnControl?.stopping ? "mobile.composer.stopStopping" : "mobile.composer.stop"
            )}
          </button>
        ) : (
          <button
            type="button"
            data-testid="composer-send"
            disabled={!canSend}
            onClick={() => {
              // **冻结本次按钮意图**（点击帧读取，不依赖后续渲染/存储变化）。
              w4VerifyIntentRef.current = w4VerifyReady;
              void handleSend();
            }}
            className="shrink-0 rounded-full bg-[var(--btnp)]/10 px-4 py-2 text-sm text-[var(--tx)] disabled:opacity-40"
          >
            {i18n.t(
              sending
                ? "mobile.composer.sending"
                : w4StoredAnchor.kind === "anchor" && w4VerifyReady
                  ? "mobile.codex.composer.w4VerifySend"
                  : "mobile.composer.send"
            )}
          </button>
        )}
        {stopCompact && (
          // T05：已有草稿时主按钮保持发送，停止收进紧凑入口（spec §5：已有草稿时
          // 另在紧凑菜单保留停止入口）——同一控制器，互斥闸防双发
          <button
            type="button"
            data-testid="composer-stop-compact"
            aria-label={i18n.t("mobile.composer.stopCompactAria")}
            disabled={turnControl?.stopping === true}
            onClick={handleStopTurn}
            className="shrink-0 rounded-full border border-red-500/40 px-2 py-1 text-xs text-red-700 disabled:opacity-40 dark:text-red-300"
          >
            {i18n.t(
              turnControl?.stopping ? "mobile.composer.stopStopping" : "mobile.composer.stop"
            )}
          </button>
        )}
      </div>
      {/* T05：就近短状态（spec §5 最后行）。仅运行中且不可执行停止时出现一次；
          停止结果（不确定/无回合/失败）复用队列面板既有键，同一事实不两套措辞 */}
      {dshTurnControl?.phase === "unknown" && (
        <p role="status" className="text-xs text-[var(--mut)]">
          {i18n.t("mobile.codex.queue.interruptUncertain")}
        </p>
      )}
      {dshTurnControl?.phase === "failed" && (
        <p role="status" className="text-xs text-[var(--mut)]">
          {i18n.t("mobile.composer.stopUnavailable")}
        </p>
      )}
      {turnControl?.turnRunning && !turnControl.canStop && (
        <p data-testid="composer-stop-unavailable" className="mt-1 text-[11px] text-[var(--mut)]">
          {i18n.t("mobile.composer.stopUnavailable")}
        </p>
      )}
      {turnControl?.result?.kind === "uncertain" && (
        <p
          data-testid="composer-stop-uncertain"
          className="mt-1 text-[11px] text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.codex.queue.interruptUncertain")}
        </p>
      )}
      {turnControl?.result?.kind === "no_active_turn" && (
        <p data-testid="composer-stop-no-turn" className="mt-1 text-[11px] text-[var(--mut)]">
          {i18n.t("mobile.codex.queue.interruptNoTurn")}
        </p>
      )}
      {turnControl?.result?.kind === "failed" && (
        <p
          data-testid="composer-stop-failed"
          className="mt-1 text-[11px] text-rose-700 dark:text-rose-400"
        >
          {i18n.t("mobile.codex.queue.interruptFailed", {
            message: turnControl.result.message,
          })}
        </p>
      )}
      {/* 知情披露（2026-09-20 用户要求）：「?」点开才显示——附件落在用户项目目录，
          已本地 git 排除不会提交；项目收尾可整目录清理。看过即收、不平铺常驻 */}
      {attachHintOpen && (
        <p
          data-testid="attach-hint"
          className="mt-1 rounded-lg bg-[var(--cbg)] px-2 py-1.5 text-[11px] leading-4 text-[var(--mut)]"
        >
          {i18n.t("mobile.composer.attachHint")}
        </p>
      )}
    </div>
  );
}
